//! Application configuration data structures.
//!
//! This module defines the configuration types shared by the frontend and the
//! backend, split by lifecycle:
//!
//! - [`CoreConfig`]: startup-only instance identity (data directory, database
//!   name, SDK settings, dev-mode output). Consumed once by
//!   [`crate::builder::CoreBuilder`]; changes only take effect after restart.
//! - [`TaskSettings`]: per-task strategy. Passed by value when a task/operation
//!   is created and frozen into that task's [`crate::core::TaskContext`].
//! - [`CorePaths`]: immutable paths derived from [`CoreConfig`], shared by
//!   reference counting inside `Core` / `TaskContext`.
//!
//! This module performs no file I/O and holds no global state: loading, saving,
//! and migration are owned by each frontend (e.g. `gpui-app/src/config.rs`).
//!
//! ## 目录布局
//!
//! 配置里只保留一个 [`CoreConfig::data_dir`]（外加可选的 [`CoreConfig::db_name`]），
//! 所有运行时数据都由它派生，避免多个路径互不一致：
//!
//! ```text
//! <data_dir>/
//!   ├── weiback.db        (CoreConfig::db_path，文件名由 db_name 指定)
//!   ├── session.json      (CoreConfig::session_path)
//!   ├── pictures/         (CoreConfig::picture_path)
//!   ├── videos/           (CoreConfig::video_path)
//!   └── failed_media.json (CoreConfig::failed_media_path)
//! ```
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use weibosdk_rs::config::Config as SdkConfig;

use crate::models::PictureDefinition;
use crate::storage::StoragePaths;

/// 默认数据库文件名。
pub const DB_FILE_NAME: &str = "weiback.db";
/// 会话文件名（固定在数据目录下）。
pub const SESSION_FILE_NAME: &str = "session.json";
/// 图片子目录名。
pub const PICTURE_DIR_NAME: &str = "pictures";
/// 视频子目录名。
pub const VIDEO_DIR_NAME: &str = "videos";
/// 下载失败清单文件名。
pub const FAILED_MEDIA_FILE_NAME: &str = "failed_media.json";

/// Helper module for serializing/deserializing `std::time::Duration` as seconds.
mod duration_as_secs {
    use std::time::Duration;

    use serde::{Deserialize, Deserializer, Serializer};

    /// Custom serialization for `Duration` to seconds (u64).
    pub fn serialize<S>(duration: &Duration, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_u64(duration.as_secs())
    }

    /// Custom deserialization for `Duration` from seconds (u64).
    pub fn deserialize<'de, D>(deserializer: D) -> Result<Duration, D::Error>
    where
        D: Deserializer<'de>,
    {
        let secs = u64::deserialize(deserializer)?;
        Ok(Duration::from_secs(secs))
    }
}

/// Startup-only backend identity.
///
/// Consumed once by `CoreBuilder`; paths are derived from `data_dir` +
/// `db_name`. No runtime mutation is possible: changing these values only
/// affects the next launch.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct CoreConfig {
    /// 数据根目录：数据库、媒体、会话与失败清单都放在这里。
    ///
    /// 其余路径均由它派生（见各 `*_path` 方法），配置里不再单独出现。
    pub data_dir: PathBuf,
    /// 数据库文件名（仅文件名，不含路径），默认 [`DB_FILE_NAME`]。
    pub db_name: String,
    /// Configuration settings for the Weibo SDK.
    pub sdk_config: SdkConfig,
    /// Output directory for dev mode, if enabled.
    #[cfg(feature = "dev-mode")]
    pub dev_mode_out_dir: Option<PathBuf>,
}

impl CoreConfig {
    /// 数据库文件的绝对路径。
    pub fn db_path(&self) -> PathBuf {
        self.data_dir.join(sanitize_db_name(&self.db_name))
    }

    /// 会话文件路径（固定放在数据目录下）。
    pub fn session_path(&self) -> PathBuf {
        self.data_dir.join(SESSION_FILE_NAME)
    }

    /// 图片根目录。
    pub fn picture_path(&self) -> PathBuf {
        self.data_dir.join(PICTURE_DIR_NAME)
    }

    /// 视频根目录。
    pub fn video_path(&self) -> PathBuf {
        self.data_dir.join(VIDEO_DIR_NAME)
    }

    /// 下载失败清单文件路径。
    pub fn failed_media_path(&self) -> PathBuf {
        self.data_dir.join(FAILED_MEDIA_FILE_NAME)
    }

    /// 建立数据目录（不含 `pictures` / `videos`，它们在首次写盘时按需创建）。
    ///
    /// 会话文件与失败清单都直接写在 `data_dir` 下，所以启动时必须先确保它存在。
    pub fn ensure_data_dir(&self) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.data_dir)
    }
}

