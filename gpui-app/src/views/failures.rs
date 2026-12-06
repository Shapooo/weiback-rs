//! 下载失败页：展示数据目录下的失败清单（`failed_media.json`）。
//!
//! - 清单由后端维护：下载失败自动写入，下载成功自动摘除；
//! - 本页只负责展示 + 发起操作：单条重试 / 全部重试 / 单条忽略 / 清空；
//! - 「重试」走统一任务通道（`TaskType::RetryFailedMedia`）：进度见状态栏，
//!   任务进行中所有按钮禁用；任务结束后自动重查清单（`observe` 检测 busy 由真转假）。

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::Disableable as _;
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::{DialogClose, DialogFooter};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::{AppContext as _, *};
use tracing::{debug, error};
use weiback::core::TaskRequest;
use weiback::core::task::RetryFailedMediaOptions;
use weiback::media_failure::{FailedMediaEntry, MediaKind};

use crate::backend::{BackendClient, ClearFailedMedia, ListFailedMedia, StartTask};
use crate::ui_bridge::{notify_error, notify_info, notify_success};
use crate::components::task_monitor::TaskMonitor;

pub struct FailuresView {
    monitor: Entity<TaskMonitor>,
    window_handle: AnyWindowHandle,
    entries: Vec<FailedMediaEntry>,
    loading: bool,
    /// 本地提交中（重试/清空请求已发出，尚未回包）。
    busy: bool,
    error: Option<String>,
    /// 上一帧是否有任务在跑：用于识别「任务刚结束」并刷新清单。
    was_busy: bool,
    _subs: Vec<Subscription>,
}

impl FailuresView {
    pub fn new(
        window: &mut Window,
        cx: &mut Context<Self>,
        monitor: Entity<TaskMonitor>,
    ) -> Self {
        let mut this = Self {
            monitor: monitor.clone(),
            window_handle: window.window_handle(),
            entries: Vec::new(),
            loading: true,
            busy: false,
            error: None,
            was_busy: monitor.read(cx).is_busy(),
            _subs: Vec::new(),
        };
        this._subs.push(cx.observe(&monitor, |this, monitor, cx| {
            let busy = monitor.read(cx).is_busy();
            let just_finished = this.was_busy && !busy;
            this.was_busy = busy;
            // 任务结束：重试结果已经落盘，重查一次清单。
            if just_finished {
                this.reload(cx);
            }
            cx.notify();
        }));
        this.reload(cx);
        this
    }

    /// 供侧边栏徽标使用的条目数。
    pub fn count(&self) -> usize {
        self.entries.len()
    }

