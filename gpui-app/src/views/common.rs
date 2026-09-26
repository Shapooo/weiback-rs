//! 各页面共享的小组件：输入框内模式 selector、循环切换式下拉占位、宽窄屏判断。
//!
//! 以所在视图类型 `V` 为泛型，状态由各视图自己持有，`WeibackApp` 只做页面分发。

use gpui_kit::component::Sizable as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::*;

use crate::app::USER_MODES;

/// 内容区双栏/单栏的分界（窗口视口宽度）。
pub fn is_wide(window: &Window) -> bool {
    window.viewport_size().width > px(1150.)
}

/// 输入框内的模式 selector（对应原 UI 输入框里的 用户名/UID、模糊/严格 下拉）。
/// 雏形：点击轮换选项并打印 stub，不弹完整下拉菜单。
pub fn mode_prefix<V: 'static>(
    id: &'static str,
    current: &str,
    cx: &mut Context<V>,
    on_next: impl Fn(&mut V, &mut Context<V>) + 'static,
) -> Button {
    Button::new(id)
        .ghost()
        .small()
        .label(format!("{current} ▾"))
        .on_click(cx.listener(move |this: &mut V, _, _, cx| on_next(this, cx)))
}

/// 用户搜索输入框：`[用户名 ▾ | 输入…]`（对应原 UI 的 UserSelector）。
pub fn user_search_input<V: 'static>(
    input: &Entity<InputState>,
    mode_idx: usize,
    cx: &mut Context<V>,
    on_next: impl Fn(&mut V, &mut Context<V>) + 'static,
) -> Input {
    Input::new(input).prefix(mode_prefix(
        "user-mode-prefix",
        USER_MODES[mode_idx],
        cx,
        on_next,
    ))
}

/// 整宽的循环切换式下拉占位（对应原 UI 的备份类型、图片清晰度等下拉）。
/// 雏形：点击轮换选项并打印 stub。
pub fn cycle_select<V: 'static>(
    id: &'static str,
    options: &[&str],
    current_idx: usize,
    cx: &mut Context<V>,
    on_next: impl Fn(&mut V, &mut Context<V>) + 'static,
) -> Button {
    Button::new(id)
        .w_full()
        .label(format!("{} ▾", options[current_idx]))
        .on_click(cx.listener(move |this: &mut V, _, _, cx| on_next(this, cx)))
}
