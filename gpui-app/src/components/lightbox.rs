//! 灯箱：原图查看，滚轮缩放（1～10x）+ 放大后拖拽平移。
//!
//! 自包含 Entity：图片为子 Entity（全量加载）；点击图片（未拖拽）、
//! 背景与 ESC 由外层 `Dialog` 经 `on_close` 回调关闭。
//! livephoto/视频当前只显示封面（后续步骤再接播放）。

use std::rc::Rc;

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{AppContext as _, *};
use tracing::debug;
use weiback::core::task::AttachedImage;

use super::async_image::AsyncImage;
use super::post_card::attached_id;

/// 灯箱关闭回调（图片点击，由父视图清状态）。
pub type OnLightboxClose = Rc<dyn Fn(&mut App)>;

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
}

impl LightboxView {
    pub fn new(image: AttachedImage, cx: &mut Context<Self>) -> Self {
        let blob_id = attached_id(&image).to_string();
        debug!("lightbox open: {blob_id}");
        let image = cx.new(|cx| AsyncImage::new_full(blob_id, cx));
        Self {
            image,
            scale: 1.0,
            offset_x: 0.0,
            offset_y: 0.0,
            drag: None,
            on_close: None,
        }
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

    fn close(&self, cx: &mut App) {
        if let Some(cb) = &self.on_close {
            cb(cx);
        }
    }
}

fn px_f(p: Pixels) -> f32 {
    f32::from(p)
}

impl Render for LightboxView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let view = cx.entity();
        let vp = window.viewport_size();
        let max_w = px_f(vp.width) * 0.9;
        let max_h = px_f(vp.height) * 0.9;
        let scale = self.scale;
        let (ox, oy) = (self.offset_x, self.offset_y);
        let dragging = self.drag.is_some();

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
            .when(scale <= 1.0, |this| this.cursor_pointer())
            .on_scroll_wheel(move |ev, _, cx: &mut App| {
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
            .on_mouse_up(MouseButton::Left, move |_, _, cx: &mut App| {
                up_view.update(cx, |v, cx| {
                    let moved = v.drag.as_ref().is_some_and(|d| d.moved);
                    v.drag = None;
                    if !moved {
                        v.close(cx);
                    } else {
                        cx.notify();
                    }
                });
            })
            .child(
                div()
                    .relative()
                    .left(px(ox))
                    .top(px(oy))
                    .child(self.image.read(cx).render_full(max_w, max_h, scale)),
            )
            .into_any_element()
    }
}
