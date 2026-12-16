//! WeiBack 播放内核：把磁盘上的 livephoto 视频变成一串 RGBA 帧。
//!
//! 这一层刻意**不认识任何 UI 框架**（不依赖 gpui / tokio），只回答四个问题：
//!
//! 1. 这个文件多大、多长、要不要旋转？（[`probe`]）
//! 2. 下一帧在哪？（[`FrameSource`] / [`FfmpegSource`]）
//! 3. 这一刻该出哪一帧？（[`Player::tick`] / [`Player::next_deadline`]）
//! 4. 播挂了怎么跟用户说？（[`Failure`] / [`FailureKind`]）
//!
//! # 契约边界（改实现之前先读这段）
//!
//! 调用方只认 `Player` / `PlayerState` / `Poll` / `Frame` / `VideoInfo` /
//! `SourceOptions` / `Failure` / `FailureKind` 这几个类型，**不认底下是谁在解码、
//! 帧从哪来、时间戳怎么排**。
//! 因此：
//!
//! - 节拍（什么时候显示下一帧）归内核，UI 只负责“睡到点、醒来问一声”。
//!   换音频主时钟 / PTS 时间轴 / 追帧丢帧时，调用方一行都不用改。
//! - 像素只有 [`Frame::into_rgba`] 一个出口，换缓冲池、换像素格式时也只改这里。
//! - 失败只有 [`FailureKind`] 一个分类维度，加错误类型不会让调用方编译失败。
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
//! # 典型用法（按节拍播放）
//!
//! ```no_run
//! use std::time::{Duration, Instant};
//! use weiback_player::{Player, Poll, SourceOptions};
//!
//! # fn demo() -> Result<(), weiback_player::Error> {
//! let mut player = Player::open("clip.mov", SourceOptions::default())?;
//! loop {
//!     // 1. 睡到内核说的下一拍 —— 是 1/fps 还是音频时钟，调用方不关心。
//!     let wait = player
//!         .next_deadline()
//!         .map(|deadline| deadline.saturating_duration_since(Instant::now()))
//!         .unwrap_or(Duration::ZERO);
//!     std::thread::sleep(wait);
//!
//!     // 2. 问一声“这一刻有帧吗”，有就上纹理。
//!     match player.tick(Instant::now()) {
//!         Poll::Frame(frame) => {
//!             let (width, height, rgba) = frame.into_rgba();
//!             let _ = (width, height, rgba.len());
//!         }
//!         Poll::Pending => continue,
//!         Poll::Finished => break,
//!     }
//! }
//! # Ok(())
//! # }
//! ```
//!
//! 同步消费（命令行工具、测试）可以直接用 [`Player::recv_timeout`]，
//! 它跳过节拍判断，来一帧给一帧。

mod cmd;

pub mod error;
pub mod ffmpeg;
pub mod frame;
pub mod locate;
pub mod player;
pub mod probe;
pub mod source;

pub use error::{Error, Failure, FailureKind, Result};
pub use ffmpeg::{FfmpegSource, SourceOptions};
pub use frame::{Frame, VideoInfo};
pub use locate::{BinarySource, FfmpegBinary, locate_ffmpeg};
pub use player::{Player, PlayerState, Poll};
pub use probe::Probe;
pub use source::FrameSource;

/// 编译期契约：播放器与帧必须 `Send`。
///
/// 宿主（gpui-app）在后台线程里完成 `Player::open`（阻塞）再把播放器搬回 UI 线程；
/// 将来若有人往内核里塞个 `Rc`/`RefCell`，这条断言会当场编译失败，而不是等到
/// 某个调用方莫名其妙报 `future is not Send`。
const _: fn() = || {
    fn assert_send<T: Send>() {}
    assert_send::<Player>();
    assert_send::<Frame>();
};
