//! 底部窄状态栏：后端状态 + 任务进度 + 计数/下载概要。
//!
//! 只读 [`TaskMonitor`]，不认识 `WeibackApp` 或任何页面。

use gpui_kit::component::status_bar::StatusBar;
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, h_flex};
use gpui_kit::*;
use gpui_kit_assets::IconName;

use crate::backend::BackendStatus;
use crate::components::task_monitor::{TaskMonitor, render_task_center, render_task_right};

/// 底部窄状态栏（对标 story StatusBar Application 节）：
/// 左 = 后端状态，中 = 任务进度环 + 描述，右 = 计数 / 下载概要；常驻不断行。
pub fn render_status_bar(monitor: &TaskMonitor, cx: &App) -> AnyElement {
    let mut bar = StatusBar::new()
        .w_full()
        .left(render_backend_state(monitor, cx));
    if let Some(center) = render_task_center(monitor) {
        bar = bar.child(center);
    }
    if let Some(right) = render_task_right(monitor) {
        bar = bar.right(right);
    }
    bar.into_any_element()
}

/// 状态栏左侧：后端连接状态（Application 节的 Connected 位）。
fn render_backend_state(monitor: &TaskMonitor, cx: &App) -> AnyElement {
    let row = h_flex().items_center().gap_1();
    match monitor.backend_status() {
        BackendStatus::Running => row
            .child(Icon::new(IconName::Check).xsmall())
            .child("已连接")
            .into_any_element(),
        // actor 捕获到 panic：请求已失败，进程还活着。诚实提示需重启，
        // 而不是继续显示"已连接"。
        BackendStatus::Crashed => row
            .text_color(cx.theme().danger)
            .child(Icon::new(IconName::TriangleAlert).xsmall())
            .child("后端异常（需重启）")
            .into_any_element(),
        BackendStatus::Error { .. } => row
            .text_color(cx.theme().danger)
            .child(Icon::new(IconName::TriangleAlert).xsmall())
            .child("后端异常")
            .into_any_element(),
    }
}
