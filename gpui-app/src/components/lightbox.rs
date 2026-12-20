//! 灯箱：原图查看 + livephoto 播放，滚轮缩放（1～10x）+ 放大后拖拽平移。
//!
//! 自包含 Entity：图片为子 Entity（全量加载）；点击图片（未拖拽）、
//! 背景与 ESC 由外层 `Dialog` 经 `on_close` 回调关闭。
//!
//! livephoto 的交互（它是唯一有第二态的东西，所以可以和"点一下关闭"共存）：
//! - 打开即播（“活图”的默认预期）：`new` 里就启动解码，不等鼠标
//! - 播放中：**点一下停止**，回到封面（不关闭）；封面再点一下＝重播
//! - 关闭仍走 ESC / 点背景 / 关闭按钮
//!
//! 只是浏览、不打算播图片时不会白起进程：非 livephoto 的 `video_url` 为 `None`，
//! 启动路径直接返回。

use std::rc::Rc;

use gpui_kit::component::{Icon, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{AppContext as _, *};
use gpui_kit_assets::IconName;
use tracing::debug;
use weiback::core::task::AttachedImage;
use weiback_player::{Failure, FailureKind, Player, PlayerState, SourceOptions};

use super::async_image::AsyncImage;
use super::post_card::attached_id;
use super::video_player::VideoPlayer;
use crate::backend::{BackendClient, GetVideoPath};

/// 灯箱关闭回调（图片点击，由父视图清状态并回收纹理）。
/// 用真实 `&mut Window` 而非窗口句柄：同步事件回调里窗口已从 `cx.windows` 取出，
/// `window_handle.update` 必然失败。
pub type OnLightboxClose = Rc<dyn Fn(&mut Window, &mut App)>;

/// 解码输出的长边上限：灯箱最大也就千把像素，再大只是白吃内存与带宽。
const VIDEO_MAX_EDGE: u32 = 1280;
/// 播放帧率：把 VFR 重采样成 CFR，播放端只需固定节拍。
const VIDEO_FPS: f32 = 24.0;

struct DragState {
    start_x: f32,
    start_y: f32,
    orig_x: f32,
    orig_y: f32,
    moved: bool,
}

pub struct LightboxView {
    image: Entity<AsyncImage>,
    scale: f32,
    offset_x: f32,
    offset_y: f32,
    drag: Option<DragState>,
    on_close: Option<OnLightboxClose>,
    /// livephoto 的视频 URL（非 livephoto 为 `None`，此时点击仍是"关闭"）。
    video_url: Option<String>,
    /// 播放器实体：打开灯箱（`new`）时就创建并自动开播；停止/播完回封面时置 `None`。
    playback: Option<Entity<VideoPlayer>>,
    /// 正在解析路径/启动解码器（防重复点击重复起进程）。
    starting: bool,
    /// 播放失败的一句话，压在封面底部。
    play_error: Option<String>,
}

impl LightboxView {
    pub fn new(image: AttachedImage, cx: &mut Context<Self>) -> Self {
        let blob_id = attached_id(&image).to_string();
        let video_url = match &image {
            AttachedImage::LivePhoto { video_url, .. } => Some(video_url.clone()),
            _ => None,
        };
        debug!("lightbox open: {blob_id} live={}", video_url.is_some());
        let image = cx.new(|cx| AsyncImage::new_full(blob_id, cx));
        let mut this = Self {
            image,
            scale: 1.0,
            offset_x: 0.0,
            offset_y: 0.0,
            drag: None,
            on_close: None,
            video_url,
            playback: None,
            starting: false,
            play_error: None,
        };
        // 活图打开就播：首帧到之前仍显示封面，播完自动回封面（再点一下＝重播）。
        // 非 livephoto 时 `video_url` 为 `None`，这里什么都不做。
        this.start_playback(cx);
        this
    }

    pub fn set_on_close(&mut self, cb: OnLightboxClose) {
        self.on_close = Some(cb);
    }

    /// 丢弃框架侧纹理：资产缓存无淘汰，原图 RGBA（可达上百 MB）常驻即泄漏；
    /// LRU 里的小字节还在，重开灯箱只是再解一次（后台线程）。
    pub(crate) fn evict_cached_image(&self, cx: &mut App) {
        if let Some(image) = self.image.read(cx).loaded_image() {
            debug!("lightbox evict texture: bytes={}", image.bytes.len());
            ImageSource::Image(image).remove_asset(cx);
        }
    }

    /// 关闭释放：原图纹理 + 播放器纹理都要手动收（框架不淘汰）。
    pub(crate) fn evict_all_textures(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.evict_cached_image(cx);
        if let Some(player) = self.playback.take() {
            player.update(cx, |vp, _| vp.release(window));
        }
    }

    fn zoom(&mut self, delta_y: f32, cx: &mut Context<Self>) {
        let factor = if delta_y < 0.0 { 1.1 } else { 1.0 / 1.1 };
        self.scale = (self.scale * factor).clamp(1.0, 10.0);
        if self.scale <= 1.0 {
            self.scale = 1.0;
            self.offset_x = 0.0;
            self.offset_y = 0.0;
        }
        cx.notify();
    }

    /// 关闭灯箱：触发父视图关闭回调。
    ///
    /// 关联函数且以 `&Entity` 调用：调用点在 `on_mouse_up` 的 `up_view.update`
    /// 释放租借之后；父视图的回调会再次 `lb.update` 回收纹理，嵌套更新会 panic。
    fn close(view: &Entity<Self>, window: &mut Window, cx: &mut App) {
        let cb = view.read(cx).on_close.clone();
        if let Some(cb) = cb {
            cb(window, cx);
        }
    }

    /// 这条帖子有没有可播的视频（决定"点一下"是播放还是关闭）。
    fn can_play(&self) -> bool {
        self.video_url.is_some()
    }

    fn is_playing(&self) -> bool {
        self.playback.is_some()
    }

    /// 解析本地路径 → 后台启动解码器 → 建播放器实体。
    ///
    /// 两步都不能占用 UI 线程：`get_video_path` 要走后端 actor，
    /// `Player::open` 要跑一次 `ffmpeg -i` 探测（几十毫秒）。
    fn start_playback(&mut self, cx: &mut Context<Self>) {
        if self.starting || self.playback.is_some() {
            return;
        }
        let Some(url) = self.video_url.clone() else {
            return;
        };
        self.starting = true;
        self.play_error = None;
        cx.notify();
        debug!("livephoto playback requested: url={url}");

        let client: BackendClient = cx.read_global(|c: &BackendClient, _| c.clone());
        cx.spawn(async move |this, cx| {
            let path = match client.call(GetVideoPath { url: url.clone() }).await {
                Ok(Some(path)) => path,
                Ok(None) => {
                    debug!("livephoto video missing: url={url}");
                    this.update(cx, |lb, _| lb.fail_playback("视频文件缺失，可在失败页重下"))
                        .ok();
                    return;
                }
                Err(e) => {
                    debug!("GetVideoPath failed: {e}");
                    this.update(cx, |lb, _| lb.fail_playback(&e.to_string()))
                        .ok();
                    return;
                }
            };
            debug!("livephoto path resolved: {path}");

            let options = SourceOptions {
                max_edge: VIDEO_MAX_EDGE,
                fps: VIDEO_FPS,
            };
            // 阻塞活（起子进程 + 探测）丢到后台线程池，别卡前台执行器。
            let opened = cx
                .background_executor()
                .spawn(async move { Player::open(path, options) })
                .await;

            this.update(cx, |lb, cx| {
                lb.starting = false;
                match opened {
                    Ok(player) => {
                        debug!("player opened: state={:?}", player.state());
                        lb.playback = Some(cx.new(|cx| VideoPlayer::new(player, cx)));
                    }
                    Err(e) => {
                        let failure = Failure::from(&e);
                        debug!("player open failed: {}", failure.message());
                        lb.play_error = Some(playback_error_text(&failure));
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// 停止播放：先释放纹理再丢实体（没有 Window 时纹理收不掉）。
    fn stop_playback(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(player) = self.playback.take() {
            player.update(cx, |vp, _| vp.release(window));
        }
        cx.notify();
    }

    fn fail_playback(&mut self, reason: &str) {
        self.starting = false;
        self.play_error = Some(reason.to_string());
    }

    /// 播放自然结束/失败：回到封面（并释放纹理、保留原因）。
    fn settle_playback(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(player) = self.playback.clone() else {
            return;
        };
        let (state, failure) = {
            let view = player.read(cx);
            (view.state(), view.failure())
        };
        if !matches!(state, PlayerState::Finished | PlayerState::Failed) {
            return;
        }
        self.stop_playback(window, cx);
        if let Some(failure) = failure {
            self.play_error = Some(playback_error_text(&failure));
        }
    }
}

/// 播放失败 → 给用户看的一句话（“打开就失败”和“播到一半失败”共用同一套分类）。
fn playback_error_text(failure: &Failure) -> String {
    match failure.kind() {
        // 解码器找不到 / 起不来：都归到“装包不完整”，引导用户重装。
        FailureKind::Locate | FailureKind::Binary => {
            "未找到可用的视频解码器（安装包可能不完整）".to_string()
        }
        _ => format!("这个 live 图播不了：{}", failure.message()),
    }
}

fn px_f(p: Pixels) -> f32 {
    f32::from(p)
}

/// 封面上的播放按钮（居中圆形）。
fn play_overlay() -> AnyElement {
    div()
        .absolute()
        .inset_0()
        .flex()
        .items_center()
        .justify_center()
        .child(
            div()
                .size(px(64.))
                .rounded_full()
                .bg(hsla(0., 0., 0., 0.45))
                .text_color(hsla(0., 0., 1., 0.9))
                .flex()
                .items_center()
                .justify_center()
                .child(Icon::new(IconName::Play).with_size(px(32.))),
        )
        .into_any_element()
}

impl Render for LightboxView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // 播完/播挂 → 回封面（渲染前收敛状态，避免多一帧空窗）。
        self.settle_playback(window, cx);

        let view = cx.entity();
        let vp = window.viewport_size();
        let max_w = px_f(vp.width) * 0.9;
        let max_h = px_f(vp.height) * 0.9;
        let scale = self.scale;
        let (ox, oy) = (self.offset_x, self.offset_y);
        let dragging = self.drag.is_some();
        let playing = self.is_playing();
        let can_play = self.can_play();
        let starting = self.starting;

        let content = match self.playback.as_ref() {
            // 播放器是**真 view**：先把可用盒子与缩放告诉它（灯箱才知道视口与手势），
            // 再把它插进元素树。这样它每出一帧的 `cx.notify()` 才会真的重绘这张图；
            // 若只当普通方法调（`vp.render(window, ..)`），notify 只会标记窗口脏，
            // 灯箱视图不会重渲染 —— 表现为“能解码、能出帧，画面一动不动”。
            Some(player) => {
                player.update(cx, |vp, cx| vp.set_stage(max_w, max_h, scale, cx));
                player.clone().into_any_element()
            }
            None => self.image.read(cx).render_full(max_w, max_h, scale),
        };

        let mut stage_inner = div().relative().left(px(ox)).top(px(oy)).child(content);
        if can_play && !playing && !starting {
            stage_inner = stage_inner.child(play_overlay());
        }
        if let Some(error) = self.play_error.clone() {
            stage_inner = stage_inner.child(
                div()
                    .absolute()
                    .bottom(px(8.))
                    .left(px(8.))
                    .right(px(8.))
                    .text_size(px(12.))
                    .text_color(hsla(0., 0., 1., 0.85))
                    .child(error),
            );
        }

        let zoom_view = view.clone();
        let down_view = view.clone();
        let move_view = view.clone();
        let up_view = view.clone();
        div()
            .id("lightbox-stage")
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .when(scale > 1.0, |this| {
                if dragging {
                    this.cursor_grabbing()
                } else {
                    this.cursor_grab()
                }
            })
            .when(scale <= 1.0 && can_play, |this| this.cursor_pointer())
            .on_scroll(move |ev, _, cx: &mut App| {
                let dy = match ev.delta {
                    ScrollDelta::Pixels(p) => px_f(p.y),
                    ScrollDelta::Lines(p) => p.y,
                };
                zoom_view.update(cx, |v, cx| v.zoom(dy, cx));
            })
            .on_mouse_down(
                MouseButton::Left,
                move |ev: &MouseDownEvent, _, cx: &mut App| {
                    down_view.update(cx, |v, cx| {
                        if v.scale <= 1.0 {
                            return;
                        }
                        v.drag = Some(DragState {
                            start_x: px_f(ev.position.x),
                            start_y: px_f(ev.position.y),
                            orig_x: v.offset_x,
                            orig_y: v.offset_y,
                            moved: false,
                        });
                        cx.notify();
                    });
                },
            )
            .on_mouse_move(move |ev: &MouseMoveEvent, _, cx: &mut App| {
                move_view.update(cx, |v, cx| {
                    let Some(drag) = &mut v.drag else { return };
                    drag.moved = true;
                    v.offset_x = drag.orig_x + (px_f(ev.position.x) - drag.start_x);
                    v.offset_y = drag.orig_y + (px_f(ev.position.y) - drag.start_y);
                    cx.notify();
                });
            })
            .on_mouse_up(MouseButton::Left, move |_, window, cx: &mut App| {
                let should_close = up_view.update(cx, |v, cx| {
                    let moved = v.drag.as_ref().is_some_and(|d| d.moved);
                    v.drag = None;
                    if moved {
                        cx.notify();
                        false
                    } else if v.is_playing() {
                        // 播放中：点一下回封面（不关闭）
                        v.stop_playback(window, cx);
                        false
                    } else if v.can_play() {
                        // livephoto：点一下开始播放（不关闭）
                        v.start_playback(cx);
                        false
                    } else {
                        true
                    }
                });
                // 关闭回调会再次 `lb.update` 回收纹理，必须在本次 update 结束、
                // LightboxView 租借归还之后再触发。
                if should_close {
                    Self::close(&up_view, window, cx);
                }
            })
            .child(stage_inner)
            .into_any_element()
    }
}
