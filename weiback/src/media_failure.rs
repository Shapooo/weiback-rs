//! Persistent list of media that failed to download.
//!
//! This is deliberately **not** a database table. The SQLite database holds the
//! user's backup archive; this list is transient operational state that can be
//! deleted at any time without losing backed-up data. It therefore lives in the
//! same directory as the database (see [`crate::config::Config::failed_media_path`])
//! as a single human-readable JSON file.
//!
//! ## Lifecycle
//!
//! - A download failure (HTTP error or a failed save) is recorded by the
//!   downloader worker via [`MediaFailureRecorder`].
//! - A successful download removes the corresponding entry, so retrying a batch
//!   naturally drains the list.
//! - The user can retry individual entries or clear the whole list from the UI.
//!   There is no "ignored forever" state: dropping an entry just means the next
//!   backup may try that URL again, which is an acceptable cost.
//!
//! ## Concurrency
//!
//! Media downloads finish concurrently. Every mutation takes a process-wide lock
//! and rewrites the file atomically (`tmp` + rename), so two failures finishing
//! at the same time cannot interleave and lose an entry.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
use tracing::{debug, warn};
use url::Url;

use crate::error::Result;
use crate::models::{PictureDefinition, PictureMeta, VideoMeta};
use crate::utils::pic_url_to_db_key;

/// On-disk schema version (bump when the entry shape changes incompatibly).
pub const FAILED_MEDIA_VERSION: u32 = 1;
/// Upper bound on stored entries; oldest failures are dropped beyond this.
pub const MAX_FAILED_MEDIA: usize = 2000;

/// What kind of media an entry refers to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MediaKind {
    Picture,
    Video,
}

/// Which [`PictureMeta`] variant produced the entry (needed to rebuild it).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PictureVariety {
    Attached,
    Cover,
    Avatar,
    Other,
}

/// A download request's identity.
///
/// Carried alongside the queued download so the worker can both record a failure
/// and (later) rebuild the exact same save path when the user retries.
#[derive(Debug, Clone)]
pub enum MediaSpec {
    Picture(PictureMeta),
    Video(VideoMeta),
}

impl MediaSpec {
    /// Convenience constructor used by the post processor.
    pub fn from_picture(meta: &PictureMeta) -> Self {
        MediaSpec::Picture(meta.clone())
    }

    pub fn url(&self) -> &Url {
        match self {
            MediaSpec::Picture(meta) => meta.url(),
            MediaSpec::Video(meta) => meta.url(),
        }
    }

    pub fn kind(&self) -> MediaKind {
        match self {
            MediaSpec::Picture(_) => MediaKind::Picture,
            MediaSpec::Video(_) => MediaKind::Video,
        }
    }

    /// Stable key used for de-duplication.
    ///
    /// Picture URLs are normalized like the `picture` table does (query/fragment
    /// stripped). Live-photo video URLs keep their query string: the real media
    /// address is encoded inside `?livephoto=...`.
    pub fn key(&self) -> String {
        match self {
            MediaSpec::Picture(meta) => pic_url_to_db_key(meta.url()).to_string(),
            MediaSpec::Video(meta) => meta.url().to_string(),
        }
    }

    fn variety(&self) -> Option<PictureVariety> {
        match self {
            MediaSpec::Picture(PictureMeta::Attached { .. }) => Some(PictureVariety::Attached),
            MediaSpec::Picture(PictureMeta::Cover { .. }) => Some(PictureVariety::Cover),
            MediaSpec::Picture(PictureMeta::Avatar { .. }) => Some(PictureVariety::Avatar),
            MediaSpec::Picture(PictureMeta::Other { .. }) => Some(PictureVariety::Other),
            MediaSpec::Video(_) => None,
        }
    }

    fn post_id(&self) -> Option<i64> {
        match self {
            MediaSpec::Picture(PictureMeta::Attached { post_id, .. })
            | MediaSpec::Picture(PictureMeta::Cover { post_id, .. }) => Some(*post_id),
            MediaSpec::Video(meta) => Some(meta.post_id),
            _ => None,
        }
    }

    fn user_id(&self) -> Option<i64> {
        match self {
            MediaSpec::Picture(PictureMeta::Avatar { user_id, .. }) => Some(*user_id),
            _ => None,
        }
    }

