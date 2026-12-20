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
use weiback::core::task::{BackupFavoritesOptions, BackupUserPostsOptions};

use super::common::is_wide;
use crate::backend::LoginState;
use crate::components::task_monitor::TaskMonitor;
use crate::components::ui::busy_label;
use crate::components::user_selector::UserSelector;
use crate::ui_bridge::{notify_error, spawn_call, submit_task_action};
use tracing::{error, warn};

mod state;
use state::{BACKUP_TYPES, action_busy, backup_type_at, backup_type_idx, parse_pages};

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
                    && let Some(idx) = backup_type_idx(value)
                {
                    this.backup_type_idx = idx;
                    cx.notify();
                }
            },
        ));
        this
    }
}

impl OnlineBackupView {
    /// 用户备份按钮逻辑：解析用户与页数 → Actor 入队 → 上屏。
    ///
    /// 关联函数而非 `&mut self` 方法：调用方在 `on_click` 里不能先 `view.update`，
    /// 否则内部 `submit_task_action` 再 update 同一实体直接 panic（嵌套租借）。
    fn start_user_backup(
        view: &Entity<Self>,
        window_handle: gpui_kit::AnyWindowHandle,
        window: &mut Window,
        cx: &mut App,
    ) {
        // 选择器内同步解析：选中 → id；无选中纯数字 → UID；
        // 空 → 回退登录用户；无选中非数字 → 拦截。
        let (resolved, backup_type, raw_pages) = {
            let this = view.read(cx);
            let resolved = this.selector.read(cx).resolve_uid(cx);
            let backup_type = backup_type_at(this.backup_type_idx);
            let raw_pages = this.user_pages_input.read(cx).value().to_string();
            (resolved, backup_type, raw_pages)
        };
        let num_pages = match parse_pages(&raw_pages) {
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
        match uid_opt {
            Some(uid) => {
                let request = TaskRequest::BackupUser(BackupUserPostsOptions {
                    num_pages,
                    uid,
                    backup_type,
                });
                submit_task_action(
                    view,
                    window_handle,
                    cx,
                    request,
                    |v| v.busy_user = true,
                    |v| v.busy_user = false,
                );
            }
            None => {
                view.update(cx, |v, cx| {
                    v.busy_user = true;
                    cx.notify();
                });
                let this = view.clone();
                spawn_call(window_handle, cx, LoginState, move |window, cx, result| {
                    let user = match result {
                        Ok(Some(user)) => Some(user),
                        Ok(None) => None,
                        Err(e) => {
                            error!("query login state failed: {e}");
                            None
                        }
                    };
                    if let Some(user) = user {
                        let request = TaskRequest::BackupUser(BackupUserPostsOptions {
                            num_pages,
                            uid: user.id,
                            backup_type,
                        });
                        submit_task_action(
                            &this,
                            window_handle,
                            cx,
                            request,
                            |v| v.busy_user = true,
                            |v| v.busy_user = false,
                        );
                    } else {
                        warn!("backup user rejected: not logged in and no user given");
                        notify_error(
                            window,
                            cx,
                            "备份失败",
                            "请输入用户ID或选择一个用户（未登录时需填写）",
                        );
                        this.update(cx, |v, cx| {
                            v.busy_user = false;
                            cx.notify();
                        });
                    }
                });
            }
        }
    }

    /// 收藏备份按钮逻辑。
    fn start_fav_backup(
        view: &Entity<Self>,
        window_handle: gpui_kit::AnyWindowHandle,
        window: &mut Window,
        cx: &mut App,
    ) {
        let raw_pages = view.read(cx).fav_pages_input.read(cx).value().to_string();
        let num_pages = match parse_pages(&raw_pages) {
            Ok(n) => n,
            Err(msg) => {
                warn!("backup favorites rejected (pages): {msg}");
                notify_error(window, cx, "备份页数有误", &msg);
                return;
            }
        };
        let request = TaskRequest::BackupFavorites(BackupFavoritesOptions { num_pages });
        submit_task_action(
            view,
            window_handle,
            cx,
            request,
            |v| v.busy_fav = true,
            |v| v.busy_fav = false,
        );
    }

    /// 取消已备份收藏按钮逻辑。
    fn cancel_favorites(
        view: &Entity<Self>,
        window_handle: gpui_kit::AnyWindowHandle,
        cx: &mut App,
    ) {
        let request = TaskRequest::UnfavoritePosts;
        submit_task_action(
            view,
            window_handle,
            cx,
            request,
            |v| v.busy_unfav = true,
            |v| v.busy_unfav = false,
        );
    }

    /// 用户备份卡片：选择器 + 类型 + 页数 + 提交按钮。
    fn render_user_card(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let view = cx.entity();
        let v = view.clone();
        let wh = window.window_handle();
        // 本地忙（乐观）或全局有任务在跑时禁用。
        let busy = action_busy(self.busy_user, self.monitor.read(cx).is_busy());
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
                                Self::start_user_backup(&v, wh, window, cx);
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
        let fav_busy = action_busy(self.busy_fav, global_busy);
        let unfav_busy = action_busy(self.busy_unfav, global_busy);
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
                            .label(busy_label(fav_busy, "开始备份"))
                            .disabled(fav_busy)
                            .on_click(move |_, window, cx: &mut App| {
                                Self::start_fav_backup(&fav_view, fav_window, window, cx);
                            }),
                    )
                    .child(
                        Button::new("unfav")
                            .w_full()
                            .label(busy_label(unfav_busy, "取消已备份收藏"))
                            .disabled(unfav_busy)
                            .on_click(move |_, _, cx: &mut App| {
                                Self::cancel_favorites(&unfav_view, unfav_window, cx);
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
