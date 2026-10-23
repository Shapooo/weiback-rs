//! 帧源抽象。
//!
//! 播放器 UI 只认这个 trait；底下是 ffmpeg 子进程、Media Foundation、
//! VideoToolbox 还是**一段预先解好的内存数据**（测试桩），UI 都不用知道。
//!
//! 接口刻意做成同步阻塞：解码是 CPU 密集 + 有阻塞 IO（读子进程管道），
//! 放在异步运行时里反而要和 `spawn_blocking` 打架。调用方（gpui-app）
//! 把它放在后台线程/阻塞线程池里跑即可。

use crate::error::Result;
use crate::frame::{Frame, VideoInfo};

/// 顺序产出 RGBA 帧的源。
pub trait FrameSource {
    /// 解码输出的规格（scale 之后、已摆正）。
    fn info(&self) -> &VideoInfo;

    /// 取下一帧。返回 `Ok(None)` 表示已经到结尾（不是错误）。
    fn next_frame(&mut self) -> Result<Option<Frame>>;

    /// 回到开头重放。livephoto 很短，实现上直接重启解码器最省事。
    fn rewind(&mut self) -> Result<()>;
}
