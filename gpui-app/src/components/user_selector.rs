//! 用户选择框：单输入框 + 即时下拉候选（用户名前缀匹配）。
//!
//! 自包含视图（实现 `Render`）：输入框、下拉状态、选中结果都在内部；父视图把
//! `Entity<UserSelector>` 当元素 `.child(selector.clone())` 渲染，并负责读取
//! （[`UserSelector::resolve_uid`]）、清空（[`UserSelector::clear`]）。
//!
//! 解析规则（纯前端，不依赖后端改动）：
//! - 选中了候选 → 该候选的 id；
//! - 无选中但文本是纯数字 → 当 UID 直传；
//! - 无选中且非数字 → `Err`，调用方拦截提交。

use std::collections::HashMap;
use std::time::Duration;

use gpui_kit::base::ElementExt as _;
use gpui_kit::base::Popup;
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::Sizable as _;
use gpui_kit::component::ThemeStyled as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::h_flex;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::v_flex;
use gpui_kit::component::{Icon, Size};
use gpui_kit::{AppContext as _, *};
use gpui_kit_assets::IconName;
use tracing::debug;
use weiback::models::User;
use weiback::utils::pic_url_to_id;

use crate::backend::{BackendClient, SearchUsers};
use crate::components::ui::hint_line;
use crate::components::user_avatar::UserAvatar;

/// 联想防抖间隔（对标 Tauri 版 300ms）。
const LOOKUP_DEBOUNCE: Duration = Duration::from_millis(300);
/// 下拉可见行数上限：超出部分纵向滚动。
const SUGGEST_MAX_ROWS: usize = 6;
/// 候选行高估算（头像行 + 上下内边距），下拉最大高度据此推导。
const SUGGEST_ROW_H_PX: f32 = 44.0;

pub struct UserSelector {
    input: Entity<InputState>,
    candidates: Vec<User>,
    /// 候选头像 entity（随候选结果重建；图片字节走全局缓存，命中即瞬间回填）。
    avatars: HashMap<i64, Entity<UserAvatar>>,
    loading: bool,
    open: bool,
    selected: Option<User>,
    selected_avatar: Option<Entity<UserAvatar>>,
    /// 选中 token 的焦点：聚焦时退格/删除键整体清除选中。
    chip_focus: FocusHandle,
    /// 输入框实测宽度（`on_prepaint` 回填）：浮窗内容据此定宽，与输入框等宽。
    trigger_w: Option<Pixels>,
    lookup_seq: u64,
    _subs: Vec<Subscription>,
}

