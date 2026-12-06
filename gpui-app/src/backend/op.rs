//! 后端操作：一个操作 = 一个结构体 + 一次 `execute`。
//!
//! 取代此前三层同构枚举（`BackendCommand` 27 个变体 + `BackendClient` 27 个
//! 一字不差的转发方法 + actor 里 27 个 match 臂）。现在：
//!
//! - 加一个后端操作 = 加一个结构体（+ 一处调用），**不用改枚举、不用加方法、
//!   不用加派发臂**；
//! - 超时、是否需要会话、是否长任务，作为操作自己的属性声明（`timeout` /
//!   `needs_session`），actor 不需要认识具体类型；
//! - 11 个长任务合并为 [`StartTask`]：它们的共同语义就是"入队即返回，进度走事件"。

use std::any::Any;
use std::time::Duration;

use async_trait::async_trait;
use tokio::sync::oneshot;
use tracing::warn;

use weiback::config::Config;
use weiback::core::{Core, DeletePostOptions, PaginatedPostInfo, PostQuery, Task, TaskRequest};
use weiback::error::Result as WResult;
use weiback::media_failure::FailedMediaEntry;
use weiback::models::User;

use super::error::BackendError;

/// 默认超时：本地 DB / 配置类操作足够宽裕，同时避免 UI 永远等一个死掉的请求。
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
/// 网络类（短信 / 登录）留足一次 RTT 与重试。
const NETWORK_TIMEOUT: Duration = Duration::from_secs(60);
/// 单张 blob 可能要走磁盘解密 + 解码，给更宽的预算。
const BLOB_TIMEOUT: Duration = Duration::from_secs(120);

/// 类型擦除后的执行结果：`Box<dyn Any>` 由调用方按 `Output` 下转型。
pub(crate) type BoxedOutcome = Result<Box<dyn Any + Send>, weiback::error::Error>;

/// 一个后端操作。
///
/// 实现者只关心"拿 `Core` 做什么"；超时/会话/排队策略由默认实现兜住，
/// 需要时再覆盖。
#[async_trait]
pub trait BackendOp: Send + 'static {
    type Output: Send + 'static;

    /// 操作名：只用于日志与超时/崩溃提示，保持稳定。
    fn name(&self) -> &'static str;

    /// `None` = 不设超时（仅长任务，见 [`StartTask`]）。
    fn timeout(&self) -> Option<Duration> {
        Some(DEFAULT_TIMEOUT)
    }

    /// 是否必须等会话恢复完成才能执行（避免与启动时 `login_with_session` 竞态）。
    fn needs_session(&self) -> bool {
        false
    }

    async fn execute(self, core: &Core) -> WResult<Self::Output>;
}

/// 擦除后的操作，供 actor 统一持有（`Box<dyn ErasedOp>`）。
#[async_trait]
pub(crate) trait ErasedOp: Send + 'static {
    fn name(&self) -> &'static str;
    fn timeout(&self) -> Option<Duration>;
    fn needs_session(&self) -> bool;
    async fn run(self: Box<Self>, core: &Core) -> BoxedOutcome;
}

#[async_trait]
impl<O: BackendOp> ErasedOp for O {
    fn name(&self) -> &'static str {
        BackendOp::name(self)
    }

    fn timeout(&self) -> Option<Duration> {
        BackendOp::timeout(self)
    }

    fn needs_session(&self) -> bool {
        BackendOp::needs_session(self)
    }

    async fn run(self: Box<Self>, core: &Core) -> BoxedOutcome {
        let out = (*self).execute(core).await?;
        Ok(Box::new(out))
    }
}

/// 通道上的一条消息：操作 + 一次性回包器。
pub(crate) struct Envelope {
    pub op: Box<dyn ErasedOp>,
    pub reply: oneshot::Sender<Result<Box<dyn Any + Send>, BackendError>>,
}

// ============================ 会话 / 账号 ============================

pub struct GetSmsCode {
    pub phone: String,
}

#[async_trait]
impl BackendOp for GetSmsCode {
    type Output = ();
    fn name(&self) -> &'static str {
        "GetSmsCode"
    }
    fn timeout(&self) -> Option<Duration> {
        Some(NETWORK_TIMEOUT)
    }
    async fn execute(self, core: &Core) -> WResult<()> {
        core.get_sms_code(self.phone).await
    }
}

pub struct Login {
    pub code: String,
}

#[async_trait]
impl BackendOp for Login {
    type Output = User;
    fn name(&self) -> &'static str {
        "Login"
    }
    fn timeout(&self) -> Option<Duration> {
        Some(NETWORK_TIMEOUT)
    }
    /// 等会话恢复完成，否则可能与启动时的静默恢复重复登录。
    fn needs_session(&self) -> bool {
        true
    }
    async fn execute(self, core: &Core) -> WResult<User> {
        core.login(self.code).await
    }
}

