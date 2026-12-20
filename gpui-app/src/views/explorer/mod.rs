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
//! 真 masonry 需手写列，见 `state::column_count` 与 `render_results`。

mod ops;
mod render;
mod state;

use ops::{execute_query, export_job};
use state::CollectedFilters;

use gpui_kit::component::calendar::Date;
use gpui_kit::component::date_picker::DatePickerState;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::select::{SelectEvent, SelectState};
use gpui_kit::component::{IndexPath, v_flex};
use gpui_kit::{AppContext as _, *};
use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};
use tracing::warn;
use weiback::core::TaskRequest;
use weiback::core::task::{AttachedImage, SearchTerm};

use crate::components::lightbox::LightboxView;
use crate::components::post_card::{CardCallbacks, PostCardView};
use crate::components::task_monitor::TaskMonitor;
use crate::components::user_selector::UserSelector;
use crate::ui_bridge::{notify_error, notify_info, submit_task_action};

/// 正文搜索模式下拉。
const SEARCH_MODES: [&str; 2] = ["模糊", "严格"];

/// 与 Tauri 版一致：12 条/页。
pub(crate) const POSTS_PER_PAGE: u32 = 12;

/// 预览弹窗宽度：随视口动态变化（视口宽减两侧留白），宽屏封顶居中，
/// 避免固定宽度在大屏上过窄逼仄、小屏上溢出。
const PREVIEW_MAX_WIDTH_PX: f32 = 880.0;
const PREVIEW_H_MARGIN_PX: f32 = 80.0;
const PREVIEW_MIN_WIDTH_PX: f32 = 320.0;

/// 经窗口句柄操作窗口，失败时留日志而不是用 `let _ =` 静默吞掉。
///
/// 同步事件派发/窗口更新栈内窗口已从 `cx.windows` 取出，这里会返回 Err
/// （表现为提示/聚焦静默失效，见 `docs/ai/gpui.md` 第 4 条）；能拿到回调的
/// `&mut Window` 时应优先直接用它。
fn update_window(
    wh: gpui_kit::AnyWindowHandle,
    cx: &mut App,
    action: &str,
    f: impl FnOnce(&mut Window, &mut App),
) {
    if let Err(err) = wh.update(cx, |_, window, cx| f(window, cx)) {
        warn!("{action}: window update failed: {err}");
    }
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
                    // 订阅回调由 `invoke_subscriber*` 以 `subscriber.update` 形式调用，
                    // 回调期间 Self 已被租借：直接 `cx.entity().read/update` 会二次租借
                    // panic。延迟到本轮 effect 结束（实体与窗口都已归还）再执行跳页。
                    let view = cx.entity();
                    cx.defer(move |cx| Self::jump_to_page(&view, jump_wh, cx));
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
                update_window(wh, cx, "跳页失败提示", |window, cx| {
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
                update_window(wh, cx, "刷新失败提示", |window, cx| {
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
        window: &mut Window,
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
                    on_image: Some(Rc::new(move |image, window, cx| {
                        ExplorerView::open_lightbox(&img_view, image, window, cx);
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
        // 同步事件派发中窗口已从 `cx.windows` 取出，不能用 `window_handle.update`
        // （必然返回 Err，focus trap 不生效）；直接用回调给的真实窗口聚焦。
        window.focus(&focus, cx);
    }

    /// 打开灯箱：按附图建全量加载视图（`layer 1`，焦点入 trap；关闭时焦点回到预览）。
    pub(crate) fn open_lightbox(
        view: &Entity<Self>,
        image: AttachedImage,
        window: &mut Window,
        cx: &mut App,
    ) {
        let close_view = view.clone();
        let focus = cx.focus_handle();
        let entity = cx.new(|cx| {
            let mut lb = LightboxView::new(image, cx);
            lb.set_on_close(Rc::new(move |window, cx| {
                Self::close_lightbox(&close_view, window, cx);
            }));
            lb
        });
        view.update(cx, |v, cx| {
            v.lightbox = Some(entity);
            v.lightbox_focus = Some(focus.clone());
            cx.notify();
        });
        // 同 `open_preview`：用真实窗口直接聚焦，不绕 `window_handle.update`。
        window.focus(&focus, cx);
    }

    /// 关闭灯箱并把焦点还给预览（预览若还在；图片点击与 ESC/背景关闭共用）。
    fn close_lightbox(view: &Entity<Self>, window: &mut Window, cx: &mut App) {
        let (preview_focus, lightbox) = {
            let v = view.read(cx);
            (v.preview_focus.clone(), v.lightbox.clone())
        };
        // 先丢纹理再清状态：原图 / 视频帧的 RGBA 常驻即泄漏（框架资产缓存无淘汰）。
        // 这里已经拿到真实窗口（回调参数），不再绕 `window_handle.update`：同步事件
        // 派发中窗口已从 `cx.windows` 取出，那个 update 必然返回 Err（纹理/聚焦静默失效）。
        if let Some(lb) = lightbox {
            lb.update(cx, |l, cx| l.evict_all_textures(window, cx));
        }
        view.update(cx, |v, cx| {
            v.lightbox = None;
            v.lightbox_focus = None;
            cx.notify();
        });
        if let Some(focus) = preview_focus {
            window.focus(&focus, cx);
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
                update_window(window_handle, cx, "查询失败提示", |window, cx| {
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
                update_window(wh, cx, "导出失败提示", |window, cx| {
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
        let view = view.clone();
        cx.spawn(async move |cx| {
            let dir = match picked.await {
                Ok(Ok(Some(mut paths))) if !paths.is_empty() => paths.remove(0),
                _ => {
                    cx.update(|cx| {
                        update_window(wh, cx, "取消导出提示", |window, cx| {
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
            let options = export_job(dir, now, &filters);
            cx.update(|cx| {
                submit_task_action(
                    &view,
                    wh,
                    cx,
                    TaskRequest::Export(options),
                    |v| v.busy = true,
                    |v| v.busy = false,
                );
            });
        })
        .detach();
    }

    /// 重备份筛选结果（全量查询）。闭包里只调它。
    fn rebackup_posts(view: &Entity<Self>, wh: gpui_kit::AnyWindowHandle, cx: &mut App) {
        let query = match view.read(cx).collect_filters(cx) {
            Ok(f) => f.to_batch_query(),
            Err(msg) => {
                warn!("rebackup rejected: {msg}");
                update_window(wh, cx, "重备份启动失败提示", |window, cx| {
                    notify_error(window, cx, "任务启动失败", &msg);
                });
                return;
            }
        };
        submit_task_action(
            view,
            wh,
            cx,
            TaskRequest::RebackupPosts(query),
            |v| v.busy = true,
            |v| v.busy = false,
        );
    }

    /// 重备份缺失图片（全量查询）。闭包里只调它。
    fn rebackup_missing_images(view: &Entity<Self>, wh: gpui_kit::AnyWindowHandle, cx: &mut App) {
        let query = match view.read(cx).collect_filters(cx) {
            Ok(f) => f.to_batch_query(),
            Err(msg) => {
                warn!("rebackup-missing rejected: {msg}");
                update_window(
                    wh,
                    cx,
                    "缺失图重备份启动失败提示",
                    |window, cx| {
                        notify_error(window, cx, "任务启动失败", &msg);
                    },
                );
                return;
            }
        };
        submit_task_action(
            view,
            wh,
            cx,
            TaskRequest::RebackupMissingImages(query),
            |v| v.busy = true,
            |v| v.busy = false,
        );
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
