//! `TaskMonitor` 的纯状态：任务/下载快照、差分、节流与淡出。
//!
//! 不依赖 gpui，可在单测里直接驱动；渲染见 [`super::render`]。

use std::time::{Duration, Instant};

use tracing::debug;
use weiback::core::Task;
use weiback::core::task_manager::TaskStatus;
use weiback::media_downloader::DownloaderStatus;

use crate::backend::BackendStatus;

/// 侧边栏下载列表最多保留行数（下载中全留，完成行只留最新的若干）。
const MAX_SIDEBAR_ROWS: usize = 6;
/// 完成行留存：成功色常亮 [`FADE_HOLD`] 后线性淡出，淡完由 [`TaskMonitor::tick_fade`] 移除。
pub(super) const FADE_TOTAL: Duration = Duration::from_secs(4);
pub(super) const FADE_HOLD: Duration = Duration::from_secs(1);
/// 淡出 ticker 步长（`backend::spawn_fade_ticker` 用）。
pub(crate) const FADE_TICK: Duration = Duration::from_millis(400);
/// 媒体失败通知的节流间隔：批量失败时只弹首条，其余静默进失败清单。
const ERROR_NOTICE_INTERVAL: Duration = Duration::from_secs(3);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum DownloadState {
    Downloading,
    Done,
}

pub(super) struct DownloadItem {
    pub(super) url: String,
    pub(super) state: DownloadState,
    pub(super) completed_at: Option<Instant>,
}

pub struct TaskMonitor {
    pub(super) task: Option<Task>,
    pub(super) queue_length: usize,
    /// 新条目 append 在尾；完成行原位淡出，不重排。
    pub(super) downloads: Vec<DownloadItem>,
    /// 上次为媒体失败弹通知的时间（节流用）。
    last_error_notice: Option<Instant>,
    /// 后端生命周期：由 `BackendEvent::Status` 推送，状态栏直接读这里。
    backend_status: BackendStatus,
}

impl TaskMonitor {
    pub fn new() -> Self {
        Self {
            task: None,
            queue_length: 0,
            downloads: Vec::new(),
            last_error_notice: None,
            backend_status: BackendStatus::Running,
        }
    }

    /// 后端状态变化（初始化失败 / actor 崩溃）。
    pub fn set_backend_status(&mut self, status: BackendStatus) {
        self.backend_status = status;
    }

    /// 状态栏读取的后端状态。
    pub fn backend_status(&self) -> &BackendStatus {
        &self.backend_status
    }

    pub fn on_task_updated(&mut self, task: Task) {
        debug!(
            "task updated: {} {}/{} {:?}",
            task.description, task.progress, task.total, task.status
        );
        self.task = Some(task);
    }

    /// 终态（完成/失败）后藏起进度；下载器的完成淡出不受影响，继续走完。
    pub fn clear_task(&mut self) {
        self.task = None;
    }

    /// 快照差分出条目三态：新进 active 的标下载中（已完成的同 URL 会翻回
    /// 下载中，同一资源可被重复下载），掉出 active 的标完成并记时；
    /// 完成行只留最新的若干，优先丢最旧的。
    pub fn on_downloader_status(&mut self, status: DownloaderStatus) {
        for url in &status.active_downloads {
            match self.downloads.iter_mut().find(|d| d.url == *url) {
                Some(item) => {
                    item.state = DownloadState::Downloading;
                    item.completed_at = None;
                }
                None => self.downloads.push(DownloadItem {
                    url: url.clone(),
                    state: DownloadState::Downloading,
                    completed_at: None,
                }),
            }
        }
        let now = Instant::now();
        for item in self.downloads.iter_mut() {
            if item.state == DownloadState::Downloading
                && !status.active_downloads.contains(&item.url)
            {
                item.state = DownloadState::Done;
                item.completed_at = Some(now);
            }
        }
        self.queue_length = status.queue_length;
        let downloading = self
            .downloads
            .iter()
            .filter(|d| d.state == DownloadState::Downloading)
            .count();
        let excess = self
            .downloads
            .iter()
            .filter(|d| d.state == DownloadState::Done)
            .count()
            .saturating_sub(MAX_SIDEBAR_ROWS.saturating_sub(downloading));
        if excess > 0 {
            let mut dropped = 0;
            self.downloads.retain(|d| {
                if d.state == DownloadState::Done && dropped < excess {
                    dropped += 1;
                    false
                } else {
                    true
                }
            });
        }
    }

    /// 媒体失败是否该弹通知（节流：3 秒内只弹一条）。
    ///
    /// 失败条目本身已进入下载失败清单，通知只做「有事发生」的提示，
    /// 批量失败时不应该刷屏。
    pub fn should_notice_error(&mut self) -> bool {
        let now = Instant::now();
        let due = self
            .last_error_notice
            .map(|at| now.duration_since(at) >= ERROR_NOTICE_INTERVAL)
            .unwrap_or(true);
        if due {
            self.last_error_notice = Some(now);
        }
        due
    }

