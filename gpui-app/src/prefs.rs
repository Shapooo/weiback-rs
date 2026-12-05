//! UI 偏好（叶子模块：不依赖 crate 内任何其它模块）。
//!
//! 两个职责，都是"前端自己的配置"，但与后端 `weiback::config::Config` 无关：
//!
//! 1. [`UiConfig`]：落盘形状，作为大配置的 `[ui]` 节由 `config::AppConfig` 持有；
//! 2. 缩略图磁盘缓存的**运行时快照**：`thumb_disk` 的读写跑在 tokio 线程上，
//!    拿不到 GPUI `App` 上下文，所以只能放在进程级静态里。
//!
//! 把这两件事放一起，是为了让"配置层 / 缓存层 / 桥接层"都只依赖这个叶子，
//! 而不是互相 import（此前 `config` → `components::thumb_disk` → `backend` 成环）。
//! 快照的唯一写入口是 [`apply_settings`]，读出口是 [`thumb`]——不再另存一份
//! GPUI `Global`，避免"设置页读一份、实际 IO 读另一份"。

use std::path::PathBuf;
use std::sync::{OnceLock, RwLock};

use serde::{Deserialize, Serialize};
use tracing::warn;

/// 默认缩略图缓存配额（MB）。
const DEFAULT_THUMB_MAX_MB: u64 = 512;

/// 前端自己的配置项：新增 UI 偏好时往这里加字段（均需 `#[serde(default)]` 兼容老文件；
/// 非零值默认的字段要再配 `default = "..."`，否则老文件缺键会落到类型零值）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct UiConfig {
    /// 暗色模式（此前为纯内存状态，现持久化）。
    pub dark_mode: bool,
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
    DEFAULT_THUMB_MAX_MB
}

/// 默认目录：`cache_dir/weiback/.thumbs`（可被系统清理，纯派生缓存语义正确）。
pub fn default_thumb_dir() -> PathBuf {
    dirs::cache_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("weiback/.thumbs")
}

impl Default for UiConfig {
    fn default() -> Self {
        Self {
            dark_mode: false,
            thumb_cache_enabled: default_thumb_enabled(),
            thumb_cache_dir: default_thumb_dir(),
            thumb_cache_max_mb: default_thumb_max_mb(),
        }
    }
}

/// 缩略图磁盘缓存的运行时视图（`UiConfig` 三项的子集）。
#[derive(Debug, Clone)]
pub struct ThumbCacheSettings {
    pub enabled: bool,
    pub dir: PathBuf,
    pub max_mb: u64,
}

impl Default for ThumbCacheSettings {
    fn default() -> Self {
        Self {
            enabled: default_thumb_enabled(),
            dir: default_thumb_dir(),
            max_mb: default_thumb_max_mb(),
        }
    }
}

impl From<&UiConfig> for ThumbCacheSettings {
    fn from(ui: &UiConfig) -> Self {
        Self {
            enabled: ui.thumb_cache_enabled,
            dir: ui.thumb_cache_dir.clone(),
            max_mb: ui.thumb_cache_max_mb,
        }
    }
}

fn current() -> &'static RwLock<ThumbCacheSettings> {
    static CURRENT: OnceLock<RwLock<ThumbCacheSettings>> = OnceLock::new();
    CURRENT.get_or_init(|| RwLock::new(ThumbCacheSettings::default()))
}

/// 应用新设置（启动时由 `init_backend` 调一次，之后每次改设置调一次）。
pub fn apply_settings(settings: ThumbCacheSettings) {
    match current().write() {
        Ok(mut guard) => *guard = settings,
        Err(_) => warn!("thumb cache settings lock poisoned, update skipped"),
    }
}

/// 从完整 UI 配置刷新运行时快照（`[ui]` 节变化后调用）。
pub fn apply_ui(ui: &UiConfig) {
    apply_settings(ThumbCacheSettings::from(ui));
}

/// 当前生效的缩略图缓存设置（`thumb_disk` 与设置页共用同一个来源）。
pub fn thumb() -> ThumbCacheSettings {
    current()
        .read()
        .map(|guard| guard.clone())
        .unwrap_or_default()
}
