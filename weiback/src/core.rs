//! The `core` module is the heart of the application, coordinating task execution,
//! user session management, and high-level operations.
//!
//! It provides the [`Core`] struct, which serves as the primary interface for the
//! frontend (via Tauri or CLI) to trigger actions like backing up posts, exporting
//! data, and managing login states.
//!
//! Key components within this module include:
//! - [`TaskHandler`]: Implements the specific logic for various backup and export tasks.
//! - [`TaskManager`]: Tracks the status and progress of currently running tasks.
//! - [`PostProcesser`]: Handles the downloading of media and insertion of posts into storage.

pub mod post_processer;
pub mod task;
pub mod task_handler;
pub mod task_manager;

use bytes::Bytes;
use std::path::PathBuf;
use std::sync::{
    Arc, RwLock,
    atomic::{AtomicU64, Ordering},
};
use tokio::spawn;
use tracing::{error, info, warn};
use weibosdk_rs::{ApiClient as SdkApiClient, api_client::LoginState, session::Session};

#[cfg(not(feature = "dev-mode"))]
use crate::api::DefaultApiClient;
#[cfg(feature = "dev-mode")]
use crate::api::DevApiClient;
use crate::config::Config;
use crate::error::Result;
use crate::exporter::ExporterImpl;
use crate::media_downloader::MediaDownloaderHandle;
use crate::models::User;
use crate::storage::StorageImpl;
pub use task::{
    BackupFavoritesOptions, BackupUserPostsOptions, CleanupInvalidPostsOptions, DeletePostOptions,
    ExportJobOptions, PaginatedPostInfo, PostQuery, RetryFailedMediaOptions, TaskContext,
    TaskRequest, UserPostFilter,
};
pub use task_handler::TaskHandler;
pub use task_manager::{Task, TaskError, TaskEventListener, TaskManager, TaskType};

/// Runs a short-lived task and logs the error if it fails.
///
/// This provides consistent error logging for short tasks, mirroring the pattern
/// used by long tasks in [`handle_task_request`].
macro_rules! run_short_task {
    ($self:expr, $task_name:expr, $expr:expr) => {{
        match $expr.await {
            Ok(ret) => Ok(ret),
            Err(e) => {
                error!(concat!($task_name, " failed: {}"), e);
                Err(e)
            }
        }
    }};
}

#[cfg(not(feature = "dev-mode"))]
type TH = TaskHandler<DefaultApiClient, StorageImpl, ExporterImpl, MediaDownloaderHandle>;
#[cfg(feature = "dev-mode")]
type TH = TaskHandler<DevApiClient, StorageImpl, ExporterImpl, MediaDownloaderHandle>;

#[cfg(feature = "dev-mode")]
type CurrentSdkApiClient = SdkApiClient<crate::dev_client::DevClient>;
#[cfg(not(feature = "dev-mode"))]
type CurrentSdkApiClient = SdkApiClient<weibosdk_rs::Client>;

/// The main application engine that orchestrates all services.
///
/// `Core` maintains the state of running tasks and provides high-level methods for
/// interacting with Weibo APIs and local storage. It is typically wrapped in an
/// [`Arc`] and shared across the application.
pub struct Core {
    next_task_id: AtomicU64,
    task_handler: Arc<TH>,
    task_manager: Arc<TaskManager>,
    sdk_api_client: Arc<CurrentSdkApiClient>,
    config: Arc<RwLock<Config>>,
}

impl Core {
    /// Creates a new `Core` instance.
    ///
    /// This is an internal constructor used by `CoreBuilder`.
    /// The backend [`Config`] is injected by the frontend; this crate
    /// performs no config file I/O itself.
    pub(crate) fn new(
        task_handler: TH,
        sdk_api_client: Arc<CurrentSdkApiClient>,
        config: Arc<RwLock<Config>>,
    ) -> Result<Self> {
        Ok(Self {
            next_task_id: AtomicU64::new(1),
            task_handler: Arc::new(task_handler),
            task_manager: Arc::new(TaskManager::new()),
            sdk_api_client,
            config,
        })
    }

    /// Returns a snapshot of the current backend configuration.
    pub fn config_snapshot(&self) -> Result<Config> {
        Ok(self.config.read()?.clone())
    }

