//! 图片加载中枢（阶段 5）。
//!
//! - 1a 在途去重：同一 `(blob_id, kind)` 的并发请求只发一次后端 fetch，结果分发给
//!   所有等待者（同头像跨卡、同表情跨卡是最常见的重复；开页瞬间几十并发是放大器之一）。
//! - 1c 合并通知：完成回填只写状态、不逐个 `notify`；按所属卡片去重后由卡片做 60ms
//!   尾缘批量刷新。无所属者（灯箱单图）仍直接通知。
//! - 阶段 2 缩略图管线：列表只解/只传显示尺寸。后台线程全解码一次并 downscale
//!   （内容 140px / 头像 72px，均为显示尺寸 2x，盖住 hidpi），重编码为 KB 级小字节
//!   再交给框架；动图（GIF/WebP）与表情原样透传（小且框架负责动画）。
//!   注意全量 JPEG 解码本身省不掉（`image` 必须先全解才能缩小），赢的是下游：
//!   框架解码/上传/显存全按 KB 级走，且计算发生在 blocking 池而非 UI 线程。
//!   冷启动重复解码由前端磁盘缓存消除（见 `thumb_disk`，方案 A 懒生成：
//!   内存未命中先试磁盘，磁盘未命中才走 Actor 取原图并顺手落盘）。
//!
//! - 只跑在 GPUI 前台执行器上（`Mutex` 仅作 `Sync` 容器，与 `image_cache` 同理）。
//! - [`BackendClient`] 的 `get_picture_blob` await 不占 UI 线程（挂起即让出）。

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use gpui_kit::*;
use image::{ImageDecoder as _, ImageEncoder as _};
use tracing::debug;

use crate::backend::{BackendClient, tokio_handle};
use crate::components::image_cache::{
    CachedImage, cached_full, cached_thumb, store_full, store_thumb,
};
use crate::components::post_card::{AsyncImage, PostCardView};
use crate::components::thumb_disk;

/// 批量刷新的尾缘窗口：散落在串行 fetch 各完成点（~10ms 间隔）的回填合并为一次重排。
const BATCH_DELAY: Duration = Duration::from_millis(60);
/// 缩略图边长：显示尺寸 2x（内容 70px / 头像 36px，盖住 hidpi，仍是 KB 级）。
pub(crate) const THUMB_EDGE_CONTENT: u32 = 140;
pub(crate) const THUMB_EDGE_AVATAR: u32 = 72;
/// JPEG 重编码质量：照片主体，KB 级与观感的折中。
const THUMB_JPEG_QUALITY: u8 = 85;

/// 去重键：缩略图与原图是两套字节产物，不能混用等待者。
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
/// 同一 blob 只存一份缩略图（头像/内容混用同一 id 时先到先得，均为显示尺寸 2x 量级，
/// 视觉无差；`edge` 只影响本次拉取的 downscale 目标，见 `load_thumb`）。
/// `owner` 为 `None` 时完成后直接通知图片 entity（独立头像 / 灯箱路径）。
pub(crate) fn subscribe_thumb(
    id: String,
    image: WeakEntity<AsyncImage>,
    owner: Option<WeakEntity<PostCardView>>,
) -> bool {
    subscribe(id, false, Waiter { image, owner })
}

/// 首个请求者调用：登记原图（灯箱）等待。返回 `true` 时调用方须 `spawn` 起拉取。
pub(crate) fn subscribe_full(id: String, image: WeakEntity<AsyncImage>) -> bool {
    subscribe(id, true, Waiter { image, owner: None })
}

/// 经 Actor 拉取 blob（await 期间不占 UI 线程；串行排队见阶段 5-1b，暂缓）。
pub(crate) async fn fetch_bytes(client: &BackendClient, id: &str) -> Option<Vec<u8>> {
    client.get_picture_blob(id.to_string()).await.ok().flatten()
}

