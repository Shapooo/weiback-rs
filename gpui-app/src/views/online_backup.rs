//! 在线备份页：用户备份 + 收藏备份，对标 Tauri 版 `OnlineBackup.tsx`。
//!
//! - 用户备份：单输入框 + 即时下拉候选（用户名前缀匹配），无选中纯数字按 UID，
//!   空输入默认备份当前登录用户；备份类型 + 页数；提交走 Actor，成功/失败上屏。
//! - 收藏备份：页数 + 开始备份；取消已备份收藏。
//!
//! - 全局任务进行中（`TaskMonitor::is_busy`）时三个按钮连同本地 busy 一起禁用。
//!
//! 未接入（后续）：回车提交。

use gpui_kit::component::Disableable as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::group_box::{GroupBox, GroupBoxVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::select::{Select, SelectEvent, SelectState};
use gpui_kit::component::{IndexPath, h_flex, v_flex};
use gpui_kit::*;
use weiback::core::TaskRequest;
use weiback::core::task::{BackupFavoritesOptions, BackupType, BackupUserPostsOptions};

use super::common::is_wide;
use crate::backend::{BackendClient, LoginState, StartTask};
use crate::components::task_monitor::TaskMonitor;
use crate::components::ui::busy_label;
use crate::components::user_selector::UserSelector;
use crate::ui_bridge::{notify_error, notify_success};
use tracing::{error, info, warn};

/// 备份类型下拉（顺序与 Tauri 版一致）。
const BACKUP_TYPES: [&str; 5] = ["全部", "原创", "图片", "视频", "文章"];

/// `BACKUP_TYPES` 下标 <-> `BackupType` 映射（顺序与 Tauri 版一致）。
const BACKUP_TYPE_VALS: [BackupType; 5] = [
    BackupType::Normal,
    BackupType::Original,
    BackupType::Picture,
    BackupType::Video,
    BackupType::Article,
];

pub struct OnlineBackupView {
    monitor: Entity<TaskMonitor>,
    selector: Entity<UserSelector>,
    user_pages_input: Entity<InputState>,
    fav_pages_input: Entity<InputState>,
    backup_type_select: Entity<SelectState<Vec<&'static str>>>,
    backup_type_idx: usize,
    busy_user: bool,
    busy_fav: bool,
    busy_unfav: bool,
    _subs: Vec<Subscription>,
}

impl OnlineBackupView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>, monitor: Entity<TaskMonitor>) -> Self {
        let backup_type_select = cx.new(|cx| {
            SelectState::new(
                BACKUP_TYPES.to_vec(),
                Some(IndexPath::default().row(0)),
                window,
                cx,
            )
        });
        let this = Self {
            monitor: monitor.clone(),
            selector: cx.new(|cx| UserSelector::new(window, cx)),
            user_pages_input: cx
                .new(|cx| InputState::new(window, cx).placeholder("备份页数，默认 1")),
            fav_pages_input: cx
                .new(|cx| InputState::new(window, cx).placeholder("备份页数，默认 1")),
            backup_type_select: backup_type_select.clone(),
            backup_type_idx: 0,
            busy_user: false,
            busy_fav: false,
            busy_unfav: false,
            _subs: Vec::new(),
        };
        let mut this = this;
        this._subs
            .push(cx.observe(&monitor, |_, _, cx| cx.notify()));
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

impl OnlineBackupView {
    /// 用户备份按钮逻辑：解析用户与页数 → Actor 入队 → 上屏。闭包里只调它。
    fn start_user_backup(
        &mut self,
        window_handle: gpui_kit::AnyWindowHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // 选择器内同步解析：选中 → id；无选中纯数字 → UID；
        // 空 → 回退登录用户；无选中非数字 → 拦截。
        let resolved = self.selector.read(cx).resolve_uid(cx);
        let backup_type = BACKUP_TYPE_VALS[self.backup_type_idx];
        let num_pages = match parse_pages(&self.user_pages_input, cx) {
            Ok(n) => n,
            Err(msg) => {
                warn!("backup user rejected (pages): {msg}");
                notify_error(window, cx, "备份页数有误", &msg);
                return;
            }
        };
        let uid_opt = match resolved {
            Ok(uid) => uid,
            Err(msg) => {
                warn!("backup user rejected (user): {msg}");
                notify_error(window, cx, "备份失败", &msg);
                return;
            }
        };
        let client: BackendClient = cx.read_global(|c: &BackendClient, _| c.clone());
        self.busy_user = true;
        cx.notify();
        let done = cx.entity();
        cx.spawn(async move |_, cx| {
            let uid = match uid_opt {
                Some(uid) => uid,
                None => match client.call(LoginState).await {
                    Ok(Some(user)) => user.id,
                    _ => {
                        warn!("backup user rejected: not logged in and no user given");
                        cx.update(|cx| {
                            let _ = window_handle.update(cx, |_, window, cx| {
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
                .call(StartTask::new(TaskRequest::BackupUser(
                    BackupUserPostsOptions {
                        num_pages,
                        uid,
                        backup_type,
                    },
                )))
                .await;
            cx.update(|cx| {
                let _ = window_handle.update(cx, |_, window, cx| match &result {
                    Ok(()) => {
                        info!("backup user enqueued: uid={uid} pages={num_pages}");
                        notify_success(window, cx, "用户备份任务已成功启动")
                    }
                    Err(e) => {
                        error!("backup user failed to start: {e}");
                        notify_error(window, cx, "备份失败", e)
                    }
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
    }

    /// 收藏备份按钮逻辑。闭包里只调它。
    fn start_fav_backup(
        &mut self,
        window_handle: gpui_kit::AnyWindowHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let num_pages = match parse_pages(&self.fav_pages_input, cx) {
            Ok(n) => n,
            Err(msg) => {
                warn!("backup favorites rejected (pages): {msg}");
                notify_error(window, cx, "备份页数有误", &msg);
                return;
            }
        };
        let client: BackendClient = cx.read_global(|c: &BackendClient, _| c.clone());
        self.busy_fav = true;
        cx.notify();
        let done = cx.entity();
        cx.spawn(async move |_, cx| {
            let result = client
                .call(StartTask::new(TaskRequest::BackupFavorites(
                    BackupFavoritesOptions { num_pages },
                )))
                .await;
            cx.update(|cx| {
                let _ = window_handle.update(cx, |_, window, cx| match &result {
                    Ok(()) => {
                        info!("backup favorites enqueued: pages={num_pages}");
                        notify_success(window, cx, "收藏备份任务已成功启动")
                    }
                    Err(e) => {
                        error!("backup favorites failed to start: {e}");
                        notify_error(window, cx, "备份失败", e)
                    }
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
    }

    /// 取消已备份收藏按钮逻辑。闭包里只调它。
    fn cancel_favorites(
        &mut self,
        window_handle: gpui_kit::AnyWindowHandle,
        cx: &mut Context<Self>,
    ) {
        let client: BackendClient = cx.read_global(|c: &BackendClient, _| c.clone());
        self.busy_unfav = true;
        cx.notify();
        let done = cx.entity();
        cx.spawn(async move |_, cx| {
            let result = client
                .call(StartTask::new(TaskRequest::UnfavoritePosts))
                .await;
            cx.update(|cx| {
                let _ = window_handle.update(cx, |_, window, cx| match &result {
                    Ok(()) => {
                        info!("unfavorite started");
                        notify_success(window, cx, "开始取消已备份收藏")
                    }
                    Err(e) => {
                        error!("unfavorite failed to start: {e}");
                        notify_error(window, cx, "取消收藏失败", e)
                    }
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
    }

    /// 用户备份卡片：选择器 + 类型 + 页数 + 提交按钮。
    fn render_user_card(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let view = cx.entity();
        let v = view.clone();
        let wh = window.window_handle();
        // 本地忙（乐观）或全局有任务在跑时禁用。
        let busy = self.busy_user || self.monitor.read(cx).is_busy();
        GroupBox::new()
            .outline()
            .title("用户备份")
            .child(
                v_flex()
                    .gap_3()
                    .child(UserSelector::render_input(&self.selector, cx))
                    .child(self.selector.read(cx).render_hint(cx))
                    .child(Select::new(&self.backup_type_select).w_full())
                    .child(Input::new(&self.user_pages_input))
                    .child(
                        Button::new("backup-user")
                            .primary()
                            .w_full()
                            .label(busy_label(busy, "开始备份"))
                            .disabled(busy)
                            .on_click(move |_, window, cx: &mut App| {
                                v.update(cx, |v, cx| v.start_user_backup(wh, window, cx));
                            }),
                    ),
            )
            .into_any_element()
    }

    /// 收藏备份卡片：页数 + 备份/取消按钮。
    fn render_fav_card(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let view = cx.entity();
        let fav_view = view.clone();
        let fav_window = window.window_handle();
        let unfav_view = view.clone();
        let unfav_window = window.window_handle();
        // 本地忙（乐观）或全局有任务在跑时禁用。
        let global_busy = self.monitor.read(cx).is_busy();
        GroupBox::new()
            .outline()
            .title("收藏备份")
            .child(
                v_flex()
                    .gap_3()
                    .child(Input::new(&self.fav_pages_input))
                    .child(
                        Button::new("backup-fav")
                            .primary()
                            .w_full()
                            .label(busy_label(self.busy_fav || global_busy, "开始备份"))
                            .disabled(self.busy_fav || global_busy)
                            .on_click(move |_, window, cx: &mut App| {
                                fav_view
                                    .update(cx, |v, cx| v.start_fav_backup(fav_window, window, cx));
                            }),
                    )
                    .child(
                        Button::new("unfav")
                            .w_full()
                            .label(busy_label(self.busy_unfav || global_busy, "取消已备份收藏"))
                            .disabled(self.busy_unfav || global_busy)
                            .on_click(move |_, _, cx: &mut App| {
                                unfav_view.update(cx, |v, cx| v.cancel_favorites(unfav_window, cx));
                            }),
                    ),
            )
            .into_any_element()
    }
}

impl Render for OnlineBackupView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let user_card = self.render_user_card(window, cx);
        let fav_card = self.render_fav_card(window, cx);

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