    /// 重新读取清单（幂等，任务结束后也会调用）。
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        let client: BackendClient = cx.read_global(|c: &BackendClient, _| c.clone());
        let this = cx.weak_entity();
        self.loading = true;
        self.error = None;
        cx.notify();
        cx.spawn(async move |_, cx| {
            let result = client.call(ListFailedMedia).await;
            cx.update(|cx| {
                let _ = this.update(cx, |v, cx| {
                    v.loading = false;
                    match result {
                        Ok(entries) => {
                            debug!("failed media reloaded: {} item(s)", entries.len());
                            v.entries = entries;
                        }
                        Err(e) => {
                            error!("list failed media failed: {e}");
                            v.error = Some(e.to_string());
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    /// 提交重试：`urls = None` 表示重试全部。
    fn retry(view: &Entity<Self>, urls: Option<Vec<String>>, wh: AnyWindowHandle, cx: &mut App) {
        let client: BackendClient = cx.read_global(|c: &BackendClient, _| c.clone());
        view.update(cx, |v, cx| {
            v.busy = true;
            cx.notify();
        });
        let this = view.clone();
        cx.spawn(async move |cx| {
            let result = client
                .call(StartTask(TaskRequest::RetryFailedMedia(
                    RetryFailedMediaOptions { urls },
                )))
                .await;
            cx.update(|cx| {
                let _ = wh.update(cx, |_, window, cx| match &result {
                    Ok(()) => notify_info(window, cx, "已开始重试，进度见底部状态栏"),
                    Err(e) => notify_error(window, cx, "重试启动失败", e),
                });
                this.update(cx, |v, cx| {
                    v.busy = false;
                    cx.notify();
                });
            });
        })
        .detach();
    }

    /// 忽略单条 = 从清单移除（下次备份失败会重新写入）。
    fn forget(view: &Entity<Self>, url: String, wh: AnyWindowHandle, cx: &mut App) {
        let client: BackendClient = cx.read_global(|c: &BackendClient, _| c.clone());
        let this = view.clone();
        cx.spawn(async move |cx| {
            let result = client
                .call(ClearFailedMedia {
                    urls: Some(vec![url.clone()]),
                })
                .await;
            cx.update(|cx| {
                let _ = wh.update(cx, |_, window, cx| match &result {
                    Ok(_) => notify_success(window, cx, "已忽略该项"),
                    Err(e) => notify_error(window, cx, "忽略失败", e),
                });
                if result.is_ok() {
                    this.update(cx, |v, cx| {
                        v.entries.retain(|e| e.url != url);
                        cx.notify();
                    });
                }
            });
        })
        .detach();
    }

    /// 清空整个清单（二次确认后调用）。
    fn clear(view: &Entity<Self>, wh: AnyWindowHandle, cx: &mut App) {
        let client: BackendClient = cx.read_global(|c: &BackendClient, _| c.clone());
        view.update(cx, |v, cx| {
            v.busy = true;
            cx.notify();
        });
        let this = view.clone();
        cx.spawn(async move |cx| {
            let result = client.call(ClearFailedMedia { urls: None }).await;
            cx.update(|cx| {
                let _ = wh.update(cx, |_, window, cx| match &result {
                    Ok(n) => notify_success(window, cx, format!("已清空 {n} 项")),
                    Err(e) => notify_error(window, cx, "清空失败清单失败", e),
                });
                this.update(cx, |v, cx| {
                    v.busy = false;
                    if result.is_ok() {
                        v.entries.clear();
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    fn open_clear_dialog(view: &Entity<Self>, wh: AnyWindowHandle, window: &mut Window, cx: &mut App) {
        let view = view.clone();
        window.open_dialog(cx, move |dialog, _, _| {
            let confirm_view = view.clone();
            dialog
                .title("清空下载失败清单")
                .child(
                    v_flex().gap_2().child(div().text_sm().child(
                        "清空后这些资源不再出现在本页；若之后备份时仍然失败，会重新记录。",
                    )),
                )
                .footer(
                    DialogFooter::new().gap_2().child(
                        DialogClose::new().child(Button::new("clear-cancel").ghost().label("取消")),
                    ).child(
                        Button::new("clear-confirm")
                            .danger()
                            .label("清空")
                            .on_click(move |_, window, cx: &mut App| {
                                window.close_dialog(cx);
                                Self::clear(&confirm_view, wh, cx);
                            }),
                    ),
                )
        });
    }

    /// 顶部统计 + 工具条。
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
            .child(
                div()
                    .flex_none()
                    .w(px(28.))
                    .text_xs()
                    .child(attempts),
            )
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
            let mut list = v_flex().flex_1().min_h_0().overflow_y_scrollbar().id("failed-media-list").pr(px(12.));
            for (idx, entry) in self.entries.iter().enumerate() {
                list = list.child(self.render_row(idx, entry, busy, &view, cx));
            }
            list.into_any_element()
        };

        v_flex().gap_3().size_full().child(header).child(body)
    }
}

/// 从错误串里提炼一个可读原因：`(文案, 是否偏严重)`。
///
/// 只做粗分类，完整错误串留在清单文件里，排查时可直接看。
fn reason_label(error: &str) -> (&'static str, bool) {
    let lower = error.to_lowercase();
    if lower.contains("404") || lower.contains("403") || lower.contains("410") {
        ("资源不存在", true)
    } else if lower.contains("timeout")
        || lower.contains("timed out")
        || lower.contains("connect")
        || lower.contains("dns")
        || lower.contains("request")
    {
        ("网络异常", false)
    } else if lower.contains("permission") || lower.contains("no space") || lower.contains("io error") {
        ("保存失败", true)
    } else {
        ("下载失败", false)
    }
}

/// 展示用的资源名：取路径末段；livephoto 视频的真实地址在 `?livephoto=` 里。
fn media_label(entry: &FailedMediaEntry) -> String {
    let url = entry.url.as_str();
    if let Some(encoded) = url.split("livephoto=").nth(1) {
        let tail = encoded.rsplit("%2F").next().unwrap_or(encoded);
        return tail.to_string();
    }
    let path = url.split(['?', '#']).next().unwrap_or(url);
    path.rsplit('/')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(url)
        .to_string()
}

/// 相对时间（清单跨重启保留，绝对时间意义不大）。
fn ago(ts: i64) -> String {
    let diff = (chrono::Utc::now().timestamp() - ts).max(0);
    if diff < 60 {
        "刚刚".to_string()
    } else if diff < 3600 {
        format!("{} 分钟前", diff / 60)
    } else if diff < 86_400 {
        format!("{} 小时前", diff / 3600)
    } else {
        format!("{} 天前", diff / 86_400)
    }
}

#[cfg(test)]
mod local_tests {
    // 精确导入：`use super::*` 会把 gpui 的 `test` 宏带进来，覆盖 `#[test]`。
    use super::{media_label, reason_label};
    use weiback::media_failure::{FailedMediaEntry, MediaKind};

    #[test]
    fn reason_buckets() {
        assert_eq!(reason_label("HTTP 404 Not Found").0, "资源不存在");
        assert_eq!(reason_label("error sending request: timeout").0, "网络异常");
        assert_eq!(reason_label("I/O error: permission denied").0, "保存失败");
        assert_eq!(reason_label("something else").0, "下载失败");
    }

    #[test]
    fn livephoto_label_uses_inner_name() {
        let mut entry = FailedMediaEntry {
            url: "https://video.weibo.com/media/play?livephoto=https%3A%2F%2Fus.sinaimg.cn%2Fv_1.mov"
                .to_string(),
            kind: MediaKind::Video,
            variety: None,
            post_id: Some(1),
            user_id: None,
            definition: None,
            last_error: "x".into(),
            attempts: 0,
            first_failed_at: 0,
            last_failed_at: 0,
        };
        assert_eq!(media_label(&entry), "v_1.mov");
        entry.url = "https://wx1.sinaimg.cn/large/abc.jpg?x=1".into();
        assert_eq!(media_label(&entry), "abc.jpg");
    }
}
