//! UI 桥接：把后端的**事件**翻译成 UI 行为。
//!
//! 这一层从旧的 `backend.rs` 拆出来，因为它是 UI 策略而不是传输：
//! 通知弹窗要 `Window`、淡出要前景 ticker、初始同步要写 `TaskMonitor`。
//! 反过来，`crate::backend` 只管通道、超时与 panic 监督，不认识窗口与通知。
//!
//! 数据流向：
//! ```text
//! backend::BackendEvent --mpsc--> spawn_event_pump（前台）--> TaskMonitor
//!                                                          + 通知上屏
//! ```

use gpui_kit::component::WindowExt;
use gpui_kit::component::notification::{Notification, NotificationType};
use gpui_kit::{App, Entity, Window};
use tokio::sync::mpsc::UnboundedReceiver;
use tracing::{error, info};

use weiback::core::task_manager::{TaskErrorType, TaskStatus};

use crate::backend::{BackendClient, BackendEvent, GetCurrentTask};
use crate::components::task_monitor::{FADE_TICK, TaskMonitor};

/// 把事件泵回 UI 线程（GPUI 前台 executor，无需 `Send`），在 `Window` 上下文里处理。
/// 在 `open_window` 回调里调用一次即可；`monitor` 负责状态栏状态。
pub fn spawn_event_pump(
    rx: UnboundedReceiver<BackendEvent>,
    monitor: Entity<TaskMonitor>,
    window: gpui_kit::AnyWindowHandle,
    cx: &mut App,
) {
    cx.spawn(async move |async_cx| {
        let mut rx = rx;
        while let Some(ev) = rx.recv().await {
            async_cx.update(|cx| {
                let _ = window.update(cx, |_, window, cx| {
                    handle_event_in_ui(&ev, &monitor, window, cx);
                });
            });
        }
    })
    .detach();
}

/// 在 `Window` 上下文里处理单个事件：任务条状态写回 monitor，
/// 终态与非致命错误上屏（失败类常驻，需用户手动关闭）。
pub fn handle_event_in_ui(
    ev: &BackendEvent,
    monitor: &Entity<TaskMonitor>,
    window: &mut Window,
    cx: &mut App,
) {
    match ev {
        BackendEvent::Status(status) => {
            // 后端崩溃/初始化失败都在这里反映到状态栏；此前只在启动时赋值一次。
            monitor.update(cx, |m, cx| {
                m.set_backend_status(status.clone());
                cx.notify();
            });
        }
        BackendEvent::TaskError(e) => {
            error!("task error: {}", e.message);
            // 失败条目已写入失败清单；通知只提示一次，避免批量失败刷屏。
            let due = monitor.update(cx, |m, _| m.should_notice_error());
            if due {
                let (title, hint) = error_label(&e.error_type);
                notify_error_sticky(window, cx, title, format!("{}（{hint}）", e.message));
            }
        }
        BackendEvent::TaskUpdated(t) => {
            info!("task updated: {} {}/{}", t.description, t.progress, t.total);
            monitor.update(cx, |m, cx| {
                m.on_task_updated(t.clone());
                cx.notify();
            });
            match t.status {
                TaskStatus::Completed => {
                    info!("task completed: {}", t.description);
                    notify_success(window, cx, format!("{} 已完成", t.description));
                    monitor.update(cx, |m, cx| {
                        m.clear_task();
                        cx.notify();
                    });
                }
                TaskStatus::Failed => {
                    let msg = t.error.clone().unwrap_or_else(|| "未知错误".to_string());
                    error!("task failed: {}: {msg}", t.description);
                    notify_error_sticky(window, cx, &format!("{} 失败", t.description), &msg);
                    monitor.update(cx, |m, cx| {
                        m.clear_task();
                        cx.notify();
                    });
                }
                TaskStatus::InProgress => {}
            }
        }
        BackendEvent::DownloaderStatus(s) => {
            monitor.update(cx, |m, cx| {
                m.on_downloader_status(s.clone());
                cx.notify();
            });
        }
    }
}

/// 错误类型 → 通知标题与补救提示。
///
/// 之前不论哪种失败都报"媒体下载失败"（`TaskErrorType` 只有一个变体），
/// 取消收藏失败也这么提示，属于在界面上说假话。
fn error_label(kind: &TaskErrorType) -> (&'static str, &'static str) {
    match kind {
        TaskErrorType::DownloadMedia(_) => ("媒体下载失败", "已记入「下载失败」页，可稍后重试"),
        TaskErrorType::Favorite(_) => ("收藏状态同步失败", "本地数据未受影响，可稍后重试"),
        TaskErrorType::Post(_) => ("帖子处理失败", "详情见日志"),
        TaskErrorType::Other(_) => ("任务出错", "详情见日志"),
    }
}

/// 启动初始同步：开窗后拉一次当前任务，有进行中任务才写入 monitor。
/// 对标 Tauri `useTaskEvents` 的 `getCurrentTaskStatus`，补"开窗时已有任务
/// 在跑则状态栏空白直到下一个事件"的空窗；终态任务不管（终态通知靠终态
/// 事件本身，monitor 只保留进行中）。后端未就绪时静默跳过，各视图调用时
/// 自会按失败上屏。
pub fn spawn_initial_sync(client: BackendClient, monitor: Entity<TaskMonitor>, cx: &mut App) {
    cx.spawn(async move |cx| {
        let task = client.call(GetCurrentTask).await.ok().flatten();
        cx.update(|cx| {
            if let Some(t) = task
                && matches!(t.status, TaskStatus::InProgress)
            {
                monitor.update(cx, |m, cx| {
                    m.on_task_updated(t);
                    cx.notify();
                });
            }
        });
    })
    .detach();
}

/// 完成行淡出 ticker：`TaskMonitor::tick_fade` 按年龄推进 opacity，
/// 只有存在 fading 行时才 notify，平时每次 tick 只是空转等待。
pub fn spawn_fade_ticker(monitor: Entity<TaskMonitor>, cx: &mut App) {
    cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(FADE_TICK).await;
            cx.update(|cx| {
                monitor.update(cx, |m, cx| {
                    if m.tick_fade() {
                        cx.notify();
                    }
                });
            });
        }
    })
    .detach();
}

/// 错误上屏（自动消失）；需常驻用 [`notify_error_sticky`]。
pub fn notify_error(
    window: &mut Window,
    cx: &mut App,
    title: &str,
    message: impl std::fmt::Display,
) {
    window.push_notification(
        Notification::new()
            .with_type(NotificationType::Error)
            .title(title.to_string())
            .message(message.to_string()),
        cx,
    );
}

/// 成功提示上屏。
pub fn notify_success(window: &mut Window, cx: &mut App, message: impl std::fmt::Display) {
    window.push_notification(Notification::success(message.to_string()), cx);
}

/// 失败提示常驻上屏（需用户手动关闭，用于任务失败与媒体失败）。
pub fn notify_error_sticky(
    window: &mut Window,
    cx: &mut App,
    title: &str,
    message: impl std::fmt::Display,
) {
    window.push_notification(
        Notification::new()
            .with_type(NotificationType::Error)
            .title(title.to_string())
            .message(message.to_string())
            .autohide(false),
        cx,
    );
}

/// 一般信息提示上屏。
pub fn notify_info(window: &mut Window, cx: &mut App, message: impl std::fmt::Display) {
    window.push_notification(Notification::info(message.to_string()), cx);
}
