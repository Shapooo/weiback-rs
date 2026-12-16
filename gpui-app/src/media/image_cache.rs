//! 全局图片 LRU 缓存：两档隔离（阶段 5-2）。
//!
//! - 缩略图档：列表/头像/表情吃。存的是后台 downscale 后的小字节（KB 级），
//!   框架解码/上传/显存都按小图走；`id` 取稳定 id（blob_id + 长度 + 档位），跨淘汰保持稳定，
//!   同一 blob 重进缓存也不再让框架纹理缓存失配。
//! - 原图档：灯箱专用。关闭灯箱时调 `ImageSource::remove_asset` 丢纹理，
//!   避免 GB 级 RGBA 常驻（框架资产缓存本身无淘汰，只增不减）。
//!
//! - 条目数上限 + 字节上限双保险（`push`/`pop_lru` 返还被淘汰项，字节账不错乱）；
//! - 只在前台执行器上访问（构造与回填都在主线程），`Mutex` 仅作 `Sync` 容器；
//! - 加载失败不缓存（翻页/重进可重试）；单张超过字节上限的不进缓存。

use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex, OnceLock};

use gpui_kit::*;
use lru::LruCache;

/// 缩略图档预算（KB 级小图为主，64MB 可容上万张；条目数是后备线）。
const THUMB_BYTES: usize = 64 * 1024 * 1024;
const THUMB_COUNT: usize = 4096;
/// 原图档预算（MB 级，一次只看一张灯箱；大图另设上限、关闭可丢）。
const FULL_BYTES: usize = 128 * 1024 * 1024;
const FULL_COUNT: usize = 256;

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
    capacity_bytes: usize,
}

impl ImageCache {
    fn new(capacity_count: usize, capacity_bytes: usize) -> Self {
        Self {
            lru: LruCache::new(NonZeroUsize::new(capacity_count).expect("cache count > 0")),
            bytes: 0,
            capacity_bytes,
        }
    }

    fn get(&mut self, id: &str) -> Option<CachedImage> {
        // `get` 命中即提到最新。
        self.lru.get(id).map(|e| (e.image.clone(), e.dims))
    }

    fn insert(&mut self, id: String, image: Arc<Image>, dims: Option<(f32, f32)>) {
        let len = image.bytes.len();
        if len > self.capacity_bytes {
            return;
        }
        if let Some(old) = self.lru.pop(&id) {
            self.bytes -= old.bytes_len;
        }
        while self.bytes + len > self.capacity_bytes {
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

fn thumb_cache() -> &'static Mutex<ImageCache> {
    static CACHE: OnceLock<Mutex<ImageCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(ImageCache::new(THUMB_COUNT, THUMB_BYTES)))
}

fn full_cache() -> &'static Mutex<ImageCache> {
    static CACHE: OnceLock<Mutex<ImageCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(ImageCache::new(FULL_COUNT, FULL_BYTES)))
}

/// 查缩略图缓存（命中即提到最新）。返回图片 + 已知的自然尺寸（可能没有）。
pub fn cached_thumb(id: &str) -> Option<CachedImage> {
    thumb_cache().lock().ok()?.get(id)
}

/// 写缩略图缓存（覆盖同键旧值；超限时淘汰最旧）。
pub fn store_thumb(id: String, image: Arc<Image>, dims: Option<(f32, f32)>) {
    if let Ok(mut c) = thumb_cache().lock() {
        c.insert(id, image, dims);
    }
}

/// 查原图缓存（灯箱用）。
pub fn cached_full(id: &str) -> Option<CachedImage> {
    full_cache().lock().ok()?.get(id)
}

/// 写原图缓存（灯箱用）。
pub fn store_full(id: String, image: Arc<Image>, dims: Option<(f32, f32)>) {
    if let Ok(mut c) = full_cache().lock() {
        c.insert(id, image, dims);
    }
}
