//! 内容浏览与处理页：筛选 + 查询 + 卡片网格 + 分页，对标 Tauri 版 `ContentExplorer.tsx`。
//!
//! - 进入页面自动按当前筛选查第 1 页；查询按钮沿用当前页码（不强制回 1）。
//! - 卡片固定宽度自动换行（列数随窗口宽度自适应），宫格为带常显滚动条的
//!   `Scrollable` 独立滚动区，底部状态行 + 分页条常显。
//! - 清空筛选复位（含日期与页码）。
//!
//! 未做（后续）：批量操作（导出/重备份）、单卡操作、全文预览/大图、
//! 富文本、跳页输入、UTC/本地时区对齐。

use gpui_kit::component::Disableable as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::calendar::Date;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::date_picker::{DatePicker, DatePickerState};
use gpui_kit::component::group_box::GroupBox;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::pagination::Pagination;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::select::{Select, SelectEvent, SelectState};
use gpui_kit::component::skeleton::Skeleton;
use gpui_kit::component::{IndexPath, h_flex, v_flex};
use gpui_kit::{AppContext as _, *};
use weiback::core::task::{PostQuery, SearchTerm};

use super::common::is_wide;
use super::online_backup::lookup_hint;
use crate::app::{SEARCH_MODES, USER_MODES};
use crate::backend::{BackendClient, notify_error};
use crate::components::post_card::{CARD_GRID_GAP_PX, CARD_MIN_WIDTH_PX, PostCardView};

/// 与 Tauri 版一致：12 条/页，卡片内最多 3 张缩略图。
const POSTS_PER_PAGE: u32 = 12;
const MAX_CARD_IMAGES: usize = 3;
/// 内容区宽度估算：视口减侧边栏（展开 220；折叠 48，此时少算列偏安全，
/// 卡片只会更宽不会溢出）减右列 p_5 两侧内边距。
const SIDEBAR_WIDTH_PX: f32 = 220.0;
const PAGE_PADDING_X_PX: f32 = 40.0;

/// 瀑布流列数：按 MIN 宽度能装下几列就算几列（不超过卡片数）。
fn column_count(window: &Window, card_count: usize) -> usize {
    let viewport_w: f32 = window.viewport_size().width.into();
    let content = (viewport_w - SIDEBAR_WIDTH_PX - PAGE_PADDING_X_PX).max(0.0);
    let by_width =
        ((content + CARD_GRID_GAP_PX) / (CARD_MIN_WIDTH_PX + CARD_GRID_GAP_PX)).floor() as usize;
    by_width.max(1).min(card_count.max(1))
}

pub struct ExplorerView {
    user_input: Entity<InputState>,
    search_input: Entity<InputState>,
    user_mode_select: Entity<SelectState<Vec<&'static str>>>,
    search_mode_select: Entity<SelectState<Vec<&'static str>>>,
    user_mode_idx: usize,
    search_mode_idx: usize,
    date_range: Entity<DatePickerState>,
    fav_only: bool,
    reverse_result: bool,
    cards: Vec<Entity<PostCardView>>,
    total_items: u64,
    page: u32,
    queried: bool,
    busy: bool,
    _subs: Vec<Subscription>,
}

