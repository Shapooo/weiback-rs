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
use gpui_kit::*;
use tracing::{debug, error};
use weiback::core::TaskRequest;
use weiback::core::task::RetryFailedMediaOptions;
use weiback::media_failure::FailedMediaEntry;

use crate::backend::{ClearFailedMedia, ListFailedMedia};
use crate::components::task_monitor::TaskMonitor;
use crate::ui_bridge::{notify_error, notify_success, spawn_call, submit_task_action};

mod model;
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
        let this = cx.weak_entity();
        let wh = self.window_handle;
        self.loading = true;
        self.error = None;
        cx.notify();
        spawn_call(wh, cx, ListFailedMedia, move |_, cx, result| {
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
    }

    /// 提交重试：`urls = None` 表示重试全部。
    fn retry(view: &Entity<Self>, urls: Option<Vec<String>>, wh: AnyWindowHandle, cx: &mut App) {
        let request = TaskRequest::RetryFailedMedia(RetryFailedMediaOptions { urls });
        submit_task_action(view, wh, cx, request, |v| v.busy = true, |v| v.busy = false);
    }

    /// 忽略单条 = 从清单移除（下次备份失败会重新写入）。
    fn forget(view: &Entity<Self>, url: String, wh: AnyWindowHandle, cx: &mut App) {
        let this = view.clone();
        let url_key = url.clone();
        spawn_call(
            wh,
            cx,
            ClearFailedMedia {
                urls: Some(vec![url]),
            },
            move |window, cx, result| match result {
                Ok(_) => {
                    notify_success(window, cx, "已忽略该项");
                    this.update(cx, |v, cx| {
                        v.entries.retain(|e| e.url != url_key);
                        cx.notify();
                    });
                }
                Err(e) => notify_error(window, cx, "忽略失败", e),
            },
        );
    }

    /// 清空整个清单（二次确认后调用）。
    fn clear(view: &Entity<Self>, wh: AnyWindowHandle, cx: &mut App) {
        view.update(cx, |v, cx| {
            v.busy = true;
            cx.notify();
        });
        let this = view.clone();
        spawn_call(
            wh,
            cx,
            ClearFailedMedia { urls: None },
            move |window, cx, result| match result {
                Ok(n) => {
                    notify_success(window, cx, format!("已清空 {n} 项"));
                    this.update(cx, |v, cx| {
                        v.busy = false;
                        v.entries.clear();
                        cx.notify();
                    });
                }
                Err(e) => {
                    notify_error(window, cx, "清空失败清单失败", e);
                    this.update(cx, |v, cx| {
                        v.busy = false;
                        cx.notify();
                    });
                }
            },
        );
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
