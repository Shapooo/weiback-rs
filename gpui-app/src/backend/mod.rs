//! 后端接入层：命令对象 + 单写者 actor。
//!
//! 分层：
//! - [`op`]：一个后端操作一个结构体（含超时/会话/长任务声明）；
//! - [`client`]：UI 侧唯一入口 `call(op)`；
//! - [`actor`]：独占 `Core`，负责排队、超时、panic 监督；
//! - [`event`]：推回 UI 的事件与生命周期状态。
//!
//! 本模块**不含任何 UI 代码**：通知上屏、状态栏、事件泵属于
//! `crate::ui_bridge`。这条边界靠 review 与 `REFACTOR_PLAN.md` §5 的约定守护
//! （曾经有一个 `scripts/check-layers.sh` 自动检查，现已删除）。

mod actor;
mod client;
mod error;
mod event;
mod op;

pub use actor::init_backend;
pub use client::BackendClient;
pub use error::BackendResult;
pub use event::{BackendEvent, BackendStatus};
// 下面三个是公共 API 的一部分，但当前 UI 只"用"不"命名"：
// `BackendError` 由 `notify_*` 直接 Display、`BackendOp` 只出现在泛型约束里、
// `BackendInit` 由 `init_backend` 返回后按字段解构。保留导出，别让调用方
// 只能靠 `.to_string()` 处理错误。
#[allow(unused_imports)]
pub use actor::BackendInit;
#[allow(unused_imports)]
pub use error::BackendError;
#[allow(unused_imports)]
pub use op::BackendOp;
pub use op::{
    ClearFailedMedia, DeletePost, GetConfig, GetCurrentTask, GetPictureBlob, GetSmsCode,
    GetVideoPath, ListFailedMedia, Login, LoginState, QueryPosts, RebackupPost, SaveConfig,
    SearchUsers, SetDarkMode, StartTask,
};
