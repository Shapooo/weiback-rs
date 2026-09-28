//! 全局图片 LRU 缓存：`blob_id -> Entry`（`lru` crate 维护访问顺序）。
//!
//! 背景：此前每张卡片每次创建 `AsyncImage` 都经 Actor 从 SQLite 重拉 blob
//!（翻页/重查即重建全部卡片），同页同一头像也要并发拉多次，且每次解码都发
//! 新 `Image id` 导致框架 GPU 纹理缓存失效。命中即复用同一 `Arc<Image>`，
//! 一次解决 DB 重读与纹理重传。
//!
//! - 条目数上限 + 字节上限双保险（`push`/`pop_lru` 返还被淘汰项，字节账不错乱）；
//! - 只在前台执行器上访问（构造与回填都在主线程），`Mutex` 仅作 `Sync` 容器；
//! - 加载失败不缓存（翻页/重进可重试）；单张超过字节上限的不进缓存。

use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex, OnceLock};

use gpui_kit::*;
use lru::LruCache;

/// 缓存字节上限（256MB；缩略图/头像/表情多为 KB 级，原图 MB 级也能容下不少）。
const CACHE_BYTES: usize = 256 * 1024 * 1024;
/// 条目数上限（后备线，正常到不了；字节上限先起作用）。
const CACHE_COUNT: usize = 2048;

/// 缓存命中产物：共享图片 + 已知的自然尺寸（可能还没有，灯箱首次解码后回填）。
pub type CachedImage = (Arc<Image>, Option<(f32, f32)>);

struct Entry {
    image: Arc<Image>,
    /// 原图自然尺寸（灯箱第一次解码后回填，之后复用不再解码）。
    dims: Option<(f32, f32)>,
    bytes_len: usize,
}

struct ImageCache {
    lru: LruCache<String, Entry>,
    bytes: usize,
}

impl ImageCache {
    fn get(&mut self, id: &str) -> Option<CachedImage> {
        // `get` 命中即提到最新。
        self.lru.get(id).map(|e| (e.image.clone(), e.dims))
    }

    fn insert(&mut self, id: String, image: Arc<Image>, dims: Option<(f32, f32)>) {
        let len = image.bytes.len();
        if len > CACHE_BYTES {
            return;
        }
        if let Some(old) = self.lru.pop(&id) {
            self.bytes -= old.bytes_len;
        }
        while self.bytes + len > CACHE_BYTES {
            match self.lru.pop_lru() {
                Some((_, e)) => self.bytes -= e.bytes_len,
                None => break,
            }
        }
        self.bytes += len;
        // 条目数溢出时 `push` 返还被淘汰项，字节账同步扣减。
        if let Some((_, evicted)) = self.lru.push(
            id,
            Entry {
                image,
                dims,
                bytes_len: len,
            },
        ) {
            self.bytes -= evicted.bytes_len;
        }
    }
}

fn cache() -> &'static Mutex<ImageCache> {
    static CACHE: OnceLock<Mutex<ImageCache>> = OnceLock::new();
    CACHE.get_or_init(|| {
        Mutex::new(ImageCache {
            lru: LruCache::new(NonZeroUsize::new(CACHE_COUNT).expect("cache count > 0")),
            bytes: 0,
        })
    })
}

/// 查缓存（命中即提到最新）。返回图片 + 已知的自然尺寸（可能没有）。
pub fn cached_image(id: &str) -> Option<CachedImage> {
    cache().lock().ok()?.get(id)
}

/// 写缓存（覆盖同键旧值；超限时淘汰最旧）。
pub fn store_image(id: String, image: Arc<Image>, dims: Option<(f32, f32)>) {
    if let Ok(mut c) = cache().lock() {
        c.insert(id, image, dims);
    }
}
