//! 内容浏览与处理页：筛选 + 查询 + 卡片网格 + 分页，对标 Tauri 版 `ContentExplorer.tsx`。
//!
//! - 首次进入页面时自动按当前筛选查第 1 页（由 `WeibackApp::navigate` 经
//!   `ensure_first_query` 触发；构造时不查，避免启动即拉图卡顿，见阶段 5 排查）；
//!   筛选按钮沿用当前页码（不强制回 1）。
//! - 筛选字段可折叠（默认折叠），操作行常显：左组筛选/清空，右组批量操作靠右。
//! - 卡片固定宽度自动换行（列数随窗口宽度自适应），宫格为带常显滚动条的
//!   `ScrollableElement` 独立滚动区，底部状态行 + 分页条常显。
//! - 清空筛选复位（含日期与页码）。
//!
//! 已知限制：瀑布流是「等分列 + 轮转分配」的近似实现（flex-wrap 会让同一行等高），
//! 真 masonry 需手写列，见 `column_count` 与 `render_results`。

mod ops;

use ops::{CollectedFilters, execute_query};

use gpui_kit::base::Dialog;
use gpui_kit::component::Disableable as _;
use gpui_kit::component::ThemeStyled as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::calendar::Date;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::collapsible::Collapsible;
use gpui_kit::component::date_picker::{DatePicker, DatePickerState};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::pagination::Pagination;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::select::{Select, SelectEvent, SelectState};
use gpui_kit::component::skeleton::Skeleton;
use gpui_kit::component::{Icon, IconName, IndexPath, Sizable as _, h_flex, v_flex};
use gpui_kit::{AppContext as _, *};
use gpui_kit_assets::IconName as AssetIconName;
use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};
use tracing::{error, info, warn};
use weiback::core::TaskRequest;
use weiback::core::task::{AttachedImage, ExportJobOptions, ExportOutputConfig, SearchTerm};

use super::common::is_wide;
use crate::backend::{BackendClient, BackendResult, StartTask};
use crate::ui_bridge::{notify_error, notify_info, notify_success};
use crate::components::lightbox::LightboxView;
use crate::components::post_card::{
    CARD_GRID_GAP_PX, CARD_MIN_WIDTH_PX, CardCallbacks, PostCardView,
};
use crate::components::task_monitor::TaskMonitor;
use crate::components::user_selector::UserSelector;

/// 正文搜索模式下拉。
const SEARCH_MODES: [&str; 2] = ["模糊", "严格"];

/// 与 Tauri 版一致：12 条/页。
pub(crate) const POSTS_PER_PAGE: u32 = 12;
/// 内容区宽度估算：视口减侧边栏（展开 220；折叠 48，此时少算列偏安全，
/// 卡片只会更宽不会溢出）减右列 p_5 两侧内边距。
const SIDEBAR_WIDTH_PX: f32 = 220.0;
const PAGE_PADDING_X_PX: f32 = 40.0;

/// 预览弹窗宽度：随视口动态变化（视口宽减两侧留白），宽屏封顶居中，
/// 避免固定宽度在大屏上过窄逼仄、小屏上溢出。
const PREVIEW_MAX_WIDTH_PX: f32 = 880.0;
const PREVIEW_H_MARGIN_PX: f32 = 80.0;
const PREVIEW_MIN_WIDTH_PX: f32 = 320.0;

/// 瀑布流列数：按 MIN 宽度能装下几列就算几列（不超过卡片数）。
fn column_count(window: &Window, card_count: usize) -> usize {
    let viewport_w: f32 = window.viewport_size().width.into();
    let content = (viewport_w - SIDEBAR_WIDTH_PX - PAGE_PADDING_X_PX).max(0.0);
    let by_width =
        ((content + CARD_GRID_GAP_PX) / (CARD_MIN_WIDTH_PX + CARD_GRID_GAP_PX)).floor() as usize;
    by_width.max(1).min(card_count.max(1))
}

