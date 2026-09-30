//! 应用 logo：侧边栏 header 与关于页共用（编译期嵌入 `assets/icons/icon.png`）。
//!
//! 窗口/任务栏图标不在这里：Windows 走 exe 内嵌 `.ico`（见 `build.rs`），
//! macOS 走 `.app` 包的 `.icns`，Linux X11 走 `main.rs` 的 `WindowOptions::icon`。

use std::sync::{Arc, OnceLock};

use gpui_kit::*;

use crate::components::image_loader::kit_format;

const LOGO_BYTES: &[u8] = include_bytes!("../../assets/icons/icon.png");
/// 固定纹理 id：单字节产物，无需稳定 id（见 `image_loader::stable_image_id`）。
const LOGO_ID: u64 = 0x5745696261636b21;

fn logo_image() -> Arc<Image> {
    static LOGO: OnceLock<Arc<Image>> = OnceLock::new();
    LOGO.get_or_init(|| {
        let format = image::guess_format(LOGO_BYTES)
            .ok()
            .and_then(kit_format)
            .unwrap_or(ImageFormat::Png);
        Arc::new(Image {
            format,
            id: LOGO_ID,
            bytes: LOGO_BYTES.to_vec(),
        })
    })
    .clone()
}

/// 正方形 logo，边长 `size_px`（侧边栏传 20，关于页传 48）。
pub fn logo(size_px: f32) -> AnyElement {
    img(ImageSource::Image(logo_image()))
        .w(px(size_px))
        .h(px(size_px))
        .into_any_element()
}
