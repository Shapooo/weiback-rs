//! 用户账号管理页：登录 / 验证码 / 已登录三段式雏形。
//! 内容居中收窄；按钮均为 stub。

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::group_box::GroupBox;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::*;

pub struct UserView {
    phone_input: Entity<InputState>,
    code_input: Entity<InputState>,
}

impl UserView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self {
            phone_input: cx.new(|cx| InputState::new(window, cx).placeholder("手机号")),
            code_input: cx.new(|cx| InputState::new(window, cx).placeholder("6 位短信验证码")),
        }
    }
}

impl Render for UserView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .justify_center()
            .child(
                v_flex()
                    .gap_4()
                    .w_full()
                    .max_w(px(560.))
                    .child(
                        GroupBox::new().title("用户登录").child(
                            v_flex().gap_3().child(Input::new(&self.phone_input)).child(
                                Button::new("get-sms-code")
                                    .primary()
                                    .w_full()
                                    .label("获取验证码")
                                    .on_click(|_, _, _| {
                                        println!("[stub] get_sms_code(phone=?)");
                                    }),
                            ),
                        ),
                    )
                    .child(
                        GroupBox::new().title("输入验证码").child(
                            v_flex().gap_3().child(Input::new(&self.code_input)).child(
                                h_flex()
                                    .gap_2()
                                    .child(Button::new("login").primary().label("登录").on_click(
                                        |_, _, _| {
                                            println!("[stub] login(code=?)");
                                        },
                                    ))
                                    .child(
                                        Button::new("login-state")
                                            .ghost()
                                            .label("查询登录状态")
                                            .on_click(|_, _, _| {
                                                println!("[stub] login_state()");
                                            }),
                                    ),
                            ),
                        ),
                    )
                    .child(div().text_sm().child("当前状态：未登录（雏形占位）。"))
                    .child(
                        Button::new("logout")
                            .danger()
                            .w_full()
                            .label("退出登录")
                            .on_click(|_, _, _| {
                                println!("[stub] logout()");
                            }),
                    ),
            )
            .into_any_element()
    }
}
