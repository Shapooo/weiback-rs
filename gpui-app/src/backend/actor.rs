//! actor：独占执行所有 `Core` 调用，分串行与并行两条车道。
//!
//! 三条运行时约束都在这里落地，且都只能在 actor 侧做：
//!
//! - **有界命令队列**：短操作排队而不是无界堆积；长任务入队即返回，不占后面的位置。
//! - **超时**：用 `tokio::time::timeout` 包住操作。必须放在 actor（tokio 线程）里——
//!   GPUI 前台执行器没有 reactor，调用侧用 tokio 定时器会直接 panic。
//! - **panic 监督**：`catch_unwind` 包住单次操作，一个 `unwrap` 不会带走整个后端。
//!   串行车道共享 `Core` 可变状态，panic 后状态可能不一致 → `Crashed`，翻全局状态并
//!   提示重启；并行车道 panic 只返回 `Panicked`，不翻全局状态。
//!
//! **车道**：默认全部串行；`op.parallel()` 为真的操作（目前只有 `GetPictureBlob`）
//! 在主循环里 spawn 到子任务，由子任务自行获取 `Semaphore(PARALLEL_CONCURRENCY)`
//! permit（在主循环里 `acquire` 等于把阻塞搬回串行点），并自行等待会话门与回包。
//! 因此并行车道**不保证回包顺序**，只允许单请求自包含、不依赖 read-your-writes 的操作。

use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use futures::FutureExt as _;
use gpui_kit::App;
use gpui_kit::component::theme::{Theme, ThemeMode};
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use tokio::sync::{Semaphore, watch};
use tracing::{debug, error, info, warn};

use weiback::builder::CoreBuilder;
use weiback::core::{Core, Task, TaskError, TaskEventListener};
use weiback::media_downloader::{DownloaderStatus, MediaDownloaderStatusListener};

use super::client::BackendClient;
use super::error::BackendError;
use super::event::{BackendEvent, BackendStatus};
use super::op::Envelope;
use crate::config as app_config;
use crate::runtime;

/// 命令队列容量：远大于一屏可能并发的调用数；
/// 触到上限说明串行车道被某个慢操作卡住，背压比静默堆积更好。
const CMD_QUEUE: usize = 256;

/// 并行车道并发上限：只给 `GetPictureBlob` 这类单请求自包含的只读操作。
const PARALLEL_CONCURRENCY: usize = 4;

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

/// 初始化产物：客户端（已 `set_global`）+ 状态 + 事件接收端（交 `ui_bridge`）。
pub struct BackendInit {
    pub client: BackendClient,
    pub status: BackendStatus,
    pub event_rx: Option<UnboundedReceiver<BackendEvent>>,
}