    /// Returns the currently configured session file path.
    pub fn session_path(&self) -> Result<PathBuf> {
        Ok(self.config.read()?.session_path())
    }

    /// Replaces the in-memory backend configuration.
    ///
    /// Takes effect for subsequently created tasks and logins. A change of
    /// `data_dir` / `db_name` does not reopen the database; a change of the
    /// derived session path applies to the next login/session restore.
    /// Restart the app to fully apply path changes.
    pub fn apply_config(&self, config: Config) -> Result<()> {
        *self.config.write()? = config;
        Ok(())
    }

    /// Retrieves the status of the currently active long-running task.
    ///
    /// # Returns
    /// A `Result` containing `Some(Task)` if a task is running or recently finished, or `None`.
    pub async fn get_current_task(&self) -> Result<Option<Task>> {
        self.task_manager.get_current()
    }

    /// Searches for users in local storage whose screen name starts with the given prefix.
    pub async fn search_users_by_screen_name_prefix(&self, prefix: &str) -> Result<Vec<User>> {
        self.task_handler
            .search_users_by_screen_name_prefix(prefix)
            .await
    }

    /// Sets a listener for task-related events.
    ///
    /// This allows the UI or other components to receive real-time updates
    /// without polling.
    pub fn set_task_event_listener(&self, listener: Box<dyn TaskEventListener>) -> Result<()> {
        self.task_manager.set_listener(listener)
    }

    // ========================= login stuff =========================

    /// Requests an SMS login code for the specified phone number.
    ///
    /// # Arguments
    /// * `phone_number` - The phone number to send the code to (e.g., "13800138000").
    pub async fn get_sms_code(&self, phone_number: String) -> Result<()> {
        info!("send_code called for phone number: {phone_number}");
        self.sdk_api_client
            .get_sms_code(phone_number)
            .await
            .inspect_err(|e| error!("get_sms_code failed: {e}"))?;
        Ok(())
    }

    /// Completes the login process using an SMS code.
    ///
    /// This method updates the session, saves it to disk, and persists the logged-in
    /// user's information to local storage.
    ///
    /// # Arguments
    /// * `sms_code` - The code received via SMS.
    ///
    /// # Errors
    /// Returns an error if the login fails or if the system is not in the `WaitingForCode` state.
    pub async fn login(&self, sms_code: String) -> Result<User> {
        info!("login called with a sms_code");
        match self.sdk_api_client.login_state() {
            LoginState::WaitingForCode { .. } => {
                info!("Attempting to login with SMS code.");
                self.sdk_api_client
                    .login(&sms_code)
                    .await
                    .inspect_err(|e| error!("SDK login failed: {e}"))?;
                info!("Login successful.");
                let session_path = self.session_path()?;
                let session = self.sdk_api_client.session().inspect_err(|e| {
                    error!("get session after login failed: {e}");
                })?;
                session.save(session_path).inspect_err(|e| {
                    error!("save session to disk failed: {e}");
                })?;

                let user: User = serde_json::from_value(session.user.clone()).inspect_err(|e| {
                    error!("parse user from session failed: {e}");
                })?;
                let user_id = user.id;

                let th = self.task_handler.clone();
                let ctx = self.create_short_task_context();
                let user_clone = user.clone();
                spawn(async move {
                    if let Err(e) = th.save_user_info(ctx, &user_clone).await {
                        error!("Save user info failed: {e}");
                    }
                });
                info!("Logged in user {} saved.", user_id);

                Ok(user)
            }
            LoginState::LoggedIn { .. } => {
                warn!("Already logged in, skipping login.");
                let session = self.sdk_api_client.session().inspect_err(|e| {
                    error!("get session in AlreadyLoggedIn branch failed: {e}");
                })?;
                let user: User = serde_json::from_value(session.user).inspect_err(|e| {
                    error!("parse user from session in AlreadyLoggedIn branch failed: {e}");
                })?;
                Ok(user)
            }
            LoginState::Init => {
                error!("Wrong login state to login: Init");
                Err(crate::error::Error::InconsistentTask(
                    "FATAL: wrong login state to login".to_string(),
                ))
            }
        }
    }

