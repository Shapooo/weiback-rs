//! 内容浏览页的查询状态：筛选条件 → `PostQuery`。
//!
//! 纯数据 + 纯映射，不碰 gpui，因此可以单测。渲染在 `render`，动作在 `ops`。
//! 之前这份结构藏在 `ops.rs` 里、且只有"批量查询"一种出口，单页查询是就地
//! 拼的——两处各拼一次 `PostQuery`，字段一加就可能只改到一处。

use weiback::core::task::{PostQuery, SearchTerm};

use crate::components::post_card::{CARD_GRID_GAP_PX, CARD_MIN_WIDTH_PX};

/// 内容区宽度估算：视口减侧边栏（展开 220；折叠 48，此时少算列偏安全，
/// 卡片只会更宽不会溢出）减右列 p_5 两侧内边距。
const SIDEBAR_WIDTH_PX: f32 = 220.0;
const PAGE_PADDING_X_PX: f32 = 40.0;

/// 批量任务一次取的条数（足够大即视作全量）。
const BATCH_PAGE_SIZE: u32 = 1_000_000;

/// 瀑布流列数：按 MIN 宽度能装下几列就算几列（不超过卡片数）。
///
/// 纯函数（只吃视口宽度），窄窗 / 超宽 / 空列表边界见单测。
pub(crate) fn column_count(viewport_w: f32, card_count: usize) -> usize {
    let content = (viewport_w - SIDEBAR_WIDTH_PX - PAGE_PADDING_X_PX).max(0.0);
    let by_width =
        ((content + CARD_GRID_GAP_PX) / (CARD_MIN_WIDTH_PX + CARD_GRID_GAP_PX)).floor() as usize;
    by_width.max(1).min(card_count.max(1))
}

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
    /// 单页查询（正常翻页用）。
    pub(crate) fn to_query(&self, page: u32, posts_per_page: u32) -> PostQuery {
        PostQuery {
            user_id: self.user_id,
            start_date: self.start_date,
            end_date: self.end_date,
            search_term: self.search_term.clone(),
            is_favorited: self.is_favorited,
            reverse_order: self.reverse_order,
            page,
            posts_per_page,
        }
    }

    /// 批量操作用全量查询：从第 1 页、足够大的页长取全部（对标 Tauri 版）。
    pub(crate) fn to_batch_query(&self) -> PostQuery {
        self.to_query(1, BATCH_PAGE_SIZE)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn filters() -> CollectedFilters {
        CollectedFilters {
            user_id: Some(42),
            search_term: Some(SearchTerm::Fuzzy("猫".into())),
            start_date: Some(100),
            end_date: Some(200),
            is_favorited: true,
            reverse_order: true,
        }
    }

    /// 单页查询必须原样带上页码与页长（之前这里是就地拼的，容易漏字段）。
    #[test]
    fn to_query_keeps_paging_and_filters() {
        let q = filters().to_query(3, 20);
        assert_eq!(q.page, 3);
        assert_eq!(q.posts_per_page, 20);
        assert_eq!(q.user_id, Some(42));
        assert_eq!(q.start_date, Some(100));
        assert_eq!(q.end_date, Some(200));
        assert!(q.is_favorited);
        assert!(q.reverse_order);
        assert!(q.search_term.is_some());
    }

    /// 批量查询等价于"第 1 页 + 全量页长"。
    #[test]
    fn batch_query_is_first_page_full_scan() {
        let q = filters().to_batch_query();
        assert_eq!(q.page, 1);
        assert_eq!(q.posts_per_page, BATCH_PAGE_SIZE);
        assert_eq!(q.user_id, Some(42));
    }

    #[test]
    fn empty_filters_stay_empty() {
        let q = CollectedFilters::default().to_query(1, 20);
        assert!(q.user_id.is_none() && q.search_term.is_none());
        assert!(!q.is_favorited && !q.reverse_order);
    }

    #[test]
    fn column_count_narrow_window_keeps_one_column() {
        // 极窄窗口内容宽被夹到 0，仍至少 1 列。
        assert_eq!(super::column_count(0.0, 5), 1);
        assert_eq!(super::column_count(300.0, 5), 1);
    }

    #[test]
    fn column_count_wide_window_fits_by_card_min_width() {
        // 1600 - 220 - 40 = 1340；(1340 + 12) / (320 + 12) = 4.07 → 4 列。
        assert_eq!(super::column_count(1600.0, 10), 4);
        // 3000 - 220 - 40 = 2740；(2740 + 12) / 332 = 8.28 → 8 列。
        assert_eq!(super::column_count(3000.0, 20), 8);
    }

    #[test]
    fn column_count_never_exceeds_card_count() {
        assert_eq!(super::column_count(1600.0, 2), 2);
        // 空列表也给 1 列，避免除零 / 空 buckets。
        assert_eq!(super::column_count(1600.0, 0), 1);
    }
}