impl UserSelector {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("输入用户名搜索…"));
        let mut this = Self {
            input: input.clone(),
            candidates: Vec::new(),
            avatars: HashMap::new(),
            loading: false,
            open: false,
            selected: None,
            selected_avatar: None,
            chip_focus: cx.focus_handle(),
            trigger_w: None,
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
        this
    }

    /// 输入变化：旧选中即失效（对标 Autocomplete 失配行为），防抖后拉候选。
    fn on_input_changed(&mut self, cx: &mut Context<Self>) {
        self.selected = None;
        self.selected_avatar = None;
        self.lookup_seq += 1;
        let seq = self.lookup_seq;
        let view = cx.entity();
        let input = self.input.clone();
        let client: BackendClient = cx.read_global(|c: &BackendClient, _| c.clone());
        cx.spawn(async move |_, cx| {
            cx.background_executor().timer(LOOKUP_DEBOUNCE).await;
            let text: String = cx.update(|cx| input.read(cx).value().trim().to_string());
            if text.is_empty() {
                view.update(cx, |v, cx| {
                    if v.lookup_seq == seq {
                        v.candidates.clear();
                        v.avatars.clear();
                        v.loading = false;
                        v.open = false;
                        cx.notify();
                    }
                });
                return;
            }
            view.update(cx, |v, cx| {
                if v.lookup_seq == seq {
                    v.loading = true;
                    cx.notify();
                }
            });
            let users = match client.call(SearchUsers { prefix: text }).await {
                Ok(users) => users,
                Err(e) => {
                    debug!("user suggest failed: {e}");
                    Vec::new()
                }
            };
            view.update(cx, |v, cx| {
                if v.lookup_seq == seq {
                    v.loading = false;
                    v.candidates = users;
                    // 头像 blob 键由 `avatar_hd` 本地推导（与入库 URL 同源，
                    // 见 `save_user_info`），无需新增后端命令。
                    v.avatars = v
                        .candidates
                        .iter()
                        .map(|u| {
                            let avatar_id = pic_url_to_id(&u.avatar_hd).ok();
                            let entity = cx.new(|cx| {
                                UserAvatar::new(Some(u.id), u.screen_name.clone(), avatar_id, cx)
                                    .with_size(Size::Small)
                            });
                            (u.id, entity)
                        })
                        .collect();
                    v.open = !v.candidates.is_empty();
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn select_user(&mut self, id: i64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(user) = self.candidates.iter().find(|u| u.id == id).cloned() else {
            return;
        };
        debug!("user selected: {} ({})", user.screen_name, user.id);
        // token 复用候选行的头像 entity；输入框清空，展示位让给 token。
        // `set_value` 不触发 `InputEvent::Change`，不会重走搜索/清空选中。
        self.selected_avatar = self.avatars.get(&id).cloned();
        self.selected = Some(user);
        self.candidates.clear();
        self.avatars.clear();
        self.loading = false;
        self.open = false;
        self.input.update(cx, |s, cx| s.set_value("", window, cx));
        // 作废飞行中的请求，避免它的结果又把下拉弹开。
        self.lookup_seq += 1;
        // 焦点进 token：退格/删除键整体清除选中（见 `render_input` 的按键处理）。
        window.focus(&self.chip_focus, cx);
        cx.notify();
    }

    fn dismiss(&mut self, _: &MouseDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.open {
            self.open = false;
            cx.notify();
        }
    }

    /// 提交时解析：选中 → id；无选中纯数字 → UID；无选中非数字 → `Err`。
    /// 空输入返回 `Ok(None)`，调用方回退登录用户。
    pub fn resolve_uid(&self, cx: &App) -> Result<Option<i64>, String> {
        if let Some(user) = &self.selected {
            return Ok(Some(user.id));
        }
        let text = self.input.read(cx).value().trim().to_string();
        if text.is_empty() {
            return Ok(None);
        }
        match text.parse::<i64>() {
            Ok(uid) => Ok(Some(uid)),
            Err(_) => Err("未找到匹配用户".to_string()),
        }
    }

    /// 清空输入、候选与选中（调用方负责焦点去向：×/退格处理中回输入框，
    /// 提交后保持现状）。
    pub fn clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.candidates.clear();
        self.avatars.clear();
        self.loading = false;
        self.open = false;
        self.selected = None;
        self.selected_avatar = None;
        self.lookup_seq += 1;
        self.input.update(cx, |s, cx| s.set_value("", window, cx));
        cx.notify();
    }

    /// 输入框本体 + 下拉候选（`Popup` 锚在输入框下方，内容与输入框等宽）。
    /// 已选中时该位置显示选中 token（头像 + 用户名 + 淡色 UID + 清除），
    /// 不再另起提示行；× 与聚焦时的退格/删除键整体清除选中。
    ///
    /// 只在自身 `Render::render`（已持有 `&mut self`）中调用；不要对正在
    /// update 的 `Entity<Self>` 调 `read`/`update`（会二次租借 panic）。
    fn render_input(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let view = cx.entity();
        let input = self.input.clone();
        let open = self.open;
        let candidates = self.candidates.clone();
        let trigger_w = self.trigger_w;
        let selected = self.selected.clone();
        let selected_avatar = self.selected_avatar.clone();
        let avatars = self.avatars.clone();
        let chip_focus = self.chip_focus.clone();
        let trigger_body: AnyElement = match (selected, selected_avatar) {
            (Some(user), Some(avatar)) => {
                let clear_view = view.clone();
                let key_view = view.clone();
                div()
                    .id("user-selected")
                    .track_focus(&chip_focus)
                    .on_key_down(move |ev: &KeyDownEvent, window, cx: &mut App| {
                        let key: &str = &ev.keystroke.key;
                        if key == "backspace" || key == "delete" {
                            cx.stop_propagation();
                            let input_handle = key_view.read(cx).input.read(cx).focus_handle(cx);
                            key_view.update(cx, |s, cx| s.clear(window, cx));
                            window.focus(&input_handle, cx);
                        }
                    })
                    .w_full()
                    .border_1()
                    .border_color(cx.theme().input)
                    .rounded(cx.theme().radius)
                    .px_2()
                    .py_1()
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .w_full()
                            .child(avatar)
                            .child(div().text_sm().child(user.screen_name.clone()))
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(format!("({})", user.id)),
                            )
                            .child(div().flex_1())
                            .child(
                                Button::new(("user-selected-clear", user.id as u64))
                                    .ghost()
                                    .icon(Icon::new(IconName::X).small())
                                    .on_click(move |_, window, cx: &mut App| {
                                        let input_handle =
                                            clear_view.read(cx).input.read(cx).focus_handle(cx);
                                        clear_view.update(cx, |s, cx| s.clear(window, cx));
                                        window.focus(&input_handle, cx);
                                    }),
                            ),
                    )
                    .into_any_element()
            }
            _ => Input::new(&input).into_any_element(),
        };
        // 实测触发器宽度：`Popup` 内容是脱离文档流的 deferred 层，自身宽度与触发器
        // 无关，回填后内容按此定宽（首帧未知时先按内容自适应，次帧对齐）。
        let measure_view = view.clone();
        let trigger = div()
            .w_full()
            .on_prepaint(
                move |bounds: Bounds<Pixels>, _: &mut Window, cx: &mut App| {
                    let w = bounds.size.width;
                    if measure_view.read(cx).trigger_w != Some(w) {
                        measure_view.update(cx, |s, _| s.trigger_w = Some(w));
                    }
                },
            )
            .child(trigger_body);
        let mut popup = Popup::new("user-suggest", trigger).w_full();
        if open {
            let dismiss_view = view.clone();
            // 高度贴内容：用原生 `overflow_y_scroll`（按内容定高、`max_h`
            // 封顶后内部滚动）。kit 的 `overflow_y_scrollbar` 根节点是
            // `size_full`，在弹窗这种高度 auto 的父容器里高度会塌到 0
            // （只剩一条窄边），只适合定高父容器。
            let mut list = v_flex()
                .id("user-suggest-list")
                .w_full()
                .max_h(px(SUGGEST_MAX_ROWS as f32 * SUGGEST_ROW_H_PX))
                .overflow_y_scroll();
            for user in &candidates {
                let id = user.id;
                let name = user.screen_name.clone();
                let select_view = view.clone();
                // 头像 entity 与候选结果同批创建（见 `on_input_changed`），
                // 缺席时降级为纯文本行。
                let mut row = h_flex().gap_2().items_center().w_full();
                if let Some(avatar) = avatars.get(&id).cloned() {
                    row = row.child(avatar);
                }
                row = row.child(div().text_sm().child(name)).child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(format!("({id})")),
                );
                list = list.child(
                    div()
                        .id(("user-candidate", id as u64))
                        .px_3()
                        .py_1p5()
                        .cursor_pointer()
                        .hover(|s| {
                            s.bg(cx.theme().accent)
                                .text_color(cx.theme().accent_foreground)
                        })
                        .on_click(move |_, window, cx: &mut App| {
                            select_view.update(cx, |s, cx| s.select_user(id, window, cx));
                        })
                        .child(row),
                );
            }
            let mut panel = v_flex()
                .popover_style(cx)
                .py_1()
                .occlude()
                .on_mouse_down_out(move |ev, window, cx: &mut App| {
                    dismiss_view.update(cx, |s, cx| s.dismiss(ev, window, cx));
                })
                .child(list);
            if let Some(w) = trigger_w {
                panel = panel.w(w);
            }
            popup = popup.content(panel);
        }
        popup.into_any_element()
    }

    /// 提示行（无提示时为空块，方便调用方无条件 child）。
    /// 已选中不在此处复述，触发器位置已显示 token。
    fn render_hint(&self, cx: &App) -> AnyElement {
        if self.loading {
            return hint_line("搜索中…");
        }
        if self.selected.is_some() {
            return hint_line("");
        }
        let t = self.input.read(cx).value().trim().to_string();
        if t.is_empty() || !self.candidates.is_empty() {
            hint_line("")
        } else if t.parse::<i64>().is_ok() {
            hint_line(format!("将按 UID {t} 查询"))
        } else {
            hint_line("未找到匹配用户")
        }
    }
}

impl Render for UserSelector {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let input = self.render_input(cx);
        let hint = self.render_hint(cx);
        v_flex().gap_2().w_full().child(input).child(hint)
    }
}
