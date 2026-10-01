//! 前端缩略图磁盘缓存（方案 A：前端懒生成）。
//!
//! - 键：清洗后的 blob_id 单文件（与内存 LRU“同 id 即同图、先到先得”一致，
//!   不分 edge；见 `image_loader::subscribe_thumb` 的注释）。后缀取写入时
//!   格式的扩展名（`ImageFormat::extension`），读取时按候选后缀依次尝试。
//! - 读：`load_thumb` 走 Actor 取原图之前先试磁盘，命中即省一次后端往返。
//! - 写：产出 `ThumbOut` 后 fire-and-forget 落盘（tokio 后台，不挡首屏回填；
//!   tmp + rename 原子写入，避免读到半文件）。同 id 已有任一后缀文件即跳过，
//!   跨重启也保持“先到先得”，与内存语义对齐。
//! - 配额：写入后做节流修剪（60 秒至多一次），按 mtime 从旧到新删到预算内。
//! - 开关 / 目录 / 上限来自 `UiConfig`，经 `BackendCommand::SetThumbCache`
//!   由 actor 持久化；运行时快照放在本模块静态里（`spawn_blocking`
//!   上下文拿不到 `cx` / `Global`）。
//! - 并发约束：调用方跑在 GPUI 前台执行器上（无 Tokio reactor），所有
//!   `tokio::fs` 必须发生在 `tokio_handle` 常驻 runtime 内——对外入口
//!   （`read`/`stats`/`clear`）内部自行 `spawn` 转一手，调用方只管 await。
//!   直接在 GPUI 上下文里 `tokio::fs::read` 会 panic（no reactor）。

use std::io;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::RwLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use gpui_kit::{Global, ImageFormat};
use tracing::{debug, info, warn};

use crate::backend::tokio_handle;
use crate::config::UiConfig;

/// 缩略图磁盘缓存的运行时设置（`UiConfig` 的前端子集，`Global` + 静态各存一份）。
#[derive(Debug, Clone)]
pub struct ThumbCacheSettings {
    pub enabled: bool,
    pub dir: PathBuf,
    pub max_mb: u64,
}

impl Global for ThumbCacheSettings {}

impl Default for ThumbCacheSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            dir: default_thumb_dir(),
            max_mb: 512,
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

/// 应用新设置（启动时由 `init_backend` 调一次，之后每次 `SetThumbCache` 调一次）。
pub fn apply_settings(settings: ThumbCacheSettings) {
    match current().write() {
        Ok(mut guard) => *guard = settings,
        Err(_) => warn!("thumb cache settings lock poisoned, update skipped"),
    }
}

pub fn settings() -> ThumbCacheSettings {
    current()
        .read()
        .map(|guard| guard.clone())
        .unwrap_or_default()
}

/// 默认目录：`cache_dir/weiback/.thumbs`（可被系统清理，纯派生缓存语义正确）。
pub fn default_thumb_dir() -> PathBuf {
    dirs::cache_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("weiback/.thumbs")
}

/// 生效目录（配置里恒为具体路径）。
pub fn resolve_dir() -> PathBuf {
    settings().dir
}

/// 文件名 stem：blob_id 是 URL 文件名派生的，可能含各种字符，只保留
/// 文件系统安全字符并截断，避免超长文件名。
fn stem(id: &str) -> String {
    let cleaned: String = id
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(128)
        .collect();
    if cleaned.is_empty() {
        "_".to_string()
    } else {
        cleaned
    }
}

/// 读取时尝试的后缀（含历史/兜底 `bin`，按常见度排序）。
const READ_EXTS: [&str; 10] = [
    "jpg", "png", "gif", "webp", "bmp", "tiff", "ico", "pnm", "svg", "bin",
];

/// 磁盘命中读（未启用 / 缺文件返回 `None`，调用方回落 Actor 取原图）。
///
/// 调用方跑在 GPUI 前台执行器上（没有 Tokio reactor 上下文），文件 IO
/// 必须经由常驻 runtime 转一手；`JoinHandle` 的 await 本身不依赖上下文。
pub async fn read(id: &str) -> Option<Vec<u8>> {
    if !settings().enabled {
        return None;
    }
    let dir = resolve_dir();
    let stem = stem(id);
    tokio_handle()
        .spawn(async move {
            for ext in READ_EXTS {
                let path = dir.join(format!("{stem}.{ext}"));
                match tokio::fs::read(&path).await {
                    Ok(bytes) if !bytes.is_empty() => {
                        debug!("thumb disk hit: {}", path.display());
                        return Some(bytes);
                    }
                    Ok(_) => {}
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => {
                        debug!("thumb disk read {:?} failed: {e}", path);
                    }
                }
            }
            None
        })
        .await
        .ok()
        .flatten()
}

