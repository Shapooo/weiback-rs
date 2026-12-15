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
mod render;
mod state;

use ops::execute_query;
use state::CollectedFilters;

use gpui_kit::component::calendar::Date;
use gpui_kit::component::date_picker::DatePickerState;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::select::{SelectEvent, SelectState};
use gpui_kit::component::{IndexPath, v_flex};
use gpui_kit::{AppContext as _, *};
use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};
use tracing::{error, info, warn};
use weiback::core::TaskRequest;
use weiback::core::task::{AttachedImage, ExportJobOptions, ExportOutputConfig, SearchTerm};

use crate::backend::{BackendClient, BackendResult, StartTask};
use crate::components::lightbox::LightboxView;
use crate::components::post_card::{
    CARD_GRID_GAP_PX, CARD_MIN_WIDTH_PX, CardCallbacks, PostCardView,
};
use crate::components::task_monitor::TaskMonitor;
use crate::components::user_selector::UserSelector;
use crate::ui_bridge::{notify_error, notify_info, notify_success};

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
                    jiff::tz::TimeZone::UTC
                        .to_timestamp(d.at(0, 0, 0, 0))
                        .map(|t| t.as_second())
                        .unwrap_or(0)
                }),
                end.map(|d| {
                    jiff::tz::TimeZone::UTC
                        .to_timestamp(d.at(23, 59, 59, 0))
                        .map(|t| t.as_second())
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
        let Some(data) = card.update(cx, |c, _| c.card_data()).ok() else {
            return;
        };
        let del_view = view.clone();
        let img_view = view.clone();
        let focus = cx.focus_handle();
        let preview = cx.new(|cx| {
            PostCardView::assembled(
                data,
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
        // 先丢纹理再清状态：原图 / 视频帧的 RGBA 常驻即泄漏（框架资产缓存无淘汰）。
        // 需要 Window 才能 `drop_image`，所以借窗口句柄做一次（不依赖窗口还开着）。
        if let Some(lb) = view.read(cx).lightbox.clone() {
            let _ = wh.update(cx, |_, window, cx| {
                lb.update(cx, |l, cx| l.evict_all_textures(window, cx));
            });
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
            let result = client
                .call(StartTask::new(TaskRequest::Export(options)))
                .await;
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
                    .call(StartTask::new(TaskRequest::RebackupPosts(query)))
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
                    .call(StartTask::new(TaskRequest::RebackupMissingImages(query)))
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
