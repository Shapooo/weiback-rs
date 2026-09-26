//! 内容浏览与处理页：筛选（用户 selector、正文搜索 selector、日期范围、复选框）
//! + 查询/清空 + 批量操作。帖子卡片网格暂不实现（等后端接入）；按钮均为 stub。

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::date_picker::{DatePicker, DatePickerState};
use gpui_kit::component::group_box::GroupBox;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::{AppContext as _, *};

use super::common::{is_wide, mode_prefix, user_search_input};
use crate::app::{SEARCH_MODES, USER_MODES};

pub struct ExplorerView {
    user_input: Entity<InputState>,
    search_input: Entity<InputState>,
    user_mode_idx: usize,
    search_mode_idx: usize,
    date_range: Entity<DatePickerState>,
    fav_only: bool,
    reverse_result: bool,
}

impl ExplorerView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self {
            user_input: cx.new(|cx| InputState::new(window, cx).placeholder("输入用户名搜索…")),
            search_input: cx.new(|cx| InputState::new(window, cx).placeholder("搜索正文关键词…")),
            user_mode_idx: 0,
            search_mode_idx: 0,
            date_range: cx.new(|cx| DatePickerState::range(window, cx)),
            fav_only: false,
            reverse_result: false,
        }
    }
}

impl Render for ExplorerView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let view = cx.entity();

        let user_field = user_search_input(&self.user_input, self.user_mode_idx, cx, |this, cx| {
            this.user_mode_idx = (this.user_mode_idx + 1) % USER_MODES.len();
            println!(
                "[stub] user search mode -> {}",
                USER_MODES[this.user_mode_idx]
            );
            cx.notify();
        });
        let search_field = Input::new(&self.search_input).prefix(mode_prefix(
            "search-mode-prefix",
            SEARCH_MODES[self.search_mode_idx],
            cx,
            |this: &mut Self, cx| {
                this.search_mode_idx = (this.search_mode_idx + 1) % SEARCH_MODES.len();
                println!(
                    "[stub] search mode -> {}",
                    SEARCH_MODES[this.search_mode_idx]
                );
                cx.notify();
            },
        ));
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
        v_flex()
            .gap_4()
            .child(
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
                                                println!("[stub] fav_only={checked}");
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
                                                println!("[stub] reverse_result={checked}");
                                                cx.notify();
                                            });
                                        }),
                                ),
                        )
                        .child(
                            h_flex()
                                .gap_2()
                                .child(Button::new("query-posts").primary().label("查询").on_click(
                                    |_, _, _| {
                                        println!("[stub] query_posts(query=?)");
                                    },
                                ))
                                .child(
                                    Button::new("clear-filters")
                                        .ghost()
                                        .label("清空筛选")
                                        .on_click(|_, _, _| {
                                            println!("[stub] clear filters");
                                        }),
                                ),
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
            )
            .child(GroupBox::new().title("帖子列表（占位）").child(
                div().text_sm().child(
                    "接入后端后此处展示帖子卡片网格（头像 / 正文 / 图片 / 转发 / 互动数据）。",
                ),
            ))
            .into_any_element()
    }
}