    /// Checks the current login state and returns the logged-in user if available.
    pub async fn login_state(&self) -> Result<Option<User>> {
        info!("get login state");
        Ok(self
            .sdk_api_client
            .session()
            .ok()
            .map(|s| {
                serde_json::from_value(s.user.clone()).inspect_err(|e| {
                    error!("parse user from session failed: {e}");
                })
            })
            .transpose()?)
    }

    /// Attempts to restore a session from the saved session file.
    ///
    /// Useful for persisting login across application restarts.
    pub async fn login_with_session(&self) -> Result<()> {
        let session_path = self.session_path()?;
        if let Ok(session) = Session::load(session_path.as_path()) {
            let api_client = self.sdk_api_client.clone();
            if let Err(e) = api_client.login_with_session(session).await {
                error!("login with session failed: {e}");
            }
            info!("login with session successfully");
            match api_client.session() {
                Ok(session) => {
                    if let Err(e) = session.save(session_path) {
                        error!("save new session failed: {e}");
                    }
                }
                Err(e) => {
                    error!("get new session failed: {e}");
                }
            }
        }
        Ok(())
    }

    // ========================= short tasks =========================

    /// Queries local posts based on the provided search and filter criteria.
    pub async fn query_posts(&self, query: PostQuery) -> Result<PaginatedPostInfo> {
        let ctx = self.create_short_task_context();
        run_short_task!(
            self,
            "query_posts",
            self.task_handler.query_posts(ctx, query)
        )
    }

    /// Deletes a post from local storage.
    pub async fn delete_post(&self, options: DeletePostOptions) -> Result<()> {
        let ctx = self.create_short_task_context();
        run_short_task!(
            self,
            "delete_post",
            self.task_handler.delete_post(ctx, options)
        )
    }

    /// Re-fetches a single post from the Weibo API and updates local storage.
    pub async fn rebackup_post(&self, id: i64) -> Result<()> {
        let ctx = self.create_short_task_context();
        run_short_task!(
            self,
            "rebackup_post",
            self.task_handler.rebackup_post(ctx, id)
        )
    }

    /// Retrieves the raw image data (blob) for a given picture ID.
    pub async fn get_picture_blob(&self, id: &str) -> Result<Option<Bytes>> {
        let ctx = self.create_short_task_context();
        run_short_task!(
            self,
            "get_picture_blob",
            self.task_handler.get_picture_blob(ctx, id)
        )
    }

    /// Retrieves the raw video data (blob) for a given video URL.
    pub async fn get_video_blob(&self, url: &str) -> Result<Option<Bytes>> {
        let ctx = self.create_short_task_context();
        run_short_task!(
            self,
            "get_video_blob",
            self.task_handler.get_video_blob(ctx, url)
        )
    }

    // ========================= long tasks =========================

    /// Export local posts to another format (e.g., HTML).
    pub async fn export_posts(&self, request: TaskRequest) -> Result<()> {
        let ctx = self.create_long_task_context();
        let id = ctx.task_id.unwrap();
        if let TaskRequest::Export(options) = request {
            self.task_manager
                .start_task(id, TaskType::Export, "导出帖子".into(), 0)?;
            spawn(handle_task_request(
                self.task_handler.clone(),
                ctx,
                TaskRequest::Export(options),
            ));
            Ok(())
        } else {
            Err(crate::error::Error::InconsistentTask(
                "Invalid task request for export_posts".into(),
            ))
        }
    }

    /// Clean up redundant or low-resolution images.
    pub async fn cleanup_pictures(&self, request: TaskRequest) -> Result<()> {
        let ctx = self.create_long_task_context();
        let id = ctx.task_id.unwrap();
        if let TaskRequest::CleanupPictures(options) = request {
            self.task_manager.start_task(
                id,
                TaskType::CleanupPictures,
                "清理重复图片".into(),
                0,
            )?;
            spawn(handle_task_request(
                self.task_handler.clone(),
                ctx,
                TaskRequest::CleanupPictures(options),
            ));
            Ok(())
        } else {
            Err(crate::error::Error::InconsistentTask(
                "Invalid task request for cleanup_pictures".into(),
            ))
        }
    }

