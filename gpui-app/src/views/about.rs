//! 关于页：版本信息 + 项目链接。
//!
//! - 项目主页 / Releases 经 `cx.open_url` 用系统浏览器打开（对标 Tauri 版
//!   `updateApi.ts` 的 `openProjectPage` / `openReleasePage`）；
//! - 检查更新暂缓（需定交互与分发口径，见 TODO 阶段 4）。

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::group_box::{GroupBox, GroupBoxVariants as _};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::*;

use crate::components::logo::logo;

const PROJECT_URL: &str = "https://github.com/Shapooo/weiback-rs";
const RELEASES_URL: &str = "https://github.com/Shapooo/weiback-rs/releases";

pub struct AboutView;

impl Render for AboutView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .justify_center()
            .child(
                GroupBox::new().outline().w_full().max_w(px(760.)).child(
                    v_flex()
                        .gap_4()
                        .child(
                            GroupBox::new().title("WeiBack").child(
                                v_flex()
                                    .gap_3()
                                    .child(h_flex().items_center().gap_3().child(logo(48.)).child(
                                        div().child(format!("版本 v{}", env!("CARGO_PKG_VERSION"))),
                                    ))
                                    .child(div().text_sm().child(
                                        "用于备份微博（Weibo）数据的桌面应用程序，GPUI 原生前端。",
                                    ))
                                    .child(
                                        h_flex()
                                            .gap_2()
                                            .flex_wrap()
                                            .child(
                                                Button::new("open-homepage")
                                                    .ghost()
                                                    .label("项目主页")
                                                    .on_click(|_, _, cx: &mut App| {
                                                        cx.open_url(PROJECT_URL);
                                                    }),
                                            )
                                            .child(
                                                Button::new("open-releases")
                                                    .ghost()
                                                    .label("RELEASES")
                                                    .on_click(|_, _, cx: &mut App| {
                                                        cx.open_url(RELEASES_URL);
                                                    }),
                                            ),
                                    ),
                            ),
                        )
                        .child(
                            div()
                                .text_sm()
                                .child("本程序依据 Apache License 2.0 开源。"),
                        ),
                ),
            )
            .into_any_element()
    }
}