pub struct ExplorerView {
    monitor: Entity<TaskMonitor>,
    selector: Entity<UserSelector>,
    search_input: Entity<InputState>,
    search_mode_select: Entity<SelectState<Vec<&'static str>>>,
    search_mode_idx: usize,
    date_range: Entity<DatePickerState>,
    fav_only: bool,
    reverse_result: bool,
    /// 筛选区折叠状态（默认折叠，用户可展开以设置筛选条件）。
    filters_open: bool,
    pub(crate) cards: Vec<Entity<PostCardView>>,
    pub(crate) total_items: u64,
    pub(crate) page: u32,
    pub(crate) queried: bool,
    pub(crate) busy: bool,
    jump_input: Entity<InputState>,
    preview: Option<Entity<PostCardView>>,
    /// 预览弹窗焦点：`Dialog` 内置 `focus_trap` 只在焦点落入 trap 内才生效，
    /// 内联 `base::Dialog` 不像 `window.open_dialog` 那样自动聚焦，需自持并在打开时聚焦。
    preview_focus: Option<FocusHandle>,
    lightbox: Option<Entity<LightboxView>>,
    /// 灯箱焦点（同上；层叠在预览之上，关闭时把焦点还给预览）。
    lightbox_focus: Option<FocusHandle>,
    _subs: Vec<Subscription>,
}