    /// Clean up invalid or outdated avatars.
    pub async fn cleanup_outdated_avatars(&self) -> Result<()> {
        let ctx = self.create_long_task_context();
        let id = ctx.task_id.unwrap();
        self.task_manager
            .start_task(id, TaskType::CleanupAvatars, "清理失效头像".into(), 0)?;
        spawn(handle_task_request(
            self.task_handler.clone(),
            ctx,
            TaskRequest::CleanupOutdatedAvatars,
        ));
        Ok(())
    }

    /// Clean up invalid posts.
    pub async fn cleanup_invalid_posts(&self, request: TaskRequest) -> Result<()> {
        let ctx = self.create_long_task_context();
        let id = ctx.task_id.unwrap();
        if let TaskRequest::CleanupInvalidPosts(options) = request {
            self.task_manager.start_task(
                id,
                TaskType::CleanupInvalidPosts,
                "清理失效帖子".into(),
                0,
            )?;
            spawn(handle_task_request(
                self.task_handler.clone(),
                ctx,
                TaskRequest::CleanupInvalidPosts(options),
            ));
            Ok(())
        } else {
            Err(crate::error::Error::InconsistentTask(
                "Invalid task request for cleanup_invalid_posts".into(),
            ))
        }
    }

    /// Starts a long-running task to backup a user's posts.
    pub async fn backup_user(&self, request: TaskRequest) -> Result<()> {
        let ctx = self.create_long_task_context();
        let id = ctx.task_id.unwrap();
        let total = request.total() as u64;
        self.task_manager
            .start_task(id, TaskType::BackupUser, "备份用户微博".into(), total)?;
        spawn(handle_task_request(self.task_handler.clone(), ctx, request));
        Ok(())
    }

    /// Starts a long-running task to backup the current user's favorites.
    pub async fn backup_favorites(&self, request: TaskRequest) -> Result<()> {
        let ctx = self.create_long_task_context();
        let id = ctx.task_id.unwrap();
        let total = request.total() as u64;
        self.task_manager
            .start_task(id, TaskType::BackupFavorites, "备份收藏".into(), total)?;
        spawn(handle_task_request(self.task_handler.clone(), ctx, request));
        Ok(())
    }

    /// Starts a long-running task to unfavorite posts that are in the local database.
    pub async fn unfavorite_posts(&self) -> Result<()> {
        let ctx = self.create_long_task_context();
        let id = ctx.task_id.unwrap();
        let total = 0; // Will be updated later in task_handler
        self.task_manager
            .start_task(id, TaskType::UnfavoritePosts, "取消收藏".into(), total)?;
        spawn(handle_task_request(
            self.task_handler.clone(),
            ctx,
            TaskRequest::UnfavoritePosts,
        ));
        Ok(())
    }

    /// Starts a long-running task to re-backup posts.
    pub async fn rebackup_posts(&self, request: TaskRequest) -> Result<()> {
        let ctx = self.create_long_task_context();
        let id = ctx.task_id.unwrap();
        let total = 0; // Will be updated in task_handler
        self.task_manager
            .start_task(id, TaskType::RebackupPosts, "批量重新备份".into(), total)?;
        spawn(handle_task_request(self.task_handler.clone(), ctx, request));
        Ok(())
    }

    /// Starts a long-running task to re-backup posts with missing images.
    pub async fn rebackup_missing_images(&self, request: TaskRequest) -> Result<()> {
        let ctx = self.create_long_task_context();
        let id = ctx.task_id.unwrap();
        let total = 0; // Will be updated in task_handler
        self.task_manager.start_task(
            id,
            TaskType::RebackupMissingImages,
            "重新备份缺失图片".into(),
            total,
        )?;
        spawn(handle_task_request(self.task_handler.clone(), ctx, request));
        Ok(())
    }

    /// Starts a long-running task that retries media from the failed-media list.
    pub async fn retry_failed_media(&self, request: TaskRequest) -> Result<()> {
        let ctx = self.create_long_task_context();
        let id = ctx.task_id.unwrap();
        let total = 0; // Known once the list is read in the task handler
        self.task_manager.start_task(
            id,
            TaskType::RetryFailedMedia,
            "重试失败资源".into(),
            total,
        )?;
        spawn(handle_task_request(self.task_handler.clone(), ctx, request));
        Ok(())
    }

