//! 帖子卡片：`PostInfo` -> 展示 + 单卡操作。
//!
//! 子包分层（UI 与逻辑分离）：
//! - [`model`] —— 纯展示模型（无 gpui 依赖）：头部数据、角标种类、删除文案、尺寸常量；
//! - [`actions`] —— 后端动作 + 点击冒泡边界契约（必读，见该模块文档）；
//! - [`async_image`] —— 异步图片 Entity（最小接口对外）；
//! - 本文件 —— `PostCardView` 状态 + 薄渲染组装（只读模型，不做判定）。
//!
//! 覆盖：头像（先查 LRU 缓存，未命中异步加载，失败回退用户名首字母）、用户名、时间 + id、
//! 富文本正文（链接/@/话题/表情行内图，见 `rich_text`）、转发框、
//! 图片行（等比方块缩略图 + LIVE/播放角标 + `+N`；
//! 绘制溢出由定尺寸父盒 `overflow_hidden` 收敛，卡片高度跟随内容）。
//! 操作：重备份 / 原文外链 / 删除（内联二次确认：取消/浅层/深层，
//! 对标 Tauri 版删除对话框）；删除成功经 `on_deleted` 回调刷新列表。

mod actions;
mod async_image;
mod model;

use std::collections::HashMap;
use std::rc::Rc;

pub use async_image::AsyncImage;
pub(crate) use model::attached_id;
pub use model::{CARD_GRID_GAP_PX, CARD_MAX_WIDTH_PX, CARD_MIN_WIDTH_PX};

use actions::isolated;
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::Sizable as _;
use gpui_kit::component::StyledExt as _;
use gpui_kit::component::avatar::Avatar;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::group_box::{GroupBox, GroupBoxVariants as _};
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::{AppContext as _, *};
use gpui_kit_assets::IconName;
use tracing::{error, info};
use weiback::core::task::{AttachedImage, DeletePostOptions, PostInfo};
use weiback::models::UrlStruct;

use crate::backend::{BackendClient, notify_error, notify_success};
use crate::components::rich_text;

/// 删除成功后刷新列表：父视图传入（弱引用调回刷新当前页）。
pub type OnDeleted = Rc<dyn Fn(WeakEntity<PostCardView>, gpui_kit::AnyWindowHandle, &mut App)>;
/// 缩略图 / 内嵌图点击：父视图打开灯箱。
pub type OnImage = Rc<dyn Fn(AttachedImage, gpui_kit::AnyWindowHandle, &mut App)>;
/// 卡片点击：收起态整卡可点 → 父视图打开预览弹窗（展开态不挂）。
pub type OnPreview = Rc<dyn Fn(WeakEntity<PostCardView>, gpui_kit::AnyWindowHandle, &mut App)>;

