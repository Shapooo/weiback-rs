//! 用户选择框组件：用户名/UID 双模式下拉 + 文本输入 + 防抖联想提示。
//!
//! 自包含 Entity：输入框、模式下拉、联想状态机都在内部；
//! 父视图只负责摆放（`render_input` / `render_hint`）与读取
//! （`mode_idx` / `input_text`）、清空（`clear`）。
//! 提交时的最终解析走 [`lookup_hint`]（与联想共用逻辑，避免撞防抖窗口）。

use std::time::Duration;

use gpui_kit::component::IndexPath;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::select::{Select, SelectEvent, SelectState};
use gpui_kit::component::v_flex;
use gpui_kit::{AppContext as _, *};

use crate::app::USER_MODES;
use crate::backend::BackendClient;

/// 联想防抖间隔（Tauri 版 500ms）。
const LOOKUP_DEBOUNCE: Duration = Duration::from_millis(500);

/// 联想：返回（提示行，解析出的 uid）。空输入返回空提示 + `None`
/// （调用方回退登录用户）。
pub(crate) async fn lookup_hint(
    client: &BackendClient,
    mode_idx: usize,
    text: &str,
) -> (String, Option<i64>) {
    if text.is_empty() {
        return (String::new(), None);
    }
    if mode_idx == 1 {
        // UID 模式。
        match text.parse::<i64>() {
            Ok(uid) => match client.clone().get_username_by_id(uid).await {
                Ok(Some(name)) => (format!("用户名：{name}"), Some(uid)),
                Ok(None) | Err(_) => (String::new(), Some(uid)),
            },
            Err(_) => ("UID 格式错误".to_string(), None),
        }
    } else {
        // 用户名模式：前缀搜索。
        match client.clone().search_users(text.to_string()).await {
            Ok(users) => match users.as_slice() {
                [] => ("未找到匹配用户".to_string(), None),
                [u] => (format!("UID：{}", u.id), Some(u.id)),
                many => (
                    format!("找到 {} 个匹配，请继续输入或改用 UID", many.len()),
                    None,
                ),
            },
            Err(_) => (String::new(), None),
        }
    }
}

pub struct UserSelector {
    input: Entity<InputState>,
    mode_select: Entity<SelectState<Vec<&'static str>>>,
    mode_idx: usize,
    hint: String,
    lookup_seq: u64,
    _subs: Vec<Subscription>,
}

impl UserSelector {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("输入用户名搜索…"));
        let mode_select = cx.new(|cx| {
            SelectState::new(
                USER_MODES.to_vec(),
                Some(IndexPath::default().row(0)),
                window,
                cx,
            )
        });
        let mut this = Self {
            input: input.clone(),
            mode_select: mode_select.clone(),
            mode_idx: 0,
            hint: String::new(),
            lookup_seq: 0,
            _subs: Vec::new(),
        };
        this._subs.push(cx.subscribe(
            &input,
            |this: &mut Self, _: Entity<InputState>, event: &InputEvent, cx: &mut Context<Self>| {
                if matches!(event, InputEvent::Change) {
                    this.on_input_changed(cx);
                }
            },
        ));
        this._subs.push(cx.subscribe_in(
            &mode_select,
            window,
            |this: &mut Self,
             _: &Entity<SelectState<Vec<&'static str>>>,
             event: &SelectEvent<Vec<&'static str>>,
             _,
             cx| {
                if let SelectEvent::Confirm(Some(value)) = event
                    && let Some(idx) = USER_MODES.iter().position(|s| s == value)
                {
                    this.mode_idx = idx;
                    this.hint.clear();
                    this.lookup_seq += 1;
                    cx.notify();
                }
            },
        ));
        this
    }

    /// 输入变化：防抖后做一次联想，只更新提示行；提交时由调用方重新解析。
    fn on_input_changed(&mut self, cx: &mut Context<Self>) {
        self.lookup_seq += 1;
        let seq = self.lookup_seq;
        let view = cx.entity();
        let input = self.input.clone();
        let mode_idx = self.mode_idx;
        let client: BackendClient = cx.read_global(|c: &BackendClient, _| c.clone());
        cx.spawn(async move |_, cx| {
            cx.background_executor().timer(LOOKUP_DEBOUNCE).await;
            let text: String = cx.update(|cx| input.read(cx).value().trim().to_string());
            let (hint, _) = lookup_hint(&client, mode_idx, &text).await;
            view.update(cx, |v, cx| {
                if v.lookup_seq == seq {
                    v.hint = hint;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn mode_idx(&self) -> usize {
        self.mode_idx
    }

    pub fn input_text(&self, cx: &App) -> String {
        self.input.read(cx).value().trim().to_string()
    }

    /// 清空输入与提示（清空筛选时调用）。
    pub fn clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.hint.clear();
        self.lookup_seq += 1;
        self.input.update(cx, |s, cx| s.set_value("", window, cx));
        cx.notify();
    }

    /// 带模式前缀的输入行（对标 form story 前缀写法）。
    pub fn render_input(&self) -> AnyElement {
        Input::new(&self.input)
            .pl_0()
            .prefix(
                div()
                    .w(px(90.))
                    .child(Select::new(&self.mode_select).pr_0().appearance(false)),
            )
            .into_any_element()
    }

    /// 提示行（无提示时为空块，方便调用方无条件 child）。
    pub fn render_hint(&self) -> AnyElement {
        if self.hint.is_empty() {
            div().into_any_element()
        } else {
            div().text_sm().child(self.hint.clone()).into_any_element()
        }
    }
}

impl Render for UserSelector {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .gap_2()
            .child(self.render_input())
            .child(self.render_hint())
    }
}
