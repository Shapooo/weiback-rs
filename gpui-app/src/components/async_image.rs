//! 异步图片 Entity：显式三态机（加载中 / 成图 / 失败）+ 占位/成图两种渲染。
//!
//! 本模块与 [`crate::components::image_loader`]（去重 + 分发中枢）、
//! [`crate::components::image_cache`]（内存 LRU）、[`crate::components::thumb_disk`]
//! （磁盘缓存）共同构成图片管线，内部互引，对外只暴露本 crate 的渲染接口。
//!
//! 本模块只负责：按需发起拉取、持有状态、渲染。**不认识任何页面或卡片**：
//! 图就绪后怎么刷新由宿主通过 [`ImageLoadObserver`] 决定（卡片合并成一次尾缘刷新，
//! 灯箱/独立头像直接通知自己）。
//!
//! 对外最小接口：[`AsyncImage::is_loaded`]、[`AsyncImage::loaded_image`]、
//! [`AsyncImage::render_image`]（缩略图）、[`AsyncImage::render_full`]（灯箱原图）。
//! 调用方不得直接读内部状态（状态含义只在本模块内解释）。

use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::{AppContext as _, *};

use crate::backend::BackendClient;
use crate::components::image_cache::CachedImage;
use crate::components::image_loader::{
    ImageLoadObserver, THUMB_EDGE_AVATAR, THUMB_EDGE_CONTENT, fetch_bytes, finish_full, finish_thumb,
    load_thumb, lookup_full, lookup_thumb, subscribe_full, subscribe_thumb,
};
use crate::components::rich_text::EMOJI_PX;

/// 卡片内缩略图边长（显示尺寸，与 Tauri 版一致）。
pub const THUMB_PX: f32 = 70.0;
/// 头像直径。
pub const AVATAR_PX: f32 = 36.0;

enum ImageLoad {
    Loading,
    Loaded(Arc<Image>),
    Failed,
}

/// 一张异步图片：先查全局 LRU（见 `image_cache`），未命中才经 Actor 拉取 blob。
/// 状态机驱动占位/成图/失败三种渲染；命中缓存的图片跨卡片共享同一 `Arc`，
/// 框架侧 GPU 纹理缓存也随之命中。
pub struct AsyncImage {
    state: ImageLoad,
    size_px: f32,
    /// 原图自然尺寸（缩略图经文件头解析，灯箱经全量解码；单图盒自适应与缩放计算用）。
    natural: Option<(f32, f32)>,
}

impl AsyncImage {
    /// 缩略图加载：`edge` 为显示尺寸 2x 的 downscale 目标（hidpi），`None` 表示免
    /// downscale 直接透传（表情本就 KB 级）。去重与批量刷新见 `image_loader`。
    pub fn new(
        blob_id: Option<String>,
        size_px: f32,
        edge: Option<u32>,
        owner: Option<Rc<dyn ImageLoadObserver>>,
        cx: &mut Context<Self>,
    ) -> Self {
        let (state, natural) = match blob_id {
            None => (ImageLoad::Failed, None),
            Some(id) => {
                if let Some((image, dims)) = lookup_thumb(&id) {
                    (ImageLoad::Loaded(image), dims)
                } else if subscribe_thumb(id.clone(), cx.entity().downgrade(), owner) {
                    // 首个请求者：起拉取；后到者在中枢挂等待，分发时一并回填。
                    let client: BackendClient = cx.read_global(|c: &BackendClient, _| c.clone());
                    cx.spawn(async move |_, cx| {
                        let out = load_thumb(&client, &id, edge).await;
                        cx.update(|cx| finish_thumb(id, out, cx));
                    })
                    .detach();
                    (ImageLoad::Loading, None)
                } else {
                    (ImageLoad::Loading, None)
                }
            }
        };
        Self {
            state,
            size_px,
            natural,
        }
    }

    /// 独立头像加载（无所属卡片，完成时直接通知本 entity；
    /// 与卡片头像同一档位、共用缩略图缓存）。
    pub fn new_avatar_single(blob_id: Option<String>, cx: &mut Context<Self>) -> Self {
        Self::new(blob_id, AVATAR_PX, Some(THUMB_EDGE_AVATAR), None, cx)
    }

    /// 内容缩略图加载（`edge` 固定，见 [`THUMB_EDGE_CONTENT`]）。
    pub fn new_thumb(
        blob_id: Option<String>,
        owner: Rc<dyn ImageLoadObserver>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::new(
            blob_id,
            THUMB_PX,
            Some(THUMB_EDGE_CONTENT),
            Some(owner),
            cx,
        )
    }

