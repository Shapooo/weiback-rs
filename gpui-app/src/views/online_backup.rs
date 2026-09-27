//! 在线备份页：用户备份 + 收藏备份，对标 Tauri 版 `OnlineBackup.tsx`。
//!
//! - 用户备份：用户名/UID 双模式输入（500ms 防抖联想，唯一匹配显示提示），
//!   空输入默认备份当前登录用户；备份类型 + 页数；提交走 Actor，成功/失败上屏。
//! - 收藏备份：页数 + 开始备份；取消已备份收藏。
//!
//! 未接入（后续）：用户名下拉候选框（需 ComboBox）、全局任务运行时禁用按钮
//! （目前靠后端单任务互斥报错 + 本地 busy 禁用）、回车提交。

use std::time::Duration;

use gpui_kit::component::Disableable as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::group_box::{GroupBox, GroupBoxVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::select::{Select, SelectEvent, SelectState};
use gpui_kit::component::{IndexPath, h_flex, v_flex};
use gpui_kit::*;
use weiback::core::task::{BackupFavoritesOptions, BackupType, BackupUserPostsOptions};

use super::common::is_wide;
use crate::app::{BACKUP_TYPES, USER_MODES};
use crate::backend::{BackendClient, notify_error, notify_success};

/// `BACKUP_TYPES` 下标 <-> `BackupType` 映射（顺序与 Tauri 版一致）。
const BACKUP_TYPE_VALS: [BackupType; 5] = [
    BackupType::Normal,
    BackupType::Original,
    BackupType::Picture,
    BackupType::Video,
    BackupType::Article,
];

/// 联想防抖间隔（Tauri 版 500ms）。
const LOOKUP_DEBOUNCE: Duration = Duration::from_millis(500);

pub struct OnlineBackupView {
    uid_input: Entity<InputState>,
    user_pages_input: Entity<InputState>,
    fav_pages_input: Entity<InputState>,
    user_mode_select: Entity<SelectState<Vec<&'static str>>>,
    backup_type_select: Entity<SelectState<Vec<&'static str>>>,
    user_mode_idx: usize,
    backup_type_idx: usize,
    /// 输入区下方提示行（用户名 / UID / 匹配状态）。
    hint: String,
    /// 最近一次联想确认的 uid（仅 Florence 提示用，提交时会重新解析）。
    lookup_seq: u64,
    busy_user: bool,
    busy_fav: bool,
    busy_unfav: bool,
    _subs: Vec<Subscription>,
}

impl OnlineBackupView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let uid_input = cx.new(|cx| InputState::new(window, cx).placeholder("输入用户名搜索…"));
        let user_mode_select = cx.new(|cx| {
            SelectState::new(
                USER_MODES.to_vec(),
                Some(IndexPath::default().row(0)),
                window,
                cx,
            )
        });
        let backup_type_select = cx.new(|cx| {
            SelectState::new(
                BACKUP_TYPES.to_vec(),
                Some(IndexPath::default().row(0)),
                window,
                cx,
            )
        });
        let this = Self {
            uid_input: uid_input.clone(),
            user_pages_input: cx
                .new(|cx| InputState::new(window, cx).placeholder("备份页数，默认 1")),
            fav_pages_input: cx
                .new(|cx| InputState::new(window, cx).placeholder("备份页数，默认 1")),
            user_mode_select: user_mode_select.clone(),
            backup_type_select: backup_type_select.clone(),
            user_mode_idx: 0,
            backup_type_idx: 0,
            hint: String::new(),
            lookup_seq: 0,
            busy_user: false,
            busy_fav: false,
            busy_unfav: false,
            _subs: Vec::new(),
        };
        let sub = cx.subscribe(
            &uid_input,
            |this: &mut Self, _: Entity<InputState>, event: &InputEvent, cx: &mut Context<Self>| {
                if matches!(event, InputEvent::Change) {
                    this.on_user_input_changed(cx);
                }
            },
        );
        let mut this = this;
        this._subs.push(sub);
        this._subs.push(cx.subscribe_in(
            &this.user_mode_select,
            window,
            |this: &mut Self,
             _: &Entity<SelectState<Vec<&'static str>>>,
             event: &SelectEvent<Vec<&'static str>>,
             _,
             cx| {
                if let SelectEvent::Confirm(Some(value)) = event
                    && let Some(idx) = USER_MODES.iter().position(|s| s == value)
                {
                    this.user_mode_idx = idx;
                    this.hint.clear();
                    this.lookup_seq += 1;
                    cx.notify();
                }
            },
        ));
        this._subs.push(cx.subscribe_in(
            &this.backup_type_select,
            window,
            |this: &mut Self,
             _: &Entity<SelectState<Vec<&'static str>>>,
             event: &SelectEvent<Vec<&'static str>>,
             _,
             cx| {
                if let SelectEvent::Confirm(Some(value)) = event
                    && let Some(idx) = BACKUP_TYPES.iter().position(|s| s == value)
                {
                    this.backup_type_idx = idx;
                    cx.notify();
                }
            },
        ));
        this
    }

    /// 输入变化：防抖后做一次联想，只更新提示行；提交时会重新解析。
    fn on_user_input_changed(&mut self, cx: &mut Context<Self>) {
        self.lookup_seq += 1;
        let seq = self.lookup_seq;
        let view = cx.entity();
        let input = self.uid_input.clone();
        let mode_idx = self.user_mode_idx;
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
}

