//! 全局数据维护页：4 张清理卡片，对标 Tauri 版 `DataManage.tsx`。
//!
//! 每张卡片只有标题（嵌在框线上） + 一个动作按钮（一眼看到重点）：长细节藏进 `?`
//! 浮动说明（`Popover`），二次确认与选项收进 `Dialog`（经 `window.open_dialog`）。
//! 提交长任务（回 `Ok` 即已入队，进度走全局事件泵），成功/失败经
//! `Notification` 上屏；任一任务进行中时全部按钮禁用（后端同时只允许 1 个长任务）。

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::Disableable as _;
use gpui_kit::component::Icon;
use gpui_kit::component::Sizable as _;
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::alert::Alert;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::{DialogClose, DialogFooter};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::{AppContext as _, *};
use gpui_kit_assets::IconName;
use tracing::{error, info};
use weiback::core::task::{CleanupPicturesOptions, ResolutionPolicy};
use weiback::core::{CleanupInvalidPostsOptions, TaskRequest};

use super::common::is_wide;
use crate::backend::{BackendClient, BackendResult, StartTask};
use crate::ui_bridge::{notify_error, notify_success};

use crate::components::task_monitor::TaskMonitor;
use crate::components::thumb_disk::{self, ThumbStats, format_bytes};

/// 哪张卡片的任务在跑；`Some` 即全局忙（后端单任务互斥；缩略图清理是本地
/// 瞬时 IO，不占后端任务槽，但复用同一忙标记禁用自己的按钮）。
#[derive(Clone, Copy, PartialEq, Eq)]
enum BusySlot {
    Pics,
    Avatars,
    Posts,
    InvalidPics,
    ThumbCache,
}

/// 卡片静态配置（一眼看到的全部：标题 + 按钮 + `?` 说明 + 确认框入口；
/// `status` 有值时在线框内按钮上方加一行状态，如缩略图缓存的实时统计）。
struct CardSpec {
    title: &'static str,
    button_id: &'static str,
    button_label: &'static str,
    slot: BusySlot,
    help_id: &'static str,
    help_button_id: &'static str,
    help_detail: &'static str,
    status: Option<String>,
    on_open: fn(&Entity<ManageView>, gpui_kit::AnyWindowHandle, &mut Window, &mut App),
}

/// 确认框内动作按钮的静态配置（`run` 因类型各异单独传）。
#[derive(Clone, Copy)]
struct ConfirmSpec {
    id: &'static str,
    label: &'static str,
    danger: bool,
    slot: BusySlot,
    success_msg: &'static str,
}

pub struct ManageView {
    monitor: Entity<TaskMonitor>,
    busy: Option<BusySlot>,
    /// 缩略图缓存统计（打开页面即异步统计，清理后刷新）。
    thumb_stats: Option<ThumbStats>,
    thumb_loading: bool,
    _subs: Vec<Subscription>,
}

impl ManageView {
    pub fn new(monitor: Entity<TaskMonitor>, cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            monitor: monitor.clone(),
            busy: None,
            thumb_stats: None,
            thumb_loading: true,
            _subs: Vec::new(),
        };
        this._subs
            .push(cx.observe(&monitor, |_, _, cx| cx.notify()));
        // 缩略图统计走 tokio 文件遍历，结果回填本 entity（与后端任务无关）。
        let weak = cx.weak_entity();
        cx.spawn(async move |_, cx| {
            let stats = thumb_disk::stats().await;
            cx.update(|cx| {
                weak.update(cx, |v, cx| {
                    v.thumb_stats = Some(stats);
                    v.thumb_loading = false;
                    cx.notify();
                })
                .ok();
            });
        })
        .detach();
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

    /// `?` 说明浮动窗（长细节只在这里展示）。
    fn help_popover(id: &'static str, button_id: &'static str, detail: &'static str) -> Popover {
        Popover::new(id)
            .trigger(
                Button::new(button_id)
                    .ghost()
                    .icon(Icon::new(IconName::CircleQuestionMark).small()),
            )
            .w(px(320.))
            .text_sm()
            .child(detail.to_string())
    }

