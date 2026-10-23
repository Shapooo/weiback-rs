//! 应用大配置：唯一落盘位置。
//!
//! 文件结构为 `AppConfig { version, core, ui }`，其中 `core` 就是后端
//! `weiback::config::Config`（纯数据结构，文件 IO 全在这里），`ui` 是前端
//! 自己的配置项。后端 `Core` 在启动时由 [`load_or_create`] 的结果注入，
//! 运行时变更经 `BackendCommand::{SetConfig,SetDarkMode}` 由 actor 串行写盘，
//! UI 线程不直接写文件，避免读写竞态。
use std::{
    fs,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use tracing::{debug, warn};
use weiback::config::Config as CoreConfig;

/// 当前大配置文件版本号（预留迁移用）。
pub const APP_CONFIG_VERSION: u32 = 1;

fn default_version() -> u32 {
    APP_CONFIG_VERSION
}

use crate::components::thumb_disk::{ThumbCacheSettings, default_thumb_dir};

/// 前端自己的配置项：新增 UI 偏好时往这里加字段（均需 `#[serde(default)]` 兼容老文件；
/// 非零值默认的字段要再配 `default = "..."`，否则老文件缺键会落到类型零值）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct UiConfig {
    /// 暗色模式（此前为纯内存状态，现持久化）。
    pub dark_mode: bool,
    /// 侧边栏折叠状态。
    pub sidebar_collapsed: bool,
    /// 缩略图磁盘缓存开关（默认开；关了只停读停写，旧文件留着可手动清理）。
    #[serde(default = "default_thumb_enabled")]
    pub thumb_cache_enabled: bool,
    /// 缩略图缓存目录（恒为具体路径；老配置缺键时由 serde 默认补齐）。
    #[serde(default = "default_thumb_dir")]
    pub thumb_cache_dir: PathBuf,
    /// 缩略图缓存配额（MB，默认 512；超限按 mtime 从旧到新修剪）。
    #[serde(default = "default_thumb_max_mb")]
    pub thumb_cache_max_mb: u64,
}

fn default_thumb_enabled() -> bool {
    true
}

fn default_thumb_max_mb() -> u64 {
    512
}

impl Default for UiConfig {
    fn default() -> Self {
        Self {
            dark_mode: false,
            sidebar_collapsed: false,
            thumb_cache_enabled: default_thumb_enabled(),
            thumb_cache_dir: default_thumb_dir(),
            thumb_cache_max_mb: default_thumb_max_mb(),
        }
    }
}

/// 应用大配置：后端配置 + 前端配置。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    /// 配置文件版本。
    #[serde(default = "default_version")]
    pub version: u32,
    /// 后端配置。
    pub core: CoreConfig,
    /// 前端配置。
    pub ui: UiConfig,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            version: APP_CONFIG_VERSION,
            core: CoreConfig::default(),
            ui: UiConfig::default(),
        }
    }
}

fn candidate_paths() -> Vec<PathBuf> {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|p| p.to_path_buf()))
        .unwrap_or_default();
    vec![
        dirs::config_local_dir()
            .unwrap_or_default()
            .join("weiback/config.toml"),
        dirs::config_dir()
            .unwrap_or_default()
            .join("weiback/config.toml"),
        exe_dir.join("weiback/config.toml"),
    ]
}

/// 按既有优先级查找已存在的配置文件。
pub fn find_config_file() -> Option<PathBuf> {
    candidate_paths().into_iter().find(|p| p.exists())
}

fn default_path() -> PathBuf {
    dirs::config_local_dir()
        .unwrap_or_default()
        .join("weiback/config.toml")
}

fn save_to(app: &AppConfig, path: &Path) -> anyhow::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, toml::to_string_pretty(app)?)?;
    debug!("AppConfig saved at: {path:?}");
    Ok(())
}

/// 保存大配置：有现存文件则原地更新，否则写默认路径。
pub fn save(app: &AppConfig) -> anyhow::Result<()> {
    let path = find_config_file().unwrap_or_else(default_path);
    save_to(app, &path)
}

