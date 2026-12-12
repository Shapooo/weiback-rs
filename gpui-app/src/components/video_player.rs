//! 灯箱里的 livephoto 播放器：把 [`weiback_player`] 的 RGBA 帧推成 GPUI 纹理。
//!
//! # 这一层做四件事
//!
//! 1. **唤醒**：睡到内核给出的下一拍（`Player::next_deadline`），醒来问内核
//!    “这一刻有帧吗”（`Player::tick`）。节拍本身在 `weiback-player` 里 ——
//!    将来换成音频主时钟 / 追帧丢帧，这里一行都不用改；**暂停就是不再 tick**。
//! 2. **纹理**：每帧包成 `RenderImage`（单帧、RGBA 直传，不编码）。
//! 3. **回收**：换帧后把上一帧 `window.drop_image()` 掉。gpui-pre 的纹理走
//!    `sprite_atlas`，**没有淘汰机制**，不手动收就是显存泄漏
//!    （灯箱原图已经踩过一次，见 `evict_cached_image`）。
//! 4. **重绘**：它必须是**真正的 view**（实现 [`Render`]，由灯箱 `.child(player)`
//!    插进元素树）。gpui 的重绘判定只认 dispatch tree 里的 view
//!    （`prepaint_view` 登记 view 节点，`mark_view_dirty` 沿 view 路径上溯），
//!    所以“非 view 实体”的 `cx.notify()` 只会通知 observers + 标记窗口脏，
//!    **不会**让读它的那张图重画 —— 这正是本文件曾经“能解码、能出帧、画面不动”的原因。
//!    由于播放器不认识视口与手势，可用盒子与缩放由灯箱每帧告知
//!    （[`VideoPlayer::set_stage`]；变化时才 notify，避免每帧空转）。
//!
//! 解码本身在 `weiback-player` 的后台线程里，UI 线程只负责 `tick()`（非阻塞）。

use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::*;
use image::{Delay, Frame as ImageFrame, RgbaImage};
use tracing::debug;
use weiback_player::{Failure, Frame, Player, PlayerState, Poll};

/// 灯箱给出的画布约束：可用盒子（未缩放）+ 缩放倍数。
///
/// 播放器自己不该知道视口大小、更不该知道灯箱的缩放/拖拽状态 ——
/// 那些是宿主的策略，所以这里只被动接收。
#[derive(Clone, Copy, PartialEq)]
struct Stage {
    max_w: f32,
    max_h: f32,
    scale: f32,
}

impl Default for Stage {
    fn default() -> Self {
        Self {
            max_w: 0.0,
            max_h: 0.0,
            scale: 1.0,
        }
    }
}

pub struct VideoPlayer {
    player: Player,
    /// 当前要画的帧纹理。
    current: Option<Arc<RenderImage>>,
    /// 上一帧纹理，等下一次 `render` 时回收（没有 `Window` 拿不到 `drop_image`）。
    stale: Option<Arc<RenderImage>>,
    /// 帧间隔：只用于给 `RenderImage` 的 `Delay` 占位，**不参与节拍**。
    frame_period: Duration,
    /// 灯箱给的画布约束（`set_stage` 写入）。
    stage: Stage,
    /// 已出帧数：只用于排障日志（首帧/总帧数），不参与任何逻辑。
    frames: u64,
}

impl VideoPlayer {
    /// 用已经打开的 [`Player`] 建视图，并立刻开始按节拍取帧。
    pub fn new(player: Player, cx: &mut Context<Self>) -> Self {
        let frame_period = player.info().frame_period();
        debug!(
            "video playback start: {}x{} @ {}fps (period {:?})",
            player.info().width,
            player.info().height,
            player.info().fps,
            frame_period
        );
        let mut this = Self {
            player,
            current: None,
            stale: None,
            frame_period,
            stage: Stage::default(),
            frames: 0,
        };
        this.start_ticking(cx);
        this
    }

    /// 灯箱每帧告知“画在这块盒子里、乘这个缩放倍数”。
    ///
    /// 只有变化时才 `notify`：缩放/窗口尺寸改变要立刻按新盒子重排，
    /// 否则子 view 的 prepaint 会被缓存复用（父视图重绘不等于子 view 重绘）。
    pub fn set_stage(&mut self, max_w: f32, max_h: f32, scale: f32, cx: &mut Context<Self>) {
        let next = Stage {
            max_w,
            max_h,
            scale,
        };
        if self.stage != next {
            self.stage = next;
            cx.notify();
        }
    }

