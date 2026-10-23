//! 播放器：把帧源的同步取帧，变成 UI 可以“按节拍来拿”的东西。
//!
//! # 一个关键决定：节拍由“消费者”掌握
//!
//! 帧走一个有界通道（容量 4）。解码线程 `send` 是**阻塞**的，于是：
//!
//! - UI 按 `1/fps` 的节奏取帧 → 解码线程正好被消费速度牵着走，不会先把
//!   整段解完囤在内存里（那正是 1080p 一帧 8MB 会炸的地方）。
//! - UI 想“暂停” → 只要**不再取**就行。背压天然实现了暂停，不需要控制指令、
//!   不需要共享状态机。这是本模块最省代码、也最不容易出竞态的一处设计。
//! - UI 卡了一下（比如用户在缩放）→ 帧不会被丢弃，也不会累积延迟，
//!   只是整体慢半拍。对两三秒的 livephoto 完全可以接受。
//!
//! 反过来说，**如果将来做长视频 + 音频**，这套“背压即节拍”就不够了：
//! 那时音频是主时钟，视频要能主动追帧/丢帧，见 `NOTES.md` 的 D5 / TODO P8。

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;

use tracing::warn;

use crate::error::Result;
use crate::ffmpeg::{FfmpegSource, SourceOptions};
use crate::frame::{Frame, VideoInfo};
use crate::source::FrameSource;

/// 播放器状态（由消费侧观察到的状态，不是解码线程内部状态）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlayerState {
    /// 还能继续取帧。
    Playing,
    /// 已经播完（正常结束）。
    Finished,
    /// 中途失败（解码错误/进程异常），原因见 [`Player::last_error`]。
    Failed,
}

/// 一次取帧的结果。
#[derive(Debug)]
pub enum Poll {
    /// 拿到一帧。
    Frame(Frame),
    /// 暂时没有（生产者还在解码下一帧）。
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
    last_error: Arc<Mutex<Option<String>>>,
    state: PlayerState,
}

impl Player {
    /// 打开一个视频，立即开始解码（解码在后台线程，最多先解 4 帧就等待）。
    ///
    /// 探测与启动解码器发生在本函数内（约几十毫秒），因此错误能同步返回给调用方 ——
    /// 这对 UI 很重要：能立刻告诉用户“没找到解码器”还是“文件坏了”，
    /// 而不是开个空窗口等超时。
    pub fn open(input: impl AsRef<Path>, opts: SourceOptions) -> Result<Self> {
        let input = input.as_ref().to_path_buf();
        let source = FfmpegSource::open(&input, opts)?;
        let info = *source.info();

        let (rx, handle, last_error) = spawn_producer(source);
        Ok(Self {
            info,
            input,
            opts,
            rx: Some(rx),
            handle: Some(handle),
            last_error,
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

    /// 失败原因（仅 [`PlayerState::Failed`] 时有值）。
    pub fn last_error(&self) -> Option<String> {
        self.last_error.lock().ok().and_then(|e| e.clone())
    }

    /// 非阻塞取一帧（UI 每帧调用一次，配合自己的节拍器）。
    pub fn poll(&mut self) -> Poll {
        let Some(rx) = self.rx.as_ref() else {
            return Poll::Finished;
        };
        match rx.try_recv() {
            Ok(frame) => Poll::Frame(frame),
            Err(mpsc::TryRecvError::Empty) => Poll::Pending,
            Err(mpsc::TryRecvError::Disconnected) => {
                self.state = if self.last_error().is_some() {
                    PlayerState::Failed
                } else {
                    PlayerState::Finished
                };
                self.rx = None;
                Poll::Finished
            }
        }
    }

    /// 等到下一帧或超时（留给“同步等待”的调用方，比如命令行小工具）。
    pub fn recv_timeout(&mut self, timeout: Duration) -> Option<Frame> {
        let rx = self.rx.as_ref()?;
        match rx.recv_timeout(timeout) {
            Ok(frame) => Some(frame),
            Err(mpsc::RecvTimeoutError::Timeout) => None,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                self.state = if self.last_error().is_some() {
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
    pub fn restart(&mut self) -> Result<()> {
        self.stop();
        let source = FfmpegSource::open(&self.input, self.opts)?;
        let (rx, handle, last_error) = spawn_producer(source);
        self.rx = Some(rx);
        self.handle = Some(handle);
        self.last_error = last_error;
        self.state = PlayerState::Playing;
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

/// 起解码线程，返回接收端、线程句柄、错误槽。
fn spawn_producer(
    mut source: FfmpegSource,
) -> (
    mpsc::Receiver<Frame>,
    JoinHandle<()>,
    Arc<Mutex<Option<String>>>,
) {
    let (tx, rx) = mpsc::sync_channel::<Frame>(CHANNEL_CAPACITY);
    let last_error: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let slot = last_error.clone();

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
                            *slot = Some(e.to_string());
                        }
                        break;
                    }
                }
            }
        })
        .expect("spawn decode thread");

    (rx, handle, last_error)
}
