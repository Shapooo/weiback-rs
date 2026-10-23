//! 帧与视频信息：播放内核对外暴露的“数据形状”。

use std::time::Duration;

/// 解码输出的规格（**不是**源视频的规格）。
///
/// `width` / `height` 已经是 scale 之后的尺寸、已经按 display matrix 摆正过；
/// `fps` 是我们**要求 ffmpeg 输出的固定帧率**（CFR），不是源视频的帧率。
///
/// 这个区别是刻意的：以 CFR 输出后，帧间隔是恒定的，播放端可以直接用
/// `1/fps` 做节拍，不必为每个 VFR 的时间戳另做时间轴（见 `NOTES.md` 的 D4）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VideoInfo {
    /// 输出帧宽（像素）。
    pub width: u32,
    /// 输出帧高（像素）。
    pub height: u32,
    /// 输出帧率。
    pub fps: f32,
    /// 源视频时长；探测不到时为 `None`。
    pub duration: Option<Duration>,
}

impl VideoInfo {
    /// 每帧应显示多久（`1/fps`，异常 fps 回落到 24）。
    ///
    /// 以微秒取整而非直接用 `from_secs_f64`：浮点会把 25fps 算成 39.999999ms，
    /// 累加到几百帧就是一帧的漂移（节拍器用绝对时间还好，用累加就会漂）。
    pub fn frame_period(&self) -> Duration {
        let fps = if self.fps.is_finite() && self.fps > 0.0 {
            self.fps
        } else {
            24.0
        };
        let micros = (1_000_000.0 / f64::from(fps)).round();
        Duration::from_micros(micros.max(1.0) as u64)
    }

    /// 单帧字节数 = `w * h * 4`（RGBA，每通道 1 字节）。
    pub fn frame_len(&self) -> usize {
        self.width as usize * self.height as usize * 4
    }
}

/// 一帧解码结果。
///
/// `rgba` 是行优先、紧密排列的 RGBA8888 数据，长度恒为 `width * height * 4`。
/// 直接对应 `image::RgbaImage::from_raw` / GPU 纹理上传所需的布局，
/// 中间不做任何重编码（这是“不像图片那样走 PNG”的关键）。
#[derive(Debug, Clone, PartialEq)]
pub struct Frame {
    /// 帧序号，从 0 开始（同一段播放内单调递增；`rewind` 后归零）。
    pub index: u64,
    /// 帧宽。
    pub width: u32,
    /// 帧高。
    pub height: u32,
    /// RGBA8888 像素数据。
    pub rgba: Vec<u8>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_period_is_inverse_of_fps() {
        let info = VideoInfo {
            width: 2,
            height: 2,
            fps: 25.0,
            duration: None,
        };
        assert_eq!(info.frame_period(), Duration::from_millis(40));
        assert_eq!(info.frame_len(), 16);
    }

    #[test]
    fn frame_period_falls_back_for_bad_fps() {
        let info = VideoInfo {
            width: 1,
            height: 1,
            fps: 0.0,
            duration: None,
        };
        assert_eq!(info.frame_period(), Duration::from_micros(41_667));
    }
}
