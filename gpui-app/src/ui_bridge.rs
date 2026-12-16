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
use gpui_kit::{AnyWindowHandle, App, AppContext as _, Entity, Window};
use tokio::sync::mpsc::UnboundedReceiver;
use tracing::{error, info};

use weiback::core::TaskRequest;
use weiback::core::task_manager::{TaskErrorType, TaskStatus};

use crate::backend::{
    BackendClient, BackendError, BackendEvent, BackendOp, GetCurrentTask, StartTask,
};
use crate::components::task_monitor::{FADE_TICK, TaskMonitor};

/// 取全局后端 client（克隆出来供异步任务持有）。
fn backend_client(cx: &App) -> BackendClient {
    cx.read_global(|c: &BackendClient, _| c.clone())
}

/// 通用后端调用管道：取 client → spawn → await → 回前台把结果交给 `on_result`。
///
/// 只负责传输与回到窗口上下文，不碰 busy / 通知 / 日志文案；
/// 这些策略由调用方（如 [`submit_task_action`]）决定。窗口已关闭时结果丢弃。
pub fn spawn_call<O, F>(window_handle: AnyWindowHandle, cx: &mut App, op: O, on_result: F)
where
    O: BackendOp,
    F: FnOnce(&mut Window, &mut App, Result<O::Output, BackendError>) + 'static,
{
    let client = backend_client(cx);
    cx.spawn(async move |cx| {
        let result = client.call(op).await;
        cx.update(|cx| {
            let _ = window_handle.update(cx, |_, window, cx| {
                on_result(window, cx, result);
            });
        });
    })
    .detach();
}

/// 长任务启动动作：置忙 → `StartTask` 入队 → 统一成功/失败通知与日志 → 清忙。
///
/// 各页 busy 字段形态不同（`bool` / `BusySlot` 等），由调用方给两个闭包钩子
/// 改自己的状态，本函数统一负责 `notify`；文案由 [`task_success_message`] /
/// [`task_failure_title`] 按 `TaskRequest` 推导。
pub fn submit_task_action<V, SetBusy, ClearBusy>(
    view: &Entity<V>,
    window_handle: AnyWindowHandle,
    cx: &mut App,
    request: TaskRequest,
    set_busy: SetBusy,
    clear_busy: ClearBusy,
) where
    V: 'static,
    SetBusy: FnOnce(&mut V) + 'static,
    ClearBusy: FnOnce(&mut V) + 'static,
{
    let success_msg = task_success_message(&request);
    let failure_title = task_failure_title(&request);
    let task_label = request.task_meta().1;
    let view = view.clone();
    view.update(cx, |v, cx| {
        set_busy(v);
        cx.notify();
    });
    spawn_call(
        window_handle,
        cx,
        StartTask::new(request),
        move |window, cx, result| {
            match &result {
                Ok(()) => {
                    info!("task enqueued: {task_label}");
                    notify_success(window, cx, success_msg);
                }
                Err(e) => {
                    error!("task failed to start: {task_label}: {e}");
                    notify_error(window, cx, failure_title, e);
                }
            }
            view.update(cx, |v, cx| {
                clear_busy(v);
                cx.notify();
            });
        },
    );
}

/// 长任务成功启动后的提示文案（`TaskRequest` → 通知内容）。
pub fn task_success_message(request: &TaskRequest) -> &'static str {
    match request {
        TaskRequest::BackupFavorites(_) => "收藏备份任务已成功启动",
        TaskRequest::BackupUser(_) => "用户备份任务已成功启动",
        TaskRequest::UnfavoritePosts => "开始取消已备份收藏",
        TaskRequest::Export(_) => "导出任务已成功启动",
        TaskRequest::CleanupPictures(_) => "图片清理任务已启动",
        TaskRequest::CleanupOutdatedAvatars => "失效头像清理任务已启动",
        TaskRequest::CleanupInvalidPosts(_) => "失效内容清理任务已启动",
        TaskRequest::RebackupPosts(_) => "批量重新备份任务已成功启动",
        TaskRequest::RebackupMissingImages(_) => "重新备份缺失图片任务已成功启动",
        TaskRequest::CleanupInvalidPictures => "失效图片清理任务已启动",
        TaskRequest::RetryFailedMedia(_) => "已开始重试，进度见底部状态栏",
    }
}