/// 落盘（fire-and-forget，调用方不等待；失败仅记日志，缓存本来就可丢）。
pub fn spawn_write(id: String, bytes: Vec<u8>, format: ImageFormat) {
    if bytes.is_empty() {
        return;
    }
    let current = settings();
    if !current.enabled {
        return;
    }
    let dir = current.dir.clone();
    let max_bytes = current.max_mb.saturating_mul(1024 * 1024);
    tokio_handle().spawn(async move {
        if let Err(e) = write_atomic(&dir, &stem(&id), format.extension(), &bytes).await {
            warn!("thumb cache write failed for {id}: {e}");
            return;
        }
        prune_if_needed(&dir, max_bytes).await;
    });
}

/// 原子写入：同 id 已有任一后缀产物即跳过（先到先得，与内存 LRU 对齐）。
async fn write_atomic(dir: &Path, stem: &str, ext: &str, bytes: &[u8]) -> io::Result<()> {
    tokio::fs::create_dir_all(dir).await?;
    for other in READ_EXTS {
        if tokio::fs::try_exists(dir.join(format!("{stem}.{other}"))).await? {
            return Ok(());
        }
    }
    let dest = dir.join(format!("{stem}.{ext}"));
    // tmp 名带时间戳 + 线程 id，避免多实例并发同名互踩；rename 是原子的，
    // 读者要么看到旧文件要么看到完整新文件。
    let tmp = dir.join(format!(
        "{stem}.{ext}.tmp-{}-{:?}",
        now_secs(),
        std::thread::current().id()
    ));
    tokio::fs::write(&tmp, bytes).await?;
    if let Err(e) = tokio::fs::rename(&tmp, &dest).await {
        let _ = tokio::fs::remove_file(&tmp).await;
        return Err(e);
    }
    debug!("thumb disk stored: {}", dest.display());
    Ok(())
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn last_prune() -> &'static AtomicU64 {
    static LAST: OnceLock<AtomicU64> = OnceLock::new();
    LAST.get_or_init(|| AtomicU64::new(0))
}

struct ScannedFile {
    path: PathBuf,
    mtime: u64,
    size: u64,
}

async fn scan(dir: &Path) -> io::Result<Vec<ScannedFile>> {
    let mut out = Vec::new();
    let mut entries = tokio::fs::read_dir(dir).await?;
    while let Some(entry) = entries.next_entry().await? {
        let metadata = entry.metadata().await?;
        if !metadata.is_file() {
            continue;
        }
        let mtime = metadata
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        out.push(ScannedFile {
            path: entry.path(),
            mtime,
            size: metadata.len(),
        });
    }
    Ok(out)
}

/// 超预算时按 mtime 从旧到新删除，直到回到预算内（节流：60 秒至多跑一次）。
async fn prune_if_needed(dir: &Path, max_bytes: u64) {
    let now = now_secs();
    let last = last_prune().load(Ordering::Relaxed);
    if now.saturating_sub(last) < 60 {
        return;
    }
    if last_prune()
        .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
        .is_err()
    {
        return;
    }
    let mut files = match scan(dir).await {
        Ok(files) => files,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return,
        Err(e) => {
            debug!("thumb cache prune scan failed: {e}");
            return;
        }
    };
    let mut total: u64 = files.iter().map(|f| f.size).sum();
    if total <= max_bytes {
        return;
    }
    files.sort_by_key(|f| f.mtime);
    let mut removed = 0u64;
    for file in files {
        if total <= max_bytes {
            break;
        }
        match tokio::fs::remove_file(&file.path).await {
            Ok(()) => {
                total = total.saturating_sub(file.size);
                removed += 1;
            }
            Err(e) => debug!("thumb cache prune remove {:?} failed: {e}", file.path),
        }
    }
    info!(
        "thumb cache pruned: removed {removed} files, {} remaining",
        total
    );
}

/// 缓存统计（管理页展示 + 清理回执）。
#[derive(Debug, Clone, Copy, Default)]
pub struct ThumbStats {
    pub files: u64,
    pub bytes: u64,
}

