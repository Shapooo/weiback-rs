//! 设置页：读写大配置 `AppConfig`（`core` = 后端 `Config`，`ui` = `prefs::UiConfig`）。
//!
//! - 打开页面即经 `BackendClient::call(GetConfig)` 加载并填充表单；
//! - 保存：表单合成 `Config` + `ThumbCacheSettings`，一次 `call(SaveConfig { .. })`
//!   落盘（先落盘、再生效），成功刷新快照；
//! - 重置：将表单恢复为上次加载/保存的快照；
//! - 保存/重置按钮在表单与快照一致（不脏）或保存中时禁用；
//! - `data_dir` / `db_name` 两行带“选择…”按钮，经 GPUI 原生目录对话框填充
//!   （与浏览页导出共用模式）；其余路径全部由 `data_dir` 派生，不再单独配置；
//! - 每个输入/下拉都有常驻中文标签（`v_form` + `field`，宽屏两列、窄屏单列），
//!   `placeholder` 只写默认值提示，不再充当标签；
//! - 暗色模式开关即时调 `Theme::change` 切换，并经 `call(SetDarkMode)` 持久化到大配置 `ui` 节；
//! - 后端错误与数字解析错误经 `Notification` 上屏。

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::IndexPath;
use gpui_kit::component::input::InputState;
use gpui_kit::component::select::{SelectEvent, SelectState};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::theme::{Theme, ThemeMode};
use gpui_kit::{AppContext as _, *};
use tracing::{debug, error, info};
use weiback::config::Config;

use crate::backend::{BackendClient, SetDarkMode};
use crate::prefs::{self, ThumbCacheSettings};

mod form;
mod ops;
mod render;
use form::{QUALITIES, RawForm};
use ops::spawn_load;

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
    download_pics: bool,
    static_html: bool,
    /// 缩略图磁盘缓存（`ui` 节；与核心配置在 `SaveConfig` 里一次写盘，不再单独发命令）。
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
        // 缩略图设置的初值：启动时 `init_backend` 已把磁盘值灌进 `prefs`，
        // 与 `thumb_disk` 实际读写的是同一份快照（不再有第二份 Global）。
        let thumb_init: ThumbCacheSettings = prefs::thumb();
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
            if let Err(e) = client.call(SetDarkMode { dark }).await {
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

    /// 表单是否与快照不一致（不一致才允许保存/重置）。判定在 `form::RawForm`。
    fn is_dirty(&self, cx: &App) -> bool {
        let Some(base) = self.snapshot.as_ref() else {
            return false;
        };
        self.raw_form(cx)
            .is_dirty(base, self.thumb_snapshot.as_ref())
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
            download_pics: self.download_pics,
            static_html: self.static_html,
            thumb_enabled: self.thumb_enabled,
            thumb_dir: text(&self.thumb_dir_input),
            thumb_max: text(&self.thumb_max_input),
        }
    }

    /// 收集并校验表单：一次产出核心配置与缩略图设置（失败返回中文原因）。
    fn collect(&self, cx: &App) -> Result<(Config, ThumbCacheSettings), String> {
        let base = self.snapshot.as_ref().ok_or("设置尚未加载完成")?;
        self.raw_form(cx).validate(base)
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
