//! 下载失败页：展示数据目录下的失败清单（`failed_media.json`）。
//!
//! - 清单由后端维护：下载失败自动写入，下载成功自动摘除；
//! - 本页只负责展示 + 发起操作：单条重试 / 全部重试 / 单条忽略 / 清空；
//! - 「重试」走统一任务通道（`TaskType::RetryFailedMedia`）：进度见状态栏，
//!   任务进行中所有按钮禁用；任务结束后自动重查清单（`observe` 检测 busy 由真转假）。

use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::{DialogClose, DialogFooter};
use gpui_kit::component::v_flex;
use gpui_kit::{AppContext as _, *};
use tracing::{debug, error};
use weiback::core::TaskRequest;
use weiback::core::task::RetryFailedMediaOptions;
use weiback::media_failure::FailedMediaEntry;

use crate::backend::{BackendClient, ClearFailedMedia, ListFailedMedia, StartTask};
use crate::components::task_monitor::TaskMonitor;
use crate::ui_bridge::{notify_error, notify_info, notify_success};

mod render;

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
    pub fn new(window: &mut Window, cx: &mut Context<Self>, monitor: Entity<TaskMonitor>) -> Self {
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
                .call(StartTask::new(TaskRequest::RetryFailedMedia(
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

    fn open_clear_dialog(
        view: &Entity<Self>,
        wh: AnyWindowHandle,
        window: &mut Window,
        cx: &mut App,
    ) {
        let view = view.clone();
        window.open_dialog(cx, move |dialog, _, _| {
            let confirm_view = view.clone();
            dialog
                .title("清空下载失败清单")
                .child(
                    v_flex().gap_2().child(
                        div().text_sm().child(
                            "清空后这些资源不再出现在本页；若之后备份时仍然失败，会重新记录。",
                        ),
                    ),
                )
                .footer(
                    DialogFooter::new()
                        .gap_2()
                        .child(
                            DialogClose::new()
                                .child(Button::new("clear-cancel").ghost().label("取消")),
                        )
                        .child(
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
}