impl ExplorerView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>, monitor: Entity<TaskMonitor>) -> Self {
        let search_mode_select = cx.new(|cx| {
            SelectState::new(
                SEARCH_MODES.to_vec(),
                Some(IndexPath::default().row(0)),
                window,
                cx,
            )
        });
        let mut this = Self {
            monitor: monitor.clone(),
            selector: cx.new(|cx| UserSelector::new(window, cx)),
            search_input: cx.new(|cx| InputState::new(window, cx).placeholder("搜索正文关键词…")),
            search_mode_select: search_mode_select.clone(),
            search_mode_idx: 0,
            date_range: cx.new(|cx| DatePickerState::range(window, cx)),
            fav_only: false,
            reverse_result: false,
            filters_open: false,
            cards: Vec::new(),
            total_items: 0,
            page: 1,
            queried: false,
            busy: false,
            jump_input: cx.new(|cx| InputState::new(window, cx).placeholder("页码")),
            preview: None,
            preview_focus: None,
            lightbox: None,
            lightbox_focus: None,
            _subs: Vec::new(),
        };
        let jump_wh = window.window_handle();
        this._subs.push(cx.subscribe(
            &this.jump_input,
            move |_: &mut Self,
                  _: Entity<InputState>,
                  event: &InputEvent,
                  cx: &mut Context<Self>| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    let view = cx.entity();
                    Self::jump_to_page(&view, jump_wh, cx);
                }
            },
        ));
        this._subs.push(cx.subscribe_in(
            &this.search_mode_select,
            window,
            |this: &mut Self,
             _: &Entity<SelectState<Vec<&'static str>>>,
             event: &SelectEvent<Vec<&'static str>>,
             _,
             cx| {
                if let SelectEvent::Confirm(Some(value)) = event
                    && let Some(idx) = SEARCH_MODES.iter().position(|s| s == value)
                {
                    this.search_mode_idx = idx;
                    cx.notify();
                }
            },
        ));
        this._subs
            .push(cx.observe(&monitor, |_, _, cx| cx.notify()));
        // 首查延迟到首次进入页面（`ensure_first_query`，由 `WeibackApp::navigate`
        // 触发）：构造时即查会在启动页（在线备份）后台拉起整页图片
        // （查询 → 建卡 → `AsyncImage::new` 直接起拉取），造成启动卡顿。
        this
    }

    /// 首次进入页面时查第 1 页（由 `WeibackApp::navigate` 调用；常驻内存，
    /// 进页不重建，后续进页沿用已查结果，用户可手动点筛选重查）。
    /// 注意：只能以 `&Entity` + `&mut App` 调用，不能包在 `view.update` 里调
    /// （`run_query` 内部要 `read`/`update` 该 Entity，嵌套进 `update` 的可写
    /// 借用会 panic：cannot read while already being updated）。
    pub(crate) fn ensure_first_query(
        view: &Entity<Self>,
        window_handle: gpui_kit::AnyWindowHandle,
        cx: &mut App,
    ) {
        let (queried, busy) = {
            let v = view.read(cx);
            (v.queried, v.busy)
        };
        if queried || busy {
            return;
        }
        Self::run_query(view, 1, window_handle, cx);
    }

    /// 从表单组装筛选。用户已在选择器内同步解析，失败直接返回错误信息。
    fn collect_filters(&self, cx: &App) -> Result<CollectedFilters, String> {
        let user_id = self.selector.read(cx).resolve_uid(cx)?;
        let search_text = self.search_input.read(cx).value().trim().to_string();
        let search_term = if search_text.is_empty() {
            None
        } else if self.search_mode_idx == 1 {
            Some(SearchTerm::Strict(search_text))
        } else {
            Some(SearchTerm::Fuzzy(search_text))
        };
        let (start_date, end_date) = match self.date_range.read(cx).date() {
            Date::Range(start, end) => (
                start.map(|d| {
                    d.and_hms_opt(0, 0, 0)
                        .map(|t| t.and_utc().timestamp())
                        .unwrap_or(0)
                }),
                end.map(|d| {
                    d.and_hms_opt(23, 59, 59)
                        .map(|t| t.and_utc().timestamp())
                        .unwrap_or(0)
                }),
            ),
            _ => (None, None),
        };
        Ok(CollectedFilters {
            user_id,
            search_term,
            start_date,
            end_date,
            is_favorited: self.fav_only,
            reverse_order: self.reverse_result,
        })
    }

    /// 跳页：解析输入并夹到有效范围后查询。按钮与回车共用。
    fn jump_to_page(view: &Entity<Self>, wh: gpui_kit::AnyWindowHandle, cx: &mut App) {
        let (raw, total) = {
            let v = view.read(cx);
            (
                v.jump_input.read(cx).value().trim().to_string(),
                v.total_pages(),
            )
        };
        match raw.parse::<u32>() {
            Ok(n) => Self::run_query(view, n.clamp(1, total), wh, cx),
            Err(_) => {
                warn!("jump to page rejected: {raw:?}");
                let _ = wh.update(cx, |_, window, cx| {
                    notify_error(window, cx, "跳页失败", "请输入有效的页码");
                });
            }
        }
    }

    /// 删除单卡后刷新当前页（卡片经 `on_deleted` 回调）。
    pub(crate) fn refresh_current(
        view: &Entity<Self>,
        wh: gpui_kit::AnyWindowHandle,
        cx: &mut App,
    ) {
        let page = view.read(cx).page;
        match view.read(cx).collect_filters(cx) {
            Ok(filters) => execute_query(view.clone(), filters, page, wh, cx),
            Err(msg) => {
                let _ = wh.update(cx, |_, window, cx| {
                    notify_error(window, cx, "刷新失败", &msg);
                });
            }
        }
    }

    fn total_pages(&self) -> u32 {
        (self.total_items.div_ceil(POSTS_PER_PAGE as u64).max(1)) as u32
    }

    /// 打开全文预览：按卡片内容建展开卡（全文 + 全部图，动作照常可用）。
    /// 自持 `FocusHandle` 并聚焦，使 `Dialog` 内置的 focus trap 生效；
    /// 预览固定 `layer 0`，灯箱用 `layer 1`（见 `render_overlays`）。
    pub(crate) fn open_preview(
        view: &Entity<Self>,
        card: WeakEntity<PostCardView>,
        wh: gpui_kit::AnyWindowHandle,
        cx: &mut App,
    ) {
        let Some(info) = card.update(cx, |c, _| c.post_info()).ok() else {
            return;
        };
        let del_view = view.clone();
        let img_view = view.clone();
        let focus = cx.focus_handle();
        let preview = cx.new(|cx| {
            PostCardView::assembled(
                info,
                usize::MAX,
                true,
                CardCallbacks {
                    on_deleted: Some(Rc::new(move |_c, wh, cx| {
                        del_view.update(cx, |v, cx| {
                            v.preview = None;
                            v.preview_focus = None;
                            cx.notify();
                        });
                        ExplorerView::refresh_current(&del_view, wh, cx);
                    })),
                    on_image: Some(Rc::new(move |image, wh, cx| {
                        ExplorerView::open_lightbox(&img_view, image, wh, cx);
                    })),
                    on_preview: None,
                },
                cx,
            )
        });
        view.update(cx, |v, cx| {
            v.preview = Some(preview);
            v.preview_focus = Some(focus.clone());
            cx.notify();
        });
        let _ = wh.update(cx, |_, window, cx| {
            window.focus(&focus, cx);
        });
    }

    /// 打开灯箱：按附图建全量加载视图（`layer 1`，焦点入 trap；关闭时焦点回到预览）。
    pub(crate) fn open_lightbox(
        view: &Entity<Self>,
        image: AttachedImage,
        wh: gpui_kit::AnyWindowHandle,
        cx: &mut App,
    ) {
        let close_view = view.clone();
        let focus = cx.focus_handle();
        let entity = cx.new(|cx| {
            let mut lb = LightboxView::new(image, cx);
            lb.set_on_close(Rc::new(move |cx| {
                Self::close_lightbox(&close_view, wh, cx);
            }));
            lb
        });
        view.update(cx, |v, cx| {
            v.lightbox = Some(entity);
            v.lightbox_focus = Some(focus.clone());
            cx.notify();
        });
        let _ = wh.update(cx, |_, window, cx| {
            window.focus(&focus, cx);
        });
    }

    /// 关闭灯箱并把焦点还给预览（预览若还在；图片点击与 ESC/背景关闭共用）。
    fn close_lightbox(view: &Entity<Self>, wh: gpui_kit::AnyWindowHandle, cx: &mut App) {
        let preview_focus = view.read(cx).preview_focus.clone();
        // 先丢纹理再清状态：原图 RGBA 常驻即泄漏（框架资产缓存无淘汰）。
        if let Some(lb) = view.read(cx).lightbox.clone() {
            lb.update(cx, |l, cx| l.evict_cached_image(cx));
        }
        view.update(cx, |v, cx| {
            v.lightbox = None;
            v.lightbox_focus = None;
            cx.notify();
        });
        if let Some(focus) = preview_focus {
            let _ = wh.update(cx, |_, window, cx| {
                window.focus(&focus, cx);
            });
        }
    }

    /// 预览弹窗 + 灯箱（`base::Dialog` 受控开关，ESC/背景点击由框架处理；
    /// focus trap 由 `Dialog` 内置，打开时已聚焦对应 handle，预览 `layer 0`、灯箱 `layer 1`）。
    fn render_overlays(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let view = cx.entity();
        let vp = window.viewport_size();
        let mut stack = div();
        if let (Some(preview), Some(focus)) = (self.preview.clone(), self.preview_focus.clone()) {
            let v = view.clone();
            stack = stack.child(
                Dialog::new(cx)
                    .open(true)
                    .focus_handle(focus)
                    .layer(0, true)
                    .close_on_escape(true)
                    .close_on_backdrop_press(true)
                    .on_open_change(move |open, _, _, cx: &mut App| {
                        if !open {
                            v.update(cx, |v, cx| {
                                v.preview = None;
                                v.preview_focus = None;
                                cx.notify();
                            });
                        }
                    })
                    .backdrop(
                        div()
                            .size_full()
                            .bg(hsla(0.0, 0.0, 0.0, 0.5))
                            .into_any_element(),
                    )
                    .popup({
                        // 宽度随视口动态变化：窄窗跟随视口留边，宽屏封顶居中。
                        let vw = f32::from(vp.width);
                        let vh = f32::from(vp.height);
                        let preview_w = (vw - PREVIEW_H_MARGIN_PX)
                            .clamp(PREVIEW_MIN_WIDTH_PX, PREVIEW_MAX_WIDTH_PX);
                        // 高度贴内容：用原生 overflow_y_scroll（按内容定高、
                        // max_h 封顶后内部滚动）。kit 的 overflow_y_scrollbar
                        // 根节点是 size_full，在弹窗这种高度 auto 的父容器里
                        // 高度会塌到 0（之前窄条 bug 的原因），只适合定高父容器。
                        // 弹窗根 occlude 身后 hitbox：backdrop 报未 hover，
                        // 内部按下到不了它的关闭 handler（点卡片不误关）；
                        // 而窗口级文字选择落锚不查 hover，照常工作，
                        // 按住拖选与背景点击关闭得以共存（不用 stop 截停，
                        // 否则会连选择落锚一起掐掉）。
                        // 首行右上 X：退出展开（背景点击/ESC 同样退出）。
                        let close_view = view.clone();
                        v_flex()
                            .popover_style(cx)
                            .p_3()
                            .w(px(preview_w))
                            .max_h(px(vh * 0.9))
                            .id("preview-scroll")
                            .overflow_y_scroll()
                            .occlude()
                            .child(
                                h_flex().justify_end().child(
                                    Button::new("preview-close")
                                        .ghost()
                                        .icon(Icon::new(AssetIconName::X).small())
                                        .on_click(move |_, _, cx: &mut App| {
                                            close_view.update(cx, |v, cx| {
                                                v.preview = None;
                                                v.preview_focus = None;
                                                cx.notify();
                                            });
                                        }),
                                ),
                            )
                            .child(preview.into_any_element())
                    }),
            );
        }
        if let (Some(lb), Some(focus)) = (self.lightbox.clone(), self.lightbox_focus.clone()) {
            let v = view.clone();
            let wh = window.window_handle();
            stack = stack.child(
                Dialog::new(cx)
                    .open(true)
                    .focus_handle(focus)
                    .layer(1, true)
                    .close_on_escape(true)
                    .close_on_backdrop_press(true)
                    .on_open_change(move |open, _, _, cx: &mut App| {
                        if !open {
                            Self::close_lightbox(&v, wh, cx);
                        }
                    })
                    .backdrop(
                        div()
                            .size_full()
                            .bg(hsla(0.0, 0.0, 0.0, 0.85))
                            .into_any_element(),
                    )
                    .popup(
                        div()
                            .flex()
                            .items_center()
                            .justify_center()
                            .p_4()
                            .child(lb.into_any_element()),
                    ),
            );
        }
        stack.into_any_element()
    }
}

