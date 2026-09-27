//! 全局数据维护页：4 张清理卡片，对标 Tauri 版 `DataManage.tsx`。
//!
//! 每张卡片提交一个长任务（回 `Ok` 即已入队，进度走全局事件泵），
//! 成功/失败经 `Notification` 上屏；任一任务进行中时全部按钮禁用
//! （后端同时只允许 1 个长任务）。

use gpui_kit::component::Disableable as _;
use gpui_kit::component::alert::Alert;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::group_box::{GroupBox, GroupBoxVariants as _};
use gpui_kit::component::radio::{Radio, RadioGroup};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::{AppContext as _, *};
use tracing::{error, info};
use weiback::core::CleanupInvalidPostsOptions;
use weiback::core::task::{CleanupPicturesOptions, ResolutionPolicy};

use super::common::is_wide;
use crate::backend::{BackendClient, BackendResult, notify_error, notify_success};
use crate::components::task_monitor::TaskMonitor;

const RETAIN_OPTIONS: [&str; 2] = ["保留最高清晰度（推荐）", "保留最低清晰度（节省空间）"];

/// 哪张卡片的任务在跑；`Some` 即全局忙（后端单任务互斥）。
#[derive(Clone, Copy, PartialEq, Eq)]
enum BusySlot {
    Pics,
    Avatars,
    Posts,
    InvalidPics,
}

pub struct ManageView {
    monitor: Entity<TaskMonitor>,
    retain_idx: Option<usize>,
    deep_clean: bool,
    busy: Option<BusySlot>,
    _subs: Vec<Subscription>,
}

impl ManageView {
    pub fn new(monitor: Entity<TaskMonitor>, cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            monitor: monitor.clone(),
            retain_idx: Some(0),
            deep_clean: false,
            busy: None,
            _subs: Vec::new(),
        };
        this._subs
            .push(cx.observe(&monitor, |_, _, cx| cx.notify()));
        this
    }

    /// 本地忙（乐观）或全局有任务在跑。
    fn any_busy(&self, cx: &App) -> bool {
        self.busy.is_some() || self.monitor.read(cx).is_busy()
    }

    fn busy_label(&self, slot: BusySlot, normal: &'static str) -> &'static str {
        if self.busy == Some(slot) {
            "任务进行中…"
        } else {
            normal
        }
    }

    /// 图片清理卡片：清晰度去重策略 + 提交按钮。
    fn render_pics_card(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let view = cx.entity();
        let retain_view = view.clone();
        let v = view.clone();
        let wh = window.window_handle();
        let any_busy = self.any_busy(cx);
        let label = self.busy_label(BusySlot::Pics, "开始清理");
        let policy = if self.retain_idx == Some(1) {
            ResolutionPolicy::Lowest
        } else {
            ResolutionPolicy::Highest
        };
        GroupBox::new().outline().title("图片清理（清晰度去重）").child(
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
                                cx.notify();
                            });
                        }),
                )
                .child(
                    Button::new("cleanup-pics")
                        .primary()
                        .w_full()
                        .label(label)
                        .disabled(any_busy)
                        .on_click(move |_, _, cx: &mut App| {
                            submit_task(
                                v.clone(),
                                BusySlot::Pics,
                                wh,
                                cx,
                                "图片清理任务已启动",
                                move |client| async move {
                                    client
                                        .cleanup_pictures(CleanupPicturesOptions { policy })
                                        .await
                                },
                            );
                        }),
                ),
        )
        .into_any_element()
    }

    /// 失效头像清理卡片。
    fn render_avatar_card(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let view = cx.entity();
        let v = view.clone();
        let wh = window.window_handle();
        let any_busy = self.any_busy(cx);
        let label = self.busy_label(BusySlot::Avatars, "开始清理失效头像");
        GroupBox::new().outline().title("头像清理（失效去重）").child(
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
                        .label(label)
                        .disabled(any_busy)
                        .on_click(move |_, _, cx: &mut App| {
                            submit_task(
                                v.clone(),
                                BusySlot::Avatars,
                                wh,
                                cx,
                                "失效头像清理任务已启动",
                                move |client| async move { client.cleanup_outdated_avatars().await },
                            );
                        }),
                ),
        )
        .into_any_element()
    }

    /// 失效微博清理卡片：深度清理开关 + 提交按钮。
    fn render_posts_card(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let view = cx.entity();
        let deep_view = view.clone();
        let v = view.clone();
        let wh = window.window_handle();
        let any_busy = self.any_busy(cx);
        let label = self.busy_label(BusySlot::Posts, "开始清理失效内容");
        let deep = self.deep_clean;
        GroupBox::new().outline().title("失效微博清理").child(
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
                        .label(label)
                        .disabled(any_busy)
                        .on_click(move |_, _, cx: &mut App| {
                            submit_task(
                                v.clone(),
                                BusySlot::Posts,
                                wh,
                                cx,
                                "失效内容清理任务已启动",
                                move |client| async move {
                                    client
                                        .cleanup_invalid_posts(CleanupInvalidPostsOptions {
                                            clean_retweeted_invalid: deep,
                                        })
                                        .await
                                },
                            );
                        }),
                ),
        )
        .into_any_element()
    }

    /// 失效图片清理卡片。
    fn render_invalid_pics_card(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let view = cx.entity();
        let v = view.clone();
        let wh = window.window_handle();
        let any_busy = self.any_busy(cx);
        let label = self.busy_label(BusySlot::InvalidPics, "开始清理失效图片");
        GroupBox::new().outline().title("失效图片清理").child(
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
                        .label(label)
                        .disabled(any_busy)
                        .on_click(move |_, _, cx: &mut App| {
                            submit_task(
                                v.clone(),
                                BusySlot::InvalidPics,
                                wh,
                                cx,
                                "失效图片清理任务已启动",
                                move |client| async move { client.cleanup_invalid_pictures().await },
                            );
                        }),
                ),
        )
        .into_any_element()
    }
}

/// 提交一个长任务：置忙 → Actor 执行 → 上屏 → 清忙。
fn submit_task<Fut>(
    view: Entity<ManageView>,
    slot: BusySlot,
    window_handle: gpui_kit::AnyWindowHandle,
    cx: &mut App,
    success_msg: &'static str,
    run: impl FnOnce(BackendClient) -> Fut + Send + 'static,
) where
    Fut: Future<Output = BackendResult<()>> + Send + 'static,
{
    let client: BackendClient = cx.read_global(|c: &BackendClient, _| c.clone());
    view.update(cx, |v, cx| {
        v.busy = Some(slot);
        cx.notify();
    });
    cx.spawn(async move |cx| {
        let result = run(client).await;
        match &result {
            Ok(()) => info!("cleanup task enqueued: {success_msg}"),
            Err(e) => error!("cleanup task failed to start: {e}"),
        }
        cx.update(|cx| {
            let _ = window_handle.update(cx, |_, window, cx| match &result {
                Ok(()) => notify_success(window, cx, success_msg),
                Err(e) => notify_error(window, cx, "清理任务启动失败", e),
            });
            view.update(cx, |v, cx| {
                v.busy = None;
                cx.notify();
            });
        });
    })
    .detach();
}

impl Render for ManageView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pics_card = self.render_pics_card(window, cx);
        let avatar_card = self.render_avatar_card(window, cx);
        let posts_card = self.render_posts_card(window, cx);
        let invalid_pics_card = self.render_invalid_pics_card(window, cx);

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