/// 文件头解析自然尺寸（不做全图解码，便宜；透传路径与灯箱用）。
fn image_dims(bytes: &[u8]) -> Option<(f32, f32)> {
    image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?
        .into_dimensions()
        .ok()
        .map(|(w, h)| (w as f32, h as f32))
}

pub(crate) fn kit_format(sniffed: image::ImageFormat) -> Option<ImageFormat> {
    match sniffed {
        image::ImageFormat::Png => Some(ImageFormat::Png),
        image::ImageFormat::Jpeg => Some(ImageFormat::Jpeg),
        image::ImageFormat::Gif => Some(ImageFormat::Gif),
        image::ImageFormat::WebP => Some(ImageFormat::Webp),
        image::ImageFormat::Bmp => Some(ImageFormat::Bmp),
        image::ImageFormat::Tiff => Some(ImageFormat::Tiff),
        image::ImageFormat::Ico => Some(ImageFormat::Ico),
        image::ImageFormat::Pnm => Some(ImageFormat::Pnm),
        _ => None,
    }
}

/// 框架图片 `id`：同一 blob 同一字节长度、同一档位（缩略/原图）永远同一 `id`，
/// 跨缓存淘汰重进也不再让框架纹理缓存失配（此前每次 `fetch_add` 新 id，
/// 同图重解即多一份常驻纹理，而框架资产缓存无淘汰——只增不减）。
/// 不哈希全字节：`blob_id` 本身即内容键（同 URL 内容不变；长度作内容版本号，
/// O(1)）。已知盲区：同 id 内容被替换且长度恰好相同（与 LRU 键“同 id 即同图”
/// 的假设一致，见 `image_cache`）；后端若返回 mtime 可再混入（阶段 5-4）。
/// `full` 必须参与：缩略与原图字节不同但长度可能巧合相同，不隔离会串纹理。
fn stable_image_id(blob_id: &str, len: usize, full: bool) -> u64 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut h = DefaultHasher::new();
    blob_id.hash(&mut h);
    len.hash(&mut h);
    full.hash(&mut h);
    h.finish()
}

/// 后台 downscale 产物：KB 级小字节 + 原图自然尺寸（卡片用不上，灯箱/占位备用）。
pub(crate) struct ThumbOut {
    bytes: Vec<u8>,
    format: ImageFormat,
    full_dims: Option<(f32, f32)>,
}

/// JPEG 快速路径：turbojpeg 缩放解码（IDCT 内 1/2、1/4、1/8 档，只算缩略所需的
/// 像素量）+ libjpeg-turbo SIMD。失败返回 `None`，调用方回落通用 `make_thumb`。
/// EXIF 朝向与通用路径同源（`image` 解码器的头解析），只是在小图上执行。
fn make_thumb_turbo(bytes: &[u8], edge: u32) -> Option<ThumbOut> {
    use turbojpeg::{Decompressor, Image as TurboImage, PixelFormat, ScalingFactor};

    let header = turbojpeg::read_header(bytes).ok()?;
    if header.width == 0 || header.height == 0 {
        return None;
    }
    let orientation = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?
        .into_decoder()
        .ok()?
        .orientation()
        .ok();
    // 按短边选“解出来仍 >= edge”的最大档位（短边与朝向无关，保守即正确）。
    let short = header.width.min(header.height);
    let factor = [
        ScalingFactor::ONE_EIGHTH,
        ScalingFactor::ONE_QUARTER,
        ScalingFactor::ONE_HALF,
        ScalingFactor::ONE,
    ]
    .into_iter()
    .find(|f| f.scale(short) as u32 >= edge)
    .unwrap_or(ScalingFactor::ONE);
    let (sw, sh) = (factor.scale(header.width), factor.scale(header.height));
    if sw == 0 || sh == 0 {
        return None;
    }
    let format = PixelFormat::RGB;
    let pitch = sw * format.size();
    let mut out = TurboImage {
        pixels: vec![0u8; sh * pitch],
        width: sw,
        pitch,
        height: sh,
        format,
    };
    let mut de = Decompressor::new().ok()?;
    de.set_scaling_factor(factor).ok()?;
    de.decompress(bytes, out.as_deref_mut()).ok()?;
    let rgb = image::RgbImage::from_raw(sw as u32, sh as u32, out.pixels)?;
    let mut img = image::DynamicImage::ImageRgb8(rgb);
    if let Some(o) = orientation {
        img.apply_orientation(o);
    }
    let full_dims = Some((img.width() as f32, img.height() as f32));
    // 缩放档位是粗的（1/8 精度），尾差仍用一次小图 downscale 收敛；JPEG 无透明。
    let small = if img.width() > edge || img.height() > edge {
        img.thumbnail(edge, edge)
    } else {
        img
    };
    let mut buf = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, THUMB_JPEG_QUALITY)
        .encode_image(&small)
        .ok()?;
    if buf.is_empty() {
        return None;
    }
    Some(ThumbOut {
        bytes: buf,
        format: ImageFormat::Jpeg,
        full_dims,
    })
}