/// 加载骨架屏：模仿卡片结构（头像行 + 两行正文 + 三张缩略图）。
fn loading_skeleton() -> AnyElement {
    v_flex()
        .gap_2()
        .p_3()
        .border_1()
        .rounded_lg()
        .child(
            h_flex()
                .gap_2()
                .items_center()
                .child(Skeleton::new().w(px(36.)).h(px(36.)).rounded_full())
                .child(
                    v_flex()
                        .gap_1()
                        .flex_1()
                        .child(Skeleton::new().w(px(120.)).h(px(14.)))
                        .child(Skeleton::new().w(px(200.)).h(px(12.)).secondary()),
                ),
        )
        .child(Skeleton::new().h(px(14.)))
        .child(Skeleton::new().h(px(14.)).secondary())
        .child(
            h_flex()
                .gap_2()
                .child(Skeleton::new().w(px(70.)).h(px(70.)).rounded_md())
                .child(
                    Skeleton::new()
                        .w(px(70.))
                        .h(px(70.))
                        .rounded_md()
                        .secondary(),
                )
                .child(Skeleton::new().w(px(70.)).h(px(70.)).rounded_md()),
        )
        .into_any_element()
}

impl ExplorerView {
    /// 查询按钮 / 分页共用：解析筛选 → 执行查询，失败上屏。闭包里只调它。
    fn run_query(
        view: &Entity<Self>,
        page: u32,
        window_handle: gpui_kit::AnyWindowHandle,
        cx: &mut App,
    ) {
        match view.read(cx).collect_filters(cx) {
            Ok(filters) => execute_query(view.clone(), filters, page, window_handle, cx),
            Err(msg) => {
                warn!("query rejected: {msg}");
                let _ = window_handle.update(cx, |_, window, cx| {
                    notify_error(window, cx, "查询失败", &msg);
                });
            }
        }
    }

