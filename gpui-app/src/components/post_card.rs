//! 帖子卡片：`PostInfo` -> 展示 + 单卡操作。
//!
//! 覆盖：头像（先查 LRU 缓存，未命中异步加载，失败回退用户名首字母）、用户名、时间 + id、
//! 富文本正文（链接/@/话题/表情行内图，见 `rich_text`）、转发框、
//! 图片行（单图大展示高度自适应/上限截中间，多图等比方块 + LIVE/播放角标 + `+N`；
//! 绘制溢出由定尺寸父盒 `overflow_hidden` 收敛，卡片高度跟随内容）。
//! 操作：重备份 / 原文外链 / 删除（内联二次确认：取消/浅层/深层，
//! 对标 Tauri 版删除对话框）；删除成功经 `on_deleted` 回调刷新列表。

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use chrono::Local;

use gpui_kit::component::Sizable as _;
use gpui_kit::component::StyledExt as _;
use gpui_kit::component::avatar::Avatar;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::group_box::{GroupBox, GroupBoxVariants as _};
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::{AppContext as _, *};
use gpui_kit_assets::IconName;
use image::GenericImageView as _;
use tracing::{debug, error, info};
use weiback::core::task::{AttachedImage, DeletePostOptions, PostInfo};

use crate::backend::{BackendClient, notify_error, notify_success};
use crate::components::image_cache::{cached_image, store_image};
use crate::components::rich_text::{self, EMOJI_PX};

/// 卡片宽度上下限（瀑布流列内全宽，列宽由等分决定，卡片只守上下限）。
/// 列数公式见 explorer 的 `column_count`，与这里的 MIN/GAP 配对。
pub const CARD_MIN_WIDTH_PX: f32 = 320.0;
pub const CARD_MAX_WIDTH_PX: f32 = 520.0;
pub const CARD_GRID_GAP_PX: f32 = 12.0;

/// 缩略图边长（与 Tauri 版一致）。
const THUMBNAIL_PX: f32 = 70.0;
/// 单图展示高度：宽度占满卡片列，高度固定截取中间一段（见 `render_single`）。
const SINGLE_IMAGE_H_PX: f32 = 300.0;
/// 头像直径。
const AVATAR_PX: f32 = 36.0;

static IMAGE_ID: AtomicU64 = AtomicU64::new(1);

/// 后端 blob 字节 -> 可渲染图片（只做魔数嗅探，解码交给框架的图片缓存）。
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

/// 原图字节 ->（可渲染图片，自然尺寸）：灯箱缩放计算用，一次性解码。
fn decode_image_full(bytes: Vec<u8>) -> Option<(Arc<Image>, (f32, f32))> {
    let dims = image::load_from_memory(&bytes).ok().map(|d| {
        let (w, h) = d.dimensions();
        (w as f32, h as f32)
    })?;
    decode_image(bytes).map(|image| (image, dims))
}

/// 文件头解析自然尺寸（不做全图解码，便宜；单图盒自适应高度与缓存回填用）。
fn image_dims(bytes: &[u8]) -> Option<(f32, f32)> {
    image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?
        .into_dimensions()
        .ok()
        .map(|(w, h)| (w as f32, h as f32))
}

