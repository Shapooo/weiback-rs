//! 全局数据维护页：5 张清理卡片，对标 Tauri 版 `DataManage.tsx`。
//!
//! 每张卡片只有标题（嵌在框线上） + 一个动作按钮（一眼看到重点）：长细节藏进 `?`
//! 浮动说明（`Popover`），二次确认与选项收进 `Dialog`（经 `window.open_dialog`）。
//! 提交长任务（回 `Ok` 即已入队，进度走全局事件泵），成功/失败经
//! `Notification` 上屏；任一任务进行中时全部按钮禁用（后端同时只允许 1 个长任务）。
//!
//! 拆分：`ops` 负责任务参数构造、提交与缩略图缓存清理动作；`render` 负责
//! `CardSpec` 表、卡片与确认弹窗元素；本文件只留状态与生命周期。

mod ops;
mod render;

use gpui_kit::{App, Context, Entity, Subscription};

use crate::components::task_monitor::TaskMonitor;
use crate::components::thumb_disk::{self, ThumbStats};

/// 哪张卡片的任务在跑；`Some` 即全局忙（后端单任务互斥；缩略图清理是本地
/// 瞬时 IO，不占后端任务槽，但复用同一忙标记禁用自己的按钮）。
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum BusySlot {
    Pics,
    Avatars,
    Posts,
    InvalidPics,
    ThumbCache,
}

pub struct ManageView {
    monitor: Entity<TaskMonitor>,
    busy: Option<BusySlot>,
    /// 缩略图缓存统计（打开页面即异步统计，清理后刷新）。
    thumb_stats: Option<ThumbStats>,
    thumb_loading: bool,
    _subs: Vec<Subscription>,
}

impl ManageView {
    pub fn new(monitor: Entity<TaskMonitor>, cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            monitor: monitor.clone(),
            busy: None,
            thumb_stats: None,
            thumb_loading: true,
            _subs: Vec::new(),
        };
        this._subs
            .push(cx.observe(&monitor, |_, _, cx| cx.notify()));
        // 缩略图统计走 tokio 文件遍历，结果回填本 entity（与后端任务无关）。
        let weak = cx.weak_entity();
        cx.spawn(async move |_, cx| {
            let stats = thumb_disk::stats().await;
            cx.update(|cx| {
                weak.update(cx, |v, cx| {
                    v.apply_thumb_stats(stats);
                    cx.notify();
                })
                .ok();
            });
        })
        .detach();
        this
    }

    /// 本地忙（乐观）或全局有任务在跑。
    pub(super) fn any_busy(&self, cx: &App) -> bool {
        self.busy.is_some() || self.monitor.read(cx).is_busy()
    }

    pub(super) fn set_busy(&mut self, slot: BusySlot) {
        self.busy = Some(slot);
    }

    pub(super) fn clear_busy(&mut self) {
        self.busy = None;
    }

    pub(super) fn apply_thumb_stats(&mut self, stats: ThumbStats) {
        self.thumb_stats = Some(stats);
        self.thumb_loading = false;
    }
}
