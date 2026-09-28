//! 帖子卡片：`PostInfo` -> 展示 + 单卡操作。
//!
//! 覆盖：头像（先查 LRU 缓存，未命中异步加载，失败回退用户名首字母）、用户名、时间 + id、
//! 富文本正文（链接/@/话题/表情行内图，见 `rich_text`）、转发框、
//! 图片行（等比方块缩略图 + LIVE/播放角标 + `+N`；
//! 绘制溢出由定尺寸父盒 `overflow_hidden` 收敛，卡片高度跟随内容）。
//! 操作：重备份 / 原文外链 / 删除（内联二次确认：取消/浅层/深层，
//! 对标 Tauri 版删除对话框）；删除成功经 `on_deleted` 回调刷新列表。

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use chrono::Local;

use gpui_kit::component::Sizable as _;
use gpui_kit::component::StyledExt as _;
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::avatar::Avatar;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::group_box::{GroupBox, GroupBoxVariants as _};
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::{AppContext as _, *};
use gpui_kit_assets::IconName;
use tracing::{error, info};
use weiback::core::task::{AttachedImage, DeletePostOptions, PostInfo};

use crate::backend::{BackendClient, notify_error, notify_success};
use crate::components::image_cache::CachedImage;
use crate::components::image_loader::{
    self, THUMB_EDGE_AVATAR, THUMB_EDGE_CONTENT, lookup_full, lookup_thumb,
};
use crate::components::rich_text::{self, EMOJI_PX};

/// 卡片宽度上下限（瀑布流列内全宽，列宽由等分决定，卡片只守上下限）。
/// 列数公式见 explorer 的 `column_count`，与这里的 MIN/GAP 配对。
pub const CARD_MIN_WIDTH_PX: f32 = 320.0;
pub const CARD_MAX_WIDTH_PX: f32 = 520.0;
pub const CARD_GRID_GAP_PX: f32 = 12.0;