/// 后台线程跑：全解码一次（含 EXIF 朝向校正，对齐框架解码行为）→ 缩到 `edge` 内
/// → 重编码。调用方保证只在真需要缩小时进这里（小图/动图已在前台透传）。
fn make_thumb(bytes: Vec<u8>, edge: u32) -> Option<ThumbOut> {
    let reader = image::ImageReader::new(std::io::Cursor::new(&bytes))
        .with_guessed_format()
        .ok()?;
    let sniffed = reader.format()?;
    // JPEG 先走 turbo 缩放解码快速路径（省全分辨率 IDCT/内存带宽 + SIMD），
    // 失败或非 JPEG 回落通用全解码路径。
    if sniffed == image::ImageFormat::Jpeg
        && let Some(out) = make_thumb_turbo(&bytes, edge)
    {
        return Some(out);
    }
    let mut decoder = reader.into_decoder().ok()?;
    let orientation = decoder.orientation().ok();
    let mut img = image::DynamicImage::from_decoder(decoder).ok()?;
    if let Some(o) = orientation {
        img.apply_orientation(o);
    }
    let full_dims = Some((img.width() as f32, img.height() as f32));
    let small = img.thumbnail(edge, edge);
    let (w, h) = (small.width(), small.height());
    // 有透明通道的进 PNG，其余 JPEG（照片主体）。
    let to_png = matches!(sniffed, image::ImageFormat::Png) || small.color().has_alpha();
    let (format, bytes) = if to_png {
        let mut buf = Vec::new();
        image::codecs::png::PngEncoder::new(&mut buf)
            .write_image(small.as_bytes(), w, h, small.color().into())
            .ok()?;
        (ImageFormat::Png, buf)
    } else {
        let mut buf = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, THUMB_JPEG_QUALITY)
            .encode_image(&small)
            .ok()?;
        (ImageFormat::Jpeg, buf)
    };
    if bytes.is_empty() {
        return None;
    }
    Some(ThumbOut {
        bytes,
        format,
        full_dims,
    })
}

/// 缩略图拉取全流程（调用方在 `cx.spawn` 延续里调）：内存未命中后，
/// 先试磁盘缓存（命中即省一次 Actor 往返），未命中才取原图 → 按需后台
/// downscale → 顺手落盘（fire-and-forget，不挡回填）。
/// 动图（GIF/WebP）、免缩略图（`edge` 为空）、已够小的图直接透传原字节
/// （透传产物同样落盘：同 id 单文件，先到先得，与内存语义一致）。
pub(crate) async fn load_thumb(
    client: &BackendClient,
    id: &str,
    edge: Option<u32>,
) -> Option<ThumbOut> {
    if let Some(bytes) = thumb_disk::read(id).await {
        return process_bytes(&bytes, edge).await;
    }
    let bytes = fetch_bytes(client, id).await?;
    let out = process_bytes(&bytes, edge).await;
    if let Some(o) = out.as_ref() {
        thumb_disk::spawn_write(id.to_string(), o.bytes.clone(), o.format);
    }
    out
}