/// 初始化后端：读大配置 -> 建 Core -> 挂 listener -> 起 actor/worker -> 后台会话登录。
pub fn init_backend(cx: &mut App) -> BackendInit {
    // 事件通道保持无界：生产者是 `Core` 的回调（下载线程/任务线程），它们不能阻塞，
    // 丢事件又会让进度条停在半路。命令通道必须有界，见 `CMD_QUEUE`。
    let (event_tx, event_rx) = mpsc::unbounded_channel::<BackendEvent>();
    let (cmd_tx, cmd_rx) = mpsc::channel::<Envelope>(CMD_QUEUE);
    let (restore_tx, session_rx) = watch::channel(false);
    let bridge = GpuiBridge {
        tx: event_tx.clone(),
    };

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

    // 运行时唯一副本：此后所有读写都走它（写 = 落盘成功才换入内存）。
    app_config::store::init(app_cfg.clone(), app_config::resolve_path());

    let handle = runtime::handle();
    let _guard = handle.enter();
    let (core, mut worker) = match CoreBuilder::new(app_cfg.core.clone()).build() {
        Ok(v) => v,
        Err(e) => {
            error!("CoreBuilder::build failed: {e}");
            let status = BackendStatus::Error {
                message: e.to_string(),
            };
            let _ = event_tx.send(BackendEvent::Status(status.clone()));
            let client = BackendClient::new(cmd_tx);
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
        let _ = event_tx.send(BackendEvent::Status(status.clone()));
        let client = BackendClient::new(cmd_tx);
        cx.set_global(client.clone());
        return BackendInit {
            client,
            status,
            event_rx: Some(event_rx),
        };
    }

    handle.spawn(actor_loop(
        core.clone(),
        cmd_rx,
        session_rx,
        event_tx.clone(),
    ));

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
    let _ = event_tx.send(BackendEvent::Status(status.clone()));
    let client = BackendClient::new(cmd_tx);
    cx.set_global(client.clone());
    info!("backend actor initialized");
    BackendInit {
        client,
        status,
        event_rx: Some(event_rx),
    }
}

/// actor 主循环：跑在 tokio 上，独占执行所有 `Core` 调用。
async fn actor_loop(
    core: Arc<Core>,
    mut rx: mpsc::Receiver<Envelope>,
    mut session_ready: watch::Receiver<bool>,
    events: UnboundedSender<BackendEvent>,
) {
    let parallel_permits = Arc::new(Semaphore::new(PARALLEL_CONCURRENCY));
    let mut wait_stats = SerialWaitStats::new();
    let mut blobs_since_query: u32 = 0;
    let mut query_active = false;

    while let Some(envelope) = rx.recv().await {
        let Envelope {
            op,
            reply,
            enqueued_at,
        } = envelope;
        let name = op.name();

        // 并行车道：spawn 子任务、立即继续消费队列，不让只读取图堵住写命令。
        if op.parallel() {
            blobs_since_query = blobs_since_query.saturating_add(1);
            let permits = parallel_permits.clone();
            let core = core.clone();
            let mut session = session_ready.clone();
            tokio::spawn(async move {
                // `needs_session` 的等待也留在子任务里，避免堵住主循环。
                if op.needs_session() {
                    wait_session_ready(&mut session).await;
                }
                // permit 必须在子任务内获取：在主循环里 `acquire` 等于把阻塞搬回串行点。
                let Ok(_permit) = permits.acquire_owned().await else {
                    let _ = reply.send(Err(BackendError::Stopped));
                    return;
                };
                let outcome =
                    supervise(name, op.timeout(), PanicPolicy::Isolated, op.run(&core)).await;
                // 回包端可能已丢弃（UI 任务取消），忽略；并行车道不保证回包顺序。
                let _ = reply.send(outcome);
            });
            continue;
        }

        // 观测：以一次 `QueryPosts` 到下一次 `QueryPosts` 为一页，统计该页发出的 blob 数。
        if name == "QueryPosts" {
            if query_active {
                debug!(blobs = blobs_since_query, "blob requests per browse query");
            }
            query_active = true;
            blobs_since_query = 0;
        }
        if let Some(summary) = wait_stats.record(enqueued_at.elapsed()) {
            log_serial_waits(summary);
        }

        // 会话门只拦声明了 `needs_session` 的操作；其余操作不再被登录恢复堵住。
        if op.needs_session() {
            wait_session_ready(&mut session_ready).await;
        }

        let outcome = supervise(name, op.timeout(), PanicPolicy::Shared, op.run(&core)).await;

        if let Err(BackendError::Crashed(_)) = outcome {
            error!("backend op {name} panicked; marking backend as crashed");
            let _ = events.send(BackendEvent::Status(BackendStatus::Crashed));
        }
        // 回包端可能已丢弃（UI 任务取消），忽略。
        let _ = reply.send(outcome);
    }

    if let Some(summary) = wait_stats.flush() {
        log_serial_waits(summary);
    }
    if query_active {
        debug!(blobs = blobs_since_query, "blob requests per browse query");
    }
    info!("backend actor loop exited");
}

/// panic 归属：决定捕获后映射为哪个错误变体。
#[derive(Clone, Copy)]
enum PanicPolicy {
    /// 串行车道：与 `Core` 可变状态共享，状态可能不一致 → `Crashed`。
    Shared,
    /// 并行车道：隔离执行，后端整体仍可用 → `Panicked`。
    Isolated,
}

impl PanicPolicy {
    fn error(self, name: &'static str) -> BackendError {
        match self {
            Self::Shared => BackendError::Crashed(name),
            Self::Isolated => BackendError::Panicked(name),
        }
    }
}

/// 执行单个操作：超时 + panic 监督。
///
/// 抽成独立函数是为了可单测——各分支都不需要真的 `Core`。
/// `PanicPolicy` 只做错误变体映射；`actor_loop` 本身没有可测外壳，所以
/// 「并行车道 panic 不翻全局状态」由上面的车道分支注释声明，靠本函数的映射测试兜底。
async fn supervise<T>(
    name: &'static str,
    budget: Option<Duration>,
    panic_policy: PanicPolicy,
    fut: Pin<Box<dyn Future<Output = Result<T, weiback::error::Error>> + Send + '_>>,
) -> Result<T, BackendError> {
    let fut = AssertUnwindSafe(fut).catch_unwind();
    match budget {
        Some(budget) => match tokio::time::timeout(budget, fut).await {
            Ok(Ok(inner)) => inner.map_err(BackendError::from),
            // panic 已被捕获：请求失败，但 actor 继续活着。
            Ok(Err(_panic)) => Err(panic_policy.error(name)),
            Err(_elapsed) => Err(BackendError::Timeout(name)),
        },
        // 长任务只做入队，不按请求时长判死。
        None => match fut.await {
            Ok(inner) => inner.map_err(BackendError::from),
            Err(_panic) => Err(panic_policy.error(name)),
        },
    }
}

/// 串行车道排队时长分布（从入队到被主循环取出，不含会话等待与执行时间）。
/// 用于判断是否要把 `QueryPosts` 也搬出串行车道：累计到 `REPORT_EVERY` 条
/// 或 actor 退出时打一条 debug 日志。
struct SerialWaitStats {
    samples: u64,
    sum_ms: u64,
    max_ms: u64,
    buckets: [u64; 4], // <10ms / <100ms / <1s / >=1s
}

struct SerialWaitSummary {
    samples: u64,
    avg_ms: u64,
    max_ms: u64,
    lt_10ms: u64,
    lt_100ms: u64,
    lt_1s: u64,
    ge_1s: u64,
}

impl SerialWaitStats {
    const REPORT_EVERY: u64 = 64;
    const BOUNDS_MS: [u64; 3] = [10, 100, 1000];

    fn new() -> Self {
        Self {
            samples: 0,
            sum_ms: 0,
            max_ms: 0,
            buckets: [0; 4],
        }
    }

    fn record(&mut self, wait: Duration) -> Option<SerialWaitSummary> {
        let ms = u64::try_from(wait.as_millis()).unwrap_or(u64::MAX);
        let idx = Self::BOUNDS_MS.iter().position(|&b| ms < b).unwrap_or(3);
        self.samples += 1;
        self.sum_ms = self.sum_ms.saturating_add(ms);
        self.max_ms = self.max_ms.max(ms);
        self.buckets[idx] += 1;
        if self.samples >= Self::REPORT_EVERY {
            self.flush()
        } else {
            None
        }
    }

    fn flush(&mut self) -> Option<SerialWaitSummary> {
        if self.samples == 0 {
            return None;
        }
        let summary = SerialWaitSummary {
            samples: self.samples,
            avg_ms: self.sum_ms / self.samples,
            max_ms: self.max_ms,
            lt_10ms: self.buckets[0],
            lt_100ms: self.buckets[1],
            lt_1s: self.buckets[2],
            ge_1s: self.buckets[3],
        };
        *self = Self::new();
        Some(summary)
    }
}

fn log_serial_waits(s: SerialWaitSummary) {
    debug!(
        samples = s.samples,
        avg_ms = s.avg_ms,
        max_ms = s.max_ms,
        lt_10ms = s.lt_10ms,
        lt_100ms = s.lt_100ms,
        lt_1s = s.lt_1s,
        ge_1s = s.ge_1s,
        "serial lane queue wait"
    );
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

#[cfg(test)]
mod tests {
    use super::*;

    /// 正常完成：原样透传结果。
    #[tokio::test]
    async fn supervise_passes_success_through() {
        let fut = Box::pin(async { Ok::<_, weiback::error::Error>(7u8) });
        assert_eq!(
            supervise(
                "Test",
                Some(Duration::from_secs(1)),
                PanicPolicy::Shared,
                fut
            )
            .await
            .unwrap(),
            7
        );
    }

    /// panic 不逃逸：串行车道映射 `Crashed`，并行车道映射 `Panicked`。
    #[tokio::test]
    async fn supervise_catches_panic_by_lane() {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| {}));
        let shared_fut = Box::pin(async {
            panic!("boom");
            #[allow(unreachable_code)]
            Ok::<_, weiback::error::Error>(())
        });
        let isolated_fut = Box::pin(async {
            panic!("boom");
            #[allow(unreachable_code)]
            Ok::<_, weiback::error::Error>(())
        });
        let shared = supervise(
            "Panicky",
            Some(Duration::from_secs(1)),
            PanicPolicy::Shared,
            shared_fut,
        )
        .await
        .unwrap_err();
        let isolated = supervise(
            "IsolatedPanicky",
            Some(Duration::from_secs(1)),
            PanicPolicy::Isolated,
            isolated_fut,
        )
        .await
        .unwrap_err();
        std::panic::set_hook(prev);
        assert!(matches!(shared, BackendError::Crashed("Panicky")));
        assert!(matches!(
            isolated,
            BackendError::Panicked("IsolatedPanicky")
        ));
    }

    /// 超时：按预算返回 `Timeout`，不会把 UI 永久挂住。
    #[tokio::test]
    async fn supervise_times_out() {
        let fut = Box::pin(async {
            tokio::time::sleep(Duration::from_millis(200)).await;
            Ok::<_, weiback::error::Error>(())
        });
        let err = supervise(
            "Slow",
            Some(Duration::from_millis(10)),
            PanicPolicy::Shared,
            fut,
        )
        .await
        .unwrap_err();
        assert!(matches!(err, BackendError::Timeout("Slow")));
    }

    /// 排队观测：分桶边界、平均值与 flush 后归零。
    #[test]
    fn wait_stats_bucket_and_summary() {
        let mut stats = SerialWaitStats::new();
        for ms in [1u64, 15, 150, 2000] {
            assert!(
                stats.record(Duration::from_millis(ms)).is_none(),
                "未到上报阈值不应输出"
            );
        }
        let summary = stats.flush().unwrap();
        assert_eq!(summary.samples, 4);
        assert_eq!(summary.avg_ms, (1 + 15 + 150 + 2000) / 4);
        assert_eq!(summary.max_ms, 2000);
        assert_eq!(
            [
                summary.lt_10ms,
                summary.lt_100ms,
                summary.lt_1s,
                summary.ge_1s
            ],
            [1, 1, 1, 1]
        );
        assert!(stats.flush().is_none());
    }
}
