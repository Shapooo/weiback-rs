//! WeiBack 播放内核：把磁盘上的 livephoto 视频变成一串 RGBA 帧。
//!
//! 这一层刻意**不认识任何 UI 框架**（不依赖 gpui / tokio），只回答三个问题：
//!
//! 1. 这个文件多大、多长、要不要旋转？（[`probe`]）
//! 2. 下一帧在哪？（[`FrameSource`] / [`FfmpegSource`]）
//! 3. 以什么节奏取帧？（[`Player`]）
//!
//! # 为什么是 ffmpeg 子进程
//!
//! GPUI 没有任何媒体抽象，`img()` 只吃图片字节或原始 RGBA。解码器必须自带，
//! 而链接 FFmpeg（ffmpeg-next）在三平台都要构建期 C 依赖、发布要带 DLL。
//! 子进程方案把“解码器”当成一个外部可执行文件：构建零负担、崩溃隔离、
//! 换实现（Media Foundation / VideoToolbox）时上层代码不动。
//!
//! 决策背景与踩坑记录见仓库内 `weiback-player/NOTES.md`，实施步骤见 `TODO.md`。
//!
//! # 典型用法
//!
//! ```no_run
//! use std::time::Duration;
//! use weiback_player::{Player, SourceOptions};
//!
//! # fn demo() -> Result<(), weiback_player::Error> {
//! let mut player = Player::open("clip.mov", SourceOptions::default())?;
//! while let Some(frame) = player.recv_timeout(Duration::from_millis(200)) {
//!     // frame.rgba 是 width*height*4 的 RGBA 字节，交给 UI 上传纹理
//!     let _ = (frame.width, frame.height, frame.rgba.len());
//! }
//! # Ok(())
//! # }
//! ```

mod cmd;

pub mod error;
pub mod ffmpeg;
pub mod frame;
pub mod locate;
pub mod player;
pub mod probe;
pub mod source;

pub use error::{Error, Result};
pub use ffmpeg::{FfmpegSource, SourceOptions};
pub use frame::{Frame, VideoInfo};
pub use locate::{BinarySource, FfmpegBinary, locate_ffmpeg};
pub use player::{Player, PlayerState, Poll};
pub use probe::Probe;
pub use source::FrameSource;
