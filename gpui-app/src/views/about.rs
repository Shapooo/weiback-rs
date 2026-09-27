//! 关于页：版本信息 + 更新检查 + 项目链接。雏形：仅打印 stub 消息。

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::group_box::{GroupBox, GroupBoxVariants as _};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::*;
use tracing::warn;

pub struct AboutView;

impl Render for AboutView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .justify_center()
            .child(
                GroupBox::new()
                    .outline()
                    .w_full()
                    .max_w(px(760.))
                    .child(
                        v_flex()
                            .gap_4()
                            .child(
                                GroupBox::new().title("WeiBack").child(
                            v_flex()
                                .gap_3()
                                .child(div().child(format!("版本 v{}", env!("CARGO_PKG_VERSION"))))
                                .child(div().text_sm().child(
                                    "用于备份微博（Weibo）数据的桌面应用程序，GPUI 原生前端（雏形）。",
                                ))
                                .child(
                                    h_flex()
                                        .gap_2()
                                        .flex_wrap()
                                        .child(
                                            Button::new("check-update")
                                                .label("检查更新")
                                                .on_click(|_, _, _| {
                                                    // TODO: 接更新检查（当前仅记录点击）。
                                                    warn!("check for updates (unimplemented)");
                                                }),
                                        )
                                        .child(
                                            Button::new("open-homepage")
                                                .ghost()
                                                .label("项目主页")
                                                .on_click(|_, _, _| {
                                                    // TODO: 用系统浏览器打开项目主页。
                                                    warn!(
                                                        "open https://github.com/Shapooo/weiback-rs (unimplemented)"
                                                    );
                                                }),
                                        )
                                        .child(
                                            Button::new("open-releases")
                                                .ghost()
                                                .label("RELEASES")
                                                .on_click(|_, _, _| {
                                                    // TODO: 用系统浏览器打开 releases 页。
                                                    warn!(
                                                        "open https://github.com/Shapooo/weiback-rs/releases (unimplemented)"
                                                    );
                                                }),
                                        ),
                                )
                                .child(div().text_sm().child("上次检查：从未（雏形占位）。")),
                        ),
                    )
                    .child(div().text_sm().child("本程序依据 Apache License 2.0 开源。")),
                ),
            )
            .into_any_element()
    }
}
