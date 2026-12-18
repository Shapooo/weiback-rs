//! The `core` module is the heart of the application, coordinating task execution,
//! user session management, and high-level operations.
//!
//! It provides the [`Core`] struct, which serves as the primary interface for the
//! frontend (the GPUI app, plus CLI tooling) to trigger actions like backing up
//! posts, exporting data, and managing login states.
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
    Arc,
    atomic::{AtomicU64, Ordering},
};
use tokio::spawn;
use tracing::{error, info, warn};
use weibosdk_rs::{ApiClient as SdkApiClient, api_client::LoginState, session::Session};

use crate::api::ApiClient;
#[cfg(not(feature = "dev-mode"))]
use crate::api::DefaultApiClient;
#[cfg(feature = "dev-mode")]
use crate::api::DevApiClient;
use crate::config::{CorePaths, TaskSettings};
use crate::error::Result;
use crate::exporter::{Exporter, ExporterImpl};
use crate::media_downloader::{MediaDownloader, MediaDownloaderHandle};
use crate::models::User;
use crate::storage::{Storage, StorageImpl};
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
type DefaultCoreApiClient = DefaultApiClient;
#[cfg(feature = "dev-mode")]
type DefaultCoreApiClient = DevApiClient;

#[cfg(feature = "dev-mode")]
type CurrentSdkApiClient = SdkApiClient<crate::dev_client::DevClient>;
#[cfg(not(feature = "dev-mode"))]
type CurrentSdkApiClient = SdkApiClient<weibosdk_rs::Client>;

/// The main application engine that orchestrates all services.
///
/// `Core` maintains the state of running tasks and provides high-level methods for
/// interacting with Weibo APIs and local storage. It is typically wrapped in an
/// [`Arc`] and shared across the application.
///
/// Collaborators are generic parameters with production defaults so tests can
/// construct it with offline scripted doubles.
pub struct Core<
    A: ApiClient = DefaultCoreApiClient,
    S: Storage = StorageImpl,
    E: Exporter = ExporterImpl,
    D: MediaDownloader = MediaDownloaderHandle,
> {
    next_task_id: AtomicU64,
    task_handler: Arc<TaskHandler<A, S, E, D>>,
    task_manager: Arc<TaskManager>,
    sdk_api_client: Arc<CurrentSdkApiClient>,
    paths: Arc<CorePaths>,
}