pub(crate) fn attached_id(image: &AttachedImage) -> &str {
    match image {
        AttachedImage::LivePhoto { id, .. }
        | AttachedImage::VideoCover { id, .. }
        | AttachedImage::ArticleCover { id, .. }
        | AttachedImage::Normal { id } => id,
    }
}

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
    pub fn new(blob_id: Option<String>, size_px: f32, cx: &mut Context<Self>) -> Self {
        let (state, natural) = match blob_id {
            None => (ImageLoad::Failed, None),
            Some(id) => {
                if let Some((image, dims)) = cached_image(&id) {
                    debug!("image cache hit: {id}");
                    (ImageLoad::Loaded(image), dims)
                } else {
                    let client: BackendClient = cx.read_global(|c: &BackendClient, _| c.clone());
                    cx.spawn(async move |weak, cx| {
                        let (state, natural) = match client.get_picture_blob(id.clone()).await {
                            Ok(Some(bytes)) => {
                                let dims = image_dims(&bytes);
                                match decode_image(bytes) {
                                    Some(image) => {
                                        store_image(id, image.clone(), dims);
                                        (ImageLoad::Loaded(image), dims)
                                    }
                                    None => (ImageLoad::Failed, None),
                                }
                            }
                            _ => (ImageLoad::Failed, None),
                        };
                        cx.update(|cx| {
                            weak.update(cx, |v, cx| {
                                v.state = state;
                                v.natural = natural;
                                cx.notify();
                            })
                            .ok();
                        });
                    })
                    .detach();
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

    /// 原图加载（灯箱用）：同时解码自然尺寸供缩放计算，尺寸回填缓存。
    pub fn new_full(blob_id: String, cx: &mut Context<Self>) -> Self {
        if let Some((image, dims)) = cached_image(&blob_id) {
            debug!("image cache hit (full): {blob_id}");
            // 缓存里已有图：缺尺寸才解码一次并回填。
            let natural = match dims {
                Some(d) => Some(d),
                None => {
                    let d = image.bytes.as_slice();
                    let d = image::load_from_memory(d).ok().map(|img| {
                        let (w, h) = img.dimensions();
                        (w as f32, h as f32)
                    });
                    if let Some(d) = d {
                        store_image(blob_id, image.clone(), Some(d));
                    }
                    d
                }
            };
            return Self {
                state: ImageLoad::Loaded(image),
                size_px: 0.0,
                natural,
            };
        }
        let client: BackendClient = cx.read_global(|c: &BackendClient, _| c.clone());
        cx.spawn(async move |weak, cx| {
            let (state, natural) = match client.get_picture_blob(blob_id.clone()).await {
                Ok(Some(bytes)) => match decode_image_full(bytes) {
                    Some((image, dims)) => {
                        store_image(blob_id, image.clone(), Some(dims));
                        (ImageLoad::Loaded(image), Some(dims))
                    }
                    None => (ImageLoad::Failed, None),
                },
                _ => (ImageLoad::Failed, None),
            };
            cx.update(|cx| {
                weak.update(cx, |v, cx| {
                    v.state = state;
                    v.natural = natural;
                    cx.notify();
                })
                .ok();
            });
        })
        .detach();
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
    fn render_image(&self) -> AnyElement {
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

    /// 单图展示：宽占满列、高跟随内容（上限截中间）。
    ///
    /// `img` 只定高、宽按原比例推导，居中后双向溢出由父盒裁掉；
    /// 小图按自然高度 1:1 显示（盒子同步收窄，不留大片灰底），
    /// 超高/超宽只取中间一段。
    fn render_single(&self) -> AnyElement {
        // 自然高度未知（加载中/失败）时先按上限占位，成图后按实际调整。
        let h = px(self
            .natural
            .map(|(_, h)| h.min(SINGLE_IMAGE_H_PX))
            .unwrap_or(SINGLE_IMAGE_H_PX));
        match &self.state {
            ImageLoad::Loaded(image) => div()
                .w_full()
                .h(h)
                .overflow_hidden()
                .rounded_md()
                .bg(gray())
                .flex()
                .items_center()
                .justify_center()
                .child(img(ImageSource::Image(image.clone())).h(h))
                .into_any_element(),
            ImageLoad::Loading => div()
                .w_full()
                .h(h)
                .rounded_md()
                .bg(gray())
                .into_any_element(),
            ImageLoad::Failed => div()
                .w_full()
                .h(h)
                .rounded_md()
                .flex()
                .items_center()
                .justify_center()
                .bg(gray())
                .child(div().text_xs().child("无图"))
                .into_any_element(),
        }
    }

    /// 行内表情：成图则按行内尺寸渲染，否则回退原文（对标 Tauri `Emoji`）。
    pub(crate) fn render_emoji(&self, fallback: &str, size_px: f32) -> AnyElement {
        match &self.state {
            ImageLoad::Loaded(image) => img(ImageSource::Image(image.clone()))
                .w(px(size_px))
                .h(px(size_px))
                .into_any_element(),
            _ => div().child(fallback.to_string()).into_any_element(),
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

/// 短时间展示：本地时区 `YYYY-MM-DD HH:MM`（对标 Tauri 版 `toLocaleString`）。
fn short_time(post: &weiback::models::Post) -> String {
    post.created_at
        .with_timezone(&Local)
        .format("%Y-%m-%d %H:%M")
        .to_string()
}

/// 删除成功后刷新列表：父视图传入（弱引用调回刷新当前页）。
pub type OnDeleted = Rc<dyn Fn(WeakEntity<PostCardView>, gpui_kit::AnyWindowHandle, &mut App)>;
/// 缩略图 / 内嵌图点击：父视图打开灯箱。
pub type OnImage = Rc<dyn Fn(AttachedImage, gpui_kit::AnyWindowHandle, &mut App)>;
/// 展开全文点击：父视图打开预览弹窗。
pub type OnPreview = Rc<dyn Fn(WeakEntity<PostCardView>, gpui_kit::AnyWindowHandle, &mut App)>;

/// 一张帖子卡片（展示 + 单卡操作，图片与表情为子 Entity）。
pub struct PostCardView {
    info: PostInfo,
    avatar: Entity<AsyncImage>,
    images: Vec<(AttachedImage, Entity<AsyncImage>)>,
    /// 表情 `image_id → Entity`（`emoji_map` 去重后建，渲染时查）。
    emojis: HashMap<String, Entity<AsyncImage>>,
    max_images: usize,
    /// 展开模式：全文 + 全部图片（预览弹窗用）；收起为截断预览。
    expanded: bool,
    confirm_delete: bool,
    on_deleted: Option<OnDeleted>,
    on_image: Option<OnImage>,
    on_preview: Option<OnPreview>,
}

impl PostCardView {
    pub fn new(
        info: PostInfo,
        max_images: usize,
        cx: &mut Context<Self>,
        on_deleted: Option<OnDeleted>,
    ) -> Self {
        let avatar = cx.new(|cx| AsyncImage::new(info.avatar_id.clone(), AVATAR_PX, cx));
        let images = info
            .standalone_pics
            .iter()
            .map(|image| {
                let id = attached_id(image).to_string();
                let entity = cx.new(|cx| AsyncImage::new(Some(id), THUMBNAIL_PX, cx));
                (image.clone(), entity)
            })
            .collect();
        let mut emoji_ids: Vec<&String> = info.emoji_map.values().collect();
        emoji_ids.sort();
        emoji_ids.dedup();
        let emojis = emoji_ids
            .into_iter()
            .map(|id| {
                let entity = cx.new(|cx| AsyncImage::new(Some(id.clone()), EMOJI_PX, cx));
                (id.clone(), entity)
            })
            .collect();
        Self {
            info,
            avatar,
            images,
            emojis,
            max_images,
            expanded: false,
            confirm_delete: false,
            on_deleted,
            on_image: None,
            on_preview: None,
        }
    }

    /// 切换展开模式（预览弹窗创建后调用，首绘前无需 notify 也可）。
    pub fn set_expanded(&mut self, expanded: bool) {
        self.expanded = expanded;
    }

    /// 设置图片点击回调（缩略图 + 内嵌图 → 灯箱）。
    pub fn set_on_image(&mut self, cb: OnImage) {
        self.on_image = Some(cb);
    }

    /// 设置展开全文回调（→ 预览弹窗）。
    pub fn set_on_preview(&mut self, cb: OnPreview) {
        self.on_preview = Some(cb);
    }

    /// 卡片正文（读 `info` 克隆，预览弹窗创建展开卡时用）。
    pub(crate) fn post_info(&self) -> PostInfo {
        self.info.clone()
    }

    /// 重备份按钮逻辑：单帖入队。闭包里只调它。
    fn rebackup(view: &Entity<Self>, wh: gpui_kit::AnyWindowHandle, cx: &mut App) {
        let id = view.read(cx).info.post.id;
        let client: BackendClient = cx.read_global(|c: &BackendClient, _| c.clone());
        cx.spawn(async move |cx| {
            let result = client.rebackup_post(id).await;
            cx.update(|cx| {
                let _ = wh.update(cx, |_, window, cx| match &result {
                    Ok(()) => {
                        info!("post rebackup enqueued: id={id}");
                        notify_success(window, cx, "已加入重新备份队列")
                    }
                    Err(e) => {
                        error!("post rebackup failed to start: {e}");
                        notify_error(window, cx, "重新备份失败", e)
                    }
                });
            });
        })
        .detach();
    }

    /// 删除确认（浅层/深层）逻辑。闭包里只调它。
    fn delete_post(&mut self, deep: bool, wh: gpui_kit::AnyWindowHandle, cx: &mut Context<Self>) {
        let id = self.info.post.id;
        let client: BackendClient = cx.read_global(|c: &BackendClient, _| c.clone());
        self.confirm_delete = false;
        cx.notify();
        let weak = cx.entity().downgrade();
        let on_deleted = self.on_deleted.clone();
        cx.spawn(async move |_, cx| {
            let result = client.delete_post(DeletePostOptions { id, deep }).await;
            cx.update(|cx| {
                let _ = wh.update(cx, |_, window, cx| match &result {
                    Ok(()) => {
                        info!("post deleted: id={id} deep={deep}");
                        notify_success(window, cx, "帖子已删除");
                        if let Some(cb) = on_deleted {
                            cb(weak, wh, cx);
                        }
                    }
                    Err(e) => {
                        error!("delete post failed: {e}");
                        notify_error(window, cx, "删除失败", e)
                    }
                });
            });
        })
        .detach();
    }

    fn render_header(&self, cx: &mut Context<Self>) -> AnyElement {
        let post = &self.info.post;
        let name = post
            .user
            .as_ref()
            .map(|u| u.screen_name.clone())
            .unwrap_or_else(|| "未知用户".to_string());
        let avatar_el: AnyElement = match &self.avatar.read(cx).state {
            ImageLoad::Loaded(image) => Avatar::new()
                .src(ImageSource::Image(image.clone()))
                .name(name.clone())
                .into_any_element(),
            _ => Avatar::new().name(name.clone()).into_any_element(),
        };
        h_flex()
            .gap_2()
            .items_center()
            .flex_1()
            .min_w_0()
            .child(avatar_el)
            .child(
                v_flex()
                    .min_w_0()
                    .child(div().text_sm().font_bold().truncate().child(name))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(div().text_xs().child(short_time(post)))
                            .child(
                                div()
                                    .text_xs()
                                    .truncate()
                                    .child(format!("id: {}", post.idstr)),
                            ),
                    ),
            )
            .into_any_element()
    }

    /// 头部右侧操作：重备份 / 原文外链 / 删除（对标 Tauri 版卡片头部）。
    fn render_actions(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let view = cx.entity();
        let wh = window.window_handle();
        let post = &self.info.post;
        let mut row = h_flex().gap_1().items_center().flex_shrink_0();
        if !post.idstr.is_empty() {
            let v = view.clone();
            row = row.child(
                Button::new(("rebackup-post", post.id as u64))
                    .ghost()
                    .icon(Icon::new(IconName::RefreshCw).small())
                    .on_click(move |_, _, cx: &mut App| {
                        Self::rebackup(&v, wh, cx);
                    }),
            );
        }
        if let Some(uid) = post.user.as_ref().map(|u| u.id)
            && !post.idstr.is_empty()
        {
            let idstr = post.idstr.clone();
            row = row.child(
                Button::new(("open-post", post.id as u64))
                    .ghost()
                    .icon(Icon::new(IconName::ExternalLink).small())
                    .on_click(move |_, _, cx: &mut App| {
                        cx.open_url(&format!("https://weibo.com/{uid}/{idstr}"));
                    }),
            );
        }
        if !post.idstr.is_empty() {
            let v = view.clone();
            row = row.child(
                Button::new(("delete-post", post.id as u64))
                    .ghost()
                    .icon(Icon::new(IconName::Trash).small())
                    .on_click(move |_, _, cx: &mut App| {
                        v.update(cx, |v, cx| {
                            v.confirm_delete = true;
                            cx.notify();
                        });
                    }),
            );
        }
        if self.on_preview.is_some() && !self.expanded {
            let v = view.clone();
            row = row.child(
                Button::new(("expand-post", post.id as u64))
                    .ghost()
                    .icon(Icon::new(IconName::Expand).small())
                    .on_click(move |_, window, cx: &mut App| {
                        let weak = v.downgrade();
                        if let Some(cb) = v.read(cx).on_preview.clone() {
                            cb(weak, window.window_handle(), cx);
                        }
                    }),
            );
        }
        row.into_any_element()
    }

    /// 删除二次确认行（取消/浅层/深层，文案对标 Tauri 版删除对话框）。
    fn render_delete_confirm(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let view = cx.entity();
        let wh = window.window_handle();
        let id = self.info.post.id;
        let is_retweet = self.info.post.retweeted_status.is_some();
        let cancel_view = view.clone();
        let shallow_view = view.clone();
        let deep_view = view.clone();
        v_flex()
            .gap_2()
            .child(div().text_sm().font_bold().child("确认删除"))
            .child(div().text_sm().child(if is_retweet {
                "这是一条转发帖。深层删除会同时删除原帖及所有转发；浅层删除只会删除这条转发并将其从收藏中移除。删除后无法撤回。"
            } else {
                "深层删除会删除这条帖子及所有转发；浅层删除只会删除这条帖子（如果无转发）。删除后无法撤回。"
            }))
            .child(
                h_flex()
                    .gap_2()
                    .justify_end()
                    .child(
                        Button::new(("delete-cancel", id as u64))
                            .ghost()
                            .label("取消")
                            .on_click(move |_, _, cx: &mut App| {
                                cancel_view.update(cx, |v, cx| {
                                    v.confirm_delete = false;
                                    cx.notify();
                                });
                            }),
                    )
                    .child(
                        Button::new(("delete-shallow", id as u64))
                            .label("浅层删除")
                            .on_click(move |_, _, cx: &mut App| {
                                shallow_view.update(cx, |v, cx| {
                                    v.delete_post(false, wh, cx)
                                });
                            }),
                    )
                    .child(
                        Button::new(("delete-deep", id as u64))
                            .danger()
                            .label("深层删除")
                            .on_click(move |_, _, cx: &mut App| {
                                deep_view.update(cx, |v, cx| v.delete_post(true, wh, cx));
                            }),
                    ),
            )
            .into_any_element()
    }

    fn render_thumbnails(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let wh = window.window_handle();
        let on_image = self.on_image.clone();
        // 点击缩略图 → 灯箱；无回调时保持纯展示。
        let clickable = |id: String, image: &AttachedImage, inner: AnyElement| match &on_image {
            Some(cb) => {
                let cb = cb.clone();
                let image = image.clone();
                div()
                    .id(id)
                    .cursor_pointer()
                    .on_click(move |_, _, cx: &mut App| {
                        cb(image.clone(), wh, cx);
                    })
                    .child(inner)
                    .into_any_element()
            }
            None => inner,
        };
        let article = self
            .images
            .iter()
            .find(|(image, _)| matches!(image, AttachedImage::ArticleCover { .. }));
        if let Some((AttachedImage::ArticleCover { title, .. }, entity)) = article {
            return v_flex()
                .gap_1()
                .child(div().text_sm().child(format!("文章：{title}")))
                .child(entity.read(cx).render_image())
                .into_any_element();
        }
        let shown: Vec<_> = if self.expanded {
            self.images.iter().collect()
        } else {
            self.images.iter().take(self.max_images).collect()
        };
        let remaining = self.images.len().saturating_sub(shown.len());
        // 单图大展示（宽占满、高截中间），多图保持等比方块并排。
        if self.images.len() == 1
            && let Some((image, entity)) = shown.first()
        {
            let el_id = format!("card-single-{}", attached_id(image));
            let mut cell =
                v_flex()
                    .gap_1()
                    .child(clickable(el_id, image, entity.read(cx).render_single()));
            match image {
                AttachedImage::LivePhoto { .. } => {
                    cell = cell.child(div().text_xs().child("LIVE"));
                }
                AttachedImage::VideoCover { .. } => {
                    cell = cell.child(div().text_xs().child("▶ 播放"));
                }
                _ => {}
            }
            return cell.into_any_element();
        }
        let mut row = h_flex().gap_2().flex_wrap();
        for (image, entity) in shown {
            // 附图 id 全局唯一（后端 blob 键），直接做元素 id。
            let el_id = format!("card-thumb-{}", attached_id(image));
            let mut cell =
                v_flex()
                    .gap_1()
                    .child(clickable(el_id, image, entity.read(cx).render_image()));
            match image {
                AttachedImage::LivePhoto { .. } => {
                    cell = cell.child(div().text_xs().child("LIVE"));
                }
                AttachedImage::VideoCover { .. } => {
                    cell = cell.child(div().text_xs().child("▶ 播放"));
                }
                _ => {}
            }
            row = row.child(cell);
        }
        if remaining > 0 {
            row = row.child(
                div()
                    .w(px(THUMBNAIL_PX))
                    .h(px(THUMBNAIL_PX))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_md()
                    .bg(rgb(0x222222))
                    .text_color(rgb(0xffffff))
                    .child(format!("+{remaining}")),
            );
        }
        row.into_any_element()
    }
}

impl Render for PostCardView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut body = v_flex().gap_2().child(
            h_flex()
                .w_full()
                .gap_2()
                .items_start()
                .justify_between()
                .child(self.render_header(cx))
                .child(self.render_actions(window, cx)),
        );
        if self.confirm_delete {
            body = body.child(self.render_delete_confirm(window, cx));
        }
        // 展开模式（预览弹窗）显示全文，否则截断预览。
        let text_el = if self.expanded {
            rich_text::render_full(
                &self.info.post.text,
                &self.info.emoji_map,
                self.info.post.url_struct.as_ref(),
                &self.info.inline_map,
                &self.emojis,
                self.on_image.clone(),
                cx,
            )
        } else {
            rich_text::render_preview(
                &self.info.post.text,
                &self.info.emoji_map,
                self.info.post.url_struct.as_ref(),
                &self.info.inline_map,
                &self.emojis,
                self.on_image.clone(),
                cx,
            )
        };
        body = body.child(div().text_sm().child(text_el));
        let mut card = GroupBox::new()
            .outline()
            .w_full()
            .min_w(px(CARD_MIN_WIDTH_PX))
            .max_w(px(CARD_MAX_WIDTH_PX))
            .child(body);
        if let Some(retweeted) = &self.info.post.retweeted_status {
            let name = retweeted
                .user
                .as_ref()
                .map(|u| u.screen_name.clone())
                .unwrap_or_else(|| "未知用户".to_string());
            let rt_el = if self.expanded {
                rich_text::render_full(
                    &retweeted.text,
                    &self.info.emoji_map,
                    retweeted.url_struct.as_ref(),
                    &self.info.inline_map,
                    &self.emojis,
                    self.on_image.clone(),
                    cx,
                )
            } else {
                rich_text::render_preview(
                    &retweeted.text,
                    &self.info.emoji_map,
                    retweeted.url_struct.as_ref(),
                    &self.info.inline_map,
                    &self.emojis,
                    self.on_image.clone(),
                    cx,
                )
            };
            card = card.child(
                GroupBox::new()
                    .title(format!("@{name}"))
                    .child(div().text_sm().child(rt_el)),
            );
        }
        if !self.images.is_empty() {
            card = card.child(self.render_thumbnails(window, cx));
        }
        card.into_any_element()
    }
}
