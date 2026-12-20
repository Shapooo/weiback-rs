//! 内容浏览页的查询执行层：筛选组装产物 + 单页查询。
//!
//! 纯逻辑，无渲染；通过 `Entity<ExplorerView>` 写回，与 `mod.rs` 的渲染分离。

use std::path::PathBuf;
use std::rc::Rc;

use gpui_kit::{AppContext as _, *};
use tracing::{debug, error};

use super::state::CollectedFilters;
use super::{ExplorerView, POSTS_PER_PAGE};
use crate::acl::CardData;
use crate::backend::QueryPosts;
use crate::components::post_card::{CardCallbacks, OnDeleted, OnImage, OnPreview, PostCardView};
use crate::ui_bridge::{notify_error, spawn_call};
use weiback::core::task::{ExportJobOptions, ExportOutputConfig};

/// 卡片内最多 3 张缩略图（与 Tauri 版一致）。
const MAX_CARD_IMAGES: usize = 3;

/// 执行一页查询：用户输入在延续里重新解析，结果建成卡片 Entity。
/// 若请求页超出总页（筛选收窄后页码过期），自动纠正到末页重查一次。
pub(crate) fn execute_query(
    view: Entity<ExplorerView>,
    filters: CollectedFilters,
    page: u32,
    window_handle: gpui_kit::AnyWindowHandle,
    cx: &mut App,
) {
    view.update(cx, |v, cx| {
        v.busy = true;
        cx.notify();
    });
    debug!("query posts: user={:?} page={page}", filters.user_id);
    let done = view;
    let query = filters.to_query(page, POSTS_PER_PAGE);
    spawn_call(
        window_handle,
        cx,
        QueryPosts { query },
        move |window, cx, result| match result {
            Ok(paged) => {
                let total_pages = (paged.total_items.div_ceil(POSTS_PER_PAGE as u64).max(1)) as u32;
                if page > total_pages && paged.total_items > 0 {
                    debug!("page {page} out of range, retry at {total_pages}");
                    execute_query(done, filters, total_pages, window_handle, cx);
                    return;
                }
                let refresh_view = done.clone();
                let on_deleted: OnDeleted = Rc::new(move |_card, window, cx| {
                    ExplorerView::refresh_current(&refresh_view, window, cx);
                });
                let img_view = done.clone();
                let on_image: OnImage = Rc::new(move |image, window, cx| {
                    ExplorerView::open_lightbox(&img_view, image, window, cx);
                });
                let pv_view = done.clone();
                let on_preview: OnPreview = Rc::new(move |card, window, cx| {
                    ExplorerView::open_preview(&pv_view, card, window, cx);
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
                                    CardData::from_info(&info),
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
        },
    );
}

/// 导出 HTML 任务参数：目录 + 时间戳生成任务名，查询取全量（批量）查询。
pub(crate) fn export_job(dir: PathBuf, now: u64, filters: &CollectedFilters) -> ExportJobOptions {
    ExportJobOptions {
        query: filters.to_batch_query(),
        output: ExportOutputConfig {
            task_name: format!("weiback_export_{now}"),
            export_dir: dir,
        },
    }
}

#[cfg(test)]
mod tests {
    // 精确导入：`use super::*` 会把 gpui 的 `test` 宏带进来，覆盖 `#[test]`。
    use super::{CollectedFilters, export_job};
    use std::path::PathBuf;

    #[test]
    fn export_job_uses_dir_stamp_and_full_query() {
        let filters = CollectedFilters {
            user_id: Some(7),
            ..CollectedFilters::default()
        };
        let job = export_job(PathBuf::from("/tmp/out"), 1_700_000_000, &filters);
        assert_eq!(job.output.task_name, "weiback_export_1700000000");
        assert_eq!(job.output.export_dir, PathBuf::from("/tmp/out"));
        // 批量查询：第 1 页、全量页长。
        assert_eq!(job.query.page, 1);
        assert!(job.query.posts_per_page > 1000);
        assert_eq!(job.query.user_id, Some(7));
    }
}