impl Default for CoreConfig {
    /// Provides default configuration values.
    ///
    /// These defaults are typically based on platform-specific user directories
    /// (e.g., `dirs::data_dir`).
    fn default() -> Self {
        Self {
            data_dir: dirs::data_dir().unwrap_or_default().join("weiback"),
            db_name: DB_FILE_NAME.to_string(),
            sdk_config: Default::default(),
            #[cfg(feature = "dev-mode")]
            dev_mode_out_dir: dirs::download_dir().map(|dir| dir.join("weiback_records")),
        }
    }
}

/// Per-task strategy: frozen into a task context at creation time.
///
/// All fields are small `Copy` values, so passing them by value costs no heap
/// allocation. Saving new settings while a task is running does not change that
/// task's behavior.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TaskSettings {
    /// The preferred definition/size for downloaded pictures.
    pub picture_definition: PictureDefinition,
    /// Interval for background backup tasks.
    #[serde(with = "duration_as_secs")]
    pub backup_task_interval: Duration,
    /// Interval for other background tasks.
    #[serde(with = "duration_as_secs")]
    pub other_task_interval: Duration,
    /// Number of posts to include in each generated HTML file.
    pub posts_per_html: u32,
    /// Number of posts to fetch per API request (for both favorites and profile).
    pub posts_count: u32,
    /// Whether to generate static HTML pages without JavaScript interactions.
    pub static_html: bool,
}

impl Default for TaskSettings {
    fn default() -> Self {
        Self {
            picture_definition: Default::default(),
            backup_task_interval: Duration::from_secs(3),
            other_task_interval: Duration::from_secs(1),
            posts_per_html: 200,
            posts_count: 20,
            static_html: false,
        }
    }
}

/// Immutable paths derived once from [`CoreConfig`] at startup.
///
/// Shared via `Arc` inside `Core` and every `TaskContext`, so path resolution
/// never needs a mutable config lock and all components observe the same roots.
#[derive(Debug, Clone, Default)]
pub struct CorePaths {
    /// Data root directory.
    pub data_dir: PathBuf,
    /// Media storage roots derived from `data_dir`.
    pub storage: StoragePaths,
    /// Session file path.
    pub session: PathBuf,
    /// Failed-media list file path.
    pub failed_media: PathBuf,
}

impl From<&CoreConfig> for CorePaths {
    fn from(config: &CoreConfig) -> Self {
        Self {
            data_dir: config.data_dir.clone(),
            storage: StoragePaths {
                pictures: config.picture_path(),
                videos: config.video_path(),
            },
            session: config.session_path(),
            failed_media: config.failed_media_path(),
        }
    }
}

/// 把用户填写的 `db_name` 收敛成一个纯文件名：去掉目录部分与空白，
/// 空串或非法值回退到 [`DB_FILE_NAME`]，避免配置写错把数据库写到别处。
fn sanitize_db_name(raw: &str) -> &str {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return DB_FILE_NAME;
    }
    match Path::new(trimmed).file_name().and_then(|n| n.to_str()) {
        Some(name) if !name.is_empty() => name,
        _ => DB_FILE_NAME,
    }
}

/// 旧版配置里的分散路径字段，仅用于一次性迁移到 [`CoreConfig::data_dir`]。
///
/// 0.3 早期把 db / 图片 / 视频 / 会话分散成四个路径字段，现已收敛为一个目录；
/// 前端在读到缺少 `data_dir` 的配置文件时用本结构推导新值。
#[derive(Debug, Default, Clone)]
pub struct LegacyPaths {
    pub db_path: Option<PathBuf>,
    pub picture_path: Option<PathBuf>,
    pub session_path: Option<PathBuf>,
}

/// 从 TOML 值里读出旧版路径字段（兼容 `[core]` 内嵌与更早的扁平格式）。
pub fn legacy_paths_from_toml(value: &toml::Value) -> LegacyPaths {
    let table = value.get("core").unwrap_or(value);
    let field = |key: &str| {
        table
            .get(key)
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
    };
    LegacyPaths {
        db_path: field("db_path"),
        picture_path: field("picture_path"),
        session_path: field("session_path"),
    }
}

impl CoreConfig {
    /// 用旧配置里的分散路径推导 `data_dir` / `db_name`。
    ///
    /// 以 `picture_path` 的父目录为准：图片在库里存的是相对路径，
    /// 根目录换了就等于全部读不到；只有它缺失时才退回 `db_path` 的父目录。
    ///
    /// 返回旧会话文件路径，调用方可据此把会话搬到新位置（登录态不丢）。
    pub fn absorb_legacy_paths(&mut self, legacy: &LegacyPaths) -> Option<PathBuf> {
        let from_pic = legacy
            .picture_path
            .as_ref()
            .and_then(|p| p.parent())
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf);
        let from_db = legacy
            .db_path
            .as_ref()
            .and_then(|p| p.parent())
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf);
        if let Some(dir) = from_pic.or(from_db) {
            self.data_dir = dir;
        }
        if let Some(name) = legacy
            .db_path
            .as_ref()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            && !name.is_empty()
        {
            self.db_name = name.to_string();
        }
        legacy.session_path.clone()
    }
}