impl<A, S, E, D> Core<A, S, E, D>
where
    A: ApiClient + 'static,
    S: Storage,
    E: Exporter + 'static,
    D: MediaDownloader,
{
    /// Creates a new `Core` instance.
    ///
    /// This is an internal constructor used by `CoreBuilder`.
    /// Core identity comes from the frontend once at startup; this crate
    /// performs no config file I/O itself and holds no mutable config.
    pub(crate) fn new(
        task_handler: TaskHandler<A, S, E, D>,
        sdk_api_client: Arc<CurrentSdkApiClient>,
        paths: Arc<CorePaths>,
    ) -> Result<Self> {
        Ok(Self {
            next_task_id: AtomicU64::new(1),
            task_handler: Arc::new(task_handler),
            task_manager: Arc::new(TaskManager::new()),
            sdk_api_client,
            paths,
        })
    }

    /// Returns the configured session file path.
    pub fn session_path(&self) -> PathBuf {
        self.paths.session.clone()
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
                let session_path = self.session_path();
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
                let ctx = self.create_path_only_context();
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
        let session_path = self.session_path();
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
        let ctx = self.create_path_only_context();
        run_short_task!(
            self,
            "query_posts",
            self.task_handler.query_posts(ctx, query)
        )
    }

    /// Deletes a post from local storage.
    pub async fn delete_post(&self, options: DeletePostOptions) -> Result<()> {
        let ctx = self.create_path_only_context();
        run_short_task!(
            self,
            "delete_post",
            self.task_handler.delete_post(ctx, options)
        )
    }

    /// Re-fetches a single post from the Weibo API and updates local storage.
    pub async fn rebackup_post(&self, id: i64, settings: TaskSettings) -> Result<()> {
        let ctx = self.create_short_task_context(settings);
        run_short_task!(
            self,
            "rebackup_post",
            self.task_handler.rebackup_post(ctx, id)
        )
    }

    /// Retrieves the raw image data (blob) for a given picture ID.
    pub async fn get_picture_blob(&self, id: &str) -> Result<Option<Bytes>> {
        let ctx = self.create_path_only_context();
        run_short_task!(
            self,
            "get_picture_blob",
            self.task_handler.get_picture_blob(ctx, id)
        )
    }

    /// Retrieves the local file path of a given video URL (if it is archived).
    pub async fn get_video_path(&self, url: &str) -> Result<Option<PathBuf>> {
        let ctx = self.create_path_only_context();
        run_short_task!(
            self,
            "get_video_path",
            self.task_handler.get_video_path(ctx, url)
        )
    }

    // ========================= long tasks =========================

    /// Starts a long-running task: registers it with the task manager, then
    /// spawns the handler.
    ///
    /// Every long task has the same semantics here — "enqueue and return",
    /// with progress and errors delivered through [`TaskManager`] events. The
    /// per-variant description (task type, title, initial total) lives in
    /// [`TaskRequest::task_meta`]; adding a task type no longer means adding a
    /// method here.
    pub async fn start_task(&self, request: TaskRequest, settings: TaskSettings) -> Result<()> {
        let ctx = self.create_long_task_context(settings);
        let id = ctx.task_id.unwrap();
        let (task_type, title, total) = request.task_meta();
        self.task_manager
            .start_task(id, task_type, title.into(), total)?;
        spawn(handle_task_request(self.task_handler.clone(), ctx, request));
        Ok(())
    }

    /// Reads the persisted failed-media list (newest first).
    pub async fn list_failed_media(&self) -> Result<Vec<crate::media_failure::FailedMediaEntry>> {
        let ctx = self.create_path_only_context();
        self.task_handler.list_failed_media(&ctx).await
    }

    /// Removes entries from the failed-media list.
    ///
    /// `urls = None` clears the whole list; `Some` removes just those keys.
    pub async fn clear_failed_media(&self, urls: Option<Vec<String>>) -> Result<usize> {
        let ctx = self.create_path_only_context();
        self.task_handler.clear_failed_media(&ctx, urls).await
    }

    // ========================= context creators =========================

    /// Creates a task context for long-running tasks, including a unique task ID.
    fn create_long_task_context(&self, settings: TaskSettings) -> Arc<TaskContext> {
        let id = self.next_task_id.fetch_add(1, Ordering::Relaxed);
        Arc::new(TaskContext {
            task_id: Some(id),
            paths: self.paths.clone(),
            settings,
            task_manager: self.task_manager.clone(),
        })
    }

    /// Creates a task context for short-lived operations that do not require progress tracking.
    fn create_short_task_context(&self, settings: TaskSettings) -> Arc<TaskContext> {
        Arc::new(TaskContext {
            task_id: None,
            paths: self.paths.clone(),
            settings,
            task_manager: self.task_manager.clone(),
        })
    }

    /// Short-lived operations that only touch paths (queries, deletes, media
    /// reads, failed-media list, login) do not read task strategy; use default
    /// settings as a placeholder.
    fn create_path_only_context(&self) -> Arc<TaskContext> {
        self.create_short_task_context(TaskSettings::default())
    }
}