    /// 卡片通用骨架：标题嵌在框线上（fieldset 式，kit `GroupBox` 无此样式故手写，
    /// 边框取同款 outline 参数），框内是可选状态行 + 一行动做（按钮 + `?`）。
    fn card(&self, spec: &CardSpec, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let view = cx.entity();
        let wh = window.window_handle();
        let label = self.busy_label(spec.slot, spec.button_label);
        let disabled = self.any_busy(cx);
        let on_open = spec.on_open;
        let mut rows = v_flex().gap_2();
        if let Some(status) = spec.status.clone() {
            rows = rows.child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(status),
            );
        }
        rows = rows.child(
            h_flex()
                .gap_2()
                .items_center()
                .child(
                    div().flex_1().min_w_0().child(
                        Button::new(spec.button_id)
                            .primary()
                            .w_full()
                            .label(label)
                            .disabled(disabled)
                            .on_click(move |_, window, cx: &mut App| {
                                on_open(&view, wh, window, cx);
                            }),
                    ),
                )
                .child(Self::help_popover(
                    spec.help_id,
                    spec.help_button_id,
                    spec.help_detail,
                )),
        );
        div()
            .relative()
            .w_full()
            .child(
                div()
                    .w_full()
                    .border_1()
                    .border_color(cx.theme().border)
                    .rounded(cx.theme().radius)
                    .p_4()
                    .child(rows),
            )
            .child(
                div()
                    .absolute()
                    .top(px(-10.))
                    .left(px(14.))
                    .bg(cx.theme().background)
                    .px_2()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(spec.title),
            )
            .into_any_element()
    }

    /// 确认框通用页脚：取消 + 若干动作（动作负责关框 + 提交）。
    fn confirm_footer(cancel_id: &'static str, actions: Vec<AnyElement>) -> impl IntoElement {
        let mut footer = DialogFooter::new()
            .gap_2()
            .child(DialogClose::new().child(Button::new(cancel_id).ghost().label("取消")));
        for action in actions {
            footer = footer.child(action);
        }
        footer
    }

    /// 提交按钮（确认框内用）：先关框再提交长任务。闭包里只调它。
    fn confirm_button<Fut>(
        spec: ConfirmSpec,
        view: &Entity<Self>,
        wh: gpui_kit::AnyWindowHandle,
        run: impl FnOnce(BackendClient) -> Fut + Send + 'static,
    ) -> AnyElement
    where
        Fut: Future<Output = BackendResult<()>> + Send + 'static,
    {
        use std::cell::RefCell;
        use std::rc::Rc;

        let view = view.clone();
        let run = Rc::new(RefCell::new(Some(run)));
        let mut button = Button::new(spec.id).label(spec.label);
        button = if spec.danger {
            button.danger()
        } else {
            button.primary()
        };
        let slot = spec.slot;
        let success_msg = spec.success_msg;
        button
            .on_click(move |_, window, cx: &mut App| {
                window.close_dialog(cx);
                if let Some(run) = run.borrow_mut().take() {
                    submit_task(view.clone(), slot, wh, cx, success_msg, run);
                }
            })
            .into_any_element()
    }

    /// 图片清理：按钮 → 确认框（清晰度策略二选一）。闭包里只调它。
    fn open_pics_dialog(
        view: &Entity<Self>,
        wh: gpui_kit::AnyWindowHandle,
        window: &mut Window,
        cx: &mut App,
    ) {
        let view = view.clone();
        window.open_dialog(cx, move |dialog, _, _| {
            let highest_view = view.clone();
            let lowest_view = view.clone();
            dialog
                .title("重复图片清理")
                .child(
                    v_flex().gap_2()
                        .child(div().text_sm().child(
                            "同一张微博图片存在多种清晰度时，只保留其中一个，删除多余文件及数据库记录。",
                        ))
                        .child(Alert::warning(
                            "pics-warn",
                            "此操作不可逆，请在执行前确认备份重要数据。",
                        )),
                )
                .footer(Self::confirm_footer("pics-cancel", vec![
                    Self::confirm_button(
                        ConfirmSpec {
                            id: "pics-keep-highest",
                            label: "保留最高清晰度",
                            danger: false,
                            slot: BusySlot::Pics,
                            success_msg: "图片清理任务已启动",
                        },
                        &highest_view,
                        wh,
                        |client| async move {
                            client
                                .call(StartTask::new(TaskRequest::CleanupPictures(
                                    CleanupPicturesOptions {
                                        policy: ResolutionPolicy::Highest,
                                    },
                                )))
                                .await
                        },
                    ),
                    Self::confirm_button(
                        ConfirmSpec {
                            id: "pics-keep-lowest",
                            label: "保留最低清晰度",
                            danger: false,
                            slot: BusySlot::Pics,
                            success_msg: "图片清理任务已启动",
                        },
                        &lowest_view,
                        wh,
                        |client| async move {
                            client
                                .call(StartTask::new(TaskRequest::CleanupPictures(
                                    CleanupPicturesOptions {
                                        policy: ResolutionPolicy::Lowest,
                                    },
                                )))
                                .await
                        },
                    ),
                ]))
        });
    }

    /// 头像清理：按钮 → 确认框。闭包里只调它。
    fn open_avatars_dialog(
        view: &Entity<Self>,
        wh: gpui_kit::AnyWindowHandle,
        window: &mut Window,
        cx: &mut App,
    ) {
        let view = view.clone();
        window.open_dialog(cx, move |dialog, _, _| {
            dialog
                .title("失效头像清理")
                .child(
                    v_flex()
                        .gap_2()
                        .child(
                            div()
                                .text_sm()
                                .child("确定清理所有已失效的历史头像文件吗？"),
                        )
                        .child(Alert::info(
                            "avatar-info",
                            "仅清理 user 表中已记录的用户的历史头像。",
                        )),
                )
                .footer(Self::confirm_footer(
                    "avatars-cancel",
                    vec![Self::confirm_button(
                        ConfirmSpec {
                            id: "avatars-confirm",
                            label: "开始清理",
                            danger: false,
                            slot: BusySlot::Avatars,
                            success_msg: "失效头像清理任务已启动",
                        },
                        &view,
                        wh,
                        |client| async move {
                            client
                                .call(StartTask::new(TaskRequest::CleanupOutdatedAvatars))
                                .await
                        },
                    )],
                ))
        });
    }

    /// 失效微博清理：按钮 → 确认框（标准/深度二选一）。闭包里只调它。
    fn open_posts_dialog(
        view: &Entity<Self>,
        wh: gpui_kit::AnyWindowHandle,
        window: &mut Window,
        cx: &mut App,
    ) {
        let view = view.clone();
        window.open_dialog(cx, move |dialog, _, _| {
            let standard_view = view.clone();
            let deep_view = view.clone();
            dialog
                .title("失效微博清理")
                .child(
                    v_flex().gap_2()
                        .child(div().text_sm().child(
                            "标准模式仅清理“独立”的失效内容（被其他已存微博转发的会保留）；深度模式连带清理。",
                        ))
                        .child(Alert::warning(
                            "posts-warn",
                            "此操作将永久删除失效微博及其关联媒体。",
                        )),
                )
                .footer(Self::confirm_footer("posts-cancel", vec![
                    Self::confirm_button(
                        ConfirmSpec {
                            id: "posts-standard",
                            label: "标准清理",
                            danger: false,
                            slot: BusySlot::Posts,
                            success_msg: "失效内容清理任务已启动",
                        },
                        &standard_view,
                        wh,
                        |client| async move {
                            client
                                .call(StartTask::new(TaskRequest::CleanupInvalidPosts(
                                    CleanupInvalidPostsOptions {
                                        clean_retweeted_invalid: false,
                                    },
                                )))
                                .await
                        },
                    ),
                    Self::confirm_button(
                        ConfirmSpec {
                            id: "posts-deep",
                            label: "深度清理",
                            danger: true,
                            slot: BusySlot::Posts,
                            success_msg: "失效内容清理任务已启动",
                        },
                        &deep_view,
                        wh,
                        |client| async move {
                            client
                                .call(StartTask::new(TaskRequest::CleanupInvalidPosts(
                                    CleanupInvalidPostsOptions {
                                        clean_retweeted_invalid: true,
                                    },
                                )))
                                .await
                        },
                    ),
                ]))
        });
    }

    /// 缩略图缓存清理：按钮 → 确认框（展示实时统计）。本地瞬时 IO，
    /// 不走后端 Actor，确认后直接删目录并刷新统计。闭包里只调它。
    fn open_thumb_dialog(
        view: &Entity<Self>,
        wh: gpui_kit::AnyWindowHandle,
        window: &mut Window,
        cx: &mut App,
    ) {
        let stats_text = {
            let v = view.read(cx);
            match (v.thumb_loading, v.thumb_stats) {
                (_, Some(s)) => format!(
                    "当前缓存：{} 个文件，共 {}。清空后图片列表冷启动会慢一次。",
                    s.files,
                    format_bytes(s.bytes)
                ),
                (true, None) => "正在统计缓存大小…".to_string(),
                (false, None) => "暂无缓存。".to_string(),
            }
        };
        let view = view.clone();
        window.open_dialog(cx, move |dialog, _, _| {
            let view = view.clone();
            let done = view.clone();
            let confirm = Button::new("thumb-clear-confirm")
                .danger()
                .label("清空缓存")
                .on_click(move |_, window, cx: &mut App| {
                    window.close_dialog(cx);
                    view.update(cx, |v, cx| {
                        v.busy = Some(BusySlot::ThumbCache);
                        cx.notify();
                    });
                    let done = done.clone();
                    cx.spawn(async move |cx| {
                        let result = thumb_disk::clear().await;
                        let stats = thumb_disk::stats().await;
                        cx.update(|cx| {
                            let _ = wh.update(cx, |_, window, cx| match &result {
                                Ok(freed) => notify_success(
                                    window,
                                    cx,
                                    format!(
                                        "缩略图缓存已清空：{} 个文件，释放 {}",
                                        freed.files,
                                        format_bytes(freed.bytes)
                                    ),
                                ),
                                Err(e) => notify_error(window, cx, "清理缩略图缓存失败", e),
                            });
                            done.update(cx, |v, cx| {
                                v.busy = None;
                                v.thumb_stats = Some(stats);
                                v.thumb_loading = false;
                                cx.notify();
                            });
                        });
                    })
                    .detach();
                })
                .into_any_element();
            dialog
                .title("缩略图缓存清理")
                .child(
                    v_flex()
                        .gap_2()
                        .child(div().text_sm().child(stats_text.clone()))
                        .child(Alert::warning(
                            "thumb-warn",
                            "只删除前端缩略图派生文件，原图与数据库不受影响。",
                        )),
                )
                .footer(Self::confirm_footer("thumb-cancel", vec![confirm]))
        });
    }

    /// 失效图片清理：按钮 → 确认框。闭包里只调它。
    fn open_invalid_pics_dialog(
        view: &Entity<Self>,
        wh: gpui_kit::AnyWindowHandle,
        window: &mut Window,
        cx: &mut App,
    ) {
        let view = view.clone();
        window.open_dialog(cx, move |dialog, _, _| {
            dialog
                .title("失效图片清理")
                .child(
                    v_flex()
                        .gap_2()
                        .child(div().text_sm().child("确定清理失效图片吗？"))
                        .child(Alert::warning(
                            "invalid-pics-warn",
                            "此操作将永久删除失效图片文件及其数据库记录。",
                        )),
                )
                .footer(Self::confirm_footer(
                    "invalid-pics-cancel",
                    vec![Self::confirm_button(
                        ConfirmSpec {
                            id: "invalid-pics-confirm",
                            label: "开始清理",
                            danger: true,
                            slot: BusySlot::InvalidPics,
                            success_msg: "失效图片清理任务已启动",
                        },
                        &view,
                        wh,
                        |client| async move {
                            client
                                .call(StartTask::new(TaskRequest::CleanupInvalidPictures))
                                .await
                        },
                    )],
                ))
        });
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
        let pics_card = self.card(
            &CardSpec {
                title: "重复图片清理",
                button_id: "cleanup-pics",
                button_label: "清理重复图片",
                slot: BusySlot::Pics,
                help_id: "pics-help-pop",
                help_button_id: "pics-help",
                help_detail: "同一张微博图片存在多种清晰度（如缩略图和原图）时，按所选策略只保留一个，删除多余文件及数据库记录。不可逆，执行前请确认已备份重要数据。",
                status: None,
                on_open: Self::open_pics_dialog,
            },
            window,
            cx,
        );
        let avatar_card = self.card(
            &CardSpec {
                title: "失效头像清理",
                button_id: "cleanup-avatars",
                button_label: "清理失效头像",
                slot: BusySlot::Avatars,
                help_id: "avatars-help-pop",
                help_button_id: "avatars-help",
                help_detail: "微博用户更换头像后，本地可能残留旧头像文件；对比数据库中记录的最新头像，只清理已失效的历史头像。",
                status: None,
                on_open: Self::open_avatars_dialog,
            },
            window,
            cx,
        );
        let posts_card = self.card(
            &CardSpec {
                title: "失效微博清理",
                button_id: "cleanup-posts",
                button_label: "清理失效微博",
                slot: BusySlot::Posts,
                help_id: "posts-help-pop",
                help_button_id: "posts-help",
                help_detail: "清理因原作者注销/删除等原因失效的微博。标准模式仅清理“独立”失效内容（被其他已存微博转发的会保留，以维持转发链完整）；深度模式连带清理被转发的失效内容。",
                status: None,
                on_open: Self::open_posts_dialog,
            },
            window,
            cx,
        );
        let invalid_pics_card = self.card(
            &CardSpec {
                title: "失效图片清理",
                button_id: "cleanup-invalid-pics",
                button_label: "清理失效图片",
                slot: BusySlot::InvalidPics,
                help_id: "invalid-pics-help-pop",
                help_button_id: "invalid-pics-help",
                help_detail: "清理下载出错无法解析的图片，以及内容违规被替换的图片。永久删除文件及其数据库记录。",
                status: None,
                on_open: Self::open_invalid_pics_dialog,
            },
            window,
            cx,
        );
        let thumb_status = match (self.thumb_loading, self.thumb_stats) {
            (_, Some(s)) => format!("当前缓存：{} 个文件，共 {}", s.files, format_bytes(s.bytes)),
            (true, None) => "正在统计缓存…".to_string(),
            (false, None) => "暂无缓存".to_string(),
        };
        let thumb_card = self.card(
            &CardSpec {
                title: "缩略图缓存清理",
                button_id: "cleanup-thumb-cache",
                button_label: "清理缩略图缓存",
                slot: BusySlot::ThumbCache,
                help_id: "thumb-help-pop",
                help_button_id: "thumb-help",
                help_detail: "只删除前端缩略图磁盘缓存（派生小图），原图文件与数据库不受影响。目录与上限在设置页“缩略图缓存”中配置。",
                status: Some(thumb_status),
                on_open: Self::open_thumb_dialog,
            },
            window,
            cx,
        );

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
                .child(thumb_card)
                .into_any_element()
        } else {
            v_flex()
                .gap_4()
                .child(pics_card)
                .child(avatar_card)
                .child(posts_card)
                .child(invalid_pics_card)
                .child(thumb_card)
                .into_any_element()
        }
    }
}
