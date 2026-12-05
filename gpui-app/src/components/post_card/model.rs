//! 卡片展示模型：纯逻辑（`PostInfo` → 展示用数据），无 gpui 依赖。
//!
//! 目标：渲染层只做组装，所有“算什么、显什么”的判定收敛在这里，可单测。

use chrono::Local;
use weiback::core::task::AttachedImage;
use weiback::models::Post;

/// 卡片宽度上下限（瀑布流列内全宽，列宽由等分决定，卡片只守上下限）。
/// 列数公式见 explorer 的 `column_count`，与这里的 MIN/GAP 配对。
pub const CARD_MIN_WIDTH_PX: f32 = 320.0;
pub const CARD_MAX_WIDTH_PX: f32 = 520.0;
pub const CARD_GRID_GAP_PX: f32 = 12.0;

/// 缩略图边长：唯一来源是 `async_image::THUMB_PX`（图片实体自身要用它定盒）。
pub(crate) use crate::components::async_image::THUMB_PX as THUMBNAIL_PX;
/// LIVE 角标字号（对标 Tauri 版 9px）。
pub(crate) const LIVE_BADGE_PX: f32 = 9.0;
/// 角标距缩略图边缘（对标 Tauri 版 4px）。
pub(crate) const BADGE_INSET_PX: f32 = 4.0;
/// 角标/压暗层透明度（对标 Tauri 版）。
pub(crate) const LIVE_BADGE_DIM_ALPHA: f32 = 0.5;
pub(crate) const VIDEO_DIM_ALPHA: f32 = 0.2;
pub(crate) const PLAY_ICON_ALPHA: f32 = 0.8;
/// 播放图标边长 = 缩略图边长的一半（对标 Tauri 版 `size / 2`）。
pub(crate) const PLAY_ICON_EDGE_PX: f32 = THUMBNAIL_PX / 2.0;

pub(crate) fn attached_id(image: &AttachedImage) -> &str {
    match image {
        AttachedImage::LivePhoto { id, .. }
        | AttachedImage::VideoCover { id, .. }
        | AttachedImage::ArticleCover { id, .. }
        | AttachedImage::Normal { id } => id,
    }
}

/// 短时间展示：本地时区 `YYYY-MM-DD HH:MM`（对标 Tauri 版 `toLocaleString`）。
fn short_time(post: &Post) -> String {
    post.created_at
        .with_timezone(&Local)
        .format("%Y-%m-%d %H:%M")
        .to_string()
}

/// 用户名展示（无用户时回退）。
pub(crate) fn display_name(screen_name: Option<&str>) -> String {
    screen_name
        .map(|s| s.to_string())
        .unwrap_or_else(|| "未知用户".to_string())
}

/// 卡片头部展示数据（用户名 + 时间 + 原文 id；头像 entity 建卡时已建好，不在这里）。
pub(crate) struct HeaderModel {
    pub name: String,
    pub time: String,
    pub idstr: String,
}

pub(crate) fn header_of(post: &Post) -> HeaderModel {
    HeaderModel {
        name: display_name(post.user.as_ref().map(|u| u.screen_name.as_str())),
        time: short_time(post),
        idstr: post.idstr.clone(),
    }
}

/// 缩略图角标种类（按附图变体判定；是否实际叠加还看图片加载状态，见渲染层）。
pub(crate) enum ThumbBadge {
    None,
    Live,
    Video,
}

impl ThumbBadge {
    pub(crate) fn of(image: &AttachedImage) -> Self {
        match image {
            AttachedImage::LivePhoto { .. } => Self::Live,
            AttachedImage::VideoCover { .. } => Self::Video,
            _ => Self::None,
        }
    }
}

/// 一行缩略图展示几张：展开态全显，收起态截断到 `max_images`。
pub(crate) fn shown_count(total: usize, expanded: bool, max_images: usize) -> usize {
    if expanded {
        total
    } else {
        total.min(max_images)
    }
}

/// 删除二次确认说明文案（对标 Tauri 版删除对话框）。
pub(crate) fn delete_confirm_text(is_retweet: bool) -> &'static str {
    if is_retweet {
        "这是一条转发帖。深层删除会同时删除原帖及所有转发；浅层删除只会删除这条转发并将其从收藏中移除。删除后无法撤回。"
    } else {
        "深层删除会删除这条帖子及所有转发；浅层删除只会删除这条帖子（如果无转发）。删除后无法撤回。"
    }
}