/// 联想：返回（提示行，解析出的 uid）。空输入返回空提示 + `None`（调用方回退登录用户）。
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
            Ok(uid) => match client.get_username_by_id(uid).await {
                Ok(Some(name)) => (format!("用户名：{name}"), Some(uid)),
                Ok(None) => (String::new(), Some(uid)),
                Err(_) => (String::new(), Some(uid)),
            },
            Err(_) => ("UID 格式错误".to_string(), None),
        }
    } else {
        // 用户名模式：前缀搜索。
        match client.search_users(text.to_string()).await {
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

fn parse_pages(input: &Entity<InputState>, cx: &App) -> Result<u32, String> {
    let raw = input.read(cx).value().trim().to_string();
    if raw.is_empty() {
        return Ok(1);
    }
    let n: u32 = raw
        .parse()
        .map_err(|_| format!("备份页数必须为正数，当前值：{raw:?}"))?;
    if n == 0 {
        return Err("备份页数必须为正数".to_string());
    }
    Ok(n)
}

impl Render for OnlineBackupView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let view = cx.entity();
        let user_card = GroupBox::new().outline().title("用户备份").child(
            v_flex()
                .gap_3()
                .child(
                    Input::new(&self.uid_input).pl_0().prefix(
                        div().w(px(90.)).child(
                            Select::new(&self.user_mode_select).pr_0().appearance(false),
                        ),
                    ),
                )
                .child(if self.hint.is_empty() {
                    div().into_any_element()
                } else {
                    div().text_sm().child(self.hint.clone()).into_any_element()
                })
                .child(Select::new(&self.backup_type_select).w_full())
                .child(Input::new(&self.user_pages_input))
                .child({
                    let v = view.clone();
                    let wh = window.window_handle();
                    Button::new("backup-user")
                        .primary()
                        .w_full()
                        .label(if self.busy_user { "任务进行中…" } else { "开始备份" })
                        .disabled(self.busy_user)
                        .on_click(move |_, _, cx: &mut App| {
                            let text = v.read(cx).uid_input.read(cx).value().trim().to_string();
                            let mode_idx = v.read(cx).user_mode_idx;
                            let backup_type = BACKUP_TYPE_VALS[v.read(cx).backup_type_idx];
                            let num_pages = match parse_pages(&v.read(cx).user_pages_input, cx) {
                                Ok(n) => n,
                                Err(msg) => {
                                    let _ = wh.update(cx, |_, window, cx| {
                                        notify_error(window, cx, "备份页数有误", &msg);
                                    });
                                    return;
                                }
                            };
                            let client: BackendClient =
                                cx.read_global(|c: &BackendClient, _| c.clone());
                            v.update(cx, |v, cx| {
                                v.busy_user = true;
                                cx.notify();
                            });
                            let done = v.clone();
                            cx.spawn(async move |cx| {
                                // 提交时重新解析，避免“输入完立刻点击”撞上防抖窗口。
                                let uid = match lookup_hint(&client, mode_idx, &text).await {
                                    (_, Some(uid)) => Some(uid),
                                    (_, None) if text.is_empty() => None,
                                    (hint, None) => {
                                        let msg = if hint.is_empty() {
                                            "无法解析该用户".to_string()
                                        } else {
                                            hint
                                        };
                                        cx.update(|cx| {
                                            let _ = wh.update(cx, |_, window, cx| {
                                                notify_error(window, cx, "备份失败", &msg);
                                            });
                                        });
                                        cx.update(|cx| {
                                            done.update(cx, |v, cx| {
                                                v.busy_user = false;
                                                cx.notify();
                                            });
                                        });
                                        return;
                                    }
                                };
                                let uid = match uid {
                                    Some(uid) => uid,
                                    None => match client.login_state().await {
                                        Ok(Some(user)) => user.id,
                                        _ => {
                                            cx.update(|cx| {
                                                let _ = wh.update(cx, |_, window, cx| {
                                                    notify_error(
                                                        window,
                                                        cx,
                                                        "备份失败",
                                                        "请输入用户ID或选择一个用户（未登录时需填写）",
                                                    );
                                                });
                                            });
                                            cx.update(|cx| {
                                                done.update(cx, |v, cx| {
                                                    v.busy_user = false;
                                                    cx.notify();
                                                });
                                            });
                                            return;
                                        }
                                    },
                                };
                                let result = client
                                    .backup_user(BackupUserPostsOptions {
                                        num_pages,
                                        uid,
                                        backup_type,
                                    })
                                    .await;
                                cx.update(|cx| {
                                    let _ = wh.update(cx, |_, window, cx| match &result {
                                        Ok(()) => notify_success(window, cx, "用户备份任务已成功启动"),
                                        Err(e) => notify_error(window, cx, "备份失败", e),
                                    });
                                });
                                cx.update(|cx| {
                                    done.update(cx, |v, cx| {
                                        v.busy_user = false;
                                        cx.notify();
                                    });
                                });
                            })
                            .detach();
                        })
                }),
        );

        let fav_card = GroupBox::new().outline().title("收藏备份").child(
            v_flex()
                .gap_3()
                .child(Input::new(&self.fav_pages_input))
                .child({
                    let v = view.clone();
                    let wh = window.window_handle();
                    Button::new("backup-fav")
                        .primary()
                        .w_full()
                        .label(if self.busy_fav {
                            "任务进行中…"
                        } else {
                            "开始备份"
                        })
                        .disabled(self.busy_fav)
                        .on_click(move |_, _, cx: &mut App| {
                            let num_pages = match parse_pages(&v.read(cx).fav_pages_input, cx) {
                                Ok(n) => n,
                                Err(msg) => {
                                    let _ = wh.update(cx, |_, window, cx| {
                                        notify_error(window, cx, "备份页数有误", &msg);
                                    });
                                    return;
                                }
                            };
                            let client: BackendClient =
                                cx.read_global(|c: &BackendClient, _| c.clone());
                            v.update(cx, |v, cx| {
                                v.busy_fav = true;
                                cx.notify();
                            });
                            let done = v.clone();
                            cx.spawn(async move |cx| {
                                let result = client
                                    .backup_favorites(BackupFavoritesOptions { num_pages })
                                    .await;
                                cx.update(|cx| {
                                    let _ = wh.update(cx, |_, window, cx| match &result {
                                        Ok(()) => {
                                            notify_success(window, cx, "收藏备份任务已成功启动")
                                        }
                                        Err(e) => notify_error(window, cx, "备份失败", e),
                                    });
                                });
                                cx.update(|cx| {
                                    done.update(cx, |v, cx| {
                                        v.busy_fav = false;
                                        cx.notify();
                                    });
                                });
                            })
                            .detach();
                        })
                })
                .child({
                    let v = view.clone();
                    let wh = window.window_handle();
                    Button::new("unfav")
                        .w_full()
                        .label(if self.busy_unfav {
                            "任务进行中…"
                        } else {
                            "取消已备份收藏"
                        })
                        .disabled(self.busy_unfav)
                        .on_click(move |_, _, cx: &mut App| {
                            let client: BackendClient =
                                cx.read_global(|c: &BackendClient, _| c.clone());
                            v.update(cx, |v, cx| {
                                v.busy_unfav = true;
                                cx.notify();
                            });
                            let done = v.clone();
                            cx.spawn(async move |cx| {
                                let result = client.unfavorite_posts().await;
                                cx.update(|cx| {
                                    let _ = wh.update(cx, |_, window, cx| match &result {
                                        Ok(()) => notify_success(window, cx, "开始取消已备份收藏"),
                                        Err(e) => notify_error(window, cx, "取消收藏失败", e),
                                    });
                                });
                                cx.update(|cx| {
                                    done.update(cx, |v, cx| {
                                        v.busy_unfav = false;
                                        cx.notify();
                                    });
                                });
                            })
                            .detach();
                        })
                }),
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
