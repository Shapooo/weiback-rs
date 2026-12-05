//! 常驻 tokio runtime（叶子模块：不依赖 crate 内任何其它模块）。
//!
//! `Core` 内部大量 `tokio::spawn`，必须有 multi-thread runtime 托底；前端的
//! `tokio::fs`（缩略图磁盘缓存）也必须跑在它里面——GPUI 前台执行器没有
//! reactor，直接调用会 panic（no reactor），这是曾经的启动崩溃点。
//!
//! 之所以单独成模块：`backend`（actor）与 `thumb_disk`（缓存 IO）都要用它，
//! 之前它长在 `backend.rs` 里，导致"缓存模块反向依赖后端桥接层"。

use std::sync::OnceLock;

use tokio::runtime::{Handle, Runtime};

static RT: OnceLock<Runtime> = OnceLock::new();

/// 取常驻 runtime 句柄（首次调用时惰性创建）。
pub fn handle() -> Handle {
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("build tokio runtime for weiback Core")
    })
    .handle()
    .clone()
}