    /// 当前状态（由内核给出，UI 不再维护第二套状态机）。
    pub fn state(&self) -> PlayerState {
        self.player.state()
    }

    /// 失败快照（`Failed` 时有值）。
    pub fn failure(&self) -> Option<Failure> {
        self.player.failure()
    }

    /// 起循环：睡到内核给的下一拍，tick 一次，重绘。
    fn start_ticking(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                let wait = this
                    .update(cx, |vp, _| vp.next_wait())
                    .unwrap_or(Duration::ZERO);
                cx.background_executor().timer(wait).await;

                let keep_going = this.update(cx, |vp, cx| vp.advance(cx)).unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        })
        .detach();
    }

    /// 离下一拍还有多久（还没起步就是 0：立刻问内核一次）。
    fn next_wait(&self) -> Duration {
        self.player
            .next_deadline()
            .map_or(Duration::ZERO, |deadline| {
                deadline.saturating_duration_since(Instant::now())
            })
    }

    /// 醒来取一帧并安排下一拍；返回 `false` 表示结束。
    fn advance(&mut self, cx: &mut Context<Self>) -> bool {
        match self.player.tick(Instant::now()) {
            Poll::Frame(frame) => {
                let (width, height) = frame.size();
                if let Some(texture) = frame_to_render_image(frame, self.frame_period) {
                    self.stale = self.current.replace(texture);
                    self.frames += 1;
                    if self.frames == 1 {
                        // 首帧日志 = “解码器真的出帧了”的判据：看到它就说明剩下的
                        // 只是“画没画出来”，与解码/路径无关。
                        debug!("first frame {width}x{height}");
                    }
                }
                cx.notify();
                true
            }
            // 内核说“这一拍没有帧”（未到点，或生产者还没解出来）：继续等下一拍。
            Poll::Pending => true,
            Poll::Finished => {
                debug!(
                    "video playback finished: {:?}, frames={}",
                    self.player.state(),
                    self.frames
                );
                cx.notify();
                false
            }
        }
    }

    /// 丢弃所有纹理（回封面/关灯箱时调用）。`current` 也要 drop，否则残留一张原图大小的纹理。
    pub fn release(&mut self, window: &mut Window) {
        for texture in [self.current.take(), self.stale.take()]
            .into_iter()
            .flatten()
        {
            let _ = window.drop_image(texture);
        }
    }
}

impl Render for VideoPlayer {
    /// 画当前帧（按 `stage` 盒等比适配后再乘缩放倍数，与 [`AsyncImage::render_full`] 一致）。
    ///
    /// 这里**必须**是真 view 的 `render`（而不是普通方法）：`advance()` 里的
    /// `cx.notify()` 只有对 dispatch tree 里的 view 才会换来一次重绘。
    fn render(&mut self, window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        // 上一帧到这里才回收：此刻它已经被新帧替换，不再被绘制。
        if let Some(old) = self.stale.take() {
            let _ = window.drop_image(old);
        }

        match self.current.clone() {
            Some(texture) => {
                let size = texture.size(0);
                let (w, h) = (size.width.0 as f32, size.height.0 as f32);
                let fit =
                    (self.stage.max_w / w).min(self.stage.max_h / h).min(1.0) * self.stage.scale;
                img(ImageSource::Render(texture))
                    .w(px(w * fit))
                    .h(px(h * fit))
                    .into_any_element()
            }
            None => div()
                .text_color(rgb(0xffffff))
                .child("解码中…")
                .into_any_element(),
        }
    }
}

impl Drop for VideoPlayer {
    fn drop(&mut self) {
        // 纹理由 `release` 负责（这里没有 Window）；解码线程与子进程由 Player 的 Drop 收掉。
        self.player.stop();
    }
}

/// 一帧 RGBA → 单帧 `RenderImage`。
///
/// `Delay` 取帧周期：`img()` 遇到多帧才会自动播放，这里单帧，Delay 只是占位；
/// 但填真实值可以让将来"改成一次塞多帧"时不改这段代码。
fn frame_to_render_image(frame: Frame, period: Duration) -> Option<Arc<RenderImage>> {
    let (width, height, rgba) = frame.into_rgba();
    let buffer = RgbaImage::from_raw(width, height, rgba)?;
    let delay = Delay::from_numer_denom_ms(period.as_millis().max(1) as u32, 1);
    Some(Arc::new(RenderImage::new(vec![ImageFrame::from_parts(
        buffer, 0, 0, delay,
    )])))
}