pub async fn stats() -> ThumbStats {
    // 见 `read`：调用方可能在 GPUI 执行器上，经 runtime 转一手。
    let dir = resolve_dir();
    tokio_handle()
        .spawn(async move { scan(&dir).await })
        .await
        .map(|r| {
            r.map(|files| ThumbStats {
                files: files.len() as u64,
                bytes: files.iter().map(|f| f.size).sum(),
            })
            .unwrap_or_default()
        })
        .unwrap_or_default()
}

pub fn format_bytes(bytes: u64) -> String {
    const MB: f64 = 1024.0 * 1024.0;
    const KB: f64 = 1024.0;
    if bytes as f64 >= MB {
        format!("{:.1} MB", bytes as f64 / MB)
    } else if bytes as f64 >= KB {
        format!("{:.0} KB", bytes as f64 / KB)
    } else {
        format!("{bytes} B")
    }
}

/// 清空整个缩略图目录（只删派生缓存，原图不受影响），返回清理前的统计。
pub async fn clear() -> io::Result<ThumbStats> {
    // 见 `read`：调用方可能在 GPUI 执行器上，经 runtime 转一手。
    let dir = resolve_dir();
    tokio_handle()
        .spawn(async move {
            let before = scan(&dir)
                .await
                .map(|files| ThumbStats {
                    files: files.len() as u64,
                    bytes: files.iter().map(|f| f.size).sum(),
                })
                .unwrap_or_default();
            match tokio::fs::remove_dir_all(&dir).await {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(before),
                Err(e) => return Err(e),
            }
            tokio::fs::create_dir_all(&dir).await?;
            info!(
                "thumb cache cleared: {} files, {}",
                before.files,
                format_bytes(before.bytes)
            );
            Ok(before)
        })
        .await
        .unwrap_or_else(|e| Err(io::Error::other(e.to_string())))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 单测全收拢在一个用例里：静态快照是进程全局的，并行跑多个会互踩。
    /// 用普通 `#[test]` + `block_on` 跑——调用线程上没有 Tokio reactor，
    /// 与 GPUI 前台执行器（main 线程）一致；这同时是 crash 回归测试：
    /// 所有 `tokio::fs` 必须发生在常驻 runtime 内，直接跑在调用上下文
    /// 会以 no reactor panic（曾导致启动即崩）。
    #[test]
    fn thumb_disk_roundtrip() {
        assert_eq!(stem("abc123-_x"), "abc123-_x");
        assert_eq!(stem("a/b:c.jpg"), "a_b_c_jpg");
        assert_eq!(stem(""), "_");

        let dir = std::env::temp_dir().join(format!(
            "weiback-thumb-test-{}-{}",
            std::process::id(),
            now_secs()
        ));
        apply_settings(ThumbCacheSettings {
            enabled: true,
            dir: dir.clone(),
            max_mb: 512,
        });

        futures::executor::block_on(async {
            // 未命中读空（此调用在旧代码里直接 panic）。
            assert!(read("no-such-id").await.is_none());
            assert_eq!(stats().await.files, 0);

            // 写入 → 命中（`write_atomic` 本体只在 runtime 内调，
            // 这里用同款 spawn 包一层，避免测试线程自带 reactor）。
            let written = tokio_handle()
                .spawn({
                    let dir = dir.clone();
                    async move { write_atomic(&dir, &stem("pic1"), "jpg", b"fake-jpeg").await }
                })
                .await
                .expect("spawn");
            written.expect("write");
            assert_eq!(read("pic1").await.unwrap(), b"fake-jpeg");

            // 同 id 已有产物，后写跳过（先到先得，跨重启一致）。
            tokio_handle()
                .spawn({
                    let dir = dir.clone();
                    async move { write_atomic(&dir, &stem("pic1"), "png", b"other").await }
                })
                .await
                .expect("spawn")
                .expect("write");
            assert_eq!(read("pic1").await.unwrap(), b"fake-jpeg");

            let stat = stats().await;
            assert_eq!(stat.files, 1);
            assert_eq!(stat.bytes, b"fake-jpeg".len() as u64);

            // 清空返回清理前统计且目录变空。
            let freed = clear().await.unwrap();
            assert_eq!(freed.files, 1);
            assert_eq!(stats().await.files, 0);
        });

        // format_bytes 分档（纯函数）。
        assert_eq!(format_bytes(500), "500 B");
        assert_eq!(format_bytes(2048), "2 KB");
        assert_eq!(format_bytes(3 * 1024 * 1024), "3.0 MB");

        std::fs::remove_dir_all(&dir).ok();
    }
}
