//! 后端接入层：Actor 命令通道（方案 C）。
//!
//! 设计：
//! - UI 线程永远不直接碰 `Arc<Core>`，只持有 `BackendClient`（`Global`，`Clone`）。
//! - 所有后端调用 = 发 `BackendCommand`（带 `oneshot` 回包器）到 tokio 上的 actor 循环。
//! - 长任务进度 / 非致命错误 / 下载器状态经 `BackendEvent` 通道推回 GPUI 前台 executor，
//!   在 `Window` 上下文里上屏（`Notification`）。
//! - 配置文件归前端所有（`crate::config::AppConfig`，含后端 `core` + 前端 `ui`）：
//!   启动时读盘注入 `CoreBuilder`，运行时 `SetConfig`/`SetDarkMode` 由 actor 串行写盘。

use std::sync::Arc;

use gpui_kit::component::WindowExt;
use gpui_kit::component::notification::{Notification, NotificationType};
use gpui_kit::component::theme::{Theme, ThemeMode};
use gpui_kit::{App, Entity, Global};
use tokio::runtime::Runtime;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
use tokio::sync::{oneshot, watch};
use tracing::{error, info, warn};

use weiback::builder::CoreBuilder;
use weiback::config::Config;
use weiback::core::task::CleanupPicturesOptions;
use weiback::core::task_manager::TaskStatus;
use weiback::core::{
    BackupFavoritesOptions, BackupUserPostsOptions, CleanupInvalidPostsOptions, Core,
    DeletePostOptions, ExportJobOptions, PaginatedPostInfo, PostQuery, RetryFailedMediaOptions,
    Task, TaskError, TaskEventListener, TaskRequest,
};
use weiback::media_downloader::{DownloaderStatus, MediaDownloaderStatusListener};
use weiback::media_failure::FailedMediaEntry;
use weiback::models::User;

use crate::components::task_monitor::{FADE_TICK, TaskMonitor};
use crate::components::thumb_disk::{self, ThumbCacheSettings};
use crate::config as app_config;

/// 通道上传输的错误（`weiback::Error` 已实现友好 `Display`，直接转字符串）。
pub type BackendResult<T> = Result<T, String>;

type Reply<T> = oneshot::Sender<BackendResult<T>>;

fn respond<T>(tx: Reply<T>, r: Result<T, weiback::error::Error>) {
    let _ = tx.send(r.map_err(|e| e.to_string()));
}

/// 发往后端 actor 的命令，每个后端操作一个变体。
/// 短任务直接回结果；长任务回 `Ok(())` 表示已入队，进度走 [`BackendEvent`]。
pub enum BackendCommand {
    GetSmsCode {
        phone: String,
        reply: Reply<()>,
    },
    Login {
        code: String,
        reply: Reply<User>,
    },
    LoginState {
        reply: Reply<Option<User>>,
    },
    SearchUsers {
        prefix: String,
        reply: Reply<Vec<User>>,
    },
    QueryPosts {
        query: PostQuery,
        reply: Reply<PaginatedPostInfo>,
    },
    DeletePost {
        options: DeletePostOptions,
        reply: Reply<()>,
    },
    RebackupPost {
        id: i64,
        reply: Reply<()>,
    },
    GetPictureBlob {
        id: String,
        reply: Reply<Option<Vec<u8>>>,
    },
    // Reserved for the upcoming live-photo video playback (see TODO.md);
    // no UI caller yet.
    #[allow(dead_code)]
    GetVideoBlob {
        url: String,
        reply: Reply<Option<Vec<u8>>>,
    },
    BackupUser {
        options: BackupUserPostsOptions,
        reply: Reply<()>,
    },
    BackupFavorites {
        options: BackupFavoritesOptions,
        reply: Reply<()>,
    },
    UnfavoritePosts {
        reply: Reply<()>,
    },
    ExportPosts {
        options: ExportJobOptions,
        reply: Reply<()>,
    },
    RebackupPosts {
        query: PostQuery,
        reply: Reply<()>,
    },
    RebackupMissingImages {
        query: PostQuery,
        reply: Reply<()>,
    },
    CleanupPictures {
        options: CleanupPicturesOptions,
        reply: Reply<()>,
    },
    CleanupOutdatedAvatars {
        reply: Reply<()>,
    },
    CleanupInvalidPosts {
        options: CleanupInvalidPostsOptions,
        reply: Reply<()>,
    },
    CleanupInvalidPictures {
        reply: Reply<()>,
    },
    GetConfig {
        reply: Reply<Config>,
    },
    SetConfig {
        config: Config,
        reply: Reply<()>,
    },
    /// 持久化前端 `ui.dark_mode`（actor 串行写盘，UI 线程不直接写文件）。
    SetDarkMode {
        dark: bool,
        reply: Reply<()>,
    },
    /// 持久化前端缩略图缓存设置（`ui` 节三项 + 刷新 `thumb_disk` 运行时快照）。
    SetThumbCache {
        settings: ThumbCacheSettings,
        reply: Reply<()>,
    },
    GetCurrentTask {
        reply: Reply<Option<Task>>,
    },
    /// 读取下载失败清单（最新失败在前）。
    ListFailedMedia {
        reply: Reply<Vec<FailedMediaEntry>>,
    },
    /// 重试失败清单里的条目；`urls = None` 重试全部。
    RetryFailedMedia {
        urls: Option<Vec<String>>,
        reply: Reply<()>,
    },
    /// 从失败清单里移除条目；`urls = None` 清空整个清单。
    ClearFailedMedia {
        urls: Option<Vec<String>>,
        reply: Reply<usize>,
    },
}