/// 建卡回调组（宫格 / 预览共用装配，见 [`PostCardView::assembled`]）。
pub struct CardCallbacks {
    pub on_deleted: Option<OnDeleted>,
    pub on_image: Option<OnImage>,
    pub on_preview: Option<OnPreview>,
}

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
    /// 图片批量刷新门闩（`image_loader` 的尾缘合并用，见 `set_paint_scheduled`）。
    paint_scheduled: bool,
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
        // 子图完成后经中枢回填、由本卡批量刷新，需要把自己传给子图。
        let owner = cx.entity().downgrade();
        let avatar = cx.new(|cx| AsyncImage::new_avatar(info.avatar_id.clone(), owner.clone(), cx));
        let images = info
            .standalone_pics
            .iter()
            .map(|image| {
                let id = attached_id(image).to_string();
                let entity = cx.new(|cx| AsyncImage::new_thumb(Some(id), owner.clone(), cx));
                (image.clone(), entity)
            })
            .collect();
        let mut emoji_ids: Vec<&String> = info.emoji_map.values().collect();
        emoji_ids.sort();
        emoji_ids.dedup();
        let emojis = emoji_ids
            .into_iter()
            .map(|id| {
                let entity =
                    cx.new(|cx| AsyncImage::new_emoji(Some(id.clone()), owner.clone(), cx));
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
            paint_scheduled: false,
            on_deleted,
            on_image: None,
            on_preview: None,
        }
    }

    /// 图片批量刷新的门闩（`image_loader::dispatch` 在 `&mut App` 上下文调用）：
    /// 置 `true` 表示已有尾缘定时器在途，避免同卡重复排队。
    pub(crate) fn set_paint_scheduled(&mut self, scheduled: bool) {
        self.paint_scheduled = scheduled;
    }

    /// 切换展开模式（预览弹窗创建后调用，首绘前无需 notify 也可）。
    pub fn set_expanded(&mut self, expanded: bool) {
        self.expanded = expanded;
    }

    /// 设置图片点击回调（缩略图 + 内嵌图 → 灯箱）。
    pub fn set_on_image(&mut self, cb: OnImage) {
        self.on_image = Some(cb);
    }

    /// 设置卡片点击回调（收起态整卡可点 → 预览弹窗）。
    pub fn set_on_preview(&mut self, cb: OnPreview) {
        self.on_preview = Some(cb);
    }

    /// 按规格建卡：宫格（截断 + N 图）与预览（全文 + 全图）共用一条装配路径，
    /// 调用方只给回调组，不再手写 `new + set_*` 散装。
    pub fn assembled(
        info: PostInfo,
        max_images: usize,
        expanded: bool,
        callbacks: CardCallbacks,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut card = Self::new(info, max_images, cx, callbacks.on_deleted);
        if let Some(cb) = callbacks.on_image {
            card.set_on_image(cb);
        }
        if let Some(cb) = callbacks.on_preview {
            card.set_on_preview(cb);
        }
        card.set_expanded(expanded);
        card
    }

    /// 卡片正文（读 `info` 克隆，预览弹窗创建展开卡时用）。
    pub(crate) fn post_info(&self) -> PostInfo {
        self.info.clone()
    }

    /// 表情 `image_id` → 图片 Entity（富文本表情插件渲染时查）。
    pub(crate) fn emoji_entity(&self, image_id: &str) -> Option<Entity<AsyncImage>> {
        self.emojis.get(image_id).cloned()
    }

    /// 内嵌图点击回调（富文本 `inline-pic:` 链接经卡片 Entity 转调；
    /// 回调为 `Rc` 非 `Send`，不能直接进 `TextView` 的 `'static` handler）。
    pub(crate) fn fire_on_image(
        view: &Entity<Self>,
        image: AttachedImage,
        wh: gpui_kit::AnyWindowHandle,
        cx: &mut App,
    ) {
        if let Some(cb) = view.read(cx).on_image.clone() {
            cb(image, wh, cx);
        }
    }

    /// 重备份按钮编排：单帖入队 + 通知。闭包里只调它（经 [`isolated`] 包装）。
    fn rebackup(view: &Entity<Self>, wh: gpui_kit::AnyWindowHandle, cx: &mut App) {
        let id = view.read(cx).info.post.id;
        let client: BackendClient = cx.read_global(|c: &BackendClient, _| c.clone());
        cx.spawn(async move |cx| {
            let result = actions::rebackup_post(&client, id).await;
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

    /// 删除确认（浅层/深层）编排。闭包里只调它（经 [`isolated`] 包装）。
    fn delete_post(&mut self, deep: bool, wh: gpui_kit::AnyWindowHandle, cx: &mut Context<Self>) {
        let DeletePostOptions { id, deep } = DeletePostOptions {
            id: self.info.post.id,
            deep,
        };
        let client: BackendClient = cx.read_global(|c: &BackendClient, _| c.clone());
        self.confirm_delete = false;
        cx.notify();
        let weak = cx.entity().downgrade();
        let on_deleted = self.on_deleted.clone();
        cx.spawn(async move |_, cx| {
            let result = actions::delete_post(&client, DeletePostOptions { id, deep }).await;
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

    /// 组装正文渲染输入（主帖 / 被转帖共用；正文与 url_struct 按来源传入）。
    fn text_source<'a>(
        &'a self,
        text: &'a str,
        url_struct: Option<&'a UrlStruct>,
        view: &'a Entity<Self>,
    ) -> rich_text::TextSource<'a> {
        rich_text::TextSource {
            text,
            emoji_map: &self.info.emoji_map,
            url_struct,
            inline_map: &self.info.inline_map,
            card: view,
        }
    }

    fn render_header(&self, _window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let header = model::header_of(&self.info.post);
        let avatar_el: AnyElement = match self.avatar.read(cx).loaded_image() {
            Some(image) => Avatar::new()
                .src(ImageSource::Image(image))
                .name(header.name.clone())
                .into_any_element(),
            None => Avatar::new().name(header.name.clone()).into_any_element(),
        };
        // 展开态点击头像 → 用户主页外链（经 [`isolated`] 截停，避免冒泡到弹窗 backdrop
        // 导致误关；收起态保持裸区冒泡，由卡片级 `on_preview` 打开预览）。
        let avatar_el: AnyElement = match (self.expanded, self.info.post.user.as_ref()) {
            (true, Some(user)) => {
                let uid = user.id;
                let post_id = self.info.post.id as u64;
                div()
                    .id(("post-avatar", post_id))
                    .cursor_pointer()
                    .on_click(isolated(move |_, _, cx: &mut App| {
                        cx.open_url(&format!("https://weibo.com/u/{uid}"));
                    }))
                    .child(avatar_el)
                    .into_any_element()
            }
            _ => avatar_el,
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
                    .child(div().text_sm().font_bold().truncate().child(header.name))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(div().text_xs().child(header.time))
                            .child(
                                div()
                                    .text_xs()
                                    .truncate()
                                    .child(format!("id: {}", header.idstr)),
                            ),
                    ),
            )
            .into_any_element()
    }

    /// 头部右侧操作：重备份 / 原文外链 / 删除（对标 Tauri 版卡片头部）。
    /// 所有按钮经 [`isolated`] 包装，不冒泡到卡片展开。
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
                    .on_click(isolated(move |_, _, cx: &mut App| {
                        Self::rebackup(&v, wh, cx);
                    })),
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
                    .on_click(isolated(move |_, _, cx: &mut App| {
                        cx.open_url(&format!("https://weibo.com/{uid}/{idstr}"));
                    })),
            );
        }
        if !post.idstr.is_empty() {
            let v = view.clone();
            row = row.child(
                Button::new(("delete-post", post.id as u64))
                    .ghost()
                    .icon(Icon::new(IconName::Trash).small())
                    .on_click(isolated(move |_, _, cx: &mut App| {
                        v.update(cx, |v, cx| {
                            v.confirm_delete = true;
                            cx.notify();
                        });
                    })),
            );
        }
        row.into_any_element()
    }

    /// 删除二次确认行（取消/浅层/深层，文案对标 Tauri 版删除对话框）。
    /// 所有按钮经 [`isolated`] 包装，不冒泡到卡片展开。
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
            .child(
                div()
                    .text_sm()
                    .child(model::delete_confirm_text(is_retweet)),
            )
            .child(
                h_flex()
                    .gap_2()
                    .justify_end()
                    .child(
                        Button::new(("delete-cancel", id as u64))
                            .ghost()
                            .label("取消")
                            .on_click(isolated(move |_, _, cx: &mut App| {
                                cancel_view.update(cx, |v, cx| {
                                    v.confirm_delete = false;
                                    cx.notify();
                                });
                            })),
                    )
                    .child(
                        Button::new(("delete-shallow", id as u64))
                            .label("浅层删除")
                            .on_click(isolated(move |_, _, cx: &mut App| {
                                shallow_view.update(cx, |v, cx| v.delete_post(false, wh, cx));
                            })),
                    )
                    .child(
                        Button::new(("delete-deep", id as u64))
                            .danger()
                            .label("深层删除")
                            .on_click(isolated(move |_, _, cx: &mut App| {
                                deep_view.update(cx, |v, cx| v.delete_post(true, wh, cx));
                            })),
                    ),
            )
            .into_any_element()
    }

    /// LIVE / 播放角标（叠在缩略图上，对标 Tauri 版 AttachedImage）。
    /// LIVE 左下角半透明黑底白字（Tauri 版在左上，按需求放左下）；
    /// 视频整图压暗 + 居中播放图标（图标约图宽一半）。
    fn render_badge(badge: &model::ThumbBadge) -> Option<AnyElement> {
        match badge {
            model::ThumbBadge::Live => div()
                .absolute()
                .bottom(px(model::BADGE_INSET_PX))
                .left(px(model::BADGE_INSET_PX))
                .bg(hsla(0., 0., 0., model::LIVE_BADGE_DIM_ALPHA))
                .rounded_md()
                .px_1()
                .text_size(px(model::LIVE_BADGE_PX))
                .font_bold()
                .text_color(rgb(0xffffff))
                .child("LIVE")
                .into_any_element()
                .into(),
            model::ThumbBadge::Video => div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .bg(hsla(0., 0., 0., model::VIDEO_DIM_ALPHA))
                .rounded_md()
                .text_color(hsla(0., 0., 1., model::PLAY_ICON_ALPHA))
                .child(Icon::new(IconName::Play).with_size(px(model::PLAY_ICON_EDGE_PX)))
                .into_any_element()
                .into(),
            model::ThumbBadge::None => None,
        }
    }

    fn render_thumbnails(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let wh = window.window_handle();
        let on_image = self.on_image.clone();
        // 点击缩略图 → 灯箱（[`isolated`] 截停，只有点击图片之外才展开卡片）。
        let clickable = |id: String, image: &AttachedImage, inner: AnyElement| match &on_image {
            Some(cb) => {
                let cb = cb.clone();
                let image = image.clone();
                div()
                    .id(id)
                    .cursor_pointer()
                    .on_click(isolated(move |_, _, cx: &mut App| {
                        cb(image.clone(), wh, cx);
                    }))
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
        let shown = model::shown_count(self.images.len(), self.expanded, self.max_images);
        let remaining = self.images.len().saturating_sub(shown);
        let mut row = h_flex().gap_2().flex_wrap();
        for (image, entity) in self.images.iter().take(shown) {
            // 附图 id 全局唯一（后端 blob 键），直接做元素 id。
            let el_id = format!("card-thumb-{}", attached_id(image));
            // 角标只压在已加载成图上（对标 Tauri 版：加载中/失败占位不带角标）。
            let mut thumb_box = div()
                .relative()
                .w(px(model::THUMBNAIL_PX))
                .h(px(model::THUMBNAIL_PX))
                .child(entity.read(cx).render_image());
            if entity.read(cx).is_loaded()
                && let Some(badge) = Self::render_badge(&model::ThumbBadge::of(image))
            {
                thumb_box = thumb_box.child(badge);
            }
            row = row.child(clickable(el_id, image, thumb_box.into_any_element()));
        }
        if remaining > 0 {
            row = row.child(
                div()
                    .w(px(model::THUMBNAIL_PX))
                    .h(px(model::THUMBNAIL_PX))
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
                .child(self.render_header(window, cx))
                .child(self.render_actions(window, cx)),
        );
        if self.confirm_delete {
            body = body.child(self.render_delete_confirm(window, cx));
        }
        // 展开模式（预览弹窗）显示全文，否则缩略（3 行裁）。
        let view = cx.entity();
        let post_id = self.info.post.id as u64;
        let main = self.text_source(
            &self.info.post.text,
            self.info.post.url_struct.as_ref(),
            &view,
        );
        let text_el = if self.expanded {
            rich_text::render_full(("post-full", post_id), main)
        } else {
            rich_text::render_preview(("post-preview", post_id), main)
        };
        body = body.child(text_el);
        // 展开模式（预览弹窗）吃满弹窗宽度：不设 MIN/MAX 下限上限，
        // 让外圈边框贴到弹窗内边距，避免右侧留空白；卡片态才守瀑布流列宽上下限。
        let mut card = GroupBox::new().outline().w_full();
        if !self.expanded {
            card = card
                .min_w(px(CARD_MIN_WIDTH_PX))
                .max_w(px(CARD_MAX_WIDTH_PX));
        }
        card = card.child(body);
        if let Some(retweeted) = &self.info.post.retweeted_status {
            let name = model::display_name(retweeted.user.as_ref().map(|u| u.screen_name.as_str()));
            let rt_id = retweeted.id as u64;
            let rt = self.text_source(&retweeted.text, retweeted.url_struct.as_ref(), &view);
            let rt_el = if self.expanded {
                rich_text::render_full(("post-rt-full", rt_id), rt)
            } else {
                rich_text::render_preview(("post-rt-preview", rt_id), rt)
            };
            card = card.child(
                // 内层被转帖用 fill 底 GroupBox，与外层 outline 区分层级；
                // 作者名放在框内第一行（不用 GroupBox title，避免挂在边框上）。
                GroupBox::new().fill().child(
                    v_flex()
                        .gap_1()
                        .child(div().text_sm().font_bold().child(format!("@{name}")))
                        .child(div().text_sm().child(rt_el)),
                ),
            );
        }
        if !self.images.is_empty() {
            card = card.child(self.render_thumbnails(window, cx));
        }
        let el = card.into_any_element();
        // 收起态整卡可点展开（头像/正文/空白冒泡到这里；子树交互经
        // [`isolated`] 截停，文本链接由 TextView 内部截停）。展开态不挂点击。
        // hover 高亮纯样式条件，不进渲染循环；底色跟 GroupBox 同圆角。
        if !self.expanded
            && let Some(cb) = self.on_preview.clone()
        {
            let weak = view.downgrade();
            let hover_bg = cx.theme().muted;
            let hover_radius = cx.theme().radius;
            return div()
                .id(("post-card", post_id))
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg).rounded(hover_radius))
                .on_click(move |_, window, cx: &mut App| {
                    cb(weak.clone(), window.window_handle(), cx);
                })
                .child(el)
                .into_any_element();
        }
        el
    }
}