/// 加载大配置（不建文件）：
/// - 无文件 -> 默认；
/// - 新格式（含 `[core]` 或 `version`）-> 直接解析；
/// - 老扁平格式（后端独占时期）-> 包装为 `AppConfig` 并原地迁移落盘。
///
/// 两种老格式都会顺带把「分立的 db / 图片 / 视频 / 会话路径」收敛成
/// `core.data_dir` + `core.db_name`（见 [`migrate_split_paths`]）。
pub fn load() -> anyhow::Result<AppConfig> {
    let Some(path) = find_config_file() else {
        return Ok(AppConfig::default());
    };
    let content = fs::read_to_string(&path)?;
    let value: toml::Value = toml::from_str(&content)?;
    if value.get("core").is_some() || value.get("version").is_some() {
        let mut app: AppConfig = toml::from_str(&content)?;
        if migrate_split_paths(&value, &mut app.core) {
            save_to(&app, &path)?;
            debug!(
                "Migrated split path fields to data_dir: {:?}",
                app.core.data_dir
            );
        }
        Ok(app)
    } else {
        let mut core: CoreConfig = toml::from_str(&content)?;
        migrate_split_paths(&value, &mut core);
        let app = AppConfig {
            core,
            ..Default::default()
        };
        save_to(&app, &path)?;
        debug!("Migrated legacy flat config at: {path:?}");
        Ok(app)
    }
}

/// 把旧配置里分散的路径字段收敛进 `data_dir` / `db_name`。
///
/// `picture_path` 的父目录作为数据根（图片按相对路径入库，换根就读不到），
/// 旧会话文件存在且新位置空缺时复制过去，登录态不丢。
/// 返回是否发生了迁移（调用方据此决定是否落盘）。
fn migrate_split_paths(value: &toml::Value, core: &mut CoreConfig) -> bool {
    let has_data_dir = value.get("core").and_then(|c| c.get("data_dir")).is_some()
        || value.get("data_dir").is_some();
    if has_data_dir {
        return false;
    }
    let legacy = weiback::config::legacy_paths_from_toml(value);
    if legacy.db_path.is_none() && legacy.picture_path.is_none() {
        return false;
    }
    let old_session = core.absorb_legacy_paths(&legacy);
    if let Some(old) = old_session {
        let new = core.session_path();
        if old != new && old.is_file() && !new.exists() {
            if let Some(parent) = new.parent()
                && let Err(e) = fs::create_dir_all(parent)
            {
                warn!("create data dir {parent:?} for session failed: {e}");
            }
            match fs::copy(&old, &new) {
                Ok(_) => debug!("session file migrated to {new:?}"),
                Err(e) => warn!("migrate session file {old:?} -> {new:?} failed: {e}"),
            }
        }
    }
    true
}

/// 加载大配置：无文件则创建默认并落盘。
pub fn load_or_create() -> anyhow::Result<AppConfig> {
    if find_config_file().is_none() {
        let app = AppConfig::default();
        save(&app)?;
        return Ok(app);
    }
    load()
}

/// 仅替换文件中的 `core` 节（`ui` 节原样保留），供 actor 线程调用。
pub fn update_core_on_disk(core: &CoreConfig) -> anyhow::Result<()> {
    let mut app = load()?;
    app.core = core.clone();
    save(&app)
}

/// 仅替换 `ui.dark_mode`，供 actor 线程调用。
pub fn update_dark_mode_on_disk(dark: bool) -> anyhow::Result<()> {
    let mut app = load()?;
    app.ui.dark_mode = dark;
    save(&app)
}

/// 仅替换 `ui` 节的缩略图缓存三项，供 actor 线程调用（`SetThumbCache`）。
pub fn update_thumb_cache_on_disk(settings: &ThumbCacheSettings) -> anyhow::Result<()> {
    let mut app = load()?;
    app.ui.thumb_cache_enabled = settings.enabled;
    app.ui.thumb_cache_dir = settings.dir.clone();
    app.ui.thumb_cache_max_mb = settings.max_mb;
    save(&app)
}