/// 后端推向 UI 的事件（对标 Tauri 的 `task-updated` / `task-error` / `downloader-status`）。
#[derive(Debug, Clone)]
pub enum BackendEvent {
    TaskUpdated(Task),
    TaskError(TaskError),
    DownloaderStatus(DownloaderStatus),
}

/// 后端生命周期状态（同步初始化，只有成功 / 失败两种结果）。
#[derive(Debug, Clone)]
pub enum BackendStatus {
    Running,
    Error { message: String },
}

/// UI 侧持有的后端客户端，可 `Clone` 后 move 进 `cx.spawn`。
#[derive(Clone)]
pub struct BackendClient {
    cmd_tx: UnboundedSender<BackendCommand>,
}

impl Global for BackendClient {}

impl BackendClient {
    async fn call<T>(&self, mk: impl FnOnce(Reply<T>) -> BackendCommand) -> BackendResult<T> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(mk(tx))
            .map_err(|_| "后端已停止".to_string())?;
        rx.await.map_err(|_| "后端无响应".to_string())?
    }

    pub async fn get_sms_code(&self, phone: String) -> BackendResult<()> {
        self.call(|reply| BackendCommand::GetSmsCode { phone, reply })
            .await
    }
    pub async fn login(&self, code: String) -> BackendResult<User> {
        self.call(|reply| BackendCommand::Login { code, reply })
            .await
    }
    pub async fn login_state(&self) -> BackendResult<Option<User>> {
        self.call(|reply| BackendCommand::LoginState { reply })
            .await
    }
    pub async fn search_users(&self, prefix: String) -> BackendResult<Vec<User>> {
        self.call(|reply| BackendCommand::SearchUsers { prefix, reply })
            .await
    }
    pub async fn query_posts(&self, query: PostQuery) -> BackendResult<PaginatedPostInfo> {
        self.call(|reply| BackendCommand::QueryPosts { query, reply })
            .await
    }
    pub async fn delete_post(&self, options: DeletePostOptions) -> BackendResult<()> {
        self.call(|reply| BackendCommand::DeletePost { options, reply })
            .await
    }
    pub async fn rebackup_post(&self, id: i64) -> BackendResult<()> {
        self.call(|reply| BackendCommand::RebackupPost { id, reply })
            .await
    }
    pub async fn get_picture_blob(&self, id: String) -> BackendResult<Option<Vec<u8>>> {
        self.call(|reply| BackendCommand::GetPictureBlob { id, reply })
            .await
    }
    // Reserved for the upcoming live-photo video playback (see TODO.md);
    // no UI caller yet.
    #[allow(dead_code)]
    pub async fn get_video_blob(&self, url: String) -> BackendResult<Option<Vec<u8>>> {
        self.call(|reply| BackendCommand::GetVideoBlob { url, reply })
            .await
    }
    pub async fn backup_user(&self, options: BackupUserPostsOptions) -> BackendResult<()> {
        self.call(|reply| BackendCommand::BackupUser { options, reply })
            .await
    }
    pub async fn backup_favorites(&self, options: BackupFavoritesOptions) -> BackendResult<()> {
        self.call(|reply| BackendCommand::BackupFavorites { options, reply })
            .await
    }
    pub async fn unfavorite_posts(&self) -> BackendResult<()> {
        self.call(|reply| BackendCommand::UnfavoritePosts { reply })
            .await
    }
    pub async fn export_posts(&self, options: ExportJobOptions) -> BackendResult<()> {
        self.call(|reply| BackendCommand::ExportPosts { options, reply })
            .await
    }
    pub async fn rebackup_posts(&self, query: PostQuery) -> BackendResult<()> {
        self.call(|reply| BackendCommand::RebackupPosts { query, reply })
            .await
    }
    pub async fn rebackup_missing_images(&self, query: PostQuery) -> BackendResult<()> {
        self.call(|reply| BackendCommand::RebackupMissingImages { query, reply })
            .await
    }
    pub async fn cleanup_pictures(&self, options: CleanupPicturesOptions) -> BackendResult<()> {
        self.call(|reply| BackendCommand::CleanupPictures { options, reply })
            .await
    }
    pub async fn cleanup_outdated_avatars(&self) -> BackendResult<()> {
        self.call(|reply| BackendCommand::CleanupOutdatedAvatars { reply })
            .await
    }
    pub async fn cleanup_invalid_posts(
        &self,
        options: CleanupInvalidPostsOptions,
    ) -> BackendResult<()> {
        self.call(|reply| BackendCommand::CleanupInvalidPosts { options, reply })
            .await
    }
    pub async fn cleanup_invalid_pictures(&self) -> BackendResult<()> {
        self.call(|reply| BackendCommand::CleanupInvalidPictures { reply })
            .await
    }
    pub async fn get_config(&self) -> BackendResult<Config> {
        self.call(|reply| BackendCommand::GetConfig { reply }).await
    }
    pub async fn set_config(&self, config: Config) -> BackendResult<()> {
        self.call(|reply| BackendCommand::SetConfig { config, reply })
            .await
    }
    pub async fn set_dark_mode(&self, dark: bool) -> BackendResult<()> {
        self.call(|reply| BackendCommand::SetDarkMode { dark, reply })
            .await
    }
    pub async fn set_thumb_cache(&self, settings: ThumbCacheSettings) -> BackendResult<()> {
        self.call(|reply| BackendCommand::SetThumbCache { settings, reply })
            .await
    }
    pub async fn get_current_task(&self) -> BackendResult<Option<Task>> {
        self.call(|reply| BackendCommand::GetCurrentTask { reply })
            .await
    }
    pub async fn list_failed_media(&self) -> BackendResult<Vec<FailedMediaEntry>> {
        self.call(|reply| BackendCommand::ListFailedMedia { reply })
            .await
    }
    pub async fn retry_failed_media(&self, urls: Option<Vec<String>>) -> BackendResult<()> {
        self.call(|reply| BackendCommand::RetryFailedMedia { urls, reply })
            .await
    }
    pub async fn clear_failed_media(&self, urls: Option<Vec<String>>) -> BackendResult<usize> {
        self.call(|reply| BackendCommand::ClearFailedMedia { urls, reply })
            .await
    }
}

