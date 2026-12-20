//! This module provides an asynchronous media downloader implemented using an
//! actor-based pattern.
//!
//! The downloader is split into two parts:
//! 1.  [`MediaDownloaderHandle`]: A thread-safe handle used to queue download requests
//!     via a message channel.
//! 2.  [`DownloaderWorker`]: A background task that processes these requests, performs
//!     HTTP downloads using `reqwest`, and executes callbacks upon success.
//!
//! This architecture ensures that media downloads (which can be slow or unreliable)
//! do not block the main application flow and can be easily monitored.
//!
//! ## Concurrency
//!
//! The downloader supports concurrent downloads (up to [`MAX_CONCURRENT_DOWNLOADS`]
//! simultaneous downloads) using `tokio::select!` with `FuturesUnordered` to multiplex
//! between multiple in-flight download tasks.

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use bytes::Bytes;
use futures::stream::{FuturesUnordered, StreamExt};
use reqwest::Client;
use serde::Serialize;
use tokio::sync::{mpsc, oneshot};
use tracing::{debug, error, info};

use super::core::task::TaskContext;
use super::core::task_manager::{TaskError, TaskErrorType};
use crate::error::{Error, Result};
use crate::media_failure::{MediaFailureRecorder, MediaSpec};

/// Maximum number of concurrent downloads.
pub const MAX_CONCURRENT_DOWNLOADS: usize = 5;

/// The status of the media downloader.
#[derive(Debug, Clone, Serialize)]
pub struct DownloaderStatus {
    /// URLs currently being downloaded (up to MAX_CONCURRENT_DOWNLOADS).
    pub active_downloads: Vec<String>,
    /// Number of items waiting in the queue.
    pub queue_length: usize,
}

/// A trait for receiving downloader status updates.
pub trait MediaDownloaderStatusListener: Send + Sync {
    /// Called when the downloader status changes.
    fn on_status_updated(&self, status: &DownloaderStatus);
}

/// A trait for high-level media downloading capabilities.
#[async_trait]
pub trait MediaDownloader: Clone + Send + Sync + 'static {
    /// Queues a media download request.
    ///
    /// Returns as soon as the request is queued; the save callback (or the
    /// failure recorder) runs later on the worker.
    ///
    /// # Arguments
    /// * `ctx` - The task context for progress and error reporting.
    /// * `spec` - What to download (URL plus the metadata needed to save it).
    /// * `callback` - An async closure executed on the downloaded data if successful.
    async fn download_media(
        &self,
        ctx: Arc<TaskContext>,
        spec: MediaSpec,
        callback: AsyncDownloadCallback,
    ) -> Result<()>;

    /// Queues a download and waits for its final result.
    ///
    /// The retry task uses this so it cannot finish (and report progress) before
    /// the media is actually on disk and the failed-media list has been updated.
    /// Test doubles can rely on the default implementation, which just queues.
    async fn download_media_with_result(
        &self,
        ctx: Arc<TaskContext>,
        spec: MediaSpec,
        callback: AsyncDownloadCallback,
    ) -> Result<()> {
        self.download_media(ctx, spec, callback).await
    }
}

/// A type alias for the asynchronous callback function executed after a successful download.
pub type AsyncDownloadCallback = Box<
    dyn FnOnce(
            Arc<TaskContext>,
            Bytes,
        ) -> Pin<Box<dyn Future<Output = Result<()>> + Send + 'static>>
        + Send
        + 'static,
>;

/// Internal structure representing a single download request sent to the worker.
struct DownloadTask {
    ctx: Arc<TaskContext>,
    spec: MediaSpec,
    callback: AsyncDownloadCallback,
    /// `Some` when the caller waits for the outcome
    /// (see [`MediaDownloader::download_media_with_result`]).
    done: Option<oneshot::Sender<Result<()>>>,
}

/// Internal state for tracking downloader status.
#[derive(Debug)]
pub struct DownloaderStatusState {
    /// URLs of currently active downloads.
    pub active_downloads: Mutex<Vec<String>>,
    /// Number of items waiting in the queue.
    pub queue_length: AtomicUsize,
}

impl DownloaderStatusState {
    fn new() -> Self {
        Self {
            active_downloads: Mutex::new(Vec::new()),
            queue_length: AtomicUsize::new(0),
        }
    }

    fn get_status(&self) -> DownloaderStatus {
        DownloaderStatus {
            active_downloads: self.active_downloads.lock().unwrap().clone(),
            queue_length: self.queue_length.load(Ordering::Relaxed),
        }
    }
}

