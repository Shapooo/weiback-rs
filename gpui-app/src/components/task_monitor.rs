//! 全局任务条：进行中任务的进度 + 下载器状态，忙时显示在内容区顶部。
//!
//! 自包含 Entity：事件泵把 [`BackendEvent`](crate::backend::BackendEvent)
//! 写进来（[`on_task_updated`](Self::on_task_updated) /
//! [`on_downloader_status`](Self::on_downloader_status)），`render` 只读。
//! 各页用 [`is_busy`](Self::is_busy) 决定是否禁用按钮（订阅后自动重渲染）。

use gpui_kit::component::progress::Progress;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::{AppContext as _, *};
use tracing::debug;
use weiback::core::Task;
use weiback::core::task_manager::TaskStatus;
use weiback::media_downloader::DownloaderStatus;

pub struct TaskMonitor {
    task: Option<Task>,
    downloader: DownloaderStatus,
}

impl TaskMonitor {
    pub fn new() -> Self {
        Self {
            task: None,
            downloader: DownloaderStatus {
                active_downloads: Vec::new(),
                queue_length: 0,
            },
        }
    }

    pub fn on_task_updated(&mut self, task: Task) {
        debug!(
            "task updated: {} {}/{} {:?}",
            task.description, task.progress, task.total, task.status
        );
        self.task = Some(task);
    }

    /// 终态（完成/失败）后藏起进度条。
    pub fn clear_task(&mut self) {
        self.task = None;
    }

    pub fn on_downloader_status(&mut self, status: DownloaderStatus) {
        self.downloader = status;
    }

    /// 是否有进行中的任务（各页禁用按钮用）。
    pub fn is_busy(&self) -> bool {
        matches!(
            self.task.as_ref().map(|t| &t.status),
            Some(TaskStatus::InProgress)
        )
    }

    fn render_task(&self) -> Option<AnyElement> {
        let task = self.task.as_ref()?;
        if !matches!(task.status, TaskStatus::InProgress) {
            return None;
        }
        let pct = if task.total > 0 {
            task.progress as f32 / task.total as f32 * 100.0
        } else {
            0.0
        };
        Some(
            v_flex()
                .gap_1()
                .child(div().text_sm().child(task.description.clone()))
                .child(
                    Progress::new("global-task-progress")
                        .value(pct)
                        .loading(task.total == 0)
                        .w_full(),
                )
                .child(
                    div()
                        .text_sm()
                        .child(format!("{} / {}", task.progress, task.total)),
                )
                .into_any_element(),
        )
    }

    fn render_downloader(&self) -> Option<AnyElement> {
        let active = !self.downloader.active_downloads.is_empty();
        if !active && self.downloader.queue_length == 0 {
            return None;
        }
        let mut col = v_flex()
            .gap_1()
            .child(div().text_sm().child("媒体资源下载"));
        for url in &self.downloader.active_downloads {
            col = col.child(div().text_sm().child(format_url(url)));
        }
        if self.downloader.queue_length > 0 {
            col = col.child(
                div()
                    .text_sm()
                    .child(format!("队列 {}", self.downloader.queue_length)),
            );
        }
        Some(col.into_any_element())
    }
}

/// 对标 Tauri 版：过长 URL 只留首尾各 20 字符。
fn format_url(url: &str) -> String {
    if url.chars().count() <= 45 {
        return url.to_string();
    }
    let head: String = url.chars().take(20).collect();
    let tail: String = url
        .chars()
        .rev()
        .take(20)
        .collect::<String>()
        .chars()
        .rev()
        .collect();
    format!("{head}...{tail}")
}

impl Render for TaskMonitor {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let mut col = h_flex().gap_4().items_start().w_full();
        let mut any = false;
        if let Some(el) = self.render_task() {
            any = true;
            col = col.child(div().flex_1().min_w_0().child(el));
        }
        if let Some(el) = self.render_downloader() {
            any = true;
            col = col.child(div().flex_1().min_w_0().child(el));
        }
        if any {
            col.into_any_element()
        } else {
            div().into_any_element()
        }
    }
}