/// 对一份原图字节做缩略决策：动图透传、小图免重编码、大图后台 downscale。
/// 磁盘命中与 Actor 拉取走同一函数，结果一致。
async fn process_bytes(bytes: &[u8], edge: Option<u32>) -> Option<ThumbOut> {
    let sniffed = image::guess_format(bytes).ok()?;
    let passthrough_kind =
        edge.is_none() || matches!(sniffed, image::ImageFormat::Gif | image::ImageFormat::WebP);
    if passthrough_kind {
        let dims = image_dims(bytes);
        return kit_format(sniffed).map(|format| ThumbOut {
            bytes: bytes.to_vec(),
            format,
            full_dims: dims,
        });
    }
    let edge = edge.unwrap_or(u32::MAX);
    // 文件头尺寸已够小：免重编码透传（省一次 JPEG 编解码）。
    if let Some((w, h)) = image_dims(bytes)
        && w <= edge as f32
        && h <= edge as f32
    {
        return kit_format(sniffed).map(|format| ThumbOut {
            bytes: bytes.to_vec(),
            format,
            full_dims: Some((w, h)),
        });
    }
    debug!("thumb downscale: bytes={} edge={edge}", bytes.len());
    let owned = bytes.to_vec();
    tokio_handle()
        .spawn_blocking(move || make_thumb(owned, edge))
        .await
        .ok()?
}

/// 回填分发：在前台执行器上写各等待者状态、按卡批量通知。
/// 目标 entity 已销毁（翻页）则跳过——天然取消晚到的回填。
fn dispatch(id: &str, full: bool, outcome: Option<CachedImage>, cx: &mut App) {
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
    debug!("image ready: id={id} full={full} waiters={}", waiters.len());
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
                    owner_weaks.entry(entity.entity_id()).or_insert(owner);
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
    for (eid, owner) in owner_weaks {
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
pub(crate) fn finish_thumb(id: String, out: Option<ThumbOut>, cx: &mut App) {
    let outcome = out.map(|o| {
        let dims = o.full_dims;
        let image = Arc::new(Image {
            format: o.format,
            id: stable_image_id(&id, o.bytes.len(), false),
            bytes: o.bytes,
        });
        store_thumb(id.clone(), image.clone(), dims);
        (image, dims)
    });
    if outcome.is_none() {
        debug!("thumb failed: id={id}");
    }
    dispatch(&id, false, outcome, cx);
}

/// 原图（灯箱）拉取完成后的回填入口：只做文件头尺寸解析，全量解码留给框架
/// 的资产线程（单次、后台），避免双重全解码。
pub(crate) fn finish_full(id: String, bytes: Option<Vec<u8>>, cx: &mut App) {
    let outcome = bytes.and_then(|b| {
        let sniffed = image::guess_format(&b).ok()?;
        let dims = image_dims(&b);
        let image = Arc::new(Image {
            format: kit_format(sniffed)?,
            id: stable_image_id(&id, b.len(), true),
            bytes: b,
        });
        store_full(id.clone(), image.clone(), dims);
        Some((image, dims))
    });
    if outcome.is_none() {
        debug!("full image failed: id={id}");
    }
    dispatch(&id, true, outcome, cx);
}

/// 首查缩略图缓存（命中即复用同一 `Arc`，框架侧纹理缓存随之命中）。
pub(crate) fn lookup_thumb(id: &str) -> Option<CachedImage> {
    let hit = cached_thumb(id);
    if hit.is_some() {
        debug!("thumb cache hit: {id}");
    }
    hit
}

/// 首查原图缓存（灯箱用）。
pub(crate) fn lookup_full(id: &str) -> Option<CachedImage> {
    let hit = cached_full(id);
    if hit.is_some() {
        debug!("full image cache hit: {id}");
    }
    hit
}
