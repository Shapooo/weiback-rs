//! 全局数据维护页：4 张清理卡片（警告/提示条 + 单选/复选 + 按钮）。
//! 宽屏时 2×2 并列，窄屏时单列；按钮均为 stub。

use gpui_kit::component::alert::Alert;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::group_box::GroupBox;
use gpui_kit::component::radio::{Radio, RadioGroup};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::{AppContext as _, *};

use super::common::is_wide;

const RETAIN_OPTIONS: [&str; 2] = ["保留最高清晰度（推荐）", "保留最低清晰度（节省空间）"];

pub struct ManageView {
    retain_idx: Option<usize>,
    deep_clean: bool,
}

impl ManageView {
    pub fn new() -> Self {
        Self {
            retain_idx: Some(0),
            deep_clean: false,
        }
    }
}

impl Render for ManageView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let view = cx.entity();

        let retain_view = view.clone();
        let pics_card = GroupBox::new().title("图片清理（清晰度去重）").child(
            v_flex()
                .gap_3()
                .child(div().text_sm().child(
                    "如果同一张微博图片存在多种清晰度（如缩略图和原图），此操作将根据您的选择保留其中一个，并删除多余的文件及数据库记录。",
                ))
                .child(Alert::warning(
                    "pics-warn",
                    "此操作不可逆，请在执行前确认备份重要数据。",
                ))
                .child(
                    RadioGroup::vertical("retain-policy")
                        .children(
                            RETAIN_OPTIONS
                                .iter()
                                .map(|label| Radio::new(*label).label(*label)),
                        )
                        .selected_index(self.retain_idx)
                        .on_change(move |idx, _, cx| {
                            cx.update_entity(&retain_view, |this, cx| {
                                this.retain_idx = Some(*idx);
                                println!("[stub] retain policy -> {}", RETAIN_OPTIONS[*idx]);
                                cx.notify();
                            });
                        }),
                )
                .child(
                    Button::new("cleanup-pics")
                        .primary()
                        .w_full()
                        .label("开始清理")
                        .on_click(|_, _, _| {
                            println!("[stub] cleanup_pictures()");
                        }),
                ),
        );

        let avatar_card = GroupBox::new().title("头像清理（失效去重）").child(
            v_flex()
                .gap_3()
                .child(div().text_sm().child(
                    "微博用户更换头像后，本地可能仍保留着旧的头像文件。此操作将对比数据库中记录的最新头像，清理所有已失效的历史头像文件。",
                ))
                .child(Alert::info(
                    "avatar-info",
                    "仅清理 user 表中已记录的用户的历史头像。",
                ))
                .child(
                    Button::new("cleanup-avatars")
                        .primary()
                        .w_full()
                        .label("开始清理失效头像")
                        .on_click(|_, _, _| {
                            println!("[stub] cleanup_outdated_avatars()");
                        }),
                ),
        );

        let deep_view = view.clone();
        let posts_card = GroupBox::new().title("失效微博清理").child(
            v_flex()
                .gap_3()
                .child(div().text_sm().child(
                    "清理数据库中的失效微博。这些内容通常由于原作者注销或删除或不可抗力而无法正常显示。",
                ))
                .child(Alert::warning(
                    "posts-warn",
                    "此操作将永久删除失效微博及其关联媒体。",
                ))
                .child(
                    Checkbox::new("deep-clean")
                        .label("深度清理模式")
                        .checked(self.deep_clean)
                        .on_click(move |checked, _, cx| {
                            cx.update_entity(&deep_view, |this, cx| {
                                this.deep_clean = *checked;
                                println!("[stub] deep_clean={checked}");
                                cx.notify();
                            });
                        }),
                )
                .child(div().text_sm().child(
                    "当前模式（默认）：仅清理“独立”的失效内容。如果某条失效微博被你保存的其他微博转发了，为了保持转发链条的完整性，将予以保留。",
                ))
                .child(
                    Button::new("cleanup-posts")
                        .primary()
                        .w_full()
                        .label("开始清理")
                        .on_click(|_, _, _| {
                            println!("[stub] cleanup_invalid_posts()");
                        }),
                ),
        );

        let invalid_pics_card = GroupBox::new().title("失效图片清理").child(
            v_flex()
                .gap_3()
                .child(div().text_sm().child(
                    "清理本地存储中已失效的图片：1. 下载出错导致无法正常解析的图片；2. 被和谐导致大眼化的图片。",
                ))
                .child(Alert::warning(
                    "invalid-pics-warn",
                    "此操作将永久删除失效图片文件及其数据库记录。",
                ))
                .child(
                    Button::new("cleanup-invalid-pics")
                        .primary()
                        .w_full()
                        .label("开始清理失效图片")
                        .on_click(|_, _, _| {
                            println!("[stub] cleanup_invalid_pictures()");
                        }),
                ),
        );

        if is_wide(window) {
            v_flex()
                .gap_4()
                .child(
                    h_flex()
                        .gap_4()
                        .items_start()
                        .child(div().flex_1().min_w(px(320.)).child(pics_card))
                        .child(div().flex_1().min_w(px(320.)).child(avatar_card)),
                )
                .child(
                    h_flex()
                        .gap_4()
                        .items_start()
                        .child(div().flex_1().min_w(px(320.)).child(posts_card))
                        .child(div().flex_1().min_w(px(320.)).child(invalid_pics_card)),
                )
                .into_any_element()
        } else {
            v_flex()
                .gap_4()
                .child(pics_card)
                .child(avatar_card)
                .child(posts_card)
                .child(invalid_pics_card)
                .into_any_element()
        }
    }
}
