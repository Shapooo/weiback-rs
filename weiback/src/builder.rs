//! This module provides the [`CoreBuilder`] for orchestrating the initialization of the application.
//!
//! The builder handles the complex setup process of all internal components, including:
//! - Database connection pooling and storage initialization.
//! - HTTP client and media downloader worker lifecycle management.
//! - Weibo API client configuration (supporting both standard and development modes).
//! - Task handler and core service assembly.

use std::sync::Arc;

use tracing::{debug, info};
use weibosdk_rs::{ApiClient as SdkApiClient, Client as HttpClient};

use crate::{
    config::Config,
    core::{Core, task_handler::TaskHandler},
    error::Result,
    exporter::ExporterImpl,
    media_downloader::{DownloaderWorker, create_downloader},
    media_failure::{FileFailureRecorder, MediaFailureRecorder},
    storage::{StorageImpl, database},
};
use tokio::runtime::Runtime;

#[cfg(not(feature = "dev-mode"))]
use crate::api::DefaultApiClient;
#[cfg(feature = "dev-mode")]
use crate::{api::DevApiClient, dev_client::DevClient};

const DOWNLOADER_BUFFER_SIZE: usize = 100;

/// A builder for creating and configuring the [`Core`] service.
///
/// `CoreBuilder` follows the builder pattern to encapsulate the logic required to
/// properly initialize all dependencies and sub-systems before the application starts.
/// The backend [`Config`] is supplied by the frontend at construction time;
/// this crate performs no config file I/O itself.
pub struct CoreBuilder {
    config: Config,
}

impl CoreBuilder {
    /// Creates a new instance of `CoreBuilder` with the given backend configuration.
    pub fn new(config: Config) -> Self {
        Self { config }
    }

    /// Builds and returns an initialized [`Core`] instance wrapped in an [`Arc`].
    ///
    /// This method performs the following steps:
    /// 1. Uses the injected [`Config`].
    /// 2. Initializes the database pool and [`StorageImpl`].
    /// 3. Sets up the [`ExporterImpl`].
    /// 4. Configures the [`HttpClient`] and returns the downloader worker (caller must spawn it).
    /// 5. Initializes the appropriate API client (Standard or DevMode).
    /// 6. Assembles the [`TaskHandler`] and finally the [`Core`] service.
    ///
    /// # Returns
    /// A tuple of `(Arc<Core>, DownloaderWorker)`. The worker **must** be spawned
    /// into a task (e.g., using `tokio::spawn(worker.run())`) to function.
    ///
    /// # Errors
    /// Returns a [`Result`] if any component fails to initialize (e.g., database connection error).
    pub fn build(self) -> Result<(Arc<Core>, DownloaderWorker)> {
        info!("CoreBuilder: Building Core service...");
        let config = Arc::new(std::sync::RwLock::new(self.config));
        // Snapshot what setup needs, then release the guard so `config`
        // can be moved into `Core` below.
        let snapshot: Config = config.read()?.clone();

        // 数据目录是所有路径的根（db / 媒体 / 会话 / 失败清单），先确保它存在：
        // 会话与失败清单都直接写在这里，缺目录会静默保存失败。
        snapshot.ensure_data_dir()?;
        info!("Data directory: {:?}", snapshot.data_dir);

        // Get current handle or create a temporary runtime for DB initialization
        let db_pool = if let Ok(handle) = tokio::runtime::Handle::try_current() {
            debug!("Using existing tokio handle for DB initialization");
            // We are already in an async context.
            // Use block_in_place to allow blocking the current thread for the async DB setup.
            let db_path = snapshot.db_path();
            tokio::task::block_in_place(|| handle.block_on(database::create_db_pool(&db_path)))?
        } else {
            debug!("No existing tokio handle, creating temporary runtime for DB initialization");
            let db_path = snapshot.db_path();
            let rt = Runtime::new()?;
            rt.block_on(database::create_db_pool(&db_path))?
        };
        let storage = StorageImpl::new(db_pool);
        info!("Storage initialized");

        let exporter = ExporterImpl::new();
        info!("Exporter initialized");

        let http_client = HttpClient::new()?;
        info!("HTTP client created");

        // 失败清单与数据目录同处一个文件，由 worker 在下载结果收口时维护。
        let recorder: Arc<dyn MediaFailureRecorder> =
            Arc::new(FileFailureRecorder::new(snapshot.failed_media_path()));
        let (handle, worker) = create_downloader(
            DOWNLOADER_BUFFER_SIZE,
            http_client.main_client().clone(),
            Some(recorder),
        );
        info!("MediaDownloader created (worker must be spawned by caller)");

        #[cfg(feature = "dev-mode")]
        let (sdk_api_client, api_client) = {
            let dev_client = DevClient::new(http_client, snapshot.dev_mode_out_dir.clone());
            let sdk_api_client = SdkApiClient::new(dev_client, snapshot.sdk_config);
            let api_client = DevApiClient::new(sdk_api_client.clone());
            (Arc::new(sdk_api_client), api_client)
        };
        #[cfg(not(feature = "dev-mode"))]
        let (sdk_api_client, api_client) = {
            let sdk_api_client = SdkApiClient::new(http_client, snapshot.sdk_config);
            let api_client = DefaultApiClient::new(sdk_api_client.clone());
            (Arc::new(sdk_api_client), api_client)
        };
        info!("ApiClient and SdkApiClient initialized");

        let task_handler = TaskHandler::new(api_client, storage, exporter, handle)?;
        info!("TaskHandler initialized");

        let core = Arc::new(Core::new(task_handler, sdk_api_client, config)?);
        info!("Core service built successfully.");

        Ok((core, worker))
    }
}

impl Default for CoreBuilder {
    fn default() -> Self {
        Self::new(Config::default())
    }
}
