//! 后端生命周期状态与推往 UI 的事件。
//!
//! 这里只有**数据**，没有任何 GPUI 渲染/窗口逻辑——通知与状态栏由
//! `crate::ui_bridge` 与 `app.rs` 负责。

use weiback::core::task_manager::{Task, TaskError};
use weiback::media_downloader::DownloaderStatus;

/// 后端推向 UI 的事件（对标 Tauri 的 `task-updated` / `task-error` / `downloader-status`）。
#[derive(Debug, Clone)]
pub enum BackendEvent {
    TaskUpdated(Task),
    TaskError(TaskError),
    DownloaderStatus(DownloaderStatus),
    /// 后端生命周期变化。状态栏据此刷新——此前 `BackendStatus` 只在启动时
    /// 赋值一次，actor 崩了仍显示"已连接"。
    Status(BackendStatus),
}

/// 后端生命周期状态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackendStatus {
    Running,
    /// actor 捕获到一个 panic：请求已失败，但进程还活着。
    Crashed,
    Error {
        message: String,
    },
}
