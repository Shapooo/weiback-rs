//! actor：独占执行所有 `Core` 调用。
//!
//! 三条运行时约束都在这里落地，且都只能在 actor 侧做：
//!
//! - **有界命令队列**：短操作排队而不是无界堆积；长任务入队即返回，不占后面的位置。
//! - **超时**：用 `tokio::time::timeout` 包住操作。必须放在 actor（tokio 线程）里——
//!   GPUI 前台执行器没有 reactor，调用侧用 tokio 定时器会直接 panic。
//! - **panic 监督**：`catch_unwind` 包住单次操作，一个 `unwrap` 不会带走整个后端；
//!   捕获后状态切 [`BackendStatus::Crashed`]，UI 收到事件并提示重启。

use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use futures::FutureExt as _;
use gpui_kit::App;
use gpui_kit::component::theme::{Theme, ThemeMode};
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use tokio::sync::watch;
use tracing::{error, info, warn};

use weiback::builder::CoreBuilder;
use weiback::core::{Core, Task, TaskError, TaskEventListener};
use weiback::media_downloader::{DownloaderStatus, MediaDownloaderStatusListener};

use super::client::BackendClient;
use super::error::BackendError;
use super::event::{BackendEvent, BackendStatus};
use super::op::Envelope;
use crate::config as app_config;
use crate::prefs;
use crate::runtime;

/// 命令队列容量：远大于一屏可能并发的调用数（图片 blob 是主要来源），
/// 触到上限说明 actor 被某个慢操作卡住，背压比静默堆积更好。
const CMD_QUEUE: usize = 256;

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

    // 缩略图缓存的运行时快照：`prefs` 是唯一真相，设置页也从这里读。
    prefs::apply_ui(&app_cfg.ui);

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
    while let Some(envelope) = rx.recv().await {
        let Envelope { op, reply } = envelope;
        let name = op.name();

        // 会话门只拦声明了 `needs_session` 的操作；其余操作不再被登录恢复堵住。
        if op.needs_session() {
            wait_session_ready(&mut session_ready).await;
        }

        let outcome = supervise(name, op.timeout(), op.run(&core)).await;

        if let Err(BackendError::Crashed(_)) = outcome {
            error!("backend op {name} panicked; marking backend as crashed");
            let _ = events.send(BackendEvent::Status(BackendStatus::Crashed));
        }
        // 回包端可能已丢弃（UI 任务取消），忽略。
        let _ = reply.send(outcome);
    }
    info!("backend actor loop exited");
}

/// 执行单个操作：超时 + panic 监督。
///
/// 抽成独立函数是为了可单测——两个分支（超时、panic）都不需要真的 `Core`。
async fn supervise<T>(
    name: &'static str,
    budget: Option<Duration>,
    fut: Pin<Box<dyn Future<Output = Result<T, weiback::error::Error>> + Send + '_>>,
) -> Result<T, BackendError> {
    let fut = AssertUnwindSafe(fut).catch_unwind();
    match budget {
        Some(budget) => match tokio::time::timeout(budget, fut).await {
            Ok(Ok(inner)) => inner.map_err(BackendError::from),
            // panic 已被捕获：请求失败，但 actor 继续活着。
            Ok(Err(_panic)) => Err(BackendError::Crashed(name)),
            Err(_elapsed) => Err(BackendError::Timeout(name)),
        },
        // 长任务只做入队，不按请求时长判死。
        None => match fut.await {
            Ok(inner) => inner.map_err(BackendError::from),
            Err(_panic) => Err(BackendError::Crashed(name)),
        },
    }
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
            supervise("Test", Some(Duration::from_secs(1)), fut)
                .await
                .unwrap(),
            7
        );
    }

    /// panic 不逃逸：转成 `Crashed`，actor 还能继续处理下一个操作。
    #[tokio::test]
    async fn supervise_catches_panic() {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| {}));
        let fut = Box::pin(async {
            panic!("boom");
            #[allow(unreachable_code)]
            Ok::<_, weiback::error::Error>(())
        });
        let err = supervise("Panicky", Some(Duration::from_secs(1)), fut)
            .await
            .unwrap_err();
        std::panic::set_hook(prev);
        assert!(matches!(err, BackendError::Crashed("Panicky")));
    }

    /// 超时：按预算返回 `Timeout`，不会把 UI 永久挂住。
    #[tokio::test]
    async fn supervise_times_out() {
        let fut = Box::pin(async {
            tokio::time::sleep(Duration::from_millis(200)).await;
            Ok::<_, weiback::error::Error>(())
        });
        let err = supervise("Slow", Some(Duration::from_millis(10)), fut)
            .await
            .unwrap_err();
        assert!(matches!(err, BackendError::Timeout("Slow")));
    }
}
