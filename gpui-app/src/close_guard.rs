//! 窗口关闭拦截：有未完成任务/下载时弹确认框，否则直接放行。
//!
//! 对标 Tauri 版 `App.tsx` 的 `onCloseRequested`：两段式同步 veto ——
//! `on_window_should_close` / `Quit` action 里同步判 `has_pending`，
//! 忙则 `open_dialog` 并返回 `false`/不退出；用户点“退出”后置 `confirmed`
//! 再走 `cx.quit()`（二次放行，防各平台退出路径再次触发拦截）。

use std::{cell::Cell, rc::Rc};

use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::{DialogClose, DialogFooter};
use gpui_kit::{AppContext as _, *};

use crate::components::task_monitor::TaskMonitor;

/// 关闭守卫（`Global`）：`monitor` 读 pending 状态，`confirmed` 让二次退出放行。
#[derive(Clone)]
pub struct CloseGuard {
    monitor: Entity<TaskMonitor>,
    confirmed: Rc<Cell<bool>>,
}

impl Global for CloseGuard {}

impl CloseGuard {
    /// 是否有未完成工作且尚未经用户确认（两处拦截共用）。
    pub fn has_pending(&self, cx: &App) -> bool {
        !self.confirmed.get() && self.monitor.read(cx).has_pending()
    }

    fn confirm(&self) {
        self.confirmed.set(true);
    }
}

/// 开窗后调用一次（`monitor` 在 `WeibackApp::new` 内创建）。
pub fn init_close_guard(cx: &mut App, monitor: Entity<TaskMonitor>) {
    cx.set_global(CloseGuard {
        monitor,
        confirmed: Rc::new(Cell::new(false)),
    });
}

/// 退出确认框（同 Tauri 版“程序正在运行中，确定要退出吗？”）。
pub fn open_close_confirm(window: &mut Window, cx: &mut App) {
    window.open_dialog(cx, |dialog, _, _| {
        dialog
            .title("确认退出")
            .child(div().text_sm().child("程序正在运行中，确定要退出吗？"))
            .footer(
                DialogFooter::new()
                    .gap_2()
                    .child(
                        DialogClose::new()
                            .child(Button::new("close-confirm-cancel").ghost().label("取消")),
                    )
                    .child(
                        Button::new("close-confirm-quit")
                            .danger()
                            .label("退出")
                            .on_click(|_, window, cx: &mut App| {
                                cx.read_global(|g: &CloseGuard, _| g.confirm());
                                window.close_dialog(cx);
                                cx.quit();
                            }),
                    ),
            )
    });
}