    /// Reads the persisted failed-media list (newest first).
    pub async fn list_failed_media(&self) -> Result<Vec<crate::media_failure::FailedMediaEntry>> {
        let ctx = self.create_short_task_context();
        self.task_handler.list_failed_media(&ctx).await
    }

    /// Removes entries from the failed-media list.
    ///
    /// `urls = None` clears the whole list; `Some` removes just those keys.
    pub async fn clear_failed_media(&self, urls: Option<Vec<String>>) -> Result<usize> {
        let ctx = self.create_short_task_context();
        self.task_handler.clear_failed_media(&ctx, urls).await
    }

    /// Starts a long-running task to clean up invalid pictures.
    pub async fn cleanup_invalid_pictures(&self, request: TaskRequest) -> Result<()> {
        let ctx = self.create_long_task_context();
        let id = ctx.task_id.unwrap();
        let total = 0; // Will be updated in task_handler
        self.task_manager.start_task(
            id,
            TaskType::CleanupInvalidPictures,
            "清理失效图片".into(),
            total,
        )?;
        spawn(handle_task_request(self.task_handler.clone(), ctx, request));
        Ok(())
    }

    // ========================= context creators =========================

    /// Creates a task context for long-running tasks, including a unique task ID.
    fn create_long_task_context(&self) -> Arc<TaskContext> {
        let id = self.next_task_id.fetch_add(1, Ordering::Relaxed);
        // Config lock failure here would be a programming error; fall back to
        // defaults rather than panicking the task submission path.
        let config = self.config_snapshot().unwrap_or_default();
        Arc::new(TaskContext {
            task_id: Some(id),
            config,
            task_manager: self.task_manager.clone(),
        })
    }

    /// Creates a task context for short-lived operations that do not require progress tracking.
    fn create_short_task_context(&self) -> Arc<TaskContext> {
        let config = self.config_snapshot().unwrap_or_default();
        Arc::new(TaskContext {
            task_id: None,
            config,
            task_manager: self.task_manager.clone(),
        })
    }
}

#[tracing::instrument(skip(task_handler, ctx), fields(task_id = ctx.task_id))]
async fn handle_task_request(task_handler: Arc<TH>, ctx: Arc<TaskContext>, request: TaskRequest) {
    let task_id = ctx.task_id.unwrap();
    info!("Handling task request for task_id: {}", task_id);

    let res = match request {
        TaskRequest::BackupUser(options) => task_handler.backup_user(ctx.clone(), options).await,
        TaskRequest::UnfavoritePosts => task_handler.unfavorite_posts(ctx.clone()).await,
        TaskRequest::BackupFavorites(options) => {
            task_handler.backup_favorites(ctx.clone(), options).await
        }
        TaskRequest::RebackupPosts(query) => task_handler.rebackup_posts(ctx.clone(), query).await,
        TaskRequest::RebackupMissingImages(query) => {
            task_handler
                .rebackup_missing_images(ctx.clone(), query)
                .await
        }
        TaskRequest::CleanupInvalidPictures => {
            task_handler.cleanup_invalid_pictures(ctx.clone()).await
        }
        TaskRequest::RetryFailedMedia(options) => {
            task_handler.retry_failed_media(ctx.clone(), options).await
        }
        TaskRequest::Export(options) => task_handler.export_posts(ctx.clone(), options).await,
        TaskRequest::CleanupPictures(options) => {
            task_handler.cleanup_pictures(ctx.clone(), options).await
        }
        TaskRequest::CleanupOutdatedAvatars => {
            task_handler.cleanup_outdated_avatars(ctx.clone()).await
        }
        TaskRequest::CleanupInvalidPosts(options) => {
            task_handler
                .cleanup_invalid_posts(ctx.clone(), options)
                .await
        }
    };

    if let Err(err) = res {
        error!("Task {} failed: {}", task_id, err);
        if let Err(e) = ctx.task_manager.fail(err.to_string()) {
            error!("Failed to set task {} as failed: {}", task_id, e);
        }
    } else {
        info!("Task {} completed successfully", task_id);
        if let Err(e) = ctx.task_manager.finish() {
            error!("Failed to set task {} as finished: {}", task_id, e);
        }
    }
}
