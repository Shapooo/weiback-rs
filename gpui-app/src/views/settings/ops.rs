//! 设置页的动作：加载 / 保存 / 重置 / 选目录。
//!
//! 全部经由 `Entity<SettingsView>` 回写状态；校验与产出配置在 `form`，
//! 渲染在 `render`。这里只负责"按了按钮之后发生什么"。

use gpui_kit::component::IndexPath;
use gpui_kit::component::input::InputState;
use gpui_kit::{AppContext as _, *};
use tracing::{debug, error, info, warn};
use weiback::config::Config;

use super::form::quality_to_idx;
use super::{PathField, SettingsView};
use crate::backend::{BackendClient, GetConfig, SaveConfig, SetThumbCache};
use crate::ui_bridge::{notify_error, notify_info, notify_success};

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

impl SettingsView {
    /// 将快照写入表单（含各输入框与清晰度下拉）。
    pub(crate) fn apply_config(
        &mut self,
        cfg: Config,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        debug!("config applied to form");
        self.download_pics = cfg.download_pictures;
        self.static_html = cfg.static_html;
        self.quality_idx = quality_to_idx(cfg.picture_definition);
        let quality_idx = self.quality_idx;
        cx.update_entity(&self.quality_select.clone(), |s, cx| {
            s.set_selected_index(Some(IndexPath::default().row(quality_idx)), window, cx)
        });
        let mut set = |input: &Entity<InputState>, value: String| {
            cx.update_entity(input, |s, cx| s.set_value(value, window, cx));
        };
        set(&self.per_html_input.clone(), cfg.posts_per_html.to_string());
        set(
            &self.adv_backup_interval.clone(),
            cfg.backup_task_interval.as_secs().to_string(),
        );
        set(
            &self.adv_other_interval.clone(),
            cfg.other_task_interval.as_secs().to_string(),
        );
        set(&self.adv_fetch_count.clone(), cfg.posts_count.to_string());
        set(
            &self.adv_retry.clone(),
            cfg.sdk_config.retry_times.to_string(),
        );
        set(
            &self.adv_timeout.clone(),
            cfg.sdk_config.timeout.as_secs().to_string(),
        );
        set(
            &self.adv_data_dir.clone(),
            cfg.data_dir.to_string_lossy().into_owned(),
        );
        set(&self.adv_db_name.clone(), cfg.db_name.clone());
        self.snapshot = Some(cfg);
        self.load_error = None;
        cx.notify();
    }

    /// 重置按钮逻辑：用快照恢复表单。闭包里只调它。
    pub(super) fn reset_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(cfg) = self.snapshot.clone() {
            self.apply_config(cfg, window, cx);
        }
        if let Some(thumb) = self.thumb_snapshot.clone() {
            self.thumb_enabled = thumb.enabled;
            let dir_text = thumb.dir.to_string_lossy().into_owned();
            let max_text = thumb.max_mb.to_string();
            cx.update_entity(&self.thumb_dir_input.clone(), |s, cx| {
                s.set_value(dir_text, window, cx);
            });
            cx.update_entity(&self.thumb_max_input.clone(), |s, cx| {
                s.set_value(max_text, window, cx);
            });
            cx.notify();
        }
    }

    /// 保存按钮逻辑：收集 → 校验 → Actor 落盘 → 刷新快照。闭包里只调它。
    /// 核心 `Config` 与缩略图设置同按钮提交：先存核心，成功再存缩略图。
    pub(super) fn save_config(
        &mut self,
        window_handle: gpui_kit::AnyWindowHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (cfg, thumb) = match self.collect(cx) {
            Ok(v) => v,
            Err(msg) => {
                warn!("save config rejected: {msg}");
                notify_error(window, cx, "设置有误", msg);
                return;
            }
        };
        let client: BackendClient = cx.read_global(|c: &BackendClient, _| c.clone());
        self.saving = true;
        cx.notify();
        let done = cx.entity();
        cx.spawn(async move |_, cx| {
            let result = match client
                .call(SaveConfig {
                    config: cfg.clone(),
                })
                .await
            {
                Ok(()) => client
                    .call(SetThumbCache {
                        settings: thumb.clone(),
                    })
                    .await
                    .map(|()| (cfg, thumb)),
                Err(e) => Err(e),
            };
            cx.update(|cx| {
                let _ = window_handle.update(cx, |_, window, cx| match result {
                    Ok((cfg, thumb)) => {
                        done.update(cx, |v, cx| {
                            v.snapshot = Some(cfg);
                            v.thumb_snapshot = Some(thumb);
                            v.saving = false;
                            cx.notify();
                        });
                        info!("config saved");
                        notify_success(window, cx, "设置已保存");
                    }
                    Err(e) => {
                        done.update(cx, |v, cx| {
                            v.saving = false;
                            cx.notify();
                        });
                        error!("save config failed: {e}");
                        notify_error(window, cx, "保存设置失败", &e);
                    }
                });
            });
        })
        .detach();
    }
}

impl SettingsView {
    /// 路径行“选择…”按钮逻辑：原生目录对话框 → 回填输入框；取消只记 info。闭包里只调它。
    pub(super) fn browse_path(
        view: &Entity<Self>,
        field: PathField,
        window_handle: gpui_kit::AnyWindowHandle,
        cx: &mut App,
    ) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(field.title().into()),
        });
        let view = view.clone();
        cx.spawn(async move |cx| {
            let dir = match picked.await {
                Ok(Ok(Some(mut paths))) if !paths.is_empty() => paths.remove(0),
                _ => {
                    cx.update(|cx| {
                        let _ = window_handle.update(cx, |_, window, cx| {
                            notify_info(window, cx, "已取消选择");
                        });
                    });
                    return;
                }
            };
            let dir_str = dir.to_string_lossy().into_owned();
            debug!("{} -> {dir_str:?}", field.title());
            cx.update(|cx| {
                let _ = window_handle.update(cx, |_, window, cx| {
                    view.update(cx, |v, cx| {
                        let input = match field {
                            PathField::DataDir => &v.adv_data_dir,
                            PathField::ThumbCache => &v.thumb_dir_input,
                        };
                        cx.update_entity(input, |s, cx| {
                            s.set_value(dir_str, window, cx);
                        });
                        cx.notify();
                    });
                });
            });
        })
        .detach();
    }
}
