//! 用户账号管理页：三段式（手机号 → 验证码 → 已登录），对标 Tauri 版 `User.tsx`。
//!
//! - 打开即经 `BackendClient::login_state` 恢复登录态；
//! - 未登录显示手机号输入 + 获取验证码（`1\d{10}` 校验）；
//! - 验证码阶段显示 6 格 OTP + 登录；
//! - 已登录显示 UID/用户名 + 退出登录（仅清前端，与 Tauri 一致，后端无 logout 接口）。

use gpui_kit::component::Disableable as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::group_box::{GroupBox, GroupBoxVariants as _};
use gpui_kit::component::input::{Input, InputState, OtpInput, OtpState};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::{AppContext as _, *};
use weiback::models::User;

use crate::backend::{BackendClient, notify_error, notify_info, notify_success};

/// 登录状态机（与 Tauri 版 Phone/Code/LoggedIn 三态对应）。
enum LoginPhase {
    /// 正在查询会话，初始态。
    Checking,
    /// 未登录：手机号输入。
    Phone,
    /// 已发送验证码，等待输入。
    Code { phone: String },
    /// 已登录。
    LoggedIn { user: User },
}

pub struct UserView {
    phase: LoginPhase,
    phone_input: Entity<InputState>,
    code_input: Entity<OtpState>,
    busy: bool,
}

impl UserView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let this = Self {
            phase: LoginPhase::Checking,
            phone_input: cx.new(|cx| InputState::new(window, cx).placeholder("手机号")),
            code_input: cx.new(|cx| OtpState::new(6, window, cx)),
            busy: false,
        };
        spawn_login_state(cx.weak_entity(), window.window_handle(), cx);
        this
    }

    fn set_busy(&mut self, busy: bool, cx: &mut Context<Self>) {
        self.busy = busy;
        cx.notify();
    }
}

fn is_valid_phone(phone: &str) -> bool {
    phone.len() == 11 && phone.starts_with('1') && phone.bytes().all(|b| b.is_ascii_digit())
}

/// 查询会话恢复登录态（打开页面时调用）。
fn spawn_login_state(
    view: WeakEntity<UserView>,
    window_handle: gpui_kit::AnyWindowHandle,
    cx: &mut App,
) {
    let client: BackendClient = cx.read_global(|c: &BackendClient, _| c.clone());
    cx.spawn(async move |cx| {
        let result = client.login_state().await;
        cx.update(|cx| {
            let _ = window_handle.update(cx, |_, window, cx| match result {
                Ok(Some(user)) => {
                    let _ = view.update(cx, |v, cx| {
                        v.phase = LoginPhase::LoggedIn { user };
                        v.busy = false;
                        cx.notify();
                    });
                }
                Ok(None) => {
                    let _ = view.update(cx, |v, cx| {
                        v.phase = LoginPhase::Phone;
                        v.busy = false;
                        cx.notify();
                    });
                }
                Err(e) => {
                    let _ = view.update(cx, |v, cx| {
                        v.phase = LoginPhase::Phone;
                        v.busy = false;
                        cx.notify();
                    });
                    notify_error(window, cx, "查询登录状态失败", &e);
                }
            });
        });
    })
    .detach();
}

impl Render for UserView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body: AnyElement = match &self.phase {
            LoginPhase::Checking => div().child("正在查询登录状态…").into_any_element(),
            LoginPhase::Phone => self.render_phone(window, cx),
            LoginPhase::Code { phone } => self.render_code(phone.clone(), window, cx),
            LoginPhase::LoggedIn { user } => self.render_logged_in(user.clone(), window, cx),
        };
        h_flex()
            .justify_center()
            .child(
                GroupBox::new()
                    .outline()
                    .w_full()
                    .max_w(px(560.))
                    .child(v_flex().gap_4().child(body)),
            )
            .into_any_element()
    }
}