/// 读取当前登录态（`None` = 未登录）。
pub struct LoginState;

#[async_trait]
impl BackendOp for LoginState {
    type Output = Option<User>;
    fn name(&self) -> &'static str {
        "LoginState"
    }
    fn needs_session(&self) -> bool {
        true
    }
    async fn execute(self, core: &Core) -> WResult<Option<User>> {
        core.login_state().await
    }
}

pub struct SearchUsers {
    pub prefix: String,
}

#[async_trait]
impl BackendOp for SearchUsers {
    type Output = Vec<User>;
    fn name(&self) -> &'static str {
        "SearchUsers"
    }
    async fn execute(self, core: &Core) -> WResult<Vec<User>> {
        core.search_users_by_screen_name_prefix(&self.prefix).await
    }
}

// ============================ 查询 / 单帖 ============================

pub struct QueryPosts {
    pub query: PostQuery,
}

#[async_trait]
impl BackendOp for QueryPosts {
    type Output = PaginatedPostInfo;
    fn name(&self) -> &'static str {
        "QueryPosts"
    }
    async fn execute(self, core: &Core) -> WResult<PaginatedPostInfo> {
        core.query_posts(self.query).await
    }
}

pub struct DeletePost {
    pub options: DeletePostOptions,
}

#[async_trait]
impl BackendOp for DeletePost {
    type Output = ();
    fn name(&self) -> &'static str {
        "DeletePost"
    }
    async fn execute(self, core: &Core) -> WResult<()> {
        core.delete_post(self.options).await
    }
}

pub struct RebackupPost {
    pub id: i64,
}

#[async_trait]
impl BackendOp for RebackupPost {
    type Output = ();
    fn name(&self) -> &'static str {
        "RebackupPost"
    }
    async fn execute(self, core: &Core) -> WResult<()> {
        core.rebackup_post(self.id).await
    }
}

// ============================ 媒体 ============================

pub struct GetPictureBlob {
    pub id: String,
}

#[async_trait]
impl BackendOp for GetPictureBlob {
    type Output = Option<Vec<u8>>;
    fn name(&self) -> &'static str {
        "GetPictureBlob"
    }
    fn timeout(&self) -> Option<Duration> {
        Some(BLOB_TIMEOUT)
    }
    async fn execute(self, core: &Core) -> WResult<Option<Vec<u8>>> {
        core.get_picture_blob(&self.id)
            .await
            .map(|o| o.map(|b| b.to_vec()))
    }
}

// ============================ 长任务 ============================

/// 启动一个长任务：入队即返回，进度与错误走 [`super::BackendEvent`]。
///
/// 11 个原本各自一条命令的长任务收敛到这里——它们对 actor 的语义完全相同。
pub struct StartTask(pub TaskRequest);

#[async_trait]
impl BackendOp for StartTask {
    type Output = ();
    fn name(&self) -> &'static str {
        match self.0 {
            TaskRequest::BackupUser(_) => "BackupUser",
            TaskRequest::BackupFavorites(_) => "BackupFavorites",
            TaskRequest::UnfavoritePosts => "UnfavoritePosts",
            TaskRequest::Export(_) => "ExportPosts",
            TaskRequest::CleanupPictures(_) => "CleanupPictures",
            TaskRequest::CleanupOutdatedAvatars => "CleanupOutdatedAvatars",
            TaskRequest::CleanupInvalidPosts(_) => "CleanupInvalidPosts",
            TaskRequest::RebackupPosts(_) => "RebackupPosts",
            TaskRequest::RebackupMissingImages(_) => "RebackupMissingImages",
            TaskRequest::CleanupInvalidPictures => "CleanupInvalidPictures",
            TaskRequest::RetryFailedMedia(_) => "RetryFailedMedia",
        }
    }
    /// 长任务只是"入队"，真正的进度由 `TaskManager` 跟踪，不能按请求时长来判死。
    fn timeout(&self) -> Option<Duration> {
        None
    }
    /// 需要网络 + 登录态的任务才等会话恢复；本地清理不需要。
    fn needs_session(&self) -> bool {
        matches!(
            self.0,
            TaskRequest::BackupUser(_)
                | TaskRequest::BackupFavorites(_)
                | TaskRequest::UnfavoritePosts
                | TaskRequest::RebackupPosts(_)
                | TaskRequest::RebackupMissingImages(_)
        )
    }
    async fn execute(self, core: &Core) -> WResult<()> {
        match self.0 {
            TaskRequest::UnfavoritePosts => core.unfavorite_posts().await,
            TaskRequest::CleanupOutdatedAvatars => core.cleanup_outdated_avatars().await,
            other @ TaskRequest::BackupUser(_) => core.backup_user(other).await,
            other @ TaskRequest::BackupFavorites(_) => core.backup_favorites(other).await,
            other @ TaskRequest::Export(_) => core.export_posts(other).await,
            other @ TaskRequest::CleanupPictures(_) => core.cleanup_pictures(other).await,
            other @ TaskRequest::CleanupInvalidPosts(_) => core.cleanup_invalid_posts(other).await,
            other @ TaskRequest::RebackupPosts(_) => core.rebackup_posts(other).await,
            other @ TaskRequest::RebackupMissingImages(_) => {
                core.rebackup_missing_images(other).await
            }
            other @ TaskRequest::RetryFailedMedia(_) => core.retry_failed_media(other).await,
            other @ TaskRequest::CleanupInvalidPictures => {
                core.cleanup_invalid_pictures(other).await
            }
        }
    }
}