/// 跨 tokio 线程的桥接器，同时实现两个 listener trait，只做通道转发。
#[derive(Debug, Clone)]
struct GpuiBridge {
    tx: UnboundedSender<BackendEvent>,
}

impl TaskEventListener for GpuiBridge {
    fn on_task_updated(&self, task: &Task) {
        let _ = self.tx.send(BackendEvent::TaskUpdated(task.clone()));
    }
    fn on_task_error(&self, error: &TaskError) {
        let _ = self.tx.send(BackendEvent::TaskError(error.clone()));
    }
}

impl MediaDownloaderStatusListener for GpuiBridge {
    fn on_status_updated(&self, status: &DownloaderStatus) {
        let _ = self.tx.send(BackendEvent::DownloaderStatus(status.clone()));
    }
}

static TOKIO_RT: std::sync::OnceLock<Runtime> = std::sync::OnceLock::new();

/// 常驻 tokio runtime（`Core` 内部大量 `tokio::spawn`，必须有 multi_thread runtime 托底）。
pub fn tokio_handle() -> tokio::runtime::Handle {
    TOKIO_RT
        .get_or_init(|| {
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .expect("build tokio runtime for weiback Core")
        })
        .handle()
        .clone()
}

/// actor 主循环：跑在 tokio 上，独占执行所有 `Core` 调用。
///
/// `session_ready` 是会话恢复的门控：恢复任务（文件 + 可能的网络刷新）
/// 与命令处理并发跑，但会话相关命令会等恢复完成再执行，避免
/// `login_state` 在恢复完成前返回 `None` 的竞态。
async fn actor_loop(
    core: Arc<Core>,
    mut rx: UnboundedReceiver<BackendCommand>,
    mut session_ready: watch::Receiver<bool>,
) {
    while let Some(cmd) = rx.recv().await {
        match cmd {
            BackendCommand::GetSmsCode { phone, reply } => {
                respond(reply, core.get_sms_code(phone).await)
            }
            BackendCommand::Login { code, reply } => {
                wait_session_ready(&mut session_ready).await;
                respond(reply, core.login(code).await)
            }
            BackendCommand::LoginState { reply } => {
                wait_session_ready(&mut session_ready).await;
                respond(reply, core.login_state().await)
            }
            BackendCommand::SearchUsers { prefix, reply } => respond(
                reply,
                core.search_users_by_screen_name_prefix(&prefix).await,
            ),
            BackendCommand::QueryPosts { query, reply } => {
                respond(reply, core.query_posts(query).await)
            }
            BackendCommand::DeletePost { options, reply } => {
                respond(reply, core.delete_post(options).await)
            }
            BackendCommand::RebackupPost { id, reply } => {
                respond(reply, core.rebackup_post(id).await)
            }
            BackendCommand::GetPictureBlob { id, reply } => respond(
                reply,
                core.get_picture_blob(&id)
                    .await
                    .map(|o| o.map(|b| b.to_vec())),
            ),
            BackendCommand::GetVideoBlob { url, reply } => respond(
                reply,
                core.get_video_blob(&url)
                    .await
                    .map(|o| o.map(|b| b.to_vec())),
            ),
            BackendCommand::BackupUser { options, reply } => respond(
                reply,
                core.backup_user(TaskRequest::BackupUser(options)).await,
            ),
            BackendCommand::BackupFavorites { options, reply } => respond(
                reply,
                core.backup_favorites(TaskRequest::BackupFavorites(options))
                    .await,
            ),
            BackendCommand::UnfavoritePosts { reply } => {
                respond(reply, core.unfavorite_posts().await)
            }
            BackendCommand::ExportPosts { options, reply } => {
                respond(reply, core.export_posts(TaskRequest::Export(options)).await)
            }
            BackendCommand::RebackupPosts { query, reply } => respond(
                reply,
                core.rebackup_posts(TaskRequest::RebackupPosts(query)).await,
            ),
            BackendCommand::RebackupMissingImages { query, reply } => respond(
                reply,
                core.rebackup_missing_images(TaskRequest::RebackupMissingImages(query))
                    .await,
            ),
            BackendCommand::CleanupPictures { options, reply } => respond(
                reply,
                core.cleanup_pictures(TaskRequest::CleanupPictures(options))
                    .await,
            ),
            BackendCommand::CleanupOutdatedAvatars { reply } => {
                respond(reply, core.cleanup_outdated_avatars().await)
            }
            BackendCommand::CleanupInvalidPosts { options, reply } => respond(
                reply,
                core.cleanup_invalid_posts(TaskRequest::CleanupInvalidPosts(options))
                    .await,
            ),
            BackendCommand::CleanupInvalidPictures { reply } => respond(
                reply,
                core.cleanup_invalid_pictures(TaskRequest::CleanupInvalidPictures)
                    .await,
            ),
            BackendCommand::GetConfig { reply } => respond(reply, core.config_snapshot()),
            BackendCommand::SetConfig { config, reply } => {
                // 路径类变更不重开数据库/会话：记 warn 提示重启，其余下个任务即生效。
                let r = (|| {
                    let old = core.config_snapshot()?;
                    if old.data_dir != config.data_dir {
                        warn!("data_dir changed, restart the app to take effect");
                    }
                    if old.db_name != config.db_name {
                        warn!("db_name changed, restart the app to take effect");
                    }
                    core.apply_config(config.clone())?;
                    app_config::update_core_on_disk(&config).map_err(from_sync)?;
                    Ok(())
                })();
                respond(reply, r)
            }
            BackendCommand::SetDarkMode { dark, reply } => respond(
                reply,
                app_config::update_dark_mode_on_disk(dark).map_err(from_sync),
            ),
            BackendCommand::SetThumbCache { settings, reply } => {
                let r = (|| {
                    app_config::update_thumb_cache_on_disk(&settings).map_err(from_sync)?;
                    thumb_disk::apply_settings(settings);
                    Ok(())
                })();
                respond(reply, r)
            }
            BackendCommand::GetCurrentTask { reply } => {
                respond(reply, core.get_current_task().await)
            }
            BackendCommand::ListFailedMedia { reply } => {
                respond(reply, core.list_failed_media().await)
            }
            BackendCommand::RetryFailedMedia { urls, reply } => respond(
                reply,
                core.retry_failed_media(TaskRequest::RetryFailedMedia(RetryFailedMediaOptions {
                    urls,
                }))
                .await,
            ),
            BackendCommand::ClearFailedMedia { urls, reply } => {
                respond(reply, core.clear_failed_media(urls).await)
            }
        }
    }
    info!("backend actor loop exited");
}

