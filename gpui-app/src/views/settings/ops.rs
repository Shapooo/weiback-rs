//! 设置页的配置映射与加载：清晰度映射表 + 经 Actor 加载。
//!
//! 纯逻辑，无渲染；通过 `Entity<SettingsView>` 写回。

use gpui_kit::{AppContext as _, *};
use tracing::error;
use weiback::models::PictureDefinition;

use super::SettingsView;
use crate::backend::{BackendClient, GetConfig};
use crate::ui_bridge::notify_error;

/// `QUALITIES` 下标 <-> `PictureDefinition` 映射（顺序与 Tauri 版一致）。
pub(crate) const QUALITY_DEFS: [PictureDefinition; 7] = [
    PictureDefinition::RealOriginal,
    PictureDefinition::Largest,
    PictureDefinition::Mw2000,
    PictureDefinition::Original,
    PictureDefinition::Large,
    PictureDefinition::Bmiddle,
    PictureDefinition::Thumbnail,
];

pub(crate) fn quality_to_idx(def: PictureDefinition) -> usize {
    QUALITY_DEFS.iter().position(|d| *d == def).unwrap_or(0)
}

/// 经 Actor 加载配置并填充表单（打开页面 / 重试时调用）。
pub(crate) fn spawn_load(
    view: WeakEntity<SettingsView>,
    window_handle: gpui_kit::AnyWindowHandle,
    cx: &mut App,
) {
    let client: BackendClient = cx.read_global(|c: &BackendClient, _| c.clone());
    cx.spawn(async move |cx| {
        let result = client.call(GetConfig).await;
        cx.update(|cx| {
            let _ = window_handle.update(cx, |_, window, cx| match result {
                Ok(cfg) => {
                    let _ = view.update(cx, |v, cx| v.apply_config(cfg, window, cx));
                }
                Err(e) => {
                    error!("load config failed: {e}");
                    let _ = view.update(cx, |v, cx| {
                        v.load_error = Some(e.to_string());
                        cx.notify();
                    });
                    notify_error(window, cx, "加载设置失败", &e);
                }
            });
        });
    })
    .detach();
}