    /// 导出 HTML：原生目录选择 → 全量查询组装 → 入队。闭包里只调它。
    fn export_posts(view: &Entity<Self>, wh: gpui_kit::AnyWindowHandle, cx: &mut App) {
        let filters = match view.read(cx).collect_filters(cx) {
            Ok(f) => f,
            Err(msg) => {
                warn!("export rejected: {msg}");
                let _ = wh.update(cx, |_, window, cx| {
                    notify_error(window, cx, "导出失败", &msg);
                });
                return;
            }
        };
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("选择导出目录".into()),
        });
        let client: BackendClient = cx.read_global(|c: &BackendClient, _| c.clone());
        cx.spawn(async move |cx| {
            let dir = match picked.await {
                Ok(Ok(Some(mut paths))) if !paths.is_empty() => paths.remove(0),
                _ => {
                    cx.update(|cx| {
                        let _ = wh.update(cx, |_, window, cx| {
                            notify_info(window, cx, "已取消导出");
                        });
                    });
                    return;
                }
            };
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let options = ExportJobOptions {
                query: filters.to_batch_query(),
                output: ExportOutputConfig {
                    task_name: format!("weiback_export_{now}"),
                    export_dir: dir,
                },
            };
            let result = client.call(StartTask(TaskRequest::Export(options))).await;
            cx.update(|cx| {
                let _ = wh.update(cx, |_, window, cx| match &result {
                    Ok(()) => {
                        info!("export enqueued");
                        notify_success(window, cx, "导出任务已成功启动")
                    }
                    Err(e) => {
                        error!("export failed to start: {e}");
                        notify_error(window, cx, "启动导出任务失败", e)
                    }
                });
            });
        })
        .detach();
    }

    /// 重备份筛选结果（全量查询）。闭包里只调它。
    fn rebackup_posts(view: &Entity<Self>, wh: gpui_kit::AnyWindowHandle, cx: &mut App) {
        Self::run_batch(
            view,
            wh,
            cx,
            "rebackup",
            "批量重新备份任务已成功启动",
            |client, query| async move {
                client
                    .call(StartTask(TaskRequest::RebackupPosts(query)))
                    .await
            },
        );
    }

    /// 重备份缺失图片（全量查询）。闭包里只调它。
    fn rebackup_missing_images(view: &Entity<Self>, wh: gpui_kit::AnyWindowHandle, cx: &mut App) {
        Self::run_batch(
            view,
            wh,
            cx,
            "rebackup-missing",
            "重新备份缺失图片任务已成功启动",
            |client, query| async move {
                client
                    .call(StartTask(TaskRequest::RebackupMissingImages(query)))
                    .await
            },
        );
    }

    /// 两个重备份按钮的公共流程：解析筛选 → 全量查询 → 入队 → 上屏。
    fn run_batch<Fut>(
        view: &Entity<Self>,
        wh: gpui_kit::AnyWindowHandle,
        cx: &mut App,
        action: &'static str,
        success_msg: &'static str,
        run: impl FnOnce(BackendClient, weiback::core::task::PostQuery) -> Fut + Send + 'static,
    ) where
        Fut: Future<Output = BackendResult<()>> + Send + 'static,
    {
        let query = match view.read(cx).collect_filters(cx) {
            Ok(f) => f.to_batch_query(),
            Err(msg) => {
                warn!("{action} rejected: {msg}");
                let _ = wh.update(cx, |_, window, cx| {
                    notify_error(window, cx, "任务启动失败", &msg);
                });
                return;
            }
        };
        let client: BackendClient = cx.read_global(|c: &BackendClient, _| c.clone());
        cx.spawn(async move |cx| {
            let result = run(client, query).await;
            cx.update(|cx| {
                let _ = wh.update(cx, |_, window, cx| match &result {
                    Ok(()) => {
                        info!("{action} enqueued");
                        notify_success(window, cx, success_msg)
                    }
                    Err(e) => {
                        error!("{action} failed to start: {e}");
                        notify_error(window, cx, "任务启动失败", e)
                    }
                });
            });
        })
        .detach();
    }

    /// 清空筛选复位（含日期与页码）。闭包里只调它。
    fn clear_filters(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.selector.update(cx, |s, cx| s.clear(window, cx));
        self.search_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.date_range
            .update(cx, |s, cx| s.set_date(Date::Range(None, None), window, cx));
        self.fav_only = false;
        self.reverse_result = false;
        self.cards.clear();
        self.total_items = 0;
        self.page = 1;
        self.queried = false;
        cx.notify();
    }

    /// 筛选区（含折叠触发头）：触发头常显，字段收进 `Collapsible.content`。
    fn render_filter_section(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let view = cx.entity();
        let open = self.filters_open;
        let header = h_flex().w_full().child(
            Button::new("toggle-filters")
                .ghost()
                .xsmall()
                .icon(if open {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                })
                .label("筛选条件")
                .on_click(move |_, _, cx: &mut App| {
                    view.update(cx, |v, cx| {
                        v.filters_open = !v.filters_open;
                        cx.notify();
                    });
                }),
        );
        Collapsible::new()
            .w_full()
            .gap_2()
            .open(open)
            .child(header)
            .content(self.render_filter_fields(window, cx))
            .into_any_element()
    }

    /// 筛选字段布局（`Collapsible` 的可折叠内容）：
    /// - 宽屏两行：用户（固定 360，左对齐） + 关键词（`flex_1` 吃掉剩余宽度，
    ///   长文本最受益）；日期（同用户列等宽 360，不再全屏拉长） + 两个选项
    ///   右侧 inline 居中，填掉原来的右侧空白。
    /// - 窄屏单列堆叠：全宽无右侧空白，天然合理。
    fn render_filter_fields(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let user_field = UserSelector::render_input(&self.selector, cx);
        let user_cell = v_flex()
            .gap_1()
            .child(user_field)
            .child(self.selector.read(cx).render_hint(cx));
        let search_field = Input::new(&self.search_input).pl_0().prefix(
            div().w(px(90.)).child(
                Select::new(&self.search_mode_select)
                    .pr_0()
                    .appearance(false),
            ),
        );
        let range_field = DatePicker::new(&self.date_range).placeholder("选择日期范围");
        let fav_view = cx.entity();
        let rev_view = cx.entity();
        let options = h_flex()
            .gap_4()
            .items_center()
            .child(
                Checkbox::new("fav-only")
                    .label("仅看收藏")
                    .checked(self.fav_only)
                    .on_click(move |checked, _, cx| {
                        cx.update_entity(&fav_view, |this, cx| {
                            this.fav_only = *checked;
                            cx.notify();
                        });
                    }),
            )
            .child(
                Checkbox::new("reverse")
                    .label("结果逆序")
                    .checked(self.reverse_result)
                    .on_click(move |checked, _, cx| {
                        cx.update_entity(&rev_view, |this, cx| {
                            this.reverse_result = *checked;
                            cx.notify();
                        });
                    }),
            );

        if is_wide(window) {
            v_flex()
                .gap_3()
                .child(
                    h_flex()
                        .gap_3()
                        .items_start()
                        .child(div().w(px(360.)).flex_none().child(user_cell))
                        .child(div().flex_1().min_w(px(280.)).child(search_field)),
                )
                .child(
                    h_flex()
                        .gap_3()
                        .items_center()
                        .child(div().w(px(360.)).flex_none().child(range_field))
                        .child(div().flex_1().child(options)),
                )
                .into_any_element()
        } else {
            v_flex()
                .gap_3()
                .child(user_cell)
                .child(search_field)
                .child(range_field)
                .child(options)
                .into_any_element()
        }
    }

    /// 操作行（常显，不随筛选区折叠）：左组筛选动作，右组批量操作靠右边界。
    fn render_controls(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let view = cx.entity();
        let query_view = view.clone();
        let query_window = window.window_handle();
        let clear_view = view.clone();
        let export_view = view.clone();
        let export_window = window.window_handle();
        let rebackup_view = view.clone();
        let rebackup_window = window.window_handle();
        let missing_view = view.clone();
        let missing_window = window.window_handle();
        // 本地忙（乐观）或全局有任务在跑时禁用筛选。
        let busy = self.busy || self.monitor.read(cx).is_busy();
        h_flex()
            .gap_2()
            .flex_wrap()
            .justify_between()
            .items_center()
            .w_full()
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("query-posts")
                            .primary()
                            .label(if busy { "筛选中…" } else { "筛选" })
                            .disabled(busy)
                            .on_click(move |_, _, cx: &mut App| {
                                // 沿用当前页码，不强制回第 1 页。
                                let page = query_view.read(cx).page;
                                Self::run_query(&query_view, page, query_window, cx);
                            }),
                    )
                    .child(
                        Button::new("clear-filters")
                            .ghost()
                            .label("清空筛选")
                            .on_click(move |_, window, cx: &mut App| {
                                clear_view.update(cx, |v, cx| v.clear_filters(window, cx));
                            }),
                    ),
            )
            .child(
                h_flex()
                    .gap_2()
                    .flex_wrap()
                    .justify_end()
                    .child(
                        Button::new("export-posts")
                            .label("导出为 HTML")
                            .disabled(busy)
                            .on_click(move |_, _, cx: &mut App| {
                                Self::export_posts(&export_view, export_window, cx);
                            }),
                    )
                    .child(
                        Button::new("rebackup-posts")
                            .label("重新备份筛选结果")
                            .disabled(busy)
                            .on_click(move |_, _, cx: &mut App| {
                                Self::rebackup_posts(&rebackup_view, rebackup_window, cx);
                            }),
                    )
                    .child(
                        Button::new("rebackup-missing")
                            .label("重新备份缺失图片")
                            .disabled(busy)
                            .on_click(move |_, _, cx: &mut App| {
                                Self::rebackup_missing_images(&missing_view, missing_window, cx);
                            }),
                    ),
            )
            .into_any_element()
    }

    /// 结果区：未查询为骨架屏，否则计数行 + 瀑布流宫格。
    fn render_results(&self, window: &mut Window, _cx: &mut Context<Self>) -> AnyElement {
        if !self.queried {
            return v_flex()
                .gap_3()
                .flex_1()
                .min_h_0()
                .overflow_y_scrollbar()
                .id("explorer-post-loading")
                .pr(px(20.))
                .child(loading_skeleton())
                .child(loading_skeleton())
                .child(loading_skeleton())
                .into_any_element();
        }
        let header = if self.total_items == 0 {
            "没有找到符合条件的帖子".to_string()
        } else {
            format!("共 {} 条", self.total_items)
        };
        let mut grid = h_flex().gap_3().items_start().w_full().flex_1().min_h_0();
        // 瀑布流：轮询分列，各列独立堆叠，行间不对齐。
        let n = column_count(window, self.cards.len());
        let mut buckets: Vec<Vec<Entity<PostCardView>>> = (0..n).map(|_| Vec::new()).collect();
        for (i, card) in self.cards.iter().enumerate() {
            buckets[i % n].push(card.clone());
        }
        for bucket in buckets {
            let mut column = v_flex().gap_3().flex_1().min_w_0();
            for card in bucket {
                column = column.child(card.into_any_element());
            }
            grid = grid.child(column);
        }
        // 滚动条为覆盖式（overlay，不占布局，总宽约 16px，见 kit
        // `scrollbar.rs` 的 WIDTH）：右侧留 20px，让滚动条贴在最右列
        // 卡片边框右侧、不再压住边框。
        v_flex()
            .gap_3()
            .flex_1()
            .min_h_0()
            .child(div().text_sm().child(header))
            .child(
                grid.overflow_y_scrollbar()
                    .id("explorer-post-columns")
                    .pr(px(20.)),
            )
            .into_any_element()
    }

    /// 底部状态行 + 分页条（仅出结果后展示）。
    fn render_status_row(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let view = cx.entity();
        let page_view = view.clone();
        let page_window = window.window_handle();
        let status = format!(
            "第 {} 页 / 共 {} 页",
            self.page.min(self.total_pages()),
            self.total_pages()
        );
        let current = self.page.min(self.total_pages()) as usize;
        let total = self.total_pages() as usize;
        let jump_view = view.clone();
        let jump_window = window.window_handle();
        h_flex()
            .gap_3()
            .items_center()
            .justify_between()
            .child(div().text_sm().child(status))
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        Pagination::new("explorer-pagination")
                            .current_page(current)
                            .total_pages(total)
                            .on_click(move |page, _, cx: &mut App| {
                                Self::run_query(&page_view, *page as u32, page_window, cx);
                            }),
                    )
                    .child(div().w(px(72.)).child(Input::new(&self.jump_input)))
                    .child(Button::new("jump-to-page").label("跳页").on_click(
                        move |_, _, cx: &mut App| {
                            Self::jump_to_page(&jump_view, jump_window, cx);
                        },
                    )),
            )
            .into_any_element()
    }
}

impl Render for ExplorerView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut col = v_flex().gap_4().h_full().child(
            v_flex()
                .gap_3()
                .child(self.render_filter_section(window, cx))
                .child(self.render_controls(window, cx)),
        );
        col = col.child(self.render_results(window, cx));
        if self.queried {
            col = col.child(self.render_status_row(window, cx));
        }
        if self.preview.is_some() || self.lightbox.is_some() {
            col = col.child(self.render_overlays(window, cx));
        }
        col.into_any_element()
    }
}
