//! 播放器：把帧源的同步取帧，变成 UI 可以“按节拍来拿”的东西。
//!
//! # 关键决定：节拍由内核决定，唤醒由消费者负责
//!
//! 帧走一个有界通道（容量 4）。解码线程 `send` 是**阻塞**的，于是：
//!
//! - 消费者按内核给的节拍取帧 → 解码线程正好被消费速度牵着走，不会先把
//!   整段解完囤在内存里（那正是 1080p 一帧 8MB 会炸的地方）。
//! - 消费者想“暂停” → 只要**不再 tick** 就行。背压天然实现了暂停，不需要控制指令、
//!   不需要共享状态机。这是本模块最省代码、也最不容易出竞态的一处设计。
//! - 消费者卡了一下（比如用户在缩放）→ 帧不会被丢弃，也不会累积延迟，
//!   只是整体慢半拍。对两三秒的 livephoto 完全可以接受。
//!
//! # 为什么是 `tick(now)` 而不只是 `poll()`
//!
//! 节拍是**媒体管线**的属性（固定帧率、音频主时钟、追帧/丢帧策略），不是 UI 的属性。
//! UI 只该回答“到点了吗、我该睡多久”，不该自己维护 `deadline += period` ——
//! 否则内核一换时间轴（见 `NOTES.md` D4 / TODO P8），所有调用方都得跟着改，
//! “player 的内部实现不影响调用方”这条要求就守不住了。
//!
//! [`Player::poll`] 仍然保留：它是“通道里现在有没有帧”的原始语义，给命令行小工具
//! 和测试用；UI 走 [`Player::tick`]。
//!
//! 反过来说，**如果将来做长视频 + 音频**，这套“背压即节拍”就不够了：
//! 那时音频是主时钟，视频要能主动追帧/丢帧，见 `NOTES.md` 的 D5 / TODO P8。
//! 追帧策略正是 [`Clock`] 要接手的地方 —— 调用方不需要知道它何时换掉。

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use tracing::warn;

use crate::error::{Error, Failure, Result};
use crate::ffmpeg::{FfmpegSource, SourceOptions};
use crate::frame::{Frame, VideoInfo};
use crate::source::FrameSource;

/// 播放器状态（由消费侧观察到的状态，不是解码线程内部状态）。
///
/// `#[non_exhaustive]`：以后细分（比如 `Stalled`）时，调用方已有的 `_` 分支继续成立。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum PlayerState {
    /// 还能继续取帧。
    Playing,
    /// 已经播完（正常结束）。
    Finished,
    /// 中途失败（解码错误/进程异常），分类与原因见 [`Player::failure`]。
    Failed,
}

/// 一次取帧的结果。
#[derive(Debug)]
pub enum Poll {
    /// 拿到一帧。
    Frame(Frame),
    /// 这一刻没有帧。
    ///
    /// 两种来源：还没到下一拍（[`Player::tick`]），或者生产者还在解码下一帧
    /// （[`Player::poll`]）。对消费者而言处理方式相同 —— 继续等下一拍。
    Pending,
    /// 播完了，回到封面。
    Finished,
}

/// 帧通道容量。
///
/// 4 帧 ≈ 160ms 的缓冲：足够吸收一次调度抖动，又不会让“暂停”变成
/// “还要再闪四帧才停”。容量越大越平滑、但越迟钝。
const CHANNEL_CAPACITY: usize = 4;

/// livephoto 播放器。
pub struct Player {
    info: VideoInfo,
    input: PathBuf,
    opts: SourceOptions,
    rx: Option<mpsc::Receiver<Frame>>,
    handle: Option<JoinHandle<()>>,
    /// 解码线程写、消费侧读的失败快照。
    failure: Arc<Mutex<Option<Error>>>,
    state: PlayerState,
    clock: Clock,
}

impl Player {
    /// 打开一个视频，立即开始解码（解码在后台线程，最多先解 4 帧就等待）。
    ///
    /// 探测与启动解码器发生在本函数内（约几十毫秒），因此错误能同步返回给调用方 ——
    /// 这对 UI 很重要：能立刻告诉用户“没找到解码器”还是“文件坏了”，
    /// 而不是开个空窗口等超时。
    ///
    /// **这是一个阻塞调用**（起子进程 + 读 `ffmpeg -i`）。UI 侧要放到后台线程/线程池里，
    /// 这一条属于调用方自己的调度职责，内核不替它猜。
    pub fn open(input: impl AsRef<Path>, opts: SourceOptions) -> Result<Self> {
        let input = input.as_ref().to_path_buf();
        let source = FfmpegSource::open(&input, opts)?;
        let info = *source.info();

        let (rx, handle, failure) = spawn_producer(source);
        Ok(Self {
            clock: Clock::new(info.frame_period()),
            info,
            input,
            opts,
            rx: Some(rx),
            handle: Some(handle),
            failure,
            state: PlayerState::Playing,
        })
    }