/// The worker that runs in a background task and performs actual downloads.
#[must_use = "The worker must be spawned to process download requests"]
pub struct DownloaderWorker {
    receiver: mpsc::Receiver<DownloadTask>,
    client: Client,
    status_listener: Arc<Mutex<Option<Box<dyn MediaDownloaderStatusListener>>>>,
    status: Arc<DownloaderStatusState>,
    /// Keeps the failed-media list in sync with download outcomes.
    recorder: Option<Arc<dyn MediaFailureRecorder>>,
}

/// A thread-safe handle for communicating with the [`DownloaderWorker`].
#[derive(Clone)]
pub struct MediaDownloaderHandle {
    sender: mpsc::Sender<DownloadTask>,
    status: Arc<DownloaderStatusState>,
    status_listener: Arc<Mutex<Option<Box<dyn MediaDownloaderStatusListener>>>>,
}

/// Initializes a new media downloader system.
///
/// # Arguments
/// * `buffer` - The capacity of the message channel.
/// * `client` - The HTTP client used for downloads.
///
/// # Returns
/// A tuple containing the handle and the worker. The worker **must** be spawned
/// into a task (e.g., using `tokio::spawn(worker.run())`) to function.
pub fn create_downloader(
    buffer: usize,
    client: Client,
    recorder: Option<Arc<dyn MediaFailureRecorder>>,
) -> (MediaDownloaderHandle, DownloaderWorker) {
    let (sender, receiver) = mpsc::channel(buffer);
    let status = Arc::new(DownloaderStatusState::new());
    let status_listener = Arc::new(Mutex::new(None));

    let handle = MediaDownloaderHandle {
        sender,
        status: status.clone(),
        status_listener: status_listener.clone(),
    };
    let worker = DownloaderWorker {
        receiver,
        client,
        status_listener,
        status,
        recorder,
    };
    (handle, worker)
}

#[async_trait]
impl MediaDownloader for MediaDownloaderHandle {
    /// Sends a download request to the background worker.
    ///
    /// This method is non-blocking and returns as soon as the request is queued.
    ///
    /// # Errors
    /// Returns an error if the internal channel is closed.
    #[tracing::instrument(skip(self, spec, callback), fields(url = %spec.url()))]
    async fn download_media(
        &self,
        ctx: Arc<TaskContext>,
        spec: MediaSpec,
        callback: AsyncDownloadCallback,
    ) -> Result<()> {
        self.enqueue(ctx, spec, callback, None).await
    }

    /// Queues a download and waits for the worker to finish it.
    #[tracing::instrument(skip(self, spec, callback), fields(url = %spec.url()))]
    async fn download_media_with_result(
        &self,
        ctx: Arc<TaskContext>,
        spec: MediaSpec,
        callback: AsyncDownloadCallback,
    ) -> Result<()> {
        let (tx, rx) = oneshot::channel();
        self.enqueue(ctx, spec, callback, Some(tx)).await?;
        rx.await
            .map_err(|_| Error::InconsistentTask("download worker dropped the request".into()))?
    }
}

impl MediaDownloaderHandle {
    /// Shared send path for both the fire-and-forget and the awaiting variants.
    async fn enqueue(
        &self,
        ctx: Arc<TaskContext>,
        spec: MediaSpec,
        callback: AsyncDownloadCallback,
        done: Option<oneshot::Sender<Result<()>>>,
    ) -> Result<()> {
        let task = DownloadTask {
            ctx,
            spec,
            callback,
            done,
        };
        self.status.queue_length.fetch_add(1, Ordering::Relaxed);
        self.notify_status();
        self.sender.send(task).await.inspect_err(|e| {
            error!("Failed to send download task to worker: {e}");
        })?;
        Ok(())
    }

    /// Sets a listener for downloader status updates.
    pub fn set_status_listener(&self, listener: Box<dyn MediaDownloaderStatusListener>) {
        let mut guard = self.status_listener.lock().unwrap();
        *guard = Some(listener);
    }

    /// Notifies the listener of the current status.
    fn notify_status(&self) {
        if let Some(listener) = self.status_listener.lock().unwrap().as_ref() {
            listener.on_status_updated(&self.status.get_status());
        }
    }
}

impl DownloaderWorker {
    /// Sets a listener for downloader status updates.
    ///
    /// This should be called before spawning the worker.
    pub fn set_status_listener(&mut self, listener: Box<dyn MediaDownloaderStatusListener>) {
        let mut guard = self.status_listener.lock().unwrap();
        *guard = Some(listener);
    }