// ============================ 配置 ============================

pub struct GetConfig;

#[async_trait]
impl BackendOp for GetConfig {
    type Output = Config;
    fn name(&self) -> &'static str {
        "GetConfig"
    }
    async fn execute(self, core: &Core) -> WResult<Config> {
        core.config_snapshot()
    }
}

pub struct SaveConfig {
    pub core: Config,
    /// 缩略图三项同属 `[ui]` 节：与核心配置一次写入，不再分两条命令读改写两轮。
    pub thumb: crate::prefs::ThumbCacheSettings,
}

#[async_trait]
impl BackendOp for SaveConfig {
    type Output = ();
    fn name(&self) -> &'static str {
        "SaveConfig"
    }
    async fn execute(self, core: &Core) -> WResult<()> {
        let SaveConfig {
            core: new_core,
            thumb,
        } = self;

        // 路径类变更不重开数据库/会话：记 warn 提示重启，其余下个任务即生效。
        let old = core.config_snapshot()?;
        if old.data_dir != new_core.data_dir {
            warn!("data_dir changed, restart the app to take effect");
        }
        if old.db_name != new_core.db_name {
            warn!("db_name changed, restart the app to take effect");
        }

        // 1) 落盘：失败则磁盘、内存、Core 三者都没动，不需要回滚。
        let persist_core = new_core.clone();
        let persist_thumb = thumb.clone();
        crate::config::store::get()
            .update(move |app| {
                app.core = persist_core;
                app.ui.thumb_cache_enabled = persist_thumb.enabled;
                app.ui.thumb_cache_dir = persist_thumb.dir;
                app.ui.thumb_cache_max_mb = persist_thumb.max_mb;
            })
            .map_err(|e| weiback::error::Error::ConfigError(e.to_string()))?;

        // 2) 再生效（`apply_config` 只会在锁中毒时失败，此时应用已不可用）。
        core.apply_config(new_core)?;

        // 3) 运行时快照与磁盘同步：设置页与磁盘 IO 永远读同一份。
        crate::prefs::apply_settings(thumb);
        Ok(())
    }
}

pub struct SetDarkMode {
    pub dark: bool,
}

#[async_trait]
impl BackendOp for SetDarkMode {
    type Output = ();
    fn name(&self) -> &'static str {
        "SetDarkMode"
    }
    async fn execute(self, _core: &Core) -> WResult<()> {
        crate::config::store::get()
            .update(|app| app.ui.dark_mode = self.dark)
            .map_err(|e| weiback::error::Error::ConfigError(e.to_string()))
            .map(|_| ())
    }
}

// ============================ 任务 / 失败清单 ============================

pub struct GetCurrentTask;

#[async_trait]
impl BackendOp for GetCurrentTask {
    type Output = Option<Task>;
    fn name(&self) -> &'static str {
        "GetCurrentTask"
    }
    async fn execute(self, core: &Core) -> WResult<Option<Task>> {
        core.get_current_task().await
    }
}

pub struct ListFailedMedia;

#[async_trait]
impl BackendOp for ListFailedMedia {
    type Output = Vec<FailedMediaEntry>;
    fn name(&self) -> &'static str {
        "ListFailedMedia"
    }
    async fn execute(self, core: &Core) -> WResult<Vec<FailedMediaEntry>> {
        core.list_failed_media().await
    }
}

pub struct ClearFailedMedia {
    pub urls: Option<Vec<String>>,
}

#[async_trait]
impl BackendOp for ClearFailedMedia {
    type Output = usize;
    fn name(&self) -> &'static str {
        "ClearFailedMedia"
    }
    async fn execute(self, core: &Core) -> WResult<usize> {
        core.clear_failed_media(self.urls).await
    }
}
