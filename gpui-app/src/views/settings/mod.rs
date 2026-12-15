//! 设置页：读写大配置 `AppConfig`（`core` = 启动身份，`task` = 任务策略，`ui` = 前端偏好）。
//!
//! - 打开页面同步读取 `config::store` 的唯一副本并填充表单（不走后端 actor）；
//! - 保存：表单校验出 `SettingsPatch`，直接 `config::update` 原子落盘并换入内存，
//!   落盘成功即"保存成功"，没有"盘已写、Core 未生效"的中间态；
//! - 重置：将表单恢复为上次加载/保存的快照；
//! - 保存/重置按钮在表单与快照一致（不脏）时禁用；
//! - `data_dir` / `db_name` 两行带“选择…”按钮，经 GPUI 原生目录对话框填充
//!   （与浏览页导出共用模式）；其余路径全部由 `data_dir` 派生；
//! - 每个输入/下拉都有常驻中文标签（`v_form` + `field`，宽屏两列、窄屏单列），
//!   `placeholder` 只写默认值提示，不再充当标签；
//! - 暗色模式开关即时调 `Theme::change` 切换，并经 `config::update` 持久化 `ui.dark_mode`；
//! - 校验/落盘错误经 `Notification` 上屏。

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::IndexPath;
use gpui_kit::component::input::InputState;
use gpui_kit::component::select::{SelectEvent, SelectState};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::theme::{Theme, ThemeMode};
use gpui_kit::{AppContext as _, *};
use tracing::{debug, error, info};

use crate::config::AppConfig;

mod form;
mod ops;
mod render;
use form::{QUALITIES, RawForm, SettingsPatch};

pub struct SettingsView {
    per_html_input: Entity<InputState>,
    adv_backup_interval: Entity<InputState>,
    adv_other_interval: Entity<InputState>,
    adv_fetch_count: Entity<InputState>,
    adv_retry: Entity<InputState>,
    adv_timeout: Entity<InputState>,
    adv_data_dir: Entity<InputState>,
    adv_db_name: Entity<InputState>,
    quality_select: Entity<SelectState<Vec<&'static str>>>,
    quality_idx: usize,
    dark_mode: bool,
    static_html: bool,
    /// 缩略图磁盘缓存（`ui` 节）。
    thumb_enabled: bool,
    thumb_max_input: Entity<InputState>,
    /// 上次加载/保存的完整配置基线（唯一一份，不再另存缩略图快照）。
    snapshot: AppConfig,
    _subs: Vec<Subscription>,
}

impl SettingsView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let text = |window: &mut Window, cx: &mut Context<Self>, ph: &str| {
            cx.new(|cx| InputState::new(window, cx).placeholder(ph))
        };
        let mut this = Self {
            per_html_input: text(window, cx, "默认 200"),
            adv_backup_interval: text(window, cx, "默认 3"),
            adv_other_interval: text(window, cx, "默认 1"),
            adv_fetch_count: text(window, cx, "默认 20"),
            adv_retry: text(window, cx, "默认 2"),
            adv_timeout: text(window, cx, "默认 10"),
            adv_data_dir: text(window, cx, "点击右侧“选择…”或手动输入"),
            adv_db_name: text(window, cx, "默认 weiback.db"),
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
            static_html: false,
            thumb_enabled: true,
            thumb_max_input: text(window, cx, "默认 512"),
            snapshot: AppConfig::default(),
            _subs: Vec::new(),
        };
        // 同步读唯一副本：设置页不再经后端命令加载。
        let app_cfg = crate::config::snapshot();
        this.apply_config(app_cfg, window, cx);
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
        let dark = this.dark_mode;
        match crate::config::update(|app| app.ui.dark_mode = dark) {
            Ok(updated) => this.snapshot = updated,
            Err(e) => error!("persist dark_mode failed: {e}"),
        }
        this.dark_mode
    }

    fn flip_static_html(this: &mut Self, _cx: &mut App) -> bool {
        this.static_html = !this.static_html;
        this.static_html
    }

    fn flip_thumb_enabled(this: &mut Self, _cx: &mut App) -> bool {
        this.thumb_enabled = !this.thumb_enabled;
        this.thumb_enabled
    }

    /// 表单是否与快照不一致（不一致才允许保存/重置）。判定在 `form::RawForm`。
    fn is_dirty(&self, cx: &App) -> bool {
        self.raw_form(cx).is_dirty(&self.snapshot)
    }

    fn raw_form(&self, cx: &App) -> RawForm {
        let text = |input: &Entity<InputState>| input.read(cx).value().trim().to_string();
        RawForm {
            per_html: text(&self.per_html_input),
            backup_secs: text(&self.adv_backup_interval),
            other_secs: text(&self.adv_other_interval),
            fetch_count: text(&self.adv_fetch_count),
            retry: text(&self.adv_retry),
            timeout_secs: text(&self.adv_timeout),
            data_dir: text(&self.adv_data_dir),
            db_name: text(&self.adv_db_name),
            quality_idx: self.quality_idx,
            static_html: self.static_html,
            thumb_enabled: self.thumb_enabled,
            thumb_max: text(&self.thumb_max_input),
        }
    }

    /// 收集并校验表单：产出设置补丁（失败返回中文原因）。
    fn collect(&self, cx: &App) -> Result<SettingsPatch, String> {
        self.raw_form(cx).validate()
    }
}