#[tracing::instrument(skip(task_handler, ctx), fields(task_id = ctx.task_id))]
async fn handle_task_request<A, S, E, D>(
    task_handler: Arc<TaskHandler<A, S, E, D>>,
    ctx: Arc<TaskContext>,
    request: TaskRequest,
) where
    A: ApiClient + 'static,
    S: Storage,
    E: Exporter + 'static,
    D: MediaDownloader,
{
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

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::time::Duration;

    use tokio::sync::oneshot;
    use weibosdk_rs::ApiClient as SdkApiClient;

    use super::*;
    use crate::{
        core::task::{BackupType, CleanupPicturesOptions, ExportOutputConfig, ResolutionPolicy},
        core::task_manager::TaskStatus,
        mock::{
            ScriptedApi, TestHarness, exporter::MockExporter, media_downloader::MockMediaDownloader,
        },
        models::Post,
        storage::Storage,
    };

    fn test_sdk_client() -> Arc<CurrentSdkApiClient> {
        let http_client = weibosdk_rs::Client::new().unwrap();
        Arc::new(SdkApiClient::new(http_client, Default::default()))
    }

    struct TerminalListener {
        tx: Arc<Mutex<Option<oneshot::Sender<TaskStatus>>>>,
    }

    impl TaskEventListener for TerminalListener {
        fn on_task_updated(&self, task: &Task) {
            if task.status != TaskStatus::InProgress
                && let Some(tx) = self.tx.lock().unwrap().take()
            {
                let _ = tx.send(task.status.clone());
            }
        }

        fn on_task_error(&self, _error: &TaskError) {}
    }

    async fn start_and_wait(
        core: &Core<ScriptedApi, StorageImpl, MockExporter, MockMediaDownloader>,
        request: TaskRequest,
        settings: TaskSettings,
    ) -> TaskStatus {
        let (tx, rx) = oneshot::channel();
        core.set_task_event_listener(Box::new(TerminalListener {
            tx: Arc::new(Mutex::new(Some(tx))),
        }))
        .unwrap();
        core.start_task(request, settings).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), rx)
            .await
            .unwrap()
            .unwrap()
    }

    fn base_query() -> PostQuery {
        PostQuery {
            user_id: None,
            start_date: None,
            end_date: None,
            search_term: None,
            is_favorited: false,
            reverse_order: false,
            page: 1,
            posts_per_page: 20,
        }
    }

    #[tokio::test]
    async fn start_task_completes_client_request() {
        let h = TestHarness::new().await;
        let core = Core::new(h.handler.clone(), test_sdk_client(), h.paths.clone()).unwrap();

        let status = start_and_wait(&core, TaskRequest::CleanupOutdatedAvatars, h.settings).await;
        assert_eq!(status, TaskStatus::Completed);

        let task = core.get_current_task().await.unwrap().unwrap();
        assert_eq!(task.id, 1);
        assert_eq!(task.status, TaskStatus::Completed);
        assert!(task.error.is_none());
    }

    #[tokio::test]
    async fn start_task_marks_task_failed_when_handler_fails() {
        let h = TestHarness::new().await;
        h.storage
            .save_post(&Post {
                id: 42,
                idstr: "42".to_string(),
                mblogid: "m42".to_string(),
                text: "export me".to_string(),
                ..Default::default()
            })
            .await
            .unwrap();
        h.exporter.set_should_fail(true);
        let core = Core::new(h.handler.clone(), test_sdk_client(), h.paths.clone()).unwrap();

        let status = start_and_wait(
            &core,
            TaskRequest::Export(ExportJobOptions {
                query: base_query(),
                output: ExportOutputConfig {
                    task_name: "core-fail".to_string(),
                    export_dir: h.paths.data_dir.join("export"),
                },
            }),
            h.settings,
        )
        .await;
        assert_eq!(status, TaskStatus::Failed);

        let task = core.get_current_task().await.unwrap().unwrap();
        assert_eq!(task.status, TaskStatus::Failed);
        assert!(
            task.error
                .as_deref()
                .unwrap_or_default()
                .contains("Mock error")
        );
    }

    #[tokio::test]
    async fn handle_task_request_dispatches_every_variant_to_completion() {
        let h = TestHarness::new().await;
        let requests = vec![
            TaskRequest::BackupUser(BackupUserPostsOptions {
                num_pages: 0,
                uid: 1,
                backup_type: BackupType::Normal,
            }),
            TaskRequest::UnfavoritePosts,
            TaskRequest::BackupFavorites(BackupFavoritesOptions { num_pages: 0 }),
            TaskRequest::RebackupPosts(base_query()),
            TaskRequest::RebackupMissingImages(base_query()),
            TaskRequest::CleanupInvalidPictures,
            TaskRequest::RetryFailedMedia(RetryFailedMediaOptions { urls: None }),
            TaskRequest::Export(ExportJobOptions {
                query: base_query(),
                output: ExportOutputConfig {
                    task_name: "dispatch".to_string(),
                    export_dir: h.paths.data_dir.join("export"),
                },
            }),
            TaskRequest::CleanupPictures(CleanupPicturesOptions {
                policy: ResolutionPolicy::Highest,
            }),
            TaskRequest::CleanupOutdatedAvatars,
            TaskRequest::CleanupInvalidPosts(CleanupInvalidPostsOptions {
                clean_retweeted_invalid: false,
            }),
        ];
        assert_eq!(requests.len(), 11);

        for request in requests {
            let manager = Arc::new(TaskManager::new());
            let (task_type, title, total) = request.task_meta();
            manager
                .start_task(1, task_type, title.into(), total)
                .unwrap();
            let ctx = Arc::new(TaskContext {
                task_id: Some(1),
                paths: h.paths.clone(),
                settings: h.settings,
                task_manager: manager.clone(),
            });

            handle_task_request(Arc::new(h.handler.clone()), ctx, request.clone()).await;

            let task = manager.get_current().unwrap().unwrap();
            assert_eq!(
                task.status,
                TaskStatus::Completed,
                "variant {request:?} should complete"
            );
            assert!(task.error.is_none(), "variant {request:?}");
        }
    }
}