impl UserView {
    fn render_phone(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let view = cx.entity();
        let window_handle = window.window_handle();
        let busy = self.busy;
        GroupBox::new()
            .title("用户登录")
            .child(
                v_flex().gap_3().child(Input::new(&self.phone_input)).child(
                    Button::new("get-sms-code")
                        .primary()
                        .w_full()
                        .label(if busy {
                            "发送中…"
                        } else {
                            "获取验证码"
                        })
                        .disabled(busy)
                        .on_click(move |_, window, cx: &mut App| {
                            let phone = view
                                .read(cx)
                                .phone_input
                                .read(cx)
                                .value()
                                .trim()
                                .to_string();
                            if !is_valid_phone(&phone) {
                                notify_error(
                                    window,
                                    cx,
                                    "手机号有误",
                                    "请输入 11 位数字手机号（以 1 开头）",
                                );
                                return;
                            }
                            let client: BackendClient =
                                cx.read_global(|c: &BackendClient, _| c.clone());
                            view.update(cx, |v, cx| v.set_busy(true, cx));
                            let done = view.clone();
                            cx.spawn(async move |cx| {
                                let result = client.get_sms_code(phone.clone()).await;
                                cx.update(|cx| {
                                    let _ =
                                        window_handle.update(cx, |_, window, cx| match result {
                                            Ok(()) => {
                                                done.update(cx, |v, cx| {
                                                    v.phase = LoginPhase::Code {
                                                        phone: phone.clone(),
                                                    };
                                                    v.busy = false;
                                                    cx.notify();
                                                });
                                                notify_success(
                                                    window,
                                                    cx,
                                                    &format!("验证码已发送至 {phone}"),
                                                );
                                            }
                                            Err(e) => {
                                                done.update(cx, |v, cx| {
                                                    v.busy = false;
                                                    cx.notify();
                                                });
                                                notify_error(window, cx, "发送验证码失败", &e);
                                            }
                                        });
                                });
                            })
                            .detach();
                        }),
                ),
            )
            .into_any_element()
    }

    fn render_code(
        &self,
        phone: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let view = cx.entity();
        let window_handle = window.window_handle();
        let busy = self.busy;
        let back_view = view.clone();
        let login_view = view.clone();
        let login_window = window_handle;
        GroupBox::new()
            .title("用户登录")
            .child(
                v_flex()
                    .gap_3()
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                Button::new("back-to-phone")
                                    .ghost()
                                    .label("‹ 返回")
                                    .on_click(move |_, window, cx: &mut App| {
                                        back_view.update(cx, |v, cx| {
                                            v.phase = LoginPhase::Phone;
                                            v.busy = false;
                                            v.code_input
                                                .update(cx, |s, cx| s.set_value("", window, cx));
                                            cx.notify();
                                        });
                                    }),
                            )
                            .child(div().text_sm().child(format!("验证码已发送至 {phone}"))),
                    )
                    .child(OtpInput::new(&self.code_input).groups(6))
                    .child(
                        Button::new("login")
                            .primary()
                            .w_full()
                            .label(if busy { "登录中…" } else { "登录" })
                            .disabled(busy)
                            .on_click(move |_, _, cx: &mut App| {
                                let code =
                                    login_view.read(cx).code_input.read(cx).value().to_string();
                                if code.chars().count() != 6 {
                                    return;
                                }
                                let client: BackendClient =
                                    cx.read_global(|c: &BackendClient, _| c.clone());
                                login_view.update(cx, |v, cx| v.set_busy(true, cx));
                                let done = login_view.clone();
                                cx.spawn(async move |cx| {
                                    let result = client.login(code).await;
                                    cx.update(|cx| {
                                        let _ =
                                            login_window.update(cx, |_, window, cx| match result {
                                                Ok(user) => {
                                                    let name = user.screen_name.clone();
                                                    done.update(cx, |v, cx| {
                                                        v.phase = LoginPhase::LoggedIn { user };
                                                        v.busy = false;
                                                        cx.notify();
                                                    });
                                                    notify_success(
                                                        window,
                                                        cx,
                                                        &format!("欢迎回来，{name}"),
                                                    );
                                                }
                                                Err(e) => {
                                                    done.update(cx, |v, cx| {
                                                        v.busy = false;
                                                        cx.notify();
                                                    });
                                                    notify_error(window, cx, "登录失败", &e);
                                                }
                                            });
                                    });
                                })
                                .detach();
                            }),
                    ),
            )
            .into_any_element()
    }

    fn render_logged_in(
        &self,
        user: User,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let view = cx.entity();
        let row = |label: &'static str, value: String| {
            h_flex()
                .justify_between()
                .child(div().child(label))
                .child(div().child(value))
        };
        GroupBox::new()
            .title("用户信息")
            .child(
                v_flex()
                    .gap_3()
                    .child(row("UID", user.id.to_string()))
                    .child(row("用户名", user.screen_name))
                    .child(
                        Button::new("logout")
                            .danger()
                            .w_full()
                            .label("退出登录")
                            .on_click(move |_, window, cx: &mut App| {
                                // 与 Tauri 版一致：仅清前端状态（后端无 logout 接口，
                                // 会话文件保留）。
                                view.update(cx, |v, cx| {
                                    v.phase = LoginPhase::Phone;
                                    v.busy = false;
                                    cx.notify();
                                });
                                notify_info(window, cx, "已退出登录");
                            }),
                    ),
            )
            .into_any_element()
    }
}
