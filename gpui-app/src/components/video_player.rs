//! 灯箱里的 livephoto 播放器：把 [`weiback_player`] 的 RGBA 帧推成 GPUI 纹理。
//!
//! # 这一层只做三件事
//!
//! 1. **节拍**：按 `1/fps` 定时取帧。用**绝对时间**推进（`deadline += period`），
//!    不是 `sleep(period)` 循环 —— 后者每次调度误差会累积，播到后面越拖越慢。
//! 2. **纹理**：每帧包成 `RenderImage`（单帧、RGBA 直传，不编码）。
//! 3. **回收**：换帧后把上一帧 `window.drop_image()` 掉。gpui-pre 的纹理走
//!    `sprite_atlas`，**没有淘汰机制**，不手动收就是显存泄漏
//!    （灯箱原图已经踩过一次，见 `evict_cached_image`）。
//!
//! 解码本身在 `weiback-player` 的后台线程里，UI 线程只负责 `poll()`（非阻塞）。

use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::*;
use image::{Delay, Frame as ImageFrame, RgbaImage};
use tracing::debug;
use weiback_player::{Player, Poll};

/// 播放状态（UI 视角）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaybackState {
    /// 正在出帧。
    Playing,
    /// 播完了（回封面）。
    Finished,
    /// 解码失败（回封面 + 提示）。
    Failed,
}

pub struct VideoPlayer {
    player: Player,
    /// 当前要画的帧纹理。
    current: Option<Arc<RenderImage>>,
    /// 上一帧纹理，等下一次 `render` 时回收（没有 `Window` 拿不到 `drop_image`）。
    stale: Option<Arc<RenderImage>>,
    state: PlaybackState,
    /// 帧间隔，来自解码输出的 CFR 帧率。
    period: Duration,
    /// 下一帧的绝对时间点。
    deadline: Instant,
}

impl VideoPlayer {
    /// 用已经打开的 [`Player`] 建视图，并立刻开始按节拍取帧。
    pub fn new(player: Player, cx: &mut Context<Self>) -> Self {
        let period = player.info().frame_period();
        debug!(
            "video playback start: {}x{} @ {}fps (period {:?})",
            player.info().width,
            player.info().height,
            player.info().fps,
            period
        );
        let mut this = Self {
            player,
            current: None,
            stale: None,
            state: PlaybackState::Playing,
            period,
            deadline: Instant::now() + period,
        };
        this.start_ticking(cx);
        this
    }

    /// 当前状态。
    pub fn state(&self) -> PlaybackState {
        self.state
    }

    /// 失败原因（`Failed` 时有值）。
    pub fn error(&self) -> Option<String> {
        self.player.last_error()
    }

    /// 起节拍循环：每次等 `deadline` 到点，取一帧、重绘。
    fn start_ticking(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                let wait = this
                    .update(cx, |vp, _| {
                        vp.deadline.saturating_duration_since(Instant::now())
                    })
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

    /// 取一帧并安排下一拍；返回 `false` 表示结束。
    fn advance(&mut self, cx: &mut Context<Self>) -> bool {
        match self.player.poll() {
            Poll::Frame(frame) => {
                if let Some(texture) = frame_to_render_image(frame, self.period) {
                    self.stale = self.current.replace(texture);
                }
                self.deadline += self.period;
                cx.notify();
                true
            }
            // 生产者还在解码：保持节拍继续等（livephoto 解码远快于实时，
            // 正常路径上不会走到这里；真走到了也只是这一帧少画一次）。
            Poll::Pending => {
                self.deadline += self.period;
                true
            }
            Poll::Finished => {
                self.state = if self.player.last_error().is_some() {
                    PlaybackState::Failed
                } else {
                    PlaybackState::Finished
                };
                debug!("video playback finished: {:?}", self.state);
                cx.notify();
                false
            }
        }
    }

    /// 画当前帧（按 `max` 盒等比适配后再乘缩放倍数，与 [`AsyncImage::render_full`] 一致）。
    pub fn render(
        &mut self,
        window: &mut Window,
        max_w: f32,
        max_h: f32,
        scale: f32,
    ) -> AnyElement {
        // 上一帧到这里才回收：此刻它已经被新帧替换，不再被绘制。
        if let Some(old) = self.stale.take() {
            let _ = window.drop_image(old);
        }

        match self.current.clone() {
            Some(texture) => {
                let size = texture.size(0);
                let (w, h) = (size.width.0 as f32, size.height.0 as f32);
                let fit = (max_w / w).min(max_h / h).min(1.0) * scale;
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
fn frame_to_render_image(
    frame: weiback_player::Frame,
    period: Duration,
) -> Option<Arc<RenderImage>> {
    let buffer = RgbaImage::from_raw(frame.width, frame.height, frame.rgba)?;
    let delay = Delay::from_numer_denom_ms(period.as_millis().max(1) as u32, 1);
    Some(Arc::new(RenderImage::new(vec![ImageFrame::from_parts(
        buffer, 0, 0, delay,
    )])))
}
