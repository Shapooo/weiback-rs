//! 帖子卡片 MVP：`PostInfo` -> 纯展示卡片。
//!
//! 覆盖：头像（异步加载，失败回退用户名首字母）、用户名、时间 + id、
//! 纯文本正文、转发框、缩略图行（异步加载 + LIVE/播放角标 + `+N`）。
//!
//! 未做（后续步骤）：富文本（链接/@/话题/emoji 内联图）、操作按钮
//! （重备份/原文/删除）、全文预览、大图、转发原图。

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use gpui_kit::component::StyledExt as _;
use gpui_kit::component::avatar::Avatar;
use gpui_kit::component::group_box::{GroupBox, GroupBoxVariants as _};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::{AppContext as _, *};
use weiback::core::task::{AttachedImage, PostInfo};

use crate::backend::BackendClient;

/// 卡片宽度上下限：宫格子项 `w(MIN) + flex_auto + min/max`，
/// 列数与宽度全部由 flex 换行自动决定——加宽先撑满到 MAX 再加列
/// （宽度回落），变窄先缩到 MIN 再减列（宽度回升）。
/// MIN/MAX 间有 200px 余量，保证 n≥2 时按份宽度恒 ≤MAX，无死区。
pub const CARD_MIN_WIDTH_PX: f32 = 320.0;
pub const CARD_MAX_WIDTH_PX: f32 = 520.0;

/// 缩略图边长（与 Tauri 版一致）。
const THUMBNAIL_PX: f32 = 70.0;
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

fn attached_id(image: &AttachedImage) -> &str {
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

/// 一张异步图片：创建即经 Actor 拉取 blob，状态机驱动占位/成图/失败三种渲染。
pub struct AsyncImage {
    state: ImageLoad,
    size_px: f32,
}

impl AsyncImage {
    pub fn new(blob_id: Option<String>, size_px: f32, cx: &mut Context<Self>) -> Self {
        let state = match blob_id {
            None => ImageLoad::Failed,
            Some(id) => {
                let client: BackendClient = cx.read_global(|c: &BackendClient, _| c.clone());
                cx.spawn(async move |weak, cx| {
                    let loaded = match client.get_picture_blob(id).await {
                        Ok(Some(bytes)) => decode_image(bytes).map(ImageLoad::Loaded),
                        _ => None,
                    }
                    .unwrap_or(ImageLoad::Failed);
                    cx.update(|cx| {
                        weak.update(cx, |v, cx| {
                            v.state = loaded;
                            cx.notify();
                        })
                        .ok();
                    });
                })
                .detach();
                ImageLoad::Loading
            }
        };
        Self { state, size_px }
    }

    fn render_image(&self) -> AnyElement {
        let px_size = px(self.size_px);
        match &self.state {
            ImageLoad::Loaded(image) => img(ImageSource::Image(image.clone()))
                .w(px_size)
                .h(px_size)
                .object_fit(ObjectFit::Cover)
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
}

fn gray() -> Hsla {
    rgb(0x888888).into()
}

/// 短时间展示（MVP：RFC3339 截断，后续按本地时区精修）。
fn short_time(post: &weiback::models::Post) -> String {
    post.created_at
        .to_rfc3339()
        .replace('T', " ")
        .chars()
        .take(16)
        .collect()
}

/// 一张帖子卡片（展示态 Entity，图片为子 Entity）。
pub struct PostCardView {
    info: PostInfo,
    avatar: Entity<AsyncImage>,
    images: Vec<(AttachedImage, Entity<AsyncImage>)>,
    max_images: usize,
}

impl PostCardView {
    pub fn new(
        info: PostInfo,
        max_images: usize,
        _window: &mut Window,
        cx: &mut Context<Self>,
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
        Self {
            info,
            avatar,
            images,
            max_images,
        }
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
            .child(avatar_el)
            .child(
                v_flex()
                    .child(div().text_sm().font_bold().child(name))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(div().text_xs().child(short_time(post)))
                            .child(div().text_xs().child(format!("id: {}", post.idstr))),
                    ),
            )
            .into_any_element()
    }

    fn render_thumbnails(&self, cx: &mut Context<Self>) -> AnyElement {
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
        let shown: Vec<_> = self.images.iter().take(self.max_images).collect();
        let remaining = self.images.len().saturating_sub(shown.len());
        let mut row = h_flex().gap_2().flex_wrap();
        for (image, entity) in shown {
            let mut cell = v_flex().gap_1().child(entity.read(cx).render_image());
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
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut card = GroupBox::new()
            .outline()
            .w(px(CARD_MIN_WIDTH_PX))
            .flex_auto()
            .min_w(px(CARD_MIN_WIDTH_PX))
            .max_w(px(CARD_MAX_WIDTH_PX))
            .child(
                v_flex().gap_2().child(self.render_header(cx)).child(
                    div()
                        .text_sm()
                        .line_clamp(3)
                        .child(self.info.post.text.clone()),
                ),
            );
        if let Some(retweeted) = &self.info.post.retweeted_status {
            let name = retweeted
                .user
                .as_ref()
                .map(|u| u.screen_name.clone())
                .unwrap_or_else(|| "未知用户".to_string());
            card = card.child(
                GroupBox::new()
                    .title(format!("@{name}"))
                    .child(div().text_sm().child(retweeted.text.clone())),
            );
        }
        if !self.images.is_empty() {
            card = card.child(self.render_thumbnails(cx));
        }
        card.into_any_element()
    }
}
