//! UI 偏好（叶子模块：不依赖 crate 内任何其它模块）。
//!
//! 只负责落盘形状 [`UiConfig`]，作为大配置的 `[ui]` 节由 `config::AppConfig` 持有。
//! 不回写任何运行时快照：`AppConfig` 是进程内唯一副本，缩略图设置每次从
//! `config::store` 派生（目录固定由 [`default_thumb_dir`] 派生）。
//!
//! 放在叶子模块是为了让"配置层 / 缓存层"都只依赖这个叶子，而不是互相 import。

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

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
///
/// 目录不再可配置（旧 `thumb_cache_dir` 已删除），所有缩略图 IO 都从这里派生。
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
            thumb_cache_max_mb: default_thumb_max_mb(),
        }
    }
}
