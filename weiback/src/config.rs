//! Application configuration data structures.
//!
//! This module only defines the [`Config`] struct (plus its `Default` impl
//! and serialization helpers). It performs no file I/O and holds no global
//! state: loading, saving, and path resolution are owned by each frontend
//! (e.g. `gpui-app/src/config.rs`), which embeds this struct in a larger
//! app-level config file. [`Config`] is handed to the backend by value at
//! construction time (see [`crate::builder::CoreBuilder`]); runtime updates
//! go through [`crate::core::Core::apply_config`].
use std::{path::PathBuf, time::Duration};

use serde::{Deserialize, Serialize};
use weibosdk_rs::config::Config as SdkConfig;

use crate::models::PictureDefinition;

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

/// Represents the backend configuration settings.
///
/// This includes paths for data storage, download preferences, task intervals,
/// and SDK-specific configurations.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Path to the SQLite database file.
    pub db_path: PathBuf,
    /// Path to the session file for Weibo API authentication.
    pub session_path: PathBuf,
    /// Whether to download pictures associated with posts.
    pub download_pictures: bool,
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
    /// Base path for storing downloaded pictures.
    pub picture_path: PathBuf,
    /// Base path for storing downloaded videos.
    pub video_path: PathBuf,
    /// Configuration settings for the Weibo SDK.
    pub sdk_config: SdkConfig,
    /// Output directory for dev mode, if enabled.
    #[cfg(feature = "dev-mode")]
    pub dev_mode_out_dir: Option<PathBuf>,
}

impl Default for Config {
    /// Provides default configuration values.
    ///
    /// These defaults are typically based on platform-specific user directories
    /// (e.g., `dirs::config_dir`, `dirs::data_dir`).
    fn default() -> Self {
        let config_dir = dirs::config_dir().unwrap_or_default().join("weiback");
        let data_dir = dirs::data_dir().unwrap_or_default().join("weiback");
        Self {
            db_path: data_dir.join("weiback.db"),
            session_path: config_dir.join("session.json"),
            download_pictures: true,
            picture_definition: Default::default(),
            backup_task_interval: Duration::from_secs(3),
            other_task_interval: Duration::from_secs(1),
            posts_per_html: 200,
            posts_count: 20,
            static_html: false,
            picture_path: data_dir.join("pictures"),
            video_path: data_dir.join("videos"),
            sdk_config: Default::default(),
            #[cfg(feature = "dev-mode")]
            dev_mode_out_dir: dirs::download_dir().map(|dir| dir.join("weiback_records")),
        }
    }
}
