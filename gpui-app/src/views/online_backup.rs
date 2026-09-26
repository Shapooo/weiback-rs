//! 在线备份页：用户备份 + 收藏备份。
//! 宽屏时两栏并列，窄屏时上下堆叠；按钮均为 stub（终端打印）。

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::group_box::GroupBox;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::*;

use super::common::{cycle_select, is_wide, user_search_input};
use crate::app::{BACKUP_TYPES, USER_MODES};

pub struct OnlineBackupView {
    uid_input: Entity<InputState>,
    user_pages_input: Entity<InputState>,
    fav_pages_input: Entity<InputState>,
    user_mode_idx: usize,
    backup_type_idx: usize,
}

impl OnlineBackupView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self {
            uid_input: cx.new(|cx| InputState::new(window, cx).placeholder("输入用户名搜索…")),
            user_pages_input: cx
                .new(|cx| InputState::new(window, cx).placeholder("备份页数，默认 1")),
            fav_pages_input: cx
                .new(|cx| InputState::new(window, cx).placeholder("备份页数，默认 1")),
            user_mode_idx: 0,
            backup_type_idx: 0,
        }
    }
}

impl Render for OnlineBackupView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let user_card = GroupBox::new().title("用户备份").child(
            v_flex()
                .gap_3()
                .child(user_search_input(
                    &self.uid_input,
                    self.user_mode_idx,
                    cx,
                    |this, cx| {
                        this.user_mode_idx = (this.user_mode_idx + 1) % USER_MODES.len();
                        println!(
                            "[stub] user search mode -> {}",
                            USER_MODES[this.user_mode_idx]
                        );
                        cx.notify();
                    },
                ))
                .child(cycle_select(
                    "backup-type",
                    &BACKUP_TYPES,
                    self.backup_type_idx,
                    cx,
                    |this, cx| {
                        this.backup_type_idx = (this.backup_type_idx + 1) % BACKUP_TYPES.len();
                        println!(
                            "[stub] backup type -> {}",
                            BACKUP_TYPES[this.backup_type_idx]
                        );
                        cx.notify();
                    },
                ))
                .child(Input::new(&self.user_pages_input))
                .child(
                    Button::new("backup-user")
                        .primary()
                        .w_full()
                        .label("开始备份")
                        .on_click(|_, _, _| {
                            println!("[stub] backup_user(uid=?, num_pages=?)");
                        }),
                ),
        );

        let fav_card = GroupBox::new().title("收藏备份").child(
            v_flex()
                .gap_3()
                .child(Input::new(&self.fav_pages_input))
                .child(
                    Button::new("backup-fav")
                        .primary()
                        .w_full()
                        .label("开始备份")
                        .on_click(|_, _, _| {
                            println!("[stub] backup_favorites(num_pages=?)");
                        }),
                )
                .child(
                    Button::new("unfav")
                        .w_full()
                        .label("取消已备份收藏")
                        .on_click(|_, _, _| {
                            println!("[stub] unfavorite_posts()");
                        }),
                ),
        );

        if is_wide(window) {
            h_flex()
                .gap_4()
                .items_start()
                .child(div().flex_1().min_w(px(320.)).child(user_card))
                .child(div().flex_1().min_w(px(320.)).child(fav_card))
                .into_any_element()
        } else {
            v_flex()
                .gap_4()
                .child(user_card)
                .child(fav_card)
                .into_any_element()
        }
    }
}
