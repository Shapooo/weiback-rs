//! 跨页共享的原子 UI builders。
//!
//! 约定：只放无状态、无 Entity 的纯展示小件；凡是带状态的一律做成
//! `components/` 下的独立 Entity（如 `UserSelector`），不要往这里塞。

use gpui_kit::*;

/// 提示行：空文本时输出空块，调用方可无条件 `child`。
pub fn hint_line(text: impl Into<SharedString>) -> AnyElement {
    let text: SharedString = text.into();
    if text.is_empty() {
        div().into_any_element()
    } else {
        div().text_sm().child(text).into_any_element()
    }
}

/// 忙态按钮文案：忙时统一显示"任务进行中…"。
pub fn busy_label(busy: bool, normal: &'static str) -> &'static str {
    if busy { "任务进行中…" } else { normal }
}
