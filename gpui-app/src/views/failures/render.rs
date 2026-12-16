//! 下载失败页的渲染。
//!
//! 状态与动作（重试/移除/清空）留在 `mod.rs`，纯格式化在 `model.rs`；
//! 这里只读 `entries` 画出来。

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::Disableable as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::*;
use weiback::media_failure::{FailedMediaEntry, MediaKind};

use super::FailuresView;
use super::model::{ago, media_label, reason_label};

impl FailuresView {
    fn render_header(&self, view: &Entity<Self>, busy: bool) -> AnyElement {
        let total = self.entries.len();
        let pictures = self
            .entries
            .iter()
            .filter(|e| e.kind == MediaKind::Picture)
            .count();
        let videos = total.saturating_sub(pictures);
        let wh = self.window_handle;
        let retry_view = view.clone();
        let clear_view = view.clone();
        let clear_wh = wh;

        v_flex()
            .gap_3()
            .child(
                h_flex()
                    .gap_4()
                    .items_baseline()
                    .child(div().text_sm().child(format!("共 {total} 项")))
                    .child(
                        div()
                            .text_xs()
                            .child(format!("图片 {pictures} · 视频 {videos}")),
                    ),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("retry-all")
                            .primary()
                            .label("全部重试")
                            .disabled(busy || total == 0)
                            .on_click(move |_, _, cx: &mut App| {
                                Self::retry(&retry_view, None, wh, cx);
                            }),
                    )
                    .child(
                        Button::new("clear-all")
                            .ghost()
                            .label("清空列表")
                            .disabled(busy || total == 0)
                            .on_click(move |_, window, cx: &mut App| {
                                Self::open_clear_dialog(&clear_view, clear_wh, window, cx);
                            }),
                    )
                    .child(
                        Button::new("reload-list")
                            .ghost()
                            .label("刷新")
                            .disabled(busy || self.loading)
                            .on_click({
                                let v = view.clone();
                                move |_, _, cx: &mut App| {
                                    v.update(cx, |v, cx| v.reload(cx));
                                }
                            }),
                    ),
            )
            .into_any_element()
    }

    /// 一行失败资源。
    fn render_row(
        &self,
        idx: usize,
        entry: &FailedMediaEntry,
        busy: bool,
        view: &Entity<Self>,
        cx: &App,
    ) -> AnyElement {
        let (reason, severe) = reason_label(&entry.last_error);
        let reason_color = if severe {
            cx.theme().danger
        } else {
            cx.theme().warning
        };
        let kind_label = match entry.kind {
            MediaKind::Picture => "图",
            MediaKind::Video => "视",
        };
        let title = media_label(entry);
        let attempts = if entry.attempts > 0 {
            format!("×{}", entry.attempts)
        } else {
            String::new()
        };
        let when = ago(entry.last_failed_at);
        let full_url = entry.url.clone();
        let wh = self.window_handle;

        let retry_view = view.clone();
        let forget_view = view.clone();
        let retry_url = entry.url.clone();
        let forget_url = entry.url.clone();

        h_flex()
            .gap_3()
            .items_center()
            .py_2()
            .px_1()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                div()
                    .flex_none()
                    .w(px(20.))
                    .h(px(20.))
                    .rounded(px(4.))
                    .bg(if entry.kind == MediaKind::Video {
                        cx.theme().warning.opacity(0.15)
                    } else {
                        cx.theme().secondary
                    })
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_xs()
                    .child(kind_label),
            )
            .child(
                v_flex().flex_1().min_w_0().gap_1().child(
                    div()
                        .id(format!("media-{idx}"))
                        .min_w_0()
                        .truncate()
                        .text_sm()
                        .child(title)
                        .tooltip(move |window, cx| {
                            gpui_kit::component::tooltip::Tooltip::new(full_url.clone())
                                .build(window, cx)
                        }),
                ),
            )
            .child(
                div()
                    .flex_none()
                    .w(px(76.))
                    .truncate()
                    .text_xs()
                    .text_color(reason_color)
                    .child(reason),
            )
            .child(div().flex_none().w(px(28.)).text_xs().child(attempts))
            .child(
                div()
                    .flex_none()
                    .w(px(72.))
                    .truncate()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(when),
            )
            .child(
                h_flex()
                    .flex_none()
                    .gap_1()
                    .child(
                        Button::new(format!("retry-{idx}"))
                            .ghost()
                            .label("重试")
                            .disabled(busy)
                            .on_click(move |_, _, cx: &mut App| {
                                Self::retry(&retry_view, Some(vec![retry_url.clone()]), wh, cx);
                            }),
                    )
                    .child(
                        Button::new(format!("ignore-{idx}"))
                            .ghost()
                            .label("忽略")
                            .disabled(busy)
                            .on_click(move |_, _, cx: &mut App| {
                                Self::forget(&forget_view, forget_url.clone(), wh, cx);
                            }),
                    ),
            )
            .into_any_element()
    }
}

impl Render for FailuresView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let busy = self.busy || self.monitor.read(cx).is_busy();
        let view = cx.entity();
        let header = self.render_header(&view, busy);

        let body: AnyElement = if let Some(err) = self.error.clone() {
            v_flex()
                .flex_1()
                .min_h_0()
                .items_center()
                .justify_center()
                .gap_2()
                .child(div().text_sm().child("读取失败清单失败"))
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(err),
                )
                .into_any_element()
        } else if self.loading && self.entries.is_empty() {
            v_flex()
                .flex_1()
                .min_h_0()
                .items_center()
                .justify_center()
                .child(div().text_sm().child("正在读取…"))
                .into_any_element()
        } else if self.entries.is_empty() {
            v_flex()
                .flex_1()
                .min_h_0()
                .items_center()
                .justify_center()
                .gap_2()
                .child(div().text_sm().child("没有下载失败的资源"))
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child("备份时下载失败的图片与视频会自动出现在这里"),
                )
                .into_any_element()
        } else {
            let mut list = v_flex()
                .flex_1()
                .min_h_0()
                .overflow_y_scrollbar()
                .id("failed-media-list")
                .pr(px(12.));
            for (idx, entry) in self.entries.iter().enumerate() {
                list = list.child(self.render_row(idx, entry, busy, &view, cx));
            }
            list.into_any_element()
        };

        v_flex().gap_3().size_full().child(header).child(body)
    }
}