    /// 是否有进行中的任务（各页禁用按钮用）。
    pub fn is_busy(&self) -> bool {
        matches!(
            self.task.as_ref().map(|t| &t.status),
            Some(TaskStatus::InProgress)
        )
    }

    /// 是否有未完成工作：进行中任务、下载中条目或排队（关闭拦截用，
    /// 对标 Tauri 版 `App.tsx` 的 `hasRunning`；淡出中的完成行不算）。
    pub fn has_pending(&self) -> bool {
        self.is_busy()
            || self
                .downloads
                .iter()
                .any(|d| d.state == DownloadState::Downloading)
            || self.queue_length > 0
    }

    /// 淡出推进：移除淡完的完成行；返回 true 表示刚删过行或还有 fading 行
    ///（调用方 notify 重渲染以推进下一帧，无事时不打扰 UI 线程）。
    pub fn tick_fade(&mut self) -> bool {
        let now = Instant::now();
        let before = self.downloads.len();
        self.downloads.retain(|d| match d.completed_at {
            Some(t) => now.duration_since(t) < FADE_TOTAL,
            None => true,
        });
        self.downloads.len() != before || self.downloads.iter().any(|d| d.completed_at.is_some())
    }
}

#[cfg(test)]
mod tests {
    // 精确导入：`use super::*` 会把 gpui 的 `test` 宏带进来，覆盖 `#[test]`。
    use std::time::Instant;

    use super::{DownloadState, TaskMonitor};
    use weiback::core::task_manager::{Task, TaskStatus, TaskType};
    use weiback::media_downloader::DownloaderStatus;

    fn task(status: TaskStatus) -> Task {
        Task {
            id: 1,
            task_type: TaskType::Export,
            description: "导出".into(),
            status,
            progress: 0,
            total: 1,
            error: None,
        }
    }

    fn status(active: &[&str], queued: usize) -> DownloaderStatus {
        DownloaderStatus {
            active_downloads: active.iter().map(|s| s.to_string()).collect(),
            queue_length: queued,
        }
    }

    #[test]
    fn busy_follows_task_status() {
        let mut m = TaskMonitor::new();
        assert!(!m.is_busy() && !m.has_pending());

        m.on_task_updated(task(TaskStatus::InProgress));
        assert!(m.is_busy() && m.has_pending());

        m.on_task_updated(task(TaskStatus::Completed));
        assert!(!m.is_busy(), "终态任务不再算忙");

        m.clear_task();
        assert!(!m.has_pending());
    }

    /// 队列里有等待项也算"未完成"，否则关窗口会把排队任务直接丢掉。
    #[test]
    fn queued_items_count_as_pending() {
        let mut m = TaskMonitor::new();
        m.on_downloader_status(status(&[], 3));
        assert!(m.has_pending());
    }

    /// 下载条目掉出 active 即转"完成"：不再阻止关闭，但行还留着淡出。
    #[test]
    fn finished_download_stops_blocking_close() {
        let mut m = TaskMonitor::new();
        m.on_downloader_status(status(&["http://a/1.jpg"], 0));
        assert!(m.has_pending());

        m.on_downloader_status(status(&[], 0));
        assert!(!m.has_pending(), "完成后只剩淡出行");
        assert_eq!(m.downloads.len(), 1);
        assert_eq!(m.downloads[0].state, DownloadState::Done);
        assert!(m.downloads[0].completed_at.is_some());
    }

    /// 已完成资源被重新下载时，同一行翻回"下载中"而不是新增一行。
    #[test]
    fn redownload_reuses_row() {
        let mut m = TaskMonitor::new();
        m.on_downloader_status(status(&["http://a/1.jpg"], 0));
        m.on_downloader_status(status(&[], 0));
        m.on_downloader_status(status(&["http://a/1.jpg"], 0));
        assert_eq!(m.downloads.len(), 1);
        assert_eq!(m.downloads[0].state, DownloadState::Downloading);
        assert!(m.downloads[0].completed_at.is_none());
    }

    /// 批量失败只弹第一条：3 秒节流。
    #[test]
    fn error_notice_is_throttled() {
        let mut m = TaskMonitor::new();
        assert!(m.should_notice_error(), "首条必须提示");
        assert!(!m.should_notice_error(), "节流窗口内不重复弹");
    }

    /// 淡出只应发生在有完成行的时候，没有完成行时 tick 不应触发重绘。
    #[test]
    fn tick_fade_noop_without_completed_rows() {
        let mut m = TaskMonitor::new();
        assert!(!m.tick_fade(), "没有淡出行时不该要求重绘");
        // 直接放一个早于淡出窗口的完成行，tick 应清掉它并请求重绘。
        m.downloads.push(super::DownloadItem {
            url: "http://a/2.jpg".into(),
            state: DownloadState::Done,
            completed_at: Some(
                Instant::now() - super::FADE_TOTAL - std::time::Duration::from_secs(1),
            ),
        });
        assert!(m.tick_fade());
        assert!(m.downloads.is_empty());
    }
}
