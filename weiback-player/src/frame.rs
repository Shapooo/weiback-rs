//! 帧与视频信息：播放内核对外暴露的“数据形状”。
//!
//! 这里的类型是**契约的一部分**：调用方只认它们，不认底下是谁在解码。
//! 因此 `Frame` 的字段一律私有，只暴露“消费者真正需要的东西”（尺寸 + 像素所有权），
//! 将来换缓冲区策略、加行对齐、甚至换成 GPU 帧，也不必改调用方的取值方式。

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
    ///
    /// 现在这个值只服务两件事：内核自己的节拍（[`crate::Player::tick`]），
    /// 以及 UI 给 `RenderImage` 填一个占位的 `Delay`。调用方不该再拿它
    /// 自己算 `deadline += period` —— 那样一来内核换时间轴（音频主时钟 / PTS）
    /// 就会把调用方一起震碎。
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
/// 像素是行优先、紧密排列的 RGBA8888，长度恒为 `width * height * 4`，
/// 直接对应 `image::RgbaImage::from_raw` / GPU 纹理上传所需的布局，
/// 中间不做任何重编码（这是“不像图片那样走 PNG”的关键）。
///
/// # 为什么取像素要走 `into_rgba()`
///
/// 消费者真正需要的只有“多大 + 这段像素”，而“这段像素怎么来的”属于内核：
/// 现在是每帧新分配的 `Vec`，将来可能是缓冲池、可能带行对齐、也可能是别的
/// 像素格式。让调用方去碰 `frame.rgba` 字段，等于把这些内部选择焊死在上层
/// 代码里 —— 所以字段私有，只留一个交出所有权的入口。
#[derive(Debug, Clone, PartialEq)]
pub struct Frame {
    index: u64,
    width: u32,
    height: u32,
    rgba: Vec<u8>,
}

impl Frame {
    /// 由帧源构造（crate 内部使用）。
    pub(crate) fn new(index: u64, width: u32, height: u32, rgba: Vec<u8>) -> Self {
        Self {
            index,
            width,
            height,
            rgba,
        }
    }

    /// 帧序号，从 0 开始（同一段播放内单调递增；`rewind` 后归零）。
    pub fn index(&self) -> u64 {
        self.index
    }

    /// 帧尺寸 `(宽, 高)`。
    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// 借一段像素（不转移所有权）。
    pub fn rgba(&self) -> &[u8] {
        &self.rgba
    }

    /// 交出 `(宽, 高, RGBA 像素)`：UI 上传纹理只需要这一次所有权转移。
    pub fn into_rgba(self) -> (u32, u32, Vec<u8>) {
        (self.width, self.height, self.rgba)
    }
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

    #[test]
    fn frame_hands_over_pixels_without_reencoding() {
        let frame = Frame::new(7, 2, 2, vec![1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(frame.index(), 7);
        assert_eq!(frame.size(), (2, 2));
        assert_eq!(frame.rgba().len(), 8);

        let (w, h, rgba) = frame.into_rgba();
        assert_eq!((w, h), (2, 2));
        assert_eq!(rgba, vec![1, 2, 3, 4, 5, 6, 7, 8]);
    }
}
