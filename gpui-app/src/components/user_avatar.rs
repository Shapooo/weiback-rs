//! 独立用户头像：按用户自动加载头像图，尺寸与主页跳转可选。
//!
//! 与帖子卡片头像共用缩略图管线与缓存（[`crate::components::image_loader`] +
//! [`crate::components::image_cache`]，档位 `THUMB_EDGE_AVATAR`）；无所属卡片，
//! 完成时直接通知本 entity（对标灯箱单图）。加载失败或本地无头像时回退用户名
//! 首字母（与卡片旧行为一致）。
//!
//! 用法：`cx.new(|cx| UserAvatar::new(uid, name, avatar_id, cx).with_size(..))`，
//! 渲染时直接 `.child(avatar_entity)`。

use gpui_kit::component::Sizable as _;
use gpui_kit::component::Size;
use gpui_kit::component::avatar::Avatar;
use gpui_kit::*;

use super::async_image::AsyncImage;

/// 用户头像视图（Entity）：构造即起加载，渲染由框架按 entity 依赖自动刷新。
pub struct UserAvatar {
    user_id: Option<i64>,
    name: String,
    size: Size,
    clickable: bool,
    image: Entity<AsyncImage>,
}

impl UserAvatar {
    /// `avatar_id` 为头像 blob 键（`PostInfo::avatar_id`，或由
    /// `weiback::utils::pic_url_to_id(&user.avatar_hd)` 推导）；`None` 直接回退。
    /// `user_id` 为 `None` 时不可点（无主页可跳）。
    pub fn new(
        user_id: Option<i64>,
        name: String,
        avatar_id: Option<String>,
        cx: &mut Context<Self>,
    ) -> Self {
        let image = cx.new(|cx| AsyncImage::new_avatar_single(avatar_id, cx));
        Self {
            user_id,
            name,
            size: Size::Medium,
            clickable: false,
            image,
        }
    }

    /// 头像尺寸（kit `Size` 档，默认 `Medium`，与卡片旧外观一致）。
    pub fn with_size(mut self, size: Size) -> Self {
        self.size = size;
        self
    }

    /// 切换主页跳转（卡片展开态联动用；首绘前调用无需 `notify` 也可）。
    pub fn set_clickable(&mut self, clickable: bool) {
        self.clickable = clickable;
    }
}

impl Render for UserAvatar {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let avatar = match self.image.read(cx).loaded_image() {
            Some(image) => Avatar::new()
                .src(ImageSource::Image(image))
                .name(self.name.clone())
                .with_size(self.size),
            None => Avatar::new().name(self.name.clone()).with_size(self.size),
        };
        let el = avatar.into_any_element();
        if self.clickable
            && let Some(uid) = self.user_id
        {
            // id 取 entity 维度：同 uid 的头像可多处共存（卡片 + 选择器）。
            return div()
                .id(("user-avatar", cx.entity_id()))
                .cursor_pointer()
                .on_click(move |_, _, cx: &mut App| {
                    cx.stop_propagation();
                    cx.open_url(&format!("https://weibo.com/u/{uid}"));
                })
                .child(el)
                .into_any_element();
        }
        el
    }
}
