//! 图片加载中枢：1a 在途去重 + 1c 合并通知（阶段 5）。
//!
//! - 同一 `(blob_id, kind)` 的并发请求只发一次后端 fetch，结果分发给所有等待者
//!   （同头像跨卡、同表情跨卡是最常见的重复；开页瞬间几十并发是风扇放大器之一）。
//! - 完成回填只写状态、不逐个 `notify`；按所属卡片去重后由卡片做 60ms 尾缘批量
//!   刷新，消灭散落在不同帧里的上百次全页重排版。无所属者（灯箱单图）仍直接通知。
//! - 只跑在 GPUI 前台执行器上（`Mutex` 仅作 `Sync` 容器，与 `image_cache` 同理）。
//! - [`BackendClient`] 的 `get_picture_blob` await 不占 UI 线程（挂起即让出），
//!   真正的 UI 线程 CPU 在框架解码/上传与排版，不在这里。

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use gpui_kit::*;
use tracing::debug;

use crate::backend::BackendClient;
use crate::components::image_cache::{CachedImage, cached_image, store_image};
use crate::components::post_card::{AsyncImage, PostCardView};

/// 批量刷新的尾缘窗口：散落在串行 fetch 各完成点（~10ms 间隔）的回填合并为一次重排。
const BATCH_DELAY: Duration = Duration::from_millis(60);

static IMAGE_ID: AtomicU64 = AtomicU64::new(1);

/// 后端 blob 字节 -> 可渲染图片（只做魔数嗅探，解码交给框架的图片缓存）。
/// 阶段 2 会在这里接入后台 downscale；届时本函数只保留直通（动图/表情）路径。
fn decode_image(bytes: Vec<u8>) -> Option<Arc<Image>> {
    let sniffed = image::guess_format(&bytes).ok()?;
    let format = match sniffed {
        image::ImageFormat::Png => ImageFormat::Png,
        image::ImageFormat::Jpeg => ImageFormat::Jpeg,
        image::ImageFormat::Gif => ImageFormat::Gif,
        image::ImageFormat::WebP => ImageFormat::Webp,
        image::ImageFormat::Bmp => ImageFormat::Bmp,
        image::ImageFormat::Tiff => ImageFormat::Tiff,
        image::ImageFormat::Ico => ImageFormat::Ico,
        image::ImageFormat::Pnm => ImageFormat::Pnm,
        _ => return None,
    };
    Some(Arc::new(Image {
        format,
        bytes,
        id: IMAGE_ID.fetch_add(1, Ordering::Relaxed),
    }))
}

/// 文件头解析自然尺寸（不做全图解码，便宜；缩略图回填与灯箱缩放计算用）。
fn image_dims(bytes: &[u8]) -> Option<(f32, f32)> {
    image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?
        .into_dimensions()
        .ok()
        .map(|(w, h)| (w as f32, h as f32))
}

/// 去重键：缩略图与原图是两套字节产物（阶段 2 起彻底分开），不能混用等待者。
#[derive(Clone, PartialEq, Eq, Hash)]
struct Key {
    id: String,
    full: bool,
}

struct Waiter {
    image: WeakEntity<AsyncImage>,
    /// 所属卡片；`None` = 灯箱单图，完成直接通知。
    owner: Option<WeakEntity<PostCardView>>,
}

fn inflight() -> &'static Mutex<HashMap<Key, Vec<Waiter>>> {
    static INFLIGHT: OnceLock<Mutex<HashMap<Key, Vec<Waiter>>>> = OnceLock::new();
    INFLIGHT.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 登记等待者；返回 `true` 表示你是首个调用者，需要负责 `spawn` 起拉取。
/// 后到者只挂等待，fetch 完成时一并分发（多卡同图只发一次后端请求）。
fn subscribe(id: String, full: bool, waiter: Waiter) -> bool {
    match inflight().lock() {
        Ok(mut m) => {
            use std::collections::hash_map::Entry;
            match m.entry(Key { id, full }) {
                Entry::Occupied(mut e) => {
                    e.get_mut().push(waiter);
                    false
                }
                Entry::Vacant(e) => {
                    e.insert(vec![waiter]);
                    true
                }
            }
        }
        Err(_) => true,
    }
}

/// 首个请求者调用：登记缩略图等待。返回 `true` 时调用方须 `spawn` 起拉取。
pub(crate) fn subscribe_thumb(
    id: String,
    image: WeakEntity<AsyncImage>,
    owner: WeakEntity<PostCardView>,
) -> bool {
    subscribe(id, false, Waiter {
        image,
        owner: Some(owner),
    })
}