    /// 解码输出规格（尺寸/帧率/时长）。
    pub fn info(&self) -> &VideoInfo {
        &self.info
    }

    /// 当前状态。
    pub fn state(&self) -> PlayerState {
        self.state
    }

    /// 失败快照（仅 [`PlayerState::Failed`] 时有值）。
    ///
    /// 与构造期的 [`Result`] 同属一套分类（[`crate::FailureKind`]），
    /// 所以“打开就失败”和“播到一半失败”在 UI 侧可以走同一个文案函数。
    pub fn failure(&self) -> Option<Failure> {
        self.failure
            .lock()
            .ok()
            .and_then(|slot| slot.as_ref().map(Failure::from))
    }

    /// 有没有失败过（内部用，避免为一次判断克隆文案）。
    fn has_failed(&self) -> bool {
        self.failure
            .lock()
            .map(|slot| slot.is_some())
            .unwrap_or(false)
    }

    /// 非阻塞取一帧（通道里此刻有什么就给什么）。
    ///
    /// 不做节拍判断 —— 要按节拍播请用 [`Player::tick`]。
    pub fn poll(&mut self) -> Poll {
        let Some(rx) = self.rx.as_ref() else {
            return Poll::Finished;
        };
        match rx.try_recv() {
            Ok(frame) => Poll::Frame(frame),
            Err(mpsc::TryRecvError::Empty) => Poll::Pending,
            Err(mpsc::TryRecvError::Disconnected) => {
                self.state = if self.has_failed() {
                    PlayerState::Failed
                } else {
                    PlayerState::Finished
                };
                self.rx = None;
                Poll::Finished
            }
        }
    }

    /// 按内核节拍取一帧：UI 每次醒来调用一次。
    ///
    /// - 还没到下一拍 → [`Poll::Pending`]（调用方继续睡到 [`Player::next_deadline`]）。
    /// - 到点且有帧 → [`Poll::Frame`]，下一拍按**绝对时间**推进（不累加漂移）。
    /// - 生产者还没解出来 → [`Poll::Pending`]，这一拍让掉，不补帧。
    /// - 解码跟不上（落后超过一拍）→ 直接对齐到此刻，避免“补帧风暴”。
    /// - 播完/播挂 → [`Poll::Finished`]。
    ///
    /// 暂停就是**停止调用本函数**；恢复时因为落后超过一拍，会自动对齐到恢复时刻，
    /// 不会突然快放追上（长视频若需要“追帧丢帧”，改的是内核里的 [`Clock`]，
    /// 调用方不用动）。
    pub fn tick(&mut self, now: Instant) -> Poll {
        if !self.clock.due(now) {
            return Poll::Pending;
        }
        let poll = self.poll();
        if !matches!(poll, Poll::Finished) {
            self.clock.advance(now);
        }
        poll
    }

    /// 下一次该醒来的时间点；`None` 表示还没起步（应当立刻 tick 一次）。
    ///
    /// 调用方的定时器只要睡到这一刻即可 —— 具体是 1/fps、音频时钟还是 PTS，
    /// 由内核决定。
    pub fn next_deadline(&self) -> Option<Instant> {
        self.clock.next
    }

    /// 等到下一帧或超时（留给“同步等待”的调用方，比如命令行小工具）。
    ///
    /// 同样不做节拍判断：它取到的是通道里的下一帧，不是“这一刻该显示的帧”。
    pub fn recv_timeout(&mut self, timeout: Duration) -> Option<Frame> {
        let rx = self.rx.as_ref()?;
        match rx.recv_timeout(timeout) {
            Ok(frame) => Some(frame),
            Err(mpsc::RecvTimeoutError::Timeout) => None,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                self.state = if self.has_failed() {
                    PlayerState::Failed
                } else {
                    PlayerState::Finished
                };
                self.rx = None;
                None
            }
        }
    }

    /// 从头重播（循环播放的用法：`Finished` 后调一次）。
    ///
    /// 与 [`Player::open`] 一样是阻塞调用（会重新探测并起进程）。
    pub fn restart(&mut self) -> Result<()> {
        self.stop();
        let source = FfmpegSource::open(&self.input, self.opts)?;
        let (rx, handle, failure) = spawn_producer(source);
        self.rx = Some(rx);
        self.handle = Some(handle);
        self.failure = failure;
        self.state = PlayerState::Playing;
        self.clock.reset();
        Ok(())
    }

    /// 停止并回收解码线程（幂等）。
    pub fn stop(&mut self) {
        // 丢掉接收端 → 生产者的阻塞 send 立刻返回 Err → 线程退出 → Drop 回收子进程。
        self.rx = None;
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
        if self.state == PlayerState::Playing {
            self.state = PlayerState::Finished;
        }
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.stop();
    }
}