    /// Starts the worker's processing loop.
    ///
    /// This method will run indefinitely until the handle is dropped or the channel
    /// is closed. It should be spawned onto a background executor.
    pub async fn run(mut self) {
        info!("Media downloader actor started.");
        let mut workers: FuturesUnordered<JoinHandle<(String, bool)>> = FuturesUnordered::new();

        loop {
            tokio::select! {
                // 只有当 workers 数量小于上限时，才去 poll receiver
                opt = self.receiver.recv(), if workers.len() < MAX_CONCURRENT_DOWNLOADS => {
                    match opt {
                        Some(task) => {
                            self.status.queue_length.fetch_sub(1, Ordering::Relaxed);
                            let url = task.spec.url().to_string();
                            let ctx = task.ctx.clone();
                            let client = self.client.clone();
                            let spec = task.spec.clone();
                            let recorder = self.recorder.clone();
                            let url_for_spawn = url.clone();

                            // 更新活跃列表
                            {
                                let mut active = self.status.active_downloads.lock().unwrap();
                                active.push(url.clone());
                            }
                            self.notify_status();

                            debug!("Starting download: {url}");
                            workers.push(tokio::spawn(async move {
                                let result = Self::do_process_task(&client, ctx.clone(), &spec, task.callback).await;
                                let ok = result.is_ok();

                                // 结果收口：成功清清单，失败记清单（用户可手动重试）
                                match &result {
                                    Ok(()) => {
                                        if let Some(rec) = &recorder {
                                            rec.record_success(&spec.key()).await;
                                        }
                                    }
                                    Err(err) => {
                                        if let Some(rec) = &recorder {
                                            rec.record_failure(&spec, &err.to_string(), false).await;
                                        }
                                        let task_err = TaskError {
                                            error_type: TaskErrorType::DownloadMedia(spec.url().to_string()),
                                            message: err.to_string(),
                                        };
                                        if let Err(e) = ctx.task_manager.report_task_error(task_err) {
                                            error!("Failed to add task error: {}", e);
                                        }
                                    }
                                }

                                if let Some(tx) = task.done {
                                    let _ = tx.send(result);
                                }
                                (url_for_spawn, ok)
                            }));
                        }
                        None => {
                            // channel 关了
                            if workers.is_empty() {
                                break;
                            }
                        }
                    }
                }

                // 监听已有的任务完成
                Some(res) = workers.next(), if !workers.is_empty() => {
                    // 某个任务结束了，从活跃列表移除
                    if let Ok((url, _)) = res {
                        let mut active = self.status.active_downloads.lock().unwrap();
                        active.retain(|u| u != &url);
                    }
                    self.notify_status();
                }
            }
        }

        info!("Media downloader actor finished.");
    }

    /// Notifies the listener of the current status.
    fn notify_status(&self) {
        if let Some(listener) = self.status_listener.lock().unwrap().as_ref() {
            listener.on_status_updated(&self.status.get_status());
        }
    }

    /// Performs the HTTP request and handles the response.
    #[tracing::instrument(skip(client, ctx, spec, callback), fields(url = %spec.url()))]
    async fn do_process_task(
        client: &Client,
        ctx: Arc<TaskContext>,
        spec: &MediaSpec,
        callback: AsyncDownloadCallback,
    ) -> Result<()> {
        let url = spec.url().clone();
        let response = client
            .get(url.clone())
            .send()
            .await
            .and_then(|r| r.error_for_status())
            .inspect_err(|e| {
                error!("Failed to send request when download media file from {url}: {e}");
            })?;
        let body = response.bytes().await.inspect_err(|e| {
            error!("Failed to read bytes from response for {url}: {e}");
        })?;
        debug!("Successfully downloaded media file from {url}");
        (callback)(ctx, body).await
    }
}

