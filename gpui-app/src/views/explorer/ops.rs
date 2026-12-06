//! 内容浏览页的查询执行层：筛选组装产物 + 单页查询。
//!
//! 纯逻辑，无渲染；通过 `Entity<ExplorerView>` 写回，与 `mod.rs` 的渲染分离。

use std::rc::Rc;

use gpui_kit::{AppContext as _, *};
use tracing::{debug, error};
use weiback::core::task::{PostQuery, SearchTerm};

use super::{ExplorerView, POSTS_PER_PAGE};
use crate::backend::{BackendClient, QueryPosts};
use crate::ui_bridge::notify_error;
use crate::components::post_card::{CardCallbacks, OnDeleted, OnImage, OnPreview, PostCardView};

/// 卡片内最多 3 张缩略图（与 Tauri 版一致）。
const MAX_CARD_IMAGES: usize = 3;

#[derive(Clone, Default)]
pub(crate) struct CollectedFilters {
    pub(crate) user_id: Option<i64>,
    pub(crate) search_term: Option<SearchTerm>,
    pub(crate) start_date: Option<i64>,
    pub(crate) end_date: Option<i64>,
    pub(crate) is_favorited: bool,
    pub(crate) reverse_order: bool,
}

impl CollectedFilters {
    /// 批量操作用全量查询：从第 1 页、足够大的页长取全部（对标 Tauri 版）。
    pub(crate) fn to_batch_query(&self) -> PostQuery {
        PostQuery {
            user_id: self.user_id,
            start_date: self.start_date,
            end_date: self.end_date,
            search_term: self.search_term.clone(),
            is_favorited: self.is_favorited,
            reverse_order: self.reverse_order,
            page: 1,
            posts_per_page: 1_000_000,
        }
    }
}

/// 执行一页查询：用户输入在延续里重新解析，结果建成卡片 Entity。
/// 若请求页超出总页（筛选收窄后页码过期），自动纠正到末页重查一次。
pub(crate) fn execute_query(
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
        debug!("query posts: user={:?} page={page}", filters.user_id);
        let query = PostQuery {
            user_id: filters.user_id,
            start_date: filters.start_date,
            end_date: filters.end_date,
            search_term: filters.search_term.clone(),
            is_favorited: filters.is_favorited,
            reverse_order: filters.reverse_order,
            page,
            posts_per_page: POSTS_PER_PAGE,
        };
        let result = client.call(QueryPosts { query }).await;
        cx.update(|cx| {
            let _ = wh.update(cx, |_, window, cx| match result {
                Ok(paged) => {
                    let total_pages =
                        (paged.total_items.div_ceil(POSTS_PER_PAGE as u64).max(1)) as u32;
                    if page > total_pages && paged.total_items > 0 {
                        debug!("page {page} out of range, retry at {total_pages}");
                        execute_query(done.clone(), filters.clone(), total_pages, wh, cx);
                        return;
                    }
                    let refresh_view = done.clone();
                    let on_deleted: OnDeleted = Rc::new(move |_card, wh, cx| {
                        ExplorerView::refresh_current(&refresh_view, wh, cx);
                    });
                    let img_view = done.clone();
                    let on_image: OnImage = Rc::new(move |image, wh, cx| {
                        ExplorerView::open_lightbox(&img_view, image, wh, cx);
                    });
                    let pv_view = done.clone();
                    let on_preview: OnPreview = Rc::new(move |card, wh, cx| {
                        ExplorerView::open_preview(&pv_view, card, wh, cx);
                    });
                    done.update(cx, |v, cx| {
                        v.total_items = paged.total_items;
                        v.page = page;
                        v.queried = true;
                        v.busy = false;
                        v.cards = paged
                            .posts
                            .into_iter()
                            .map(|info| {
                                cx.new(|cx| {
                                    PostCardView::assembled(
                                        info,
                                        MAX_CARD_IMAGES,
                                        false,
                                        CardCallbacks {
                                            on_deleted: Some(on_deleted.clone()),
                                            on_image: Some(on_image.clone()),
                                            on_preview: Some(on_preview.clone()),
                                        },
                                        cx,
                                    )
                                })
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
                    error!("query posts failed: {e}");
                    notify_error(window, cx, "查询失败", &e);
                }
            });
        });
    })
    .detach();
}
