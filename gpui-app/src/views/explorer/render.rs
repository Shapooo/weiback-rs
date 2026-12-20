//! 内容浏览页的渲染：只读状态、不做判定。
//!
//! 动作在 `ops`，筛选与查询映射在 `state`；这里只负责把状态画出来。
//! 拆分的直接收益：`mod.rs` 从 900+ 行降到「状态 + 生命周期」量级，
//! 改渲染不必再滚动穿过查询与批处理逻辑。

use super::state::column_count;
use super::{ExplorerView, PREVIEW_H_MARGIN_PX, PREVIEW_MAX_WIDTH_PX, PREVIEW_MIN_WIDTH_PX};
use gpui_kit::base::Dialog;
use gpui_kit::component::Disableable as _;
use gpui_kit::component::ThemeStyled as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::collapsible::Collapsible;
use gpui_kit::component::date_picker::DatePicker;
use gpui_kit::component::input::Input;
use gpui_kit::component::pagination::Pagination;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::select::Select;
use gpui_kit::component::skeleton::Skeleton;
use gpui_kit::component::{Icon, IconName, Sizable as _, h_flex, v_flex};
use gpui_kit::{AppContext as _, *};
use gpui_kit_assets::IconName as AssetIconName;

use crate::components::post_card::PostCardView;
use crate::components::user_selector::UserSelector;
use crate::views::common::is_wide;

impl ExplorerView {
    /// 预览弹窗 + 灯箱（`base::Dialog` 受控开关，ESC/背景点击由框架处理；
    /// focus trap 由 `Dialog` 内置，打开时已聚焦对应 handle，预览 `layer 0`、灯箱 `layer 1`）。
    pub(super) fn render_overlays(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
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
            stack = stack.child(
                Dialog::new(cx)
                    .open(true)
                    .focus_handle(focus)
                    .layer(1, true)
                    .close_on_escape(true)
                    .close_on_backdrop_press(true)
                    .on_open_change(move |open, _, window, cx: &mut App| {
                        if !open {
                            Self::close_lightbox(&v, window, cx);
                        }
                    })
                    .backdrop(
                        div()
                            .size_full()
                            .bg(hsla(0.0, 0.0, 0.0, 0.85))
                            .into_any_element(),
                    )
                    .popup(
                        // 与预览弹窗一致：occlude 身后 backdrop 的 hitbox，
                        // 否则点图片本体在 mouse-down 冒泡就被 backdrop 关掉，
                        // stage 的点击（关闭/livephoto 停播重播/缩放拖拽）收不到。
                        div()
                            .flex()
                            .items_center()
                            .justify_center()
                            .p_4()
                            .occlude()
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
    /// 筛选区（含折叠触发头）：触发头常显，字段收进 `Collapsible.content`。
    pub(super) fn render_filter_section(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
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
    pub(super) fn render_controls(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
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
    pub(super) fn render_results(
        &self,
        window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> AnyElement {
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
        let n = column_count(f32::from(window.viewport_size().width), self.cards.len());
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
    pub(super) fn render_status_row(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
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