use tokio::task::JoinHandle;

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    use std::time::Duration;

    use mockito::Server;
    use tokio::sync::oneshot;
    use url::Url;

    use super::*;
    use crate::core::task_manager::TaskManager;
    use crate::error::Error;
    use crate::models::PictureMeta;

    /// Upper bound for waiting on a worker result so a stalled worker fails the
    /// test instead of hanging it.
    const WAIT_TIMEOUT: Duration = Duration::from_secs(5);

    /// Test helper: a picture download identity for a plain URL.
    fn spec(url: &Url) -> MediaSpec {
        MediaSpec::Picture(PictureMeta::other(url.as_str()).unwrap())
    }

    #[tokio::test]
    async fn test_download_media_success() {
        let mut server = Server::new_async().await;
        let url = server.url();
        let mock_body = "picture data";
        let mock = server
            .mock("GET", "/")
            .with_status(200)
            .with_body(mock_body)
            .create_async()
            .await;

        let client = Client::new();
        let (handle, worker) = create_downloader(1, client, None);

        // The callback only hands the bytes back to the test thread; all
        // assertions happen there so a failure cannot stall the worker.
        let (data_tx, data_rx) = oneshot::channel();
        let callback = Box::new(
            move |_ctx: Arc<TaskContext>,
                  data: Bytes|
                  -> Pin<Box<dyn Future<Output = Result<()>> + Send>> {
                Box::pin(async move {
                    let _ = data_tx.send(data);
                    Ok(())
                })
            },
        );

        let worker_task = tokio::spawn(worker.run());

        let dummy_context = Arc::new(TaskContext {
            task_id: Some(1),
            paths: Arc::new(crate::config::CorePaths::default()),
            settings: Default::default(),
            task_manager: Arc::new(TaskManager::new()),
        });
        let result = tokio::time::timeout(
            WAIT_TIMEOUT,
            handle.download_media_with_result(
                dummy_context,
                spec(&Url::parse(&url).unwrap()),
                callback,
            ),
        )
        .await;
        worker_task.abort();

        result
            .expect("timed out waiting for the download worker")
            .expect("download should succeed");
        let data = tokio::time::timeout(WAIT_TIMEOUT, data_rx)
            .await
            .expect("timed out waiting for the download callback")
            .expect("callback dropped without delivering the downloaded bytes");
        assert_eq!(data, Bytes::from(mock_body));
        mock.assert_async().await;
    }

    #[tokio::test]
    async fn test_download_media_network_error() {
        let mut server = Server::new_async().await;
        let url = server.url();
        let url = Url::parse(&url).unwrap();
        let mock = server
            .mock("GET", "/")
            .with_status(404)
            .create_async()
            .await;

        let client = Client::new();
        let (handle, worker) = create_downloader(1, client, None);

        let callback_called = Arc::new(AtomicBool::new(false));
        let callback_called_clone = callback_called.clone();
        let callback = Box::new(
            move |_: Arc<TaskContext>,
                  _: Bytes|
                  -> Pin<Box<dyn Future<Output = Result<()>> + Send>> {
                callback_called_clone.store(true, Ordering::SeqCst);
                Box::pin(async { Ok(()) })
            },
        );

        let worker_task = tokio::spawn(worker.run());

        let task_manager = Arc::new(TaskManager::new());
        let dummy_context = Arc::new(TaskContext {
            task_id: Some(1),
            paths: Arc::new(crate::config::CorePaths::default()),
            settings: Default::default(),
            task_manager: task_manager.clone(),
        });
        let result = tokio::time::timeout(
            WAIT_TIMEOUT,
            handle.download_media_with_result(dummy_context, spec(&url), callback),
        )
        .await;
        worker_task.abort();

        let err = result
            .expect("timed out waiting for the download worker")
            .expect_err("network error should fail the download");
        assert!(
            !callback_called.load(Ordering::SeqCst),
            "Callback should not be called on network error"
        );

        let errors = task_manager.get_and_clear_task_errors().unwrap();
        assert_eq!(errors.len(), 1);
        match &errors[0].error_type {
            TaskErrorType::DownloadMedia(err_url) => {
                assert_eq!(err_url, url.as_str());
                assert_eq!(errors[0].message, err.to_string());
            }
            other => panic!("unexpected error type: {other:?}"),
        }
        mock.assert_async().await;
    }

    #[tokio::test]
    async fn test_download_media_callback_error() {
        let mut server = Server::new_async().await;
        let url = server.url();
        let mock_body = "picture data";
        let mock = server
            .mock("GET", "/")
            .with_status(200)
            .with_body(mock_body)
            .create_async()
            .await;

        let client = Client::new();
        let (handle, worker) = create_downloader(1, client, None);

        let callback = Box::new(
            move |_: Arc<TaskContext>,
                  _: Bytes|
                  -> Pin<Box<dyn Future<Output = Result<()>> + Send>> {
                Box::pin(async {
                    Err(Error::Io(std::io::Error::from(
                        std::io::ErrorKind::PermissionDenied,
                    )))
                })
            },
        );

        let worker_task = tokio::spawn(worker.run());

        let task_manager = Arc::new(TaskManager::new());
        let dummy_context = Arc::new(TaskContext {
            task_id: Some(1),
            paths: Arc::new(crate::config::CorePaths::default()),
            settings: Default::default(),
            task_manager: task_manager.clone(),
        });
        let result = tokio::time::timeout(
            WAIT_TIMEOUT,
            handle.download_media_with_result(
                dummy_context,
                spec(&Url::parse(&url).unwrap()),
                callback,
            ),
        )
        .await;
        worker_task.abort();

        let err = result
            .expect("timed out waiting for the download worker")
            .expect_err("callback error should fail the download");
        assert_eq!(err.to_string(), "I/O error: permission denied");

        let errors = task_manager.get_and_clear_task_errors().unwrap();
        assert_eq!(errors.len(), 1);
        match &errors[0].error_type {
            TaskErrorType::DownloadMedia(err_url) => {
                assert_eq!(Url::parse(err_url), Url::parse(&url));
                assert_eq!(errors[0].message, "I/O error: permission denied");
            }
            other => panic!("unexpected error type: {other:?}"),
        }
        mock.assert_async().await;
    }
}
