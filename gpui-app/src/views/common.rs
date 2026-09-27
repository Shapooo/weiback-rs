//! 各页面共享：内容区宽窄屏判断。

use gpui_kit::*;

/// 内容区双栏/单栏的分界（窗口视口宽度）。
pub fn is_wide(window: &Window) -> bool {
    window.viewport_size().width > px(1150.)
}