fn from_sync(e: impl std::fmt::Display) -> weiback::error::Error {
    // 配置写盘 / 同步原语失败：走 ConfigError（`error.rs` 已有该变体），
    // 不要塞进 InconsistentTask——那会让"任务状态不一致"的语义失真。
    weiback::error::Error::ConfigError(e.to_string())
}

/// 等待会话恢复完成。`borrow_and_update + changed` 是标准无竞态写法：
/// 先标记已见版本再等新版本，中间完成的 `send` 不会漏收；
/// 发送端已销毁也直接放行（按当前状态查询）。
async fn wait_session_ready(rx: &mut watch::Receiver<bool>) {
    if *rx.borrow() {
        return;
    }
    tracing::debug!("session-gated command waiting for restore...");
    while !*rx.borrow_and_update() {
        if rx.changed().await.is_err() {
            break;
        }
    }
    tracing::debug!("session restore settled, proceeding");
}

/// 初始化产物：客户端（已 `set_global`）+ 状态 + 事件接收端（交 `spawn_event_pump`）。
pub struct BackendInit {
    pub client: BackendClient,
    pub status: BackendStatus,
    pub event_rx: Option<UnboundedReceiver<BackendEvent>>,
}

/// 初始化后端：读大配置 -> 建 Core -> 挂 listener -> 起 actor/worker -> 后台会话登录。
pub fn init_backend(cx: &mut App) -> BackendInit {
    let (event_tx, event_rx) = tokio::sync::mpsc::unbounded_channel::<BackendEvent>();
    let (cmd_tx, cmd_rx) = tokio::sync::mpsc::unbounded_channel::<BackendCommand>();
    let (restore_tx, session_rx) = watch::channel(false);
    let bridge = GpuiBridge { tx: event_tx };

    let app_cfg = match app_config::load_or_create() {
        Ok(cfg) => cfg,
        Err(e) => {
            warn!("AppConfig load failed ({e}), falling back to in-memory defaults");
            app_config::AppConfig::default()
        }
    };

    // 应用已持久化的主题偏好（需在开窗前执行）。
    Theme::change(
        if app_cfg.ui.dark_mode {
            ThemeMode::Dark
        } else {
            ThemeMode::Light
        },
        None,
        cx,
    );

    // 缩略图磁盘缓存的运行时快照 + Global（设置页初值来源；Core 成败不影响）。
    let thumb_settings = ThumbCacheSettings::from(&app_cfg.ui);
    thumb_disk::apply_settings(thumb_settings.clone());
    cx.set_global(thumb_settings);

    let handle = tokio_handle();
    let _guard = handle.enter();
    let (core, mut worker) = match CoreBuilder::new(app_cfg.core.clone()).build() {
        Ok(v) => v,
        Err(e) => {
            error!("CoreBuilder::build failed: {e}");
            let status = BackendStatus::Error {
                message: e.to_string(),
            };
            let client = BackendClient { cmd_tx };
            cx.set_global(client.clone());
            return BackendInit {
                client,
                status,
                event_rx: Some(event_rx),
            };
        }
    };

    worker.set_status_listener(Box::new(bridge.clone()));
    handle.spawn(worker.run());

    if let Err(e) = core.set_task_event_listener(Box::new(bridge)) {
        error!("set_task_event_listener failed: {e}");
        let status = BackendStatus::Error {
            message: e.to_string(),
        };
        let client = BackendClient { cmd_tx };
        cx.set_global(client.clone());
        return BackendInit {
            client,
            status,
            event_rx: Some(event_rx),
        };
    }

    handle.spawn(actor_loop(core.clone(), cmd_rx, session_rx));

    // 静默恢复会话登录（对标 Tauri `spawn(core.login_with_session())`）。
    // 无论成功失败都要标记恢复完成，解除门控；失败仅记日志，
    // 后续 login_state 按无会话处理。
    handle.spawn(async move {
        if let Err(e) = core.login_with_session().await {
            warn!("login_with_session failed: {e}");
        }
        let _ = restore_tx.send(true);
    });

    let status = BackendStatus::Running;
    let client = BackendClient { cmd_tx };
    cx.set_global(client.clone());
    info!("backend actor initialized");
    BackendInit {
        client,
        status,
        event_rx: Some(event_rx),
    }
}

