//! 设置页：读写大配置中的后端 `Config`。
//!
//! - 打开页面即经 `BackendClient::get_config` 加载并填充表单；
//! - 保存：将表单收集为 `Config` 经 `set_config` 落盘（大配置 `core` 节），成功刷新快照；
//! - 重置：将表单恢复为上次加载/保存的快照；
//! - 保存/重置按钮在表单与快照一致（不脏）或保存中时禁用；
//! - 图片/视频路径行带“选择…”按钮，经 GPUI 原生目录对话框填充（与浏览页导出共用模式）
//! - 每个输入/下拉都有常驻中文标签（`v_form` + `field`，宽屏两列、窄屏单列），
//!   `placeholder` 只写默认值提示，不再充当标签；
//! - 暗色模式开关即时调 `Theme::change` 切换，并经 `set_dark_mode` 持久化到大配置 `ui` 节；
//! - 后端错误与数字解析错误经 `Notification` 上屏。

use std::path::PathBuf;
use std::time::Duration;

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::Disableable as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::form::{field, v_form};
use gpui_kit::component::group_box::{GroupBox, GroupBoxVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::select::{Select, SelectEvent, SelectState};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::theme::{Theme, ThemeMode};
use gpui_kit::component::{IndexPath, h_flex, v_flex};
use gpui_kit::{AppContext as _, *};
use tracing::{debug, error, info, warn};
use weiback::config::Config;

use super::common::is_wide;
use crate::backend::{BackendClient, notify_error, notify_info, notify_success};
use crate::components::thumb_disk::ThumbCacheSettings;

mod ops;
use ops::{QUALITY_DEFS, quality_to_idx, spawn_load};

/// 图片清晰度下拉（顺序与 Tauri 版一致）。
const QUALITIES: [&str; 7] = ["原始尺寸", "高", "中高", "中", "中低", "低", "缩略图"];

pub struct SettingsView {
    per_html_input: Entity<InputState>,
    adv_backup_interval: Entity<InputState>,
    adv_other_interval: Entity<InputState>,
    adv_fetch_count: Entity<InputState>,
    adv_retry: Entity<InputState>,
    adv_timeout: Entity<InputState>,
    adv_data_dir: Entity<InputState>,
    adv_db_name: Entity<InputState>,
    adv_dev_path: Entity<InputState>,
    quality_select: Entity<SelectState<Vec<&'static str>>>,
    quality_idx: usize,
    dark_mode: bool,
    download_pics: bool,
    static_html: bool,
    /// 缩略图磁盘缓存（`ui` 节，经 `set_thumb_cache` 单独持久化，与核心保存同按钮提交）。
    thumb_enabled: bool,
    thumb_dir_input: Entity<InputState>,
    thumb_max_input: Entity<InputState>,
    thumb_snapshot: Option<ThumbCacheSettings>,
    /// 上次加载/保存的快照；`None` = 尚未加载成功。
    snapshot: Option<Config>,
    pub(crate) load_error: Option<String>,
    saving: bool,
    _subs: Vec<Subscription>,
}

impl SettingsView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let text = |window: &mut Window, cx: &mut Context<Self>, ph: &str| {
            cx.new(|cx| InputState::new(window, cx).placeholder(ph))
        };
        // 缩略图设置的初值：启动时 `init_backend` 已按磁盘值设好 Global。
        let thumb_init: ThumbCacheSettings = cx
            .try_global::<ThumbCacheSettings>()
            .cloned()
            .unwrap_or_default();
        let thumb_dir_text = thumb_init.dir.to_string_lossy().into_owned();
        let thumb_max_text = thumb_init.max_mb.to_string();
        let this = Self {
            per_html_input: text(window, cx, "默认 200"),
            adv_backup_interval: text(window, cx, "默认 3"),
            adv_other_interval: text(window, cx, "默认 1"),
            adv_fetch_count: text(window, cx, "默认 20"),
            adv_retry: text(window, cx, "默认 2"),
            adv_timeout: text(window, cx, "默认 10"),
            adv_data_dir: text(window, cx, "点击右侧“选择…”或手动输入"),
            adv_db_name: text(window, cx, "默认 weiback.db"),
            adv_dev_path: text(window, cx, ""),
            quality_select: cx.new(|cx| {
                SelectState::new(
                    QUALITIES.to_vec(),
                    Some(IndexPath::default().row(0)),
                    window,
                    cx,
                )
            }),
            quality_idx: 0,
            // 暗色开关持久化到大配置 ui 节（启动时由 init_backend 应用）：
            // 初值取当前主题，启动时主题已按磁盘值设置，故与实际显示一致。
            dark_mode: cx.theme().mode.is_dark(),
            download_pics: true,
            static_html: false,
            thumb_enabled: thumb_init.enabled,
            thumb_dir_input: text(window, cx, "点击右侧“选择…”或手动输入"),
            thumb_max_input: text(window, cx, "默认 512"),
            thumb_snapshot: Some(thumb_init),
            snapshot: None,
            load_error: None,
            saving: false,
            _subs: Vec::new(),
        };
        let mut this = this;
        // 输入框初值回填（与 `apply_config` 同模式；空目录 = 用默认）。
        cx.update_entity(&this.thumb_dir_input.clone(), |s, cx| {
            s.set_value(thumb_dir_text, window, cx);
        });
        cx.update_entity(&this.thumb_max_input.clone(), |s, cx| {
            s.set_value(thumb_max_text, window, cx);
        });
        this._subs.push(cx.subscribe_in(
            &this.quality_select,
            window,
            |this: &mut Self,
             _: &Entity<SelectState<Vec<&'static str>>>,
             event: &SelectEvent<Vec<&'static str>>,
             _,
             cx| {
                if let SelectEvent::Confirm(Some(value)) = event
                    && let Some(idx) = QUALITIES.iter().position(|s| s == value)
                {
                    this.quality_idx = idx;
                    cx.notify();
                }
            },
        ));
        spawn_load(cx.weak_entity(), window.window_handle(), cx);
        this
    }

    fn switch_row(
        id: &'static str,
        label: &'static str,
        checked: bool,
        view: &Entity<Self>,
        on_flip: impl Fn(&mut Self, &mut App) -> bool + 'static,
    ) -> Switch {
        let view = view.clone();
        Switch::new(id)
            .label(label)
            .checked(checked)
            .on_click(move |new_value, _, cx: &mut App| {
                cx.update_entity(&view, |this, cx| {
                    let v = on_flip(this, cx);
                    debug_assert_eq!(v, *new_value);
                    debug!("{id} -> {new_value}");
                    cx.notify();
                });
            })
    }

    fn flip_dark_mode(this: &mut Self, cx: &mut App) -> bool {
        this.dark_mode = !this.dark_mode;
        let mode = if this.dark_mode {
            ThemeMode::Dark
        } else {
            ThemeMode::Light
        };
        Theme::change(mode, None, cx);
        info!("theme -> {}", if this.dark_mode { "dark" } else { "light" });
        // 持久化到大配置 ui 节（经 actor 串行写盘）；失败仅记日志，不打断切换。
        let client: BackendClient = cx.read_global(|c: &BackendClient, _| c.clone());
        let dark = this.dark_mode;
        cx.spawn(async move |_| {
            if let Err(e) = client.set_dark_mode(dark).await {
                error!("persist dark_mode failed: {e}");
            }
        })
        .detach();
        this.dark_mode
    }

    fn flip_download_pics(this: &mut Self, _cx: &mut App) -> bool {
        this.download_pics = !this.download_pics;
        this.download_pics
    }

    fn flip_static_html(this: &mut Self, _cx: &mut App) -> bool {
        this.static_html = !this.static_html;
        this.static_html
    }

    fn flip_thumb_enabled(this: &mut Self, _cx: &mut App) -> bool {
        this.thumb_enabled = !this.thumb_enabled;
        this.thumb_enabled
    }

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
    fn reset_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
    fn save_config(
        &mut self,
        window_handle: gpui_kit::AnyWindowHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cfg = match self.collect_config(cx) {
            Ok(cfg) => cfg,
            Err(msg) => {
                warn!("save config rejected: {msg}");
                notify_error(window, cx, "设置有误", &msg);
                return;
            }
        };
        let thumb = match self.collect_thumb(cx) {
            Ok(thumb) => thumb,
            Err(msg) => {
                warn!("save thumb cache config rejected: {msg}");
                notify_error(window, cx, "缩略图缓存设置有误", &msg);
                return;
            }
        };
        let client: BackendClient = cx.read_global(|c: &BackendClient, _| c.clone());
        self.saving = true;
        cx.notify();
        let done = cx.entity();
        cx.spawn(async move |_, cx| {
            let result = match client.set_config(cfg.clone()).await {
                Ok(()) => client
                    .set_thumb_cache(thumb.clone())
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

    /// 表单是否与快照不一致（不一致才允许保存/重置）。
    ///
    /// 只比较会进 `collect_config` 的字段：`dark_mode` 是纯 UI 状态，
    /// `adv_dev_path` 当前不参与收集（与保存一致，见 `collect_config`），
    /// 两者都不计入。
    fn is_dirty(&self, cx: &App) -> bool {
        let Some(base) = self.snapshot.as_ref() else {
            return false;
        };
        if self.download_pics != base.download_pictures {
            return true;
        }
        if self.static_html != base.static_html {
            return true;
        }
        if self.quality_idx != quality_to_idx(base.picture_definition) {
            return true;
        }
        let text = |input: &Entity<InputState>| input.read(cx).value().trim().to_string();
        if text(&self.per_html_input) != base.posts_per_html.to_string()
            || text(&self.adv_backup_interval) != base.backup_task_interval.as_secs().to_string()
            || text(&self.adv_other_interval) != base.other_task_interval.as_secs().to_string()
            || text(&self.adv_fetch_count) != base.posts_count.to_string()
            || text(&self.adv_retry) != base.sdk_config.retry_times.to_string()
            || text(&self.adv_timeout) != base.sdk_config.timeout.as_secs().to_string()
            || text(&self.adv_data_dir) != base.data_dir.to_string_lossy()
            || text(&self.adv_db_name) != base.db_name
        {
            return true;
        }
        // 缩略图三项（快照缺失视为干净，保存成功后才有快照）。
        if let Some(thumb) = self.thumb_snapshot.as_ref() {
            if self.thumb_enabled != thumb.enabled {
                return true;
            }
            let snap_dir = thumb.dir.to_string_lossy().into_owned();
            if text(&self.thumb_dir_input) != snap_dir
                || text(&self.thumb_max_input) != thumb.max_mb.to_string()
            {
                return true;
            }
        }
        false
    }

    /// 从表单收集缩略图设置（空目录 = 用默认，失败返回中文原因）。
    fn collect_thumb(&self, cx: &App) -> Result<ThumbCacheSettings, String> {
        let text = |input: &Entity<InputState>| input.read(cx).value().trim().to_string();
        let max_raw = text(&self.thumb_max_input);
        let max_mb = max_raw
            .parse::<u64>()
            .map_err(|_| format!("缓存上限必须是数字（MB），当前值：{max_raw:?}"))?;
        if max_mb == 0 {
            return Err("缓存上限必须大于 0（MB）".to_string());
        }
        let dir_raw = text(&self.thumb_dir_input);
        if dir_raw.is_empty() {
            return Err("缓存目录不能为空".to_string());
        }
        Ok(ThumbCacheSettings {
            enabled: self.thumb_enabled,
            dir: PathBuf::from(dir_raw),
            max_mb,
        })
    }
}

/// 路径选择目标（数据目录 / 缩略图缓存目录）。
#[derive(Clone, Copy)]
enum PathField {
    DataDir,
    ThumbCache,
}

impl PathField {
    fn title(self) -> &'static str {
        match self {
            PathField::DataDir => "选择数据目录",
            PathField::ThumbCache => "选择缩略图缓存目录",
        }
    }
}

impl SettingsView {
    /// 路径行“选择…”按钮逻辑：原生目录对话框 → 回填输入框；取消只记 info。闭包里只调它。
    fn browse_path(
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

impl SettingsView {
    /// 从表单收集为 `Config`（以快照为底，只覆盖本页可编辑字段）。
    // `dev-mode` feature 下 `Config` 多一个字段，届时 `..base` 才必要。
    #[allow(clippy::needless_update)]
    fn collect_config(&self, cx: &App) -> Result<Config, String> {
        let base = self.snapshot.clone().ok_or("设置尚未加载完成")?;
        let text = |input: &Entity<InputState>| input.read(cx).value().trim().to_string();
        let parse_u32 = |raw: String, name: &str| {
            raw.parse::<u32>()
                .map_err(|_| format!("{name}必须是数字，当前值：{raw:?}"))
        };
        let posts_per_html = parse_u32(text(&self.per_html_input), "每个 HTML 微博数")?;
        let backup_secs = parse_u32(text(&self.adv_backup_interval), "备份任务间隔")?;
        let other_secs = parse_u32(text(&self.adv_other_interval), "其他任务间隔")?;
        let posts_count = parse_u32(text(&self.adv_fetch_count), "单次抓取数")?;
        let retry_raw = text(&self.adv_retry);
        let retry_times = retry_raw
            .parse::<u8>()
            .map_err(|_| format!("接口重试次数必须是数字，当前值：{retry_raw:?}"))?;
        let timeout_secs = parse_u32(text(&self.adv_timeout), "接口超时时间")?;
        let data_dir_raw = text(&self.adv_data_dir);
        if data_dir_raw.is_empty() {
            return Err("数据目录不能为空".to_string());
        }
        let db_name = text(&self.adv_db_name);
        if db_name.is_empty() {
            return Err("数据库文件名不能为空".to_string());
        }
        let mut sdk_config = base.sdk_config;
        sdk_config.retry_times = retry_times;
        sdk_config.timeout = Duration::from_secs(timeout_secs as u64);
        Ok(Config {
            download_pictures: self.download_pics,
            picture_definition: QUALITY_DEFS[self.quality_idx],
            backup_task_interval: Duration::from_secs(backup_secs as u64),
            other_task_interval: Duration::from_secs(other_secs as u64),
            posts_per_html,
            posts_count,
            static_html: self.static_html,
            data_dir: data_dir_raw.into(),
            db_name,
            sdk_config,
            ..base
        })
    }
}

impl SettingsView {
    /// 三个开关（宽屏两列、窄屏单列）。
    fn render_switches(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let view = cx.entity();
        let row = |id: &'static str,
                   label: &'static str,
                   checked: bool,
                   flip: fn(&mut Self, &mut App) -> bool| {
            Self::switch_row(id, label, checked, &view, flip)
        };
        let dark = || {
            row(
                "dark-mode",
                "暗色模式",
                self.dark_mode,
                Self::flip_dark_mode,
            )
        };
        let pics = || {
            row(
                "dl-pics",
                "下载图片",
                self.download_pics,
                Self::flip_download_pics,
            )
        };
        let html = || {
            row(
                "static-html",
                "生成纯静态 HTML（无点击放大等功能）",
                self.static_html,
                Self::flip_static_html,
            )
        };
        if is_wide(window) {
            v_flex()
                .gap_3()
                .child(
                    h_flex()
                        .gap_4()
                        .child(div().flex_1().child(dark()))
                        .child(div().flex_1().child(pics())),
                )
                .child(html())
                .into_any_element()
        } else {
            v_flex()
                .gap_3()
                .child(dark())
                .child(pics())
                .child(html())
                .into_any_element()
        }
    }

    /// 清晰度下拉 + 每 HTML 微博数（标签常驻，宽屏两列、窄屏单列）。
    fn render_numbers(&self, window: &mut Window, _cx: &mut Context<Self>) -> AnyElement {
        v_form()
            .columns(if is_wide(window) { 2 } else { 1 })
            .child(
                field()
                    .label("图片清晰度")
                    .child(Select::new(&self.quality_select).w_full()),
            )
            .child(
                field()
                    .label("每个 HTML 文件包含的微博数")
                    .child(Input::new(&self.per_html_input)),
            )
            .into_any_element()
    }

    /// 高级设置：标签常驻的表单（宽屏两列、窄屏单列）+ 路径选择行。
    fn render_advanced(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let view = cx.entity();
        let path_control =
            |input: &Entity<InputState>, field_kind: PathField, id: &'static str| {
                let v = view.clone();
                h_flex()
                    .gap_2()
                    .child(div().flex_1().min_w_0().child(Input::new(input)))
                    .child(Button::new(id).label("选择…").on_click(
                        move |_, window, cx: &mut App| {
                            Self::browse_path(&v, field_kind, window.window_handle(), cx);
                        },
                    ))
            };
        v_form()
            .columns(if is_wide(window) { 2 } else { 1 })
            .child(
                field()
                    .label("备份任务间隔（秒）")
                    .child(Input::new(&self.adv_backup_interval)),
            )
            .child(
                field()
                    .label("其他任务间隔（秒）")
                    .child(Input::new(&self.adv_other_interval)),
            )
            .child(
                field()
                    .label("单次抓取的微博数量")
                    .description("收藏和用户微博接口单次返回的数量")
                    .child(Input::new(&self.adv_fetch_count)),
            )
            .child(
                field()
                    .label("接口重试次数")
                    .child(Input::new(&self.adv_retry)),
            )
            .child(
                field()
                    .label("接口超时时间（秒）")
                    .child(Input::new(&self.adv_timeout)),
            )
            .child(
                field()
                    .label("开发者模式输出路径")
                    .description("当前版本该项不会被读取和保存")
                    .child(Input::new(&self.adv_dev_path)),
            )
            .child(
                field()
                    .label("数据目录")
                    .description("数据库、图片、视频、会话与下载失败清单统一保存在该目录；改动后需重启应用")
                    .child(path_control(
                        &self.adv_data_dir,
                        PathField::DataDir,
                        "browse-data-dir",
                    )),
            )
            .child(
                field()
                    .label("数据库文件名")
                    .description("仅文件名（不含路径），保存在数据目录下")
                    .child(Input::new(&self.adv_db_name)),
            )
            .into_any_element()
    }

    /// 缩略图缓存：开关 + 目录 + 配额，随核心设置同按钮保存。
    fn render_thumb_cache(&self, cx: &mut Context<Self>) -> AnyElement {
        let view = cx.entity();
        let thumb_view = view.clone();
        let dir_input = self.thumb_dir_input.clone();
        v_flex()
            .gap_3()
            .child(Self::switch_row(
                "thumb-cache-enabled",
                "启用缩略图磁盘缓存（冷启动免重新解码）",
                self.thumb_enabled,
                &view,
                Self::flip_thumb_enabled,
            ))
            .child(
                field().label("缓存目录").child(
                    h_flex()
                        .gap_2()
                        .child(div().flex_1().min_w_0().child(Input::new(&dir_input)))
                        .child(Button::new("browse-thumb-dir").label("选择…").on_click(
                            move |_, window, cx: &mut App| {
                                Self::browse_path(
                                    &thumb_view,
                                    PathField::ThumbCache,
                                    window.window_handle(),
                                    cx,
                                );
                            },
                        )),
                ),
            )
            .child(
                field()
                    .label("缓存上限（MB）")
                    .description("超限时按修改时间从旧到新自动修剪；实际清理去“数据维护”页")
                    .child(Input::new(&self.thumb_max_input)),
            )
            .into_any_element()
    }

    /// 底部重置 / 保存按钮行：表单不脏或保存中时禁用（对标 Tauri 版 `isChanged`）。
    fn render_actions(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let view = cx.entity();
        let reset_view = view.clone();
        let save_view = view.clone();
        let save_window = window.window_handle();
        let disabled = self.saving || !self.is_dirty(cx);
        h_flex()
            .gap_2()
            .justify_end()
            .child(
                Button::new("reset-config")
                    .ghost()
                    .label("重置")
                    .disabled(disabled)
                    .on_click(move |_, window, cx: &mut App| {
                        reset_view.update(cx, |v, cx| v.reset_form(window, cx));
                    }),
            )
            .child(
                Button::new("save-config")
                    .primary()
                    .label(if self.saving {
                        "保存中…"
                    } else {
                        "保存"
                    })
                    .disabled(disabled)
                    .on_click(move |_, window, cx: &mut App| {
                        save_view.update(cx, |v, cx| v.save_config(save_window, window, cx));
                    }),
            )
            .into_any_element()
    }

    /// 快照未就绪时的加载中 / 加载失败占位。
    fn render_loading(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let mut col = v_flex()
            .gap_3()
            .items_center()
            .justify_center()
            .size_full()
            .child(div().child(if self.load_error.is_some() {
                "设置加载失败"
            } else {
                "正在加载设置…"
            }));
        if let Some(err) = self.load_error.clone() {
            col = col.child(div().text_sm().child(err));
            let view = cx.entity();
            let window_handle = window.window_handle();
            col = col.child(
                Button::new("retry-load-config")
                    .primary()
                    .label("重试")
                    .on_click(move |_, _, cx: &mut App| {
                        spawn_load(view.downgrade(), window_handle, cx);
                    }),
            );
        }
        col.into_any_element()
    }
}

impl Render for SettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // 快照未就绪：加载中 / 加载失败占位。
        if self.snapshot.is_none() {
            return self.render_loading(window, cx);
        }

        let switches = self.render_switches(window, cx);

        let numbers = self.render_numbers(window, cx);

        let advanced_grid = self.render_advanced(window, cx);

        let thumb_cache = self.render_thumb_cache(cx);

        let actions = self.render_actions(window, cx);

        h_flex()
            .justify_center()
            .child(
                GroupBox::new()
                    .outline()
                    .w_full()
                    .max_w(px(760.))
                    .child(
                        v_flex()
                            .gap_4()
                            .child(
                                GroupBox::new()
                                    .title("基本设置")
                                    .child(v_flex().gap_3().child(switches).child(numbers)),
                            )
                            .child(
                                GroupBox::new().title("高级设置").child(
                                    v_flex()
                                        .gap_3()
                                        .child(div().text_sm().child(
                                            "修改前确定你知道你在做什么，不当的设置可能会导致程序异常。",
                                        ))
                                        .child(advanced_grid),
                                ),
                            )
                            .child(
                                GroupBox::new()
                                    .title("缩略图缓存")
                                    .child(thumb_cache),
                            )
                            .child(actions),
                    ),
                )
            .into_any_element()
    }
}