impl ExplorerView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let user_mode_select = cx.new(|cx| {
            SelectState::new(
                USER_MODES.to_vec(),
                Some(IndexPath::default().row(0)),
                window,
                cx,
            )
        });
        let search_mode_select = cx.new(|cx| {
            SelectState::new(
                SEARCH_MODES.to_vec(),
                Some(IndexPath::default().row(0)),
                window,
                cx,
            )
        });
        let mut this = Self {
            user_input: cx.new(|cx| InputState::new(window, cx).placeholder("输入用户名搜索…")),
            search_input: cx.new(|cx| InputState::new(window, cx).placeholder("搜索正文关键词…")),
            user_mode_select: user_mode_select.clone(),
            search_mode_select: search_mode_select.clone(),
            user_mode_idx: 0,
            search_mode_idx: 0,
            date_range: cx.new(|cx| DatePickerState::range(window, cx)),
            fav_only: false,
            reverse_result: false,
            cards: Vec::new(),
            total_items: 0,
            page: 1,
            queried: false,
            busy: false,
            _subs: Vec::new(),
        };
        this._subs.push(cx.subscribe_in(
            &this.user_mode_select,
            window,
            |this: &mut Self,
             _: &Entity<SelectState<Vec<&'static str>>>,
             event: &SelectEvent<Vec<&'static str>>,
             _,
             cx| {
                if let SelectEvent::Confirm(Some(value)) = event
                    && let Some(idx) = USER_MODES.iter().position(|s| s == value)
                {
                    this.user_mode_idx = idx;
                    cx.notify();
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
        // 进入页面自动展示第 1 页（默认空筛选）。
        let wh = window.window_handle();
        cx.spawn(async move |weak, cx| {
            cx.update(|cx| {
                if let Some(view) = weak.upgrade() {
                    execute_query(view, CollectedFilters::default(), 1, wh, cx);
                }
            });
        })
        .detach();
        this
    }

    /// 从表单组装筛选（用户解析是异步的，在查询延续里做）。
    fn collect_filters(&self, cx: &App) -> CollectedFilters {
        let user_text = self.user_input.read(cx).value().trim().to_string();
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
        CollectedFilters {
            user_text,
            user_mode_idx: self.user_mode_idx,
            search_term,
            start_date,
            end_date,
            is_favorited: self.fav_only,
            reverse_order: self.reverse_result,
        }
    }

    fn total_pages(&self) -> u32 {
        (self.total_items.div_ceil(POSTS_PER_PAGE as u64).max(1)) as u32
    }
}

#[derive(Clone, Default)]
struct CollectedFilters {
    user_text: String,
    user_mode_idx: usize,
    search_term: Option<SearchTerm>,
    start_date: Option<i64>,
    end_date: Option<i64>,
    is_favorited: bool,
    reverse_order: bool,
}

/// 执行一页查询：用户输入在延续里重新解析，结果建成卡片 Entity。
/// 若请求页超出总页（筛选收窄后页码过期），自动纠正到末页重查一次。
fn execute_query(
    view: Entity<ExplorerView>,
    filters: CollectedFilters,
    page: u32,
    window_handle: gpui_kit::AnyWindowHandle,
    cx: &mut App,
) {
    let client: BackendClient = cx.read_global(|c: &BackendClient, _| c.clone());
    view.update(cx, |v, cx| {
        v.busy = true;
        cx.notify();
    });
    let done = view.clone();
    let wh = window_handle;
    cx.spawn(async move |cx| {
        let user_id = if filters.user_text.is_empty() {
            Ok(None)
        } else {
            match lookup_hint(&client, filters.user_mode_idx, &filters.user_text).await {
                (_, Some(uid)) => Ok(Some(uid)),
                (hint, None) => Err(if hint.is_empty() {
                    "无法解析该用户".to_string()
                } else {
                    hint
                }),
            }
        };
        let query = match user_id {
            Ok(user_id) => PostQuery {
                user_id,
                start_date: filters.start_date,
                end_date: filters.end_date,
                search_term: filters.search_term.clone(),
                is_favorited: filters.is_favorited,
                reverse_order: filters.reverse_order,
                page,
                posts_per_page: POSTS_PER_PAGE,
            },
            Err(msg) => {
                cx.update(|cx| {
                    let _ = wh.update(cx, |_, window, cx| {
                        notify_error(window, cx, "查询失败", &msg);
                    });
                });
                cx.update(|cx| {
                    done.update(cx, |v, cx| {
                        v.busy = false;
                        cx.notify();
                    });
                });
                return;
            }
        };
        let result = client.query_posts(query).await;
        cx.update(|cx| {
            let _ = wh.update(cx, |_, window, cx| match result {
                Ok(paged) => {
                    let total_pages =
                        (paged.total_items.div_ceil(POSTS_PER_PAGE as u64).max(1)) as u32;
                    if page > total_pages && paged.total_items > 0 {
                        execute_query(done.clone(), filters.clone(), total_pages, wh, cx);
                        return;
                    }
                    done.update(cx, |v, cx| {
                        v.total_items = paged.total_items;
                        v.page = page;
                        v.queried = true;
                        v.busy = false;
                        v.cards = paged
                            .posts
                            .into_iter()
                            .map(|info| {
                                cx.new(|cx| PostCardView::new(info, MAX_CARD_IMAGES, window, cx))
                            })
                            .collect();
                        cx.notify();
                    });
                }
                Err(e) => {
                    done.update(cx, |v, cx| {
                        v.busy = false;
                        cx.notify();
                    });
                    notify_error(window, cx, "查询失败", &e);
                }
            });
        });
    })
    .detach();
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

impl Render for ExplorerView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let view = cx.entity();

        let user_field = Input::new(&self.user_input).pl_0().prefix(
            div()
                .w(px(90.))
                .child(Select::new(&self.user_mode_select).pr_0().appearance(false)),
        );
        let search_field = Input::new(&self.search_input).pl_0().prefix(
            div().w(px(90.)).child(
                Select::new(&self.search_mode_select)
                    .pr_0()
                    .appearance(false),
            ),
        );
        let range_field = DatePicker::new(&self.date_range).placeholder("选择日期范围");

        let filter_grid = if is_wide(window) {
            v_flex()
                .gap_3()
                .child(
                    h_flex()
                        .gap_3()
                        .child(div().flex_1().min_w(px(280.)).child(user_field))
                        .child(div().flex_1().min_w(px(280.)).child(search_field)),
                )
                .child(range_field)
                .into_any_element()
        } else {
            v_flex()
                .gap_3()
                .child(user_field)
                .child(search_field)
                .child(range_field)
                .into_any_element()
        };

        let fav_view = view.clone();
        let rev_view = view.clone();
        let query_view = view.clone();
        let query_window = window.window_handle();
        let busy = self.busy;
        let mut col = v_flex().gap_4().h_full().child(
            GroupBox::new().title("查询与批量处理").child(
                v_flex()
                    .gap_3()
                    .child(filter_grid)
                    .child(
                        h_flex()
                            .gap_4()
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
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                Button::new("query-posts")
                                    .primary()
                                    .label(if busy { "查询中…" } else { "查询" })
                                    .disabled(busy)
                                    .on_click(move |_, _, cx: &mut App| {
                                        // 沿用当前页码，不强制回第 1 页。
                                        let page = query_view.read(cx).page;
                                        let filters = query_view.read(cx).collect_filters(cx);
                                        execute_query(
                                            query_view.clone(),
                                            filters,
                                            page,
                                            query_window,
                                            cx,
                                        );
                                    }),
                            )
                            .child({
                                let v = view.clone();
                                Button::new("clear-filters")
                                    .ghost()
                                    .label("清空筛选")
                                    .on_click(move |_, window, cx: &mut App| {
                                        v.update(cx, |v, cx| {
                                            v.user_input
                                                .update(cx, |s, cx| s.set_value("", window, cx));
                                            v.search_input
                                                .update(cx, |s, cx| s.set_value("", window, cx));
                                            v.date_range.update(cx, |s, cx| {
                                                s.set_date(Date::Range(None, None), window, cx)
                                            });
                                            v.fav_only = false;
                                            v.reverse_result = false;
                                            v.cards.clear();
                                            v.total_items = 0;
                                            v.page = 1;
                                            v.queried = false;
                                            cx.notify();
                                        });
                                    })
                            }),
                    )
                    .child(div().child("对筛选结果进行操作"))
                    .child(
                        h_flex()
                            .gap_2()
                            .flex_wrap()
                            .child(Button::new("export-posts").label("导出为 HTML").on_click(
                                |_, _, _| {
                                    println!("[stub] export_posts()");
                                },
                            ))
                            .child(
                                Button::new("rebackup-posts")
                                    .label("重新备份筛选结果")
                                    .on_click(|_, _, _| {
                                        println!("[stub] rebackup_posts()");
                                    }),
                            )
                            .child(
                                Button::new("rebackup-missing")
                                    .label("重新备份缺失图片")
                                    .on_click(|_, _, _| {
                                        println!("[stub] rebackup_missing_images()");
                                    }),
                            ),
                    ),
            ),
        );
        // 结果区：加载中为骨架屏；出结果后是计数行 + 可滚动宫格 + 常显状态/分页行。
        if !self.queried {
            col = col.child(
                v_flex()
                    .gap_3()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scrollbar()
                    .id("explorer-post-loading")
                    .child(loading_skeleton())
                    .child(loading_skeleton())
                    .child(loading_skeleton()),
            );
            return col.into_any_element();
        }
        let header = if self.total_items == 0 {
            "没有找到符合条件的帖子".to_string()
        } else {
            format!("共 {} 条", self.total_items)
        };
        col = col.child(div().text_sm().child(header));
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
        col = col.child(grid.overflow_y_scrollbar().id("explorer-post-columns"));
        let status = format!(
            "第 {} 页 / 共 {} 页",
            self.page.min(self.total_pages()),
            self.total_pages()
        );
        let page_view = view.clone();
        let page_window = window.window_handle();
        let current = self.page.min(self.total_pages()) as usize;
        let total = self.total_pages() as usize;
        col = col.child(
            h_flex()
                .gap_3()
                .items_center()
                .justify_between()
                .child(div().text_sm().child(status))
                .child(
                    Pagination::new("explorer-pagination")
                        .current_page(current)
                        .total_pages(total)
                        .on_click(move |page, _, cx: &mut App| {
                            let filters = page_view.read(cx).collect_filters(cx);
                            execute_query(
                                page_view.clone(),
                                filters,
                                *page as u32,
                                page_window,
                                cx,
                            );
                        }),
                ),
        );
        col.into_any_element()
    }
}