/// 启动初始同步：开窗后拉一次当前任务，有进行中任务才写入 monitor。
/// 对标 Tauri `useTaskEvents` 的 `getCurrentTaskStatus`，补“开窗时已有任务
/// 在跑则状态栏空白直到下一个事件”的空窗；终态任务不管（终态通知靠终态
/// 事件本身，monitor 只保留进行中）。后端未就绪时静默跳过，各视图调用时
/// 自会按失败上屏。
pub fn spawn_initial_sync(client: BackendClient, monitor: Entity<TaskMonitor>, cx: &mut App) {
    cx.spawn(async move |cx| {
        let task = client.get_current_task().await.ok().flatten();
        cx.update(|cx| {
            if let Some(t) = task
                && matches!(t.status, TaskStatus::InProgress)
            {
                monitor.update(cx, |m, cx| {
                    m.on_task_updated(t);
                    cx.notify();
                });
            }
        });
    })
    .detach();
}

/// 完成行淡出 ticker：`TaskMonitor::tick_fade` 按年龄推进 opacity，
/// 只有存在 fading 行时才 notify，平时每次 tick 只是空转等待。
pub fn spawn_fade_ticker(monitor: Entity<TaskMonitor>, cx: &mut App) {
    cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(FADE_TICK).await;
            cx.update(|cx| {
                monitor.update(cx, |m, cx| {
                    if m.tick_fade() {
                        cx.notify();
                    }
                });
            });
        }
    })
    .detach();
}