/// 长任务启动失败时的通知标题（`TaskRequest` → 标题）。
pub fn task_failure_title(request: &TaskRequest) -> &'static str {
    match request {
        TaskRequest::BackupFavorites(_) | TaskRequest::BackupUser(_) => "备份失败",
        TaskRequest::UnfavoritePosts => "取消收藏失败",
        TaskRequest::Export(_) => "启动导出任务失败",
        TaskRequest::CleanupPictures(_)
        | TaskRequest::CleanupOutdatedAvatars
        | TaskRequest::CleanupInvalidPosts(_)
        | TaskRequest::CleanupInvalidPictures => "清理任务启动失败",
        TaskRequest::RebackupPosts(_) | TaskRequest::RebackupMissingImages(_) => "任务启动失败",
        TaskRequest::RetryFailedMedia(_) => "重试启动失败",
    }
}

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

#[cfg(test)]
mod local_tests {
    // 精确导入：`use super::*` 会把 gpui 的 `test` 宏带进来，覆盖 `#[test]`。
    use std::path::PathBuf;

    use super::{task_failure_title, task_success_message};
    use weiback::core::TaskRequest;
    use weiback::core::task::{
        BackupFavoritesOptions, BackupType, BackupUserPostsOptions, CleanupInvalidPostsOptions,
        CleanupPicturesOptions, ExportJobOptions, ExportOutputConfig, PostQuery, ResolutionPolicy,
        RetryFailedMediaOptions,
    };

    fn empty_query() -> PostQuery {
        PostQuery {
            user_id: None,
            start_date: None,
            end_date: None,
            search_term: None,
            is_favorited: false,
            reverse_order: false,
            page: 1,
            posts_per_page: 12,
        }
    }

    fn all_requests() -> Vec<TaskRequest> {
        vec![
            TaskRequest::BackupFavorites(BackupFavoritesOptions { num_pages: 1 }),
            TaskRequest::UnfavoritePosts,
            TaskRequest::BackupUser(BackupUserPostsOptions {
                num_pages: 1,
                uid: 42,
                backup_type: BackupType::Normal,
            }),
            TaskRequest::Export(ExportJobOptions {
                query: empty_query(),
                output: ExportOutputConfig {
                    task_name: "weiback_export_0".to_string(),
                    export_dir: PathBuf::from("/tmp"),
                },
            }),
            TaskRequest::CleanupPictures(CleanupPicturesOptions {
                policy: ResolutionPolicy::Highest,
            }),
            TaskRequest::CleanupOutdatedAvatars,
            TaskRequest::CleanupInvalidPosts(CleanupInvalidPostsOptions {
                clean_retweeted_invalid: false,
            }),
            TaskRequest::RebackupPosts(empty_query()),
            TaskRequest::RebackupMissingImages(empty_query()),
            TaskRequest::CleanupInvalidPictures,
            TaskRequest::RetryFailedMedia(RetryFailedMediaOptions::default()),
        ]
    }

    #[test]
    fn task_copy_is_non_empty_for_every_request() {
        for request in all_requests() {
            let success = task_success_message(&request);
            let failure = task_failure_title(&request);
            assert!(!success.is_empty());
            assert!(!failure.is_empty());
        }
    }

    #[test]
    fn task_copy_matches_page_wording() {
        let messages: Vec<(&str, &str)> = all_requests()
            .into_iter()
            .map(|r| (task_success_message(&r), task_failure_title(&r)))
            .collect();
        assert_eq!(
            messages,
            vec![
                ("收藏备份任务已成功启动", "备份失败"),
                ("开始取消已备份收藏", "取消收藏失败"),
                ("用户备份任务已成功启动", "备份失败"),
                ("导出任务已成功启动", "启动导出任务失败"),
                ("图片清理任务已启动", "清理任务启动失败"),
                ("失效头像清理任务已启动", "清理任务启动失败"),
                ("失效内容清理任务已启动", "清理任务启动失败"),
                ("批量重新备份任务已成功启动", "任务启动失败"),
                ("重新备份缺失图片任务已成功启动", "任务启动失败"),
                ("失效图片清理任务已启动", "清理任务启动失败"),
                ("已开始重试，进度见底部状态栏", "重试启动失败"),
            ]
        );
    }
}
