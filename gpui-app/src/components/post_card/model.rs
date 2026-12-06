//! 卡片展示模型：纯逻辑（展示数据 → 算尺寸/角标/文案），无 gpui 依赖。
//!
//! DTO → 展示数据的转换在 `crate::acl`（防腐层）；这里只保留与 DTO 无关的
//! 展示判定，可单测。

use weiback::core::task::AttachedImage;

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

/// 缩略图角标种类（按附图变体判定；是否实际叠加还看图片加载状态，见渲染层）。
#[derive(Debug, PartialEq, Eq)]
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

#[cfg(test)]
mod tests {
    use super::*;
    use weiback::core::task::AttachedImage;

    /// 收起态只截断到上限，展开态全显，不会因为上限而丢图。
    #[test]
    fn shown_count_respects_collapse() {
        assert_eq!(shown_count(5, false, 3), 3);
        assert_eq!(shown_count(2, false, 3), 2);
        assert_eq!(shown_count(5, true, 3), 5);
    }

    /// 转发帖与非转发帖的删除后果不同，文案必须区分。
    #[test]
    fn delete_confirm_text_distinguishes_retweet() {
        assert!(delete_confirm_text(true).starts_with("这是一条转发帖"));
        assert!(delete_confirm_text(false).starts_with("深层删除会删除这条帖子"));
    }

    #[test]
    fn attached_id_covers_every_variant() {
        let live = AttachedImage::LivePhoto {
            id: "a".into(),
            video_url: "v".into(),
        };
        let cover = AttachedImage::VideoCover {
            id: "b".into(),
            video_url: "v".into(),
        };
        let article = AttachedImage::ArticleCover {
            id: "c".into(),
            title: "t".into(),
            url: "u".into(),
        };
        let normal = AttachedImage::Normal { id: "d".into() };
        assert_eq!(attached_id(&live), "a");
        assert_eq!(attached_id(&cover), "b");
        assert_eq!(attached_id(&article), "c");
        assert_eq!(attached_id(&normal), "d");
    }

    /// 角标只认动图与视频封面；普通图/文章封面不叠加。
    #[test]
    fn thumb_badge_kinds() {
        let live = AttachedImage::LivePhoto {
            id: "a".into(),
            video_url: "v".into(),
        };
        let cover = AttachedImage::VideoCover {
            id: "b".into(),
            video_url: "v".into(),
        };
        let article = AttachedImage::ArticleCover {
            id: "c".into(),
            title: "t".into(),
            url: "u".into(),
        };
        assert_eq!(ThumbBadge::of(&live), ThumbBadge::Live);
        assert_eq!(ThumbBadge::of(&cover), ThumbBadge::Video);
        assert_eq!(ThumbBadge::of(&article), ThumbBadge::None);
    }
}