/// 把事件泵回 UI 线程（GPUI 前台 executor，无需 `Send`），在 `Window` 上下文里处理。
/// 在 `open_window` 回调里调用一次即可；`monitor` 负责状态栏状态。
pub fn spawn_event_pump(
    rx: UnboundedReceiver<BackendEvent>,
    monitor: Entity<TaskMonitor>,
    window: gpui_kit::AnyWindowHandle,
    cx: &mut App,
) {
    cx.spawn(async move |async_cx| {
        let mut rx = rx;
        while let Some(ev) = rx.recv().await {
            async_cx.update(|cx| {
                let _ = window.update(cx, |_, window, cx| {
                    handle_event_in_ui(&ev, &monitor, window, cx);
                });
            });
        }
    })
    .detach();
}

/// 在 `Window` 上下文里处理单个事件：任务条状态写回 monitor，
/// 终态与非致命错误上屏（失败类常驻，需用户手动关闭）。
pub fn handle_event_in_ui(
    ev: &BackendEvent,
    monitor: &Entity<TaskMonitor>,
    window: &mut gpui_kit::Window,
    cx: &mut App,
) {
    match ev {
        BackendEvent::TaskError(e) => {
            error!("task error: {}", e.message);
            // 失败条目已写入失败清单；通知只提示一次，避免批量失败刷屏。
            let due = monitor.update(cx, |m, _| m.should_notice_error());
            if due {
                notify_error_sticky(
                    window,
                    cx,
                    "媒体下载失败",
                    &format!("{}（已记入「下载失败」页，可稍后重试）", e.message),
                );
            }
        }
        BackendEvent::TaskUpdated(t) => {
            info!("task updated: {} {}/{}", t.description, t.progress, t.total);
            monitor.update(cx, |m, cx| {
                m.on_task_updated(t.clone());
                cx.notify();
            });
            match t.status {
                TaskStatus::Completed => {
                    info!("task completed: {}", t.description);
                    notify_success(window, cx, &format!("{} 已完成", t.description));
                    monitor.update(cx, |m, cx| {
                        m.clear_task();
                        cx.notify();
                    });
                }
                TaskStatus::Failed => {
                    let msg = t.error.clone().unwrap_or_else(|| "未知错误".to_string());
                    error!("task failed: {}: {msg}", t.description);
                    notify_error_sticky(window, cx, &format!("{} 失败", t.description), &msg);
                    monitor.update(cx, |m, cx| {
                        m.clear_task();
                        cx.notify();
                    });
                }
                TaskStatus::InProgress => {}
            }
        }
        BackendEvent::DownloaderStatus(s) => {
            monitor.update(cx, |m, cx| {
                m.on_downloader_status(s.clone());
                cx.notify();
            });
        }
    }
}

/// 错误上屏（自动消失）；需常驻用 [`notify_error_sticky`]。
pub fn notify_error(window: &mut gpui_kit::Window, cx: &mut App, title: &str, message: &str) {
    window.push_notification(
        Notification::new()
            .with_type(NotificationType::Error)
            .title(title.to_string())
            .message(message.to_string()),
        cx,
    );
}

/// 成功提示上屏。
pub fn notify_success(window: &mut gpui_kit::Window, cx: &mut App, message: &str) {
    window.push_notification(Notification::success(message.to_string()), cx);
}

/// 失败提示常驻上屏（需用户手动关闭，用于任务失败与媒体失败）。
pub fn notify_error_sticky(
    window: &mut gpui_kit::Window,
    cx: &mut App,
    title: &str,
    message: &str,
) {
    window.push_notification(
        Notification::new()
            .with_type(NotificationType::Error)
            .title(title.to_string())
            .message(message.to_string())
            .autohide(false),
        cx,
    );
}

/// 一般信息提示上屏。
pub fn notify_info(window: &mut gpui_kit::Window, cx: &mut App, message: &str) {
    window.push_notification(Notification::info(message.to_string()), cx);
}
