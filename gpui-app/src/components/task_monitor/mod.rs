//! 全局任务状态：进行中任务 + 下载器各图片项（等待/下载中/完成三态）。
//!
//! 自包含 Entity：事件泵把 [`BackendEvent`](crate::backend::BackendEvent)
//! 写进来（[`on_task_updated`](TaskMonitor::on_task_updated) /
//! [`on_downloader_status`](TaskMonitor::on_downloader_status)），自己不渲染。
//! 后端只给快照（`active_downloads` + `queue_length`），条目级的三态与
//! 完成淡出由这里对前后两次快照做差分来维护。
//!
//! 分层：
//! - [`state`]：纯状态与差分/节流/淡出逻辑（无 gpui 依赖，含单测）；
//! - [`render`]：接受 `&TaskMonitor` 的渲染函数（状态栏中央/右侧、侧边栏下载列表）；
//! - 本文件只做模块组织与再导出。
//!
//! 消费方：
//! - 状态栏（`WeibackApp::render_status_bar`）：中央进度环 + 右侧计数；
//! - 侧边栏 footer（`render_sidebar`）：下载列表 Status 风 `Marker` 行；
//! - 各页 [`is_busy`](TaskMonitor::is_busy) 禁按钮，关闭拦截 [`has_pending`](TaskMonitor::has_pending)。

mod render;
mod state;

pub use render::{render_sidebar_downloads, render_task_center, render_task_right};
pub(crate) use state::FADE_TICK;
pub use state::TaskMonitor;