/// 首个请求者调用：登记原图（灯箱）等待。返回 `true` 时调用方须 `spawn` 起拉取。
pub(crate) fn subscribe_full(id: String, image: WeakEntity<AsyncImage>) -> bool {
    subscribe(id, true, Waiter { image, owner: None })
}

/// 经 Actor 拉取 blob（await 期间不占 UI 线程；串行排队见阶段 5-1b，暂缓）。
pub(crate) async fn fetch_bytes(client: &BackendClient, id: &str) -> Option<Vec<u8>> {
    client.get_picture_blob(id.to_string()).await.ok().flatten()
}

/// 回填分发：在前台执行器上写缓存、写各等待者状态、按卡批量通知。
/// 目标 entity 已销毁（翻页）则跳过——天然取消晚到的回填。
fn dispatch(id: &str, full: bool, outcome: Option<CachedImage>, cx: &mut App) {
    if let Some((image, dims)) = &outcome {
        store_image(id.to_string(), image.clone(), *dims);
    }
    let waiters = inflight()
        .lock()
        .ok()
        .and_then(|mut m| {
            m.remove(&Key {
                id: id.to_string(),
                full,
            })
        })
        .unwrap_or_default();
    if waiters.is_empty() {
        return;
    }
    let bytes = outcome.as_ref().map(|(img, _)| img.bytes.len());
    debug!(
        "image ready: id={id} full={full} bytes={bytes:?} waiters={}",
        waiters.len()
    );
    let mut owners: HashSet<EntityId> = HashSet::new();
    let mut owner_weaks: HashMap<EntityId, WeakEntity<PostCardView>> = HashMap::new();
    for w in waiters {
        let applied = w
            .image
            .update(cx, |img, _| img.apply_outcome(outcome.as_ref()));
        if applied.is_err() {
            continue;
        }
        match w.owner {
            Some(owner) => {
                if let Some(entity) = owner.upgrade() {
                    let eid = entity.entity_id();
                    owners.insert(eid);
                    owner_weaks.entry(eid).or_insert(owner);
                }
            }
            // 灯箱单图：一次完成一次通知，无需批量。
            None => {
                if let Some(entity) = w.image.upgrade() {
                    cx.notify(entity.entity_id());
                }
            }
        }
    }
    // 同一卡片的多个完成合并为一次尾缘刷新。
    for eid in owners {
        let Some(owner) = owner_weaks.remove(&eid) else {
            continue;
        };
        if owner
            .update(cx, |card, _| card.set_paint_scheduled(true))
            .is_err()
        {
            continue;
        }
        let async_cx = cx.to_async();
        async_cx
            .spawn(async move |cx: &mut AsyncApp| {
                cx.background_executor().timer(BATCH_DELAY).await;
                cx.update(|cx| {
                    owner
                        .update(cx, |card, _| card.set_paint_scheduled(false))
                        .ok();
                    cx.notify(eid);
                });
            })
            .detach();
    }
}

/// 缩略图拉取完成后的回填入口（调用方在 `cx.spawn` 延续里调）。
pub(crate) fn finish_thumb(id: String, bytes: Option<Vec<u8>>, cx: &mut App) {
    let outcome = bytes.and_then(|b| {
        let dims = image_dims(&b);
        decode_image(b).map(|image| (image, dims))
    });
    if outcome.is_none() {
        debug!("thumb failed: id={id}");
    }
    dispatch(&id, false, outcome, cx);
}

/// 原图（灯箱）拉取完成后的回填入口。尺寸经全量解码一次拿到并回填缓存。
pub(crate) fn finish_full(id: String, bytes: Option<Vec<u8>>, cx: &mut App) {
    let outcome = bytes.and_then(|b| {
        let dims = image::load_from_memory(&b).ok().map(|d| {
            use image::GenericImageView as _;
            let (w, h) = d.dimensions();
            (w as f32, h as f32)
        });
        decode_image(b).map(|image| (image, dims))
    });
    if outcome.is_none() {
        debug!("full image failed: id={id}");
    }
    dispatch(&id, true, outcome, cx);
}

/// 首查缓存（命中即复用同一 `Arc`，框架侧纹理缓存随之命中）。
pub(crate) fn lookup_cached(id: &str) -> Option<CachedImage> {
    let hit = cached_image(id);
    if hit.is_some() {
        debug!("image cache hit: {id}");
    }
    hit
}