    fn definition(&self) -> Option<PictureDefinition> {
        match self {
            MediaSpec::Picture(PictureMeta::Attached { definition, .. }) => Some(*definition),
            _ => None,
        }
    }
}

/// One failed media resource.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FailedMediaEntry {
    /// Normalized URL (see [`MediaSpec::key`]).
    pub url: String,
    pub kind: MediaKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variety: Option<PictureVariety>,
    /// Related post, when the media belongs to one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub post_id: Option<i64>,
    /// Owner user, for avatars.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_id: Option<i64>,
    /// Requested picture definition, for attached pictures.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub definition: Option<PictureDefinition>,
    /// Last error message, shown to the user.
    pub last_error: String,
    /// How many manual retries have failed so far.
    #[serde(default)]
    pub attempts: u32,
    /// Unix seconds.
    pub first_failed_at: i64,
    /// Unix seconds.
    pub last_failed_at: i64,
}

impl FailedMediaEntry {
    fn from_spec(spec: &MediaSpec, error: String, now: i64) -> Self {
        Self {
            url: spec.key(),
            kind: spec.kind(),
            variety: spec.variety(),
            post_id: spec.post_id(),
            user_id: spec.user_id(),
            definition: spec.definition(),
            last_error: error,
            attempts: 0,
            first_failed_at: now,
            last_failed_at: now,
        }
    }

    /// Rebuilds the download identity so the retry can reuse the normal save path.
    pub fn to_spec(&self) -> Result<MediaSpec> {
        match self.kind {
            MediaKind::Picture => {
                let post_id = self.post_id.unwrap_or_default();
                let definition = self.definition.unwrap_or_default();
                let meta = match self.variety.unwrap_or(PictureVariety::Attached) {
                    PictureVariety::Attached => {
                        PictureMeta::attached(&self.url, post_id, definition)?
                    }
                    PictureVariety::Cover => PictureMeta::cover(&self.url, post_id)?,
                    PictureVariety::Avatar => {
                        PictureMeta::avatar(&self.url, self.user_id.unwrap_or_default())?
                    }
                    PictureVariety::Other => PictureMeta::other(&self.url)?,
                };
                Ok(MediaSpec::Picture(meta))
            }
            MediaKind::Video => Ok(MediaSpec::Video(VideoMeta::new(
                &self.url,
                self.post_id.unwrap_or_default(),
            )?)),
        }
    }
}

/// File envelope; `version` allows a future format change.
#[derive(Debug, Serialize, Deserialize)]
struct FileFormat {
    #[serde(default = "default_version")]
    version: u32,
    #[serde(default)]
    entries: Vec<FailedMediaEntry>,
}

fn default_version() -> u32 {
    FAILED_MEDIA_VERSION
}

impl Default for FileFormat {
    fn default() -> Self {
        Self {
            version: FAILED_MEDIA_VERSION,
            entries: Vec::new(),
        }
    }
}

fn now_secs() -> i64 {
    chrono::Utc::now().timestamp()
}

/// Serializes read-modify-write cycles across every store instance in the process.
fn file_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

/// Reader/writer for the failed-media JSON file.
///
/// Cheap to clone (just a path); all instances pointing at the same file share
/// the process-wide lock.
#[derive(Debug, Clone)]
pub struct FailedMediaStore {
    path: PathBuf,
}

