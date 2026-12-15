//! UI 侧持有的后端句柄：唯一的 `call` 入口。

use std::time::Instant;

use gpui_kit::Global;
use tokio::sync::{mpsc, oneshot};

use super::error::BackendError;
use super::op::{BackendOp, Envelope};

/// UI 侧持有的后端客户端，可 `Clone` 后 move 进 `cx.spawn`。
///
/// 只有一个方法 [`BackendClient::call`]：操作是什么、要什么结果，全由
/// `BackendOp` 的关联类型表达——不再有 27 个转发方法。
#[derive(Clone)]
pub struct BackendClient {
    tx: mpsc::Sender<Envelope>,
}

impl Global for BackendClient {}

impl BackendClient {
    pub(super) fn new(tx: mpsc::Sender<Envelope>) -> Self {
        Self { tx }
    }

    /// 发送操作、等待回包，并按操作的 `Output` 下转型。
    ///
    /// 队列有界（见 `actor::CMD_QUEUE`）：actor 忙于短操作时这里会背压等待，
    /// 而不是无限堆积。长任务只做"入队"，不占队列后面的位置。
    pub async fn call<O: BackendOp>(&self, op: O) -> Result<O::Output, BackendError> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(Envelope {
                op: Box::new(op),
                reply,
                enqueued_at: Instant::now(),
            })
            .await
            .map_err(|_| BackendError::Stopped)?;
        let outcome = rx.await.map_err(|_| BackendError::Stopped)?;
        let boxed = outcome?;
        boxed
            .downcast::<O::Output>()
            .map(|v| *v)
            .map_err(|_| BackendError::Protocol)
    }
}