/// 缩略图边长（与 Tauri 版一致，单图亦然）。
const THUMBNAIL_PX: f32 = 70.0;
/// 头像直径。
const AVATAR_PX: f32 = 36.0;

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
    /// 缩略图加载：`edge` 为显示尺寸 2x 的 downscale 目标（hidpi），`None` 表示免
    /// downscale 直接透传（表情本就 KB 级）。去重与批量刷新见 `image_loader`。
    pub fn new(
        blob_id: Option<String>,
        size_px: f32,
        edge: Option<u32>,
        owner: WeakEntity<PostCardView>,
        cx: &mut Context<Self>,
    ) -> Self {
        let (state, natural) = match blob_id {
            None => (ImageLoad::Failed, None),
            Some(id) => {
                if let Some((image, dims)) = lookup_thumb(&id) {
                    (ImageLoad::Loaded(image), dims)
                } else if image_loader::subscribe_thumb(id.clone(), cx.entity().downgrade(), owner)
                {
                    // 首个请求者：起拉取；后到者在中枢挂等待，分发时一并回填。
                    let client: BackendClient = cx.read_global(|c: &BackendClient, _| c.clone());
                    cx.spawn(async move |_, cx| {
                        let out = image_loader::load_thumb(&client, &id, edge).await;
                        cx.update(|cx| image_loader::finish_thumb(id, out, cx));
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
        if image_loader::subscribe_full(blob_id.clone(), cx.entity().downgrade()) {
            let client: BackendClient = cx.read_global(|c: &BackendClient, _| c.clone());
            cx.spawn(async move |_, cx| {
                let bytes = image_loader::fetch_bytes(&client, &blob_id).await;
                cx.update(|cx| image_loader::finish_full(blob_id, bytes, cx));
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
/// 卡片点击：收起态整卡可点 → 父视图打开预览弹窗（展开态不挂）。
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
        let avatar = cx.new(|cx| {
            AsyncImage::new(
                info.avatar_id.clone(),
                AVATAR_PX,
                Some(THUMB_EDGE_AVATAR),
                owner.clone(),
                cx,
            )
        });
        let images = info
            .standalone_pics
            .iter()
            .map(|image| {
                let id = attached_id(image).to_string();
                let entity = cx.new(|cx| {
                    AsyncImage::new(
                        Some(id),
                        THUMBNAIL_PX,
                        Some(THUMB_EDGE_CONTENT),
                        owner.clone(),
                        cx,
                    )
                });
                (image.clone(), entity)
            })
            .collect();
        let mut emoji_ids: Vec<&String> = info.emoji_map.values().collect();
        emoji_ids.sort();
        emoji_ids.dedup();
        let emojis = emoji_ids
            .into_iter()
            .map(|id| {
                // 表情本就 KB 级：免 downscale，直接透传。
                let entity = cx
                    .new(|cx| AsyncImage::new(Some(id.clone()), EMOJI_PX, None, owner.clone(), cx));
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
                        // 按钮点击不冒泡到卡片展开。
                        cx.stop_propagation();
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
                        cx.stop_propagation();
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
                        cx.stop_propagation();
                        v.update(cx, |v, cx| {
                            v.confirm_delete = true;
                            cx.notify();
                        });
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
                                cx.stop_propagation();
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
                                cx.stop_propagation();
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
                                cx.stop_propagation();
                                deep_view.update(cx, |v, cx| v.delete_post(true, wh, cx));
                            }),
                    ),
            )
            .into_any_element()
    }

    fn render_thumbnails(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let wh = window.window_handle();
        let on_image = self.on_image.clone();
        // 点击缩略图 → 灯箱（stop 冒泡，只有点击图片之外才展开卡片）。
        let clickable = |id: String, image: &AttachedImage, inner: AnyElement| match &on_image {
            Some(cb) => {
                let cb = cb.clone();
                let image = image.clone();
                div()
                    .id(id)
                    .cursor_pointer()
                    .on_click(move |_, _, cx: &mut App| {
                        cx.stop_propagation();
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
        // 单图/多图一视同仁：都是 70px 方块缩略图并排（点击进灯箱看原图）。
        let mut row = h_flex().gap_2().flex_wrap();
        for (image, entity) in shown {
            // 附图 id 全局唯一（后端 blob 键），直接做元素 id。
            let el_id = format!("card-thumb-{}", attached_id(image));
            // 角标只压在已加载成图上（对标 Tauri 版：加载中/失败占位不带角标）。
            let loaded = matches!(entity.read(cx).state, ImageLoad::Loaded(_));
            let thumb = entity.read(cx).render_image();
            // LIVE / 播放角标叠在图上（relative 父盒 + absolute 角标），
            // 不再是图下方的独立文字行（对标 Tauri 版 AttachedImage）。
            // LIVE 放左下角半透明黑底白字（Tauri 版在左上，按需求放左下）；
            // 视频为整图压暗 + 居中播放图标（图标约图宽一半）。
            let thumb: AnyElement = match (image, loaded) {
                (AttachedImage::LivePhoto { .. }, true) => div()
                    .relative()
                    .w(px(THUMBNAIL_PX))
                    .h(px(THUMBNAIL_PX))
                    .child(thumb)
                    .child(
                        div()
                            .absolute()
                            .bottom(px(4.))
                            .left(px(4.))
                            .bg(hsla(0., 0., 0., 0.5))
                            .rounded_md()
                            .px_1()
                            .text_size(px(9.))
                            .font_bold()
                            .text_color(rgb(0xffffff))
                            .child("LIVE"),
                    )
                    .into_any_element(),
                (AttachedImage::VideoCover { .. }, true) => div()
                    .relative()
                    .w(px(THUMBNAIL_PX))
                    .h(px(THUMBNAIL_PX))
                    .child(thumb)
                    .child(
                        div()
                            .absolute()
                            .inset_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .bg(hsla(0., 0., 0., 0.2))
                            .rounded_md()
                            .text_color(hsla(0., 0., 1., 0.8))
                            .child(Icon::new(IconName::Play).with_size(px(THUMBNAIL_PX / 2.))),
                    )
                    .into_any_element(),
                _ => thumb,
            };
            row = row.child(clickable(el_id, image, thumb));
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
        // 展开模式（预览弹窗）显示全文，否则缩略（3 行裁）。
        let view = cx.entity();
        let post_id = self.info.post.id as u64;
        let text_el = if self.expanded {
            rich_text::render_full(
                ("post-full", post_id),
                &self.info.post.text,
                &self.info.emoji_map,
                self.info.post.url_struct.as_ref(),
                &self.info.inline_map,
                &view,
            )
        } else {
            rich_text::render_preview(
                ("post-preview", post_id),
                &self.info.post.text,
                &self.info.emoji_map,
                self.info.post.url_struct.as_ref(),
                &self.info.inline_map,
                &view,
            )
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
            let name = retweeted
                .user
                .as_ref()
                .map(|u| u.screen_name.clone())
                .unwrap_or_else(|| "未知用户".to_string());
            let rt_id = retweeted.id as u64;
            let rt_el = if self.expanded {
                rich_text::render_full(
                    ("post-rt-full", rt_id),
                    &retweeted.text,
                    &self.info.emoji_map,
                    retweeted.url_struct.as_ref(),
                    &self.info.inline_map,
                    &view,
                )
            } else {
                rich_text::render_preview(
                    ("post-rt-preview", rt_id),
                    &retweeted.text,
                    &self.info.emoji_map,
                    retweeted.url_struct.as_ref(),
                    &self.info.inline_map,
                    &view,
                )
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
        // 收起态整卡可点展开（头像/正文/空白都冒泡到这里；缩略图、按钮、
        // 文本链接各自 stop 不冒泡）。展开态卡片点击无动作。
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