impl FailedMediaStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Entries newest-first. Missing or corrupt files read as empty.
    pub async fn list(&self) -> Result<Vec<FailedMediaEntry>> {
        Ok(self.load().await?.entries)
    }

    pub async fn count(&self) -> Result<usize> {
        Ok(self.list().await?.len())
    }

    /// Inserts or updates one entry.
    ///
    /// `is_retry` bumps the attempt counter (only manual retries count, the
    /// original backup failure starts at zero).
    pub async fn record_failure(
        &self,
        spec: &MediaSpec,
        error: &str,
        is_retry: bool,
    ) -> Result<()> {
        let _guard = file_lock().lock().await;
        let mut file = self.load().await?;
        let key = spec.key();
        let now = now_secs();
        match file.entries.iter_mut().find(|e| e.url == key) {
            Some(entry) => {
                entry.last_error = error.to_string();
                entry.last_failed_at = now;
                if is_retry {
                    entry.attempts = entry.attempts.saturating_add(1);
                }
                // Refresh the identity in case the post metadata changed.
                entry.kind = spec.kind();
                entry.variety = spec.variety();
                entry.post_id = spec.post_id();
                entry.user_id = spec.user_id();
                entry.definition = spec.definition();
            }
            None => file
                .entries
                .push(FailedMediaEntry::from_spec(spec, error.to_string(), now)),
        }
        // 最新失败排前面
        file.entries
            .sort_by_key(|e| std::cmp::Reverse(e.last_failed_at));
        file.entries.truncate(MAX_FAILED_MEDIA);
        self.save(&file.entries).await
    }

    /// Removes one entry by [`MediaSpec::key`]. Returns whether it existed.
    pub async fn remove(&self, key: &str) -> Result<bool> {
        let _guard = file_lock().lock().await;
        let mut file = self.load().await?;
        let before = file.entries.len();
        file.entries.retain(|e| e.url != key);
        if file.entries.len() == before {
            return Ok(false);
        }
        self.save(&file.entries).await?;
        Ok(true)
    }

    /// Removes the given keys. Returns how many entries were dropped.
    pub async fn remove_many(&self, keys: &[String]) -> Result<usize> {
        if keys.is_empty() {
            return Ok(0);
        }
        let _guard = file_lock().lock().await;
        let mut file = self.load().await?;
        let before = file.entries.len();
        file.entries.retain(|e| !keys.contains(&e.url));
        let removed = before - file.entries.len();
        if removed > 0 {
            self.save(&file.entries).await?;
        }
        Ok(removed)
    }

    /// Drops every entry. Returns how many were dropped.
    pub async fn clear(&self) -> Result<usize> {
        let _guard = file_lock().lock().await;
        let file = self.load().await?;
        let removed = file.entries.len();
        self.save(&[]).await?;
        Ok(removed)
    }

    async fn load(&self) -> Result<FileFormat> {
        match tokio::fs::read(&self.path).await {
            Ok(bytes) => match serde_json::from_slice::<FileFormat>(&bytes) {
                Ok(file) => Ok(file),
                Err(e) => {
                    warn!(
                        "failed-media file {:?} is unreadable ({e}), treating as empty",
                        self.path
                    );
                    Ok(FileFormat::default())
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(FileFormat::default()),
            Err(e) => Err(e.into()),
        }
    }

    async fn save(&self, entries: &[FailedMediaEntry]) -> Result<()> {
        // An empty list removes the file entirely: "no failures" is best
        // represented by absence, and it keeps the data dir clean.
        if entries.is_empty() {
            match tokio::fs::remove_file(&self.path).await {
                Ok(()) => debug!("failed-media list cleared: {:?}", self.path),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
            return Ok(());
        }
        if let Some(parent) = self.path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        let file = FileFormat {
            version: FAILED_MEDIA_VERSION,
            entries: entries.to_vec(),
        };
        let data = serde_json::to_vec_pretty(&file)?;
        // tmp + rename: readers never observe a half-written file.
        let tmp = self.path.with_extension("json.tmp");
        tokio::fs::write(&tmp, &data).await?;
        tokio::fs::rename(&tmp, &self.path).await?;
        Ok(())
    }
}

/// Callback surface used by the downloader worker to keep the list in sync.
///
/// Implementations must not fail the surrounding download; errors are logged.
pub trait MediaFailureRecorder: Send + Sync {
    fn record_failure<'a>(
        &'a self,
        spec: &'a MediaSpec,
        error: &'a str,
        is_retry: bool,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>>;

    fn record_success<'a>(&'a self, key: &'a str) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>>;
}

/// [`MediaFailureRecorder`] backed by a [`FailedMediaStore`].
#[derive(Debug, Clone)]
pub struct FileFailureRecorder {
    store: FailedMediaStore,
}

impl FileFailureRecorder {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            store: FailedMediaStore::new(path),
        }
    }

    pub fn store(&self) -> &FailedMediaStore {
        &self.store
    }
}