/// 播放节拍：决定“这一拍该不该出帧”，以及下一拍的时间点。
///
/// 纯逻辑（不碰线程/IO），因此可以脱离 ffmpeg 单测 —— 见文件末尾的测试。
/// 放在内核里的理由：帧率、主时钟、追帧策略都是媒体管线的属性；换实现时
/// 只改这个结构，调用方的 `tick` / `next_deadline` 调用方式不变。
#[derive(Debug, Clone, Copy)]
struct Clock {
    period: Duration,
    /// `None` = 还没起步。首次 [`due`](Self::due) 时把起点定在 `now + period`，
    /// 与“建好视图后先等一拍、再出首帧”的旧行为一致。
    next: Option<Instant>,
}

impl Clock {
    fn new(period: Duration) -> Self {
        Self {
            // 防御 0：0 周期会让 tick 变成忙等。
            period: period.max(Duration::from_micros(1)),
            next: None,
        }
    }

    /// 到点了吗？首次调用顺带起步（返回 `false`，第一拍等一个周期）。
    fn due(&mut self, now: Instant) -> bool {
        match self.next {
            None => {
                self.next = Some(now + self.period);
                false
            }
            Some(next) => now >= next,
        }
    }

    /// 这一拍消费掉（出了帧，或生产者还没解出来）：按绝对时间推进，不累加漂移；
    /// 落后超过一拍（UI 卡顿、进程被挂起）就直接对齐到 `now`，不补帧风暴。
    fn advance(&mut self, now: Instant) {
        let base = self.next.unwrap_or(now);
        let candidate = base + self.period;
        self.next = Some(if candidate <= now {
            now + self.period
        } else {
            candidate
        });
    }

    /// 重新起步（重播 / 暂停恢复）：下一拍重新从 `now + period` 开始。
    fn reset(&mut self) {
        self.next = None;
    }
}

/// 起解码线程，返回接收端、线程句柄、失败槽。
fn spawn_producer(
    mut source: FfmpegSource,
) -> (
    mpsc::Receiver<Frame>,
    JoinHandle<()>,
    Arc<Mutex<Option<Error>>>,
) {
    let (tx, rx) = mpsc::sync_channel::<Frame>(CHANNEL_CAPACITY);
    let failure: Arc<Mutex<Option<Error>>> = Arc::new(Mutex::new(None));
    let slot = failure.clone();

    let handle = std::thread::Builder::new()
        .name("weiback-player-decode".into())
        .spawn(move || {
            loop {
                match source.next_frame() {
                    Ok(Some(frame)) => {
                        // 阻塞发送：消费端多快，解码就多快（见模块文档）。
                        if tx.send(frame).is_err() {
                            break;
                        }
                    }
                    Ok(None) => break,
                    Err(e) => {
                        warn!("解码中断：{e}");
                        if let Ok(mut slot) = slot.lock() {
                            *slot = Some(e);
                        }
                        break;
                    }
                }
            }
        })
        .expect("spawn decode thread");

    (rx, handle, failure)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_waits_one_period_before_the_first_frame() {
        let t0 = Instant::now();
        let mut clock = Clock::new(Duration::from_millis(40));

        assert!(!clock.due(t0), "第一拍应先等一个周期");
        assert_eq!(
            clock.next,
            Some(t0 + Duration::from_millis(40)),
            "起点应固定下来"
        );
        assert!(clock.due(t0 + Duration::from_millis(40)), "到点就该出帧");
    }

    #[test]
    fn clock_advances_on_absolute_time_without_drift() {
        // 24fps：1e6/24 不是整数微秒，用累加式 sleep 会漂；绝对时间推进不会。
        let period = Duration::from_micros(41_667);
        let t0 = Instant::now();
        let mut clock = Clock::new(period);
        let _ = clock.due(t0);

        for beat in 1..=100u32 {
            let at = t0 + period * beat;
            assert!(clock.due(at), "第 {beat} 拍应到点");
            clock.advance(at);
        }
        assert_eq!(
            clock.next,
            Some(t0 + period * 101),
            "100 拍之后不该有任何累积漂移"
        );
    }

    #[test]
    fn clock_realigns_instead_of_bursting_after_a_stall() {
        let period = Duration::from_millis(40);
        let t0 = Instant::now();
        let mut clock = Clock::new(period);
        let _ = clock.due(t0);

        // UI 被卡了 2 秒（切窗口、缩放、系统挂起）。
        let resumed = t0 + Duration::from_secs(2);
        clock.advance(resumed);

        assert_eq!(
            clock.next,
            Some(resumed + period),
            "应重新对齐到现在，而不是把落后的 50 帧一次补出来"
        );
        assert!(!clock.due(resumed), "对齐后要再等一拍才出帧");
    }

    #[test]
    fn reset_restarts_the_wait() {
        let t0 = Instant::now();
        let period = Duration::from_millis(40);
        let mut clock = Clock::new(period);
        let _ = clock.due(t0);
        clock.advance(t0 + period);

        clock.reset();
        let resumed = t0 + Duration::from_secs(10);
        assert!(!clock.due(resumed), "重播后的第一拍也要等一个周期");
        assert!(clock.due(resumed + period));
    }
}
