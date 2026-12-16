//! `TaskMonitor` 的渲染函数：状态栏中央/右侧与侧边栏下载列表。
//!
//! 只读 [`TaskMonitor`] 状态（纯函数，不修改状态），供组合根与侧边栏调用；
//! 状态差分/节流/淡出见 [`super::state`]。

use std::time::Instant;

use gpui_kit::component::marker::{Marker, MarkerContent, MarkerIcon};
use gpui_kit::component::progress::ProgressCircle;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::*;
use gpui_kit_assets::IconName;
use weiback::core::task_manager::TaskStatus;

use super::state::{DownloadState, FADE_HOLD, FADE_TOTAL, TaskMonitor};

/// 状态栏中央：小进度环 + 任务描述；无进行中任务时 `None`。
/// 对标 story StatusBar Application 节（`ProgressCircle` + 文案）。
pub fn render_task_center(monitor: &TaskMonitor) -> Option<AnyElement> {
    let task = monitor.task.as_ref()?;
    if !matches!(task.status, TaskStatus::InProgress) {
        return None;
    }
    let pct = if task.total > 0 {
        task.progress as f32 / task.total as f32 * 100.0
    } else {
        0.0
    };
    Some(
        h_flex()
            .items_center()
            .gap_2()
            .child(
                ProgressCircle::new("task-progress-circle")
                    .xsmall()
                    .loading(task.total == 0)
                    .value(pct),
            )
            .child(div().min_w_0().truncate().child(task.description.clone()))
            .into_any_element(),
    )
}

/// 状态栏右侧：任务计数 `x / y`；无任务时退为下载概要；无事时 `None`。
pub fn render_task_right(monitor: &TaskMonitor) -> Option<AnyElement> {
    if let Some(task) = monitor.task.as_ref()
        && matches!(task.status, TaskStatus::InProgress)
    {
        let text = if task.total > 0 {
            format!("{} / {}", task.progress, task.total)
        } else {
            format!("{}", task.progress)
        };
        return Some(div().child(text).into_any_element());
    }
    let active = monitor
        .downloads
        .iter()
        .filter(|d| d.state == DownloadState::Downloading)
        .count();
    if active > 0 || monitor.queue_length > 0 {
        return Some(
            div()
                .child(format!("下载中 {active} · 队列 {}", monitor.queue_length))
                .into_any_element(),
        );
    }
    None
}

/// 侧边栏 footer：下载列表 Status 风 `Marker` 行（一行一条 id，
/// 宽度不够省略，hover 看全串）；新条目在下方加入，完成行原位淡出；
/// 另有排队概要行；全空时 `None`（调用方直接不画 footer）。
pub fn render_sidebar_downloads(monitor: &TaskMonitor, cx: &App) -> Option<AnyElement> {
    if monitor.downloads.is_empty() && monitor.queue_length == 0 {
        return None;
    }
    let mut col = v_flex().gap_1().w_full().child(
        div()
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .child("媒体下载"),
    );
    for (i, item) in monitor.downloads.iter().enumerate() {
        let full = item.url.clone();
        let icon = match item.state {
            DownloadState::Downloading => MarkerIcon::new().child(Spinner::new().xsmall()),
            DownloadState::Done => {
                MarkerIcon::new().child(Icon::new(IconName::CircleCheck).xsmall())
            }
        };
        let mut marker = Marker::new().text_xs().icon(icon).content(
            MarkerContent::new().flex_1().min_w_0().child(
                div()
                    .id(format!("sidebar-dl-{i}"))
                    .w_full()
                    .truncate()
                    .child(media_id(&item.url).to_owned())
                    .tooltip(move |window, cx| Tooltip::new(full.clone()).build(window, cx)),
            ),
        );
        if item.state == DownloadState::Done {
            marker = marker
                .text_color(cx.theme().success)
                .opacity(fade_opacity(item.completed_at));
        }
        col = col.child(marker);
    }
    if monitor.queue_length > 0 {
        col = col.child(
            Marker::new()
                .text_xs()
                .icon(MarkerIcon::new().child(Icon::new(IconName::Hourglass).xsmall()))
                .content(
                    MarkerContent::new().child(format!("等待中 · 队列 {}", monitor.queue_length)),
                ),
        );
    }
    Some(col.into_any_element())
}

/// 完成行不透明度：常亮 [`FADE_HOLD`] 后线性淡到 0（配合 `TaskMonitor::tick_fade` 逐帧推进）。
fn fade_opacity(completed_at: Option<Instant>) -> f32 {
    let Some(t) = completed_at else {
        return 1.0;
    };
    let age = t.elapsed();
    if age < FADE_HOLD {
        1.0
    } else if FADE_TOTAL <= FADE_HOLD {
        0.0
    } else {
        (1.0 - (age - FADE_HOLD).as_secs_f32() / (FADE_TOTAL - FADE_HOLD).as_secs_f32())
            .clamp(0.0, 1.0)
    }
}

/// 下载 URL 取“图片 id”：最后一段路径（去 query/fragment）；取不到用全串兜底。
/// 显示侧按宽度省略（一行一条），hover 看全串。
fn media_id(url: &str) -> &str {
    let end = url.split('?').next().unwrap_or(url);
    let end = end.split('#').next().unwrap_or(end);
    match end.rsplit('/').next().filter(|s| !s.is_empty()) {
        Some(id) => id,
        None => url,
    }
}