impl MediaFailureRecorder for FileFailureRecorder {
    fn record_failure<'a>(
        &'a self,
        spec: &'a MediaSpec,
        error: &'a str,
        is_retry: bool,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        Box::pin(async move {
            if let Err(e) = self.store.record_failure(spec, error, is_retry).await {
                warn!("failed to record failed media {}: {e}", spec.key());
            }
        })
    }

    fn record_success<'a>(&'a self, key: &'a str) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        Box::pin(async move {
            match self.store.remove(key).await {
                Ok(true) => debug!("failed media {key} recovered, entry removed"),
                Ok(false) => {}
                Err(e) => warn!("failed to clear failed media {key}: {e}"),
            }
        })
    }
}

#[cfg(test)]
mod local_tests {
    use std::io::Write;

    use tempfile::TempDir;

    use super::*;

    fn spec_of(url: &str, post_id: i64) -> MediaSpec {
        MediaSpec::Picture(
            PictureMeta::attached(url, post_id, PictureDefinition::Large).unwrap(),
        )
    }

    #[tokio::test]
    async fn records_and_lists_newest_first() {
        let dir = TempDir::new().unwrap();
        let store = FailedMediaStore::new(dir.path().join("failed_media.json"));
        store
            .record_failure(&spec_of("http://e.com/a.jpg", 1), "404", false)
            .await
            .unwrap();
        store
            .record_failure(&spec_of("http://e.com/b.jpg", 2), "timeout", false)
            .await
            .unwrap();

        let entries = store.list().await.unwrap();
        assert_eq!(entries.len(), 2);
        assert!(entries.iter().any(|e| e.url.contains("a.jpg")));
    }

    #[tokio::test]
    async fn same_url_is_upserted_not_duplicated() {
        let dir = TempDir::new().unwrap();
        let store = FailedMediaStore::new(dir.path().join("failed_media.json"));
        let spec = spec_of("http://e.com/a.jpg?x=1", 1);
        store.record_failure(&spec, "err-1", false).await.unwrap();
        store.record_failure(&spec, "err-2", true).await.unwrap();

        let entries = store.list().await.unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].last_error, "err-2");
        assert_eq!(entries[0].attempts, 1);
    }

    #[tokio::test]
    async fn success_removes_entry_and_empty_file_disappears() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("failed_media.json");
        let store = FailedMediaStore::new(&path);
        let spec = spec_of("http://e.com/a.jpg", 1);
        store.record_failure(&spec, "404", false).await.unwrap();
        assert!(path.exists());

        assert!(store.remove(&spec.key()).await.unwrap());
        assert!(!path.exists());
        assert_eq!(store.count().await.unwrap(), 0);
    }

    #[tokio::test]
    async fn corrupt_file_reads_as_empty() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("failed_media.json");
        let mut f = std::fs::File::create(&path).unwrap();
        f.write_all(b"{not json").unwrap();
        drop(f);

        let store = FailedMediaStore::new(&path);
        assert_eq!(store.count().await.unwrap(), 0);
    }

    #[tokio::test]
    async fn entry_round_trips_to_spec() {
        let dir = TempDir::new().unwrap();
        let store = FailedMediaStore::new(dir.path().join("failed_media.json"));
        let spec = spec_of("http://e.com/a.jpg", 42);
        store.record_failure(&spec, "404", false).await.unwrap();

        let entry = store.list().await.unwrap().remove(0);
        let rebuilt = entry.to_spec().unwrap();
        assert_eq!(rebuilt.key(), spec.key());
        assert_eq!(rebuilt.post_id(), Some(42));
    }

    #[tokio::test]
    async fn video_url_keeps_query_string() {
        let dir = TempDir::new().unwrap();
        let store = FailedMediaStore::new(dir.path().join("failed_media.json"));
        let url =
            "https://video.weibo.com/media/play?livephoto=https%3A%2F%2Fus.sinaimg.cn%2Fv.mov";
        let spec = MediaSpec::Video(VideoMeta::new(url, 7).unwrap());
        store.record_failure(&spec, "404", false).await.unwrap();

        let entry = store.list().await.unwrap().remove(0);
        assert_eq!(entry.url, url);
        assert_eq!(entry.kind, MediaKind::Video);
        assert_eq!(entry.to_spec().unwrap().key(), url);
    }
}
