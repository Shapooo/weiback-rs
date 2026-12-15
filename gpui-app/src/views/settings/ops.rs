//! 设置页的动作：填充表单 / 保存 / 重置 / 选目录。
//!
//! 全部经由 `Entity<SettingsView>` 回写状态；校验与补丁在 `form`，
//! 渲染在 `render`。写入直接走 `config::update`（唯一副本 + 原子落盘），
//! 不再经后端 actor。

use gpui_kit::component::IndexPath;
use gpui_kit::component::input::InputState;
use gpui_kit::{AppContext as _, *};
use tracing::{debug, error, info, warn};

use super::SettingsView;
use super::form::quality_to_idx;
use crate::config::AppConfig;
use crate::ui_bridge::notify_info;

/// 保存按钮的结果，由调用方（持有 `&mut App` 的点击处理器）负责上屏通知。
pub(super) enum SaveOutcome {
    Saved,
    Invalid(String),
    Failed(String),
}

impl SettingsView {
    /// 将快照写入表单（含各输入框与清晰度下拉）。
    pub(crate) fn apply_config(
        &mut self,
        cfg: AppConfig,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        debug!("config applied to form");
        self.static_html = cfg.task.static_html;
        self.quality_idx = quality_to_idx(cfg.task.picture_definition);
        let quality_idx = self.quality_idx;
        cx.update_entity(&self.quality_select.clone(), |s, cx| {
            s.set_selected_index(Some(IndexPath::default().row(quality_idx)), window, cx)
        });
        let mut set = |input: &Entity<InputState>, value: String| {
            cx.update_entity(input, |s, cx| s.set_value(value, window, cx));
        };
        set(
            &self.per_html_input.clone(),
            cfg.task.posts_per_html.to_string(),
        );
        set(
            &self.adv_backup_interval.clone(),
            cfg.task.backup_task_interval.as_secs().to_string(),
        );
        set(
            &self.adv_other_interval.clone(),
            cfg.task.other_task_interval.as_secs().to_string(),
        );
        set(
            &self.adv_fetch_count.clone(),
            cfg.task.posts_count.to_string(),
        );
        set(
            &self.adv_retry.clone(),
            cfg.core.sdk_config.retry_times.to_string(),
        );
        set(
            &self.adv_timeout.clone(),
            cfg.core.sdk_config.timeout.as_secs().to_string(),
        );
        set(
            &self.adv_data_dir.clone(),
            cfg.core.data_dir.to_string_lossy().into_owned(),
        );
        set(&self.adv_db_name.clone(), cfg.core.db_name.clone());
        self.thumb_enabled = cfg.ui.thumb_cache_enabled;
        set(
            &self.thumb_max_input.clone(),
            cfg.ui.thumb_cache_max_mb.to_string(),
        );
        self.snapshot = cfg;
        cx.notify();
    }

    /// 重置按钮逻辑：用快照恢复表单。闭包里只调它。
    pub(super) fn reset_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let cfg = self.snapshot.clone();
        self.apply_config(cfg, window, cx);
    }

    /// 保存按钮逻辑：收集 → 校验 → 唯一副本原子落盘 → 刷新快照。
    pub(super) fn save_config(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> SaveOutcome {
        let patch = match self.collect(cx) {
            Ok(v) => v,
            Err(msg) => {
                warn!("save config rejected: {msg}");
                return SaveOutcome::Invalid(msg);
            }
        };
        match crate::config::update(|app| patch.apply_to(app)) {
            Ok(updated) => {
                self.apply_config(updated, window, cx);
                info!("config saved");
                SaveOutcome::Saved
            }
            Err(e) => {
                error!("save config failed: {e}");
                SaveOutcome::Failed(e.to_string())
            }
        }
    }
}

impl SettingsView {
    /// 路径行“选择…”按钮逻辑：原生目录对话框 → 回填数据目录输入框；取消只记 info。
    pub(super) fn browse_path(
        view: &Entity<Self>,
        window_handle: gpui_kit::AnyWindowHandle,
        cx: &mut App,
    ) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("选择数据目录".into()),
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
            debug!("data dir -> {dir_str:?}");
            cx.update(|cx| {
                let _ = window_handle.update(cx, |_, window, cx| {
                    view.update(cx, |v, cx| {
                        cx.update_entity(&v.adv_data_dir, |s, cx| {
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