    /// 表情加载：本就 KB 级，免 downscale 直接透传。
    pub fn new_emoji(
        blob_id: Option<String>,
        owner: Rc<dyn ImageLoadObserver>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::new(blob_id, EMOJI_PX, None, Some(owner), cx)
    }

    /// 是否已加载成图（角标叠加、头像直显的判定依据）。
    pub(crate) fn is_loaded(&self) -> bool {
        matches!(self.state, ImageLoad::Loaded(_))
    }

    /// 中枢回填入口：只写状态不通知，由所属卡片批量刷新（见 `image_loader`）。
    pub(crate) fn apply_outcome(&mut self, outcome: Option<&CachedImage>) {
        match outcome {
            Some((image, dims)) => {
                self.state = ImageLoad::Loaded(image.clone());
                self.natural = *dims;
            }
            None => {
                self.state = ImageLoad::Failed;
                self.natural = None;
            }
        }
    }

    /// 原图加载（灯箱用）：只解析文件头尺寸，全量解码留给框架资产线程（单次、后台）。
    pub fn new_full(blob_id: String, cx: &mut Context<Self>) -> Self {
        if let Some((image, dims)) = lookup_full(&blob_id) {
            return Self {
                state: ImageLoad::Loaded(image),
                size_px: 0.0,
                natural: dims,
            };
        }
        if subscribe_full(blob_id.clone(), cx.entity().downgrade()) {
            let client: BackendClient = cx.read_global(|c: &BackendClient, _| c.clone());
            cx.spawn(async move |_, cx| {
                let bytes = fetch_bytes(&client, &blob_id).await;
                cx.update(|cx| finish_full(blob_id, bytes, cx));
            })
            .detach();
        }
        Self {
            state: ImageLoad::Loading,
            size_px: 0.0,
            natural: None,
        }
    }

    /// 方块缩略图（多图）：固定盒 + 真裁剪。
    ///
    /// 框架 `img` 的 `Cover` 只算绘制矩形、不裁剪（绘制会溢出布局边界，
    /// 超高图因此画到卡片外面）；父盒定尺寸 + `overflow_hidden` 才真正截取中间。
    pub(crate) fn render_image(&self) -> AnyElement {
        let px_size = px(self.size_px);
        match &self.state {
            ImageLoad::Loaded(image) => div()
                .w(px_size)
                .h(px_size)
                .overflow_hidden()
                .rounded_md()
                .flex()
                .items_center()
                .justify_center()
                .child(
                    img(ImageSource::Image(image.clone()))
                        .w(px_size)
                        .h(px_size)
                        .object_fit(ObjectFit::Cover),
                )
                .into_any_element(),
            ImageLoad::Loading => div()
                .w(px_size)
                .h(px_size)
                .rounded_md()
                .bg(gray())
                .into_any_element(),
            ImageLoad::Failed => div()
                .w(px_size)
                .h(px_size)
                .rounded_md()
                .flex()
                .items_center()
                .justify_center()
                .bg(gray())
                .child(div().text_xs().child("无图"))
                .into_any_element(),
        }
    }

    /// 成图返回可渲染图片，否则 `None`（行内表情插件用；
    /// 加载中 / 失败时调用方回退显示原文）。
    pub(crate) fn loaded_image(&self) -> Option<Arc<Image>> {
        match &self.state {
            ImageLoad::Loaded(image) => Some(image.clone()),
            _ => None,
        }
    }

    /// 原图渲染（灯箱用）：按自然尺寸适配 `max` 盒，再乘缩放倍数。
    pub(crate) fn render_full(&self, max_w: f32, max_h: f32, scale: f32) -> AnyElement {
        match &self.state {
            ImageLoad::Loaded(image) => {
                let (w, h) = self.natural.unwrap_or((max_w, max_h));
                // 只缩小不放大（对标浏览器 `max-width/height` 行为），缩放另乘。
                let fit = (max_w / w).min(max_h / h).min(1.0) * scale;
                img(ImageSource::Image(image.clone()))
                    .w(px(w * fit))
                    .h(px(h * fit))
                    .into_any_element()
            }
            ImageLoad::Loading => div()
                .text_color(rgb(0xffffff))
                .child("加载中…")
                .into_any_element(),
            ImageLoad::Failed => div()
                .text_color(rgb(0xffffff))
                .child("图片加载失败")
                .into_any_element(),
        }
    }
}

fn gray() -> Hsla {
    rgb(0x888888).into()
}
