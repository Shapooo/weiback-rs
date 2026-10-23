//! ffmpeg 子进程帧源：一个 `ffmpeg ... -f rawvideo -pix_fmt rgba -` 管道。
//!
//! # 命令长什么样
//!
//! ```text
//! ffmpeg -nostdin -hide_banner -loglevel error -i <file> -an \
//!        -vf scale=<w>:<h>:flags=bilinear -r <fps> \
//!        -f rawvideo -pix_fmt rgba -
//! ```
//!
//! 逐条解释（每一条都是踩过一次坑才知道为什么）：
//!
//! - `-an`：只要画面。v1 不做音频（AAC 解码 + 播放要另起一路，见 TODO P8）。
//! - `-vf scale=w:h`：**我们自己算目标尺寸**，不靠 ffmpeg 自适应——因为
//!   rawvideo 管道里没有帧头，必须精确知道每帧多少字节才能切分。
//! - `-r <fps>`：把可变帧率（VFR）重采样成恒定帧率（CFR）。代价是丢/复制少量帧，
//!   换来播放端只需要一个固定节拍（见 `NOTES.md` D4）。
//! - `-pix_fmt rgba` + `-f rawvideo`：直接吐原始像素，**不编码**。
//!   这是能跑起来的关键：走图片那条路（PNG/JPEG 编码）每帧要几十毫秒，必然卡。
//! - 末位 `-`：输出到 stdout。
//!
//! # 两个必须处理的坑
//!
//! 1. **stderr 必须持续读走**。ffmpeg 会往 stderr 写日志；管道缓冲区（约 64KB）
//!    满了之后 ffmpeg 会**阻塞在写日志上**，表现为“解码到一半卡死”。所以这里
//!    专门起一个线程把 stderr 读空，只保留尾部用于报错。
//! 2. **子进程必须被回收**。`Drop` 里 kill + wait，否则进程悬挂（Windows 上会
//!    残留一个看不见的 ffmpeg.exe，反复开关灯箱就越攒越多）。

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use tracing::{debug, warn};

use crate::cmd::ffmpeg_command;
use crate::error::{Error, Result};
use crate::frame::{Frame, VideoInfo};
use crate::locate::{FfmpegBinary, locate_ffmpeg};
use crate::probe::probe_file;
use crate::source::FrameSource;

/// 打开帧源时的参数。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SourceOptions {
    /// 输出长边上限（像素）。livephoto 在灯箱里最大也就千把像素，
    /// 超过只是白白吃内存与带宽（1080p RGBA 一帧 8MB）。
    pub max_edge: u32,
    /// 要求的输出帧率（CFR）。
    pub fps: f32,
}

impl Default for SourceOptions {
    fn default() -> Self {
        Self {
            max_edge: 1280,
            fps: 24.0,
        }
    }
}

/// 基于 ffmpeg 子进程的帧源。
pub struct FfmpegSource {
    bin: FfmpegBinary,
    input: PathBuf,
    opts: SourceOptions,
    info: VideoInfo,
    /// 当前子进程的三件套；`rewind` 时整体换掉。
    child: Option<Child>,
    stdout: Option<ChildStdout>,
    stderr_tail: Arc<Mutex<String>>,
    stderr_thread: Option<JoinHandle<()>>,
    stop_flag: Arc<AtomicBool>,
    index: u64,
}

impl FfmpegSource {
    /// 探测 + 启动解码进程。
    pub fn open(input: impl AsRef<Path>, opts: SourceOptions) -> Result<Self> {
        let input = input.as_ref().to_path_buf();
        let bin = locate_ffmpeg()?;
        let probe = probe_file(&bin.path, &input)?;
        let (w, h) = target_size(probe.oriented(), opts.max_edge);

        debug!(
            "open {} via {}: {}x{} (rotation {}), out {}x{} @ {}fps",
            input.display(),
            bin.source.as_str(),
            probe.width,
            probe.height,
            probe.rotation,
            w,
            h,
            opts.fps
        );

        let info = VideoInfo {
            width: w,
            height: h,
            fps: opts.fps,
            duration: probe.duration,
        };

        let mut source = Self {
            bin,
            input,
            opts,
            info,
            child: None,
            stdout: None,
            stderr_tail: Arc::new(Mutex::new(String::new())),
            stderr_thread: None,
            stop_flag: Arc::new(AtomicBool::new(false)),
            index: 0,
        };
        source.spawn()?;
        Ok(source)
    }

    /// 启动（或重启）解码进程。
    fn spawn(&mut self) -> Result<()> {
        self.shutdown();

        let stderr_tail = Arc::new(Mutex::new(String::new()));
        let thread_tail = stderr_tail.clone();
        let stop_flag = Arc::new(AtomicBool::new(false));
        let thread_stop = stop_flag.clone();

        let mut child = ffmpeg_command(&self.bin.path)
            .arg("-loglevel")
            .arg("error")
            .arg("-i")
            .arg(&self.input)
            .arg("-an")
            .arg("-vf")
            .arg(format!(
                "scale={}:{}:flags=bilinear",
                self.info.width, self.info.height
            ))
            .arg("-r")
            .arg(format_fps(self.opts.fps))
            .arg("-f")
            .arg("rawvideo")
            .arg("-pix_fmt")
            .arg("rgba")
            .arg("-")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| Error::binary(&self.bin.path, &e))?;

        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| Error::Decode("无法接管 ffmpeg stdout".into()))?;
        let mut stderr = child
            .stderr
            .take()
            .ok_or_else(|| Error::Decode("无法接管 ffmpeg stderr".into()))?;

        // 把 stderr 读到另一个线程：既防阻塞，也留下最后一段日志用于报错。
        let handle = std::thread::Builder::new()
            .name("weiback-player-stderr".into())
            .spawn(move || {
                let mut buf = [0u8; 4096];
                loop {
                    if thread_stop.load(Ordering::Relaxed) {
                        break;
                    }
                    match stderr.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            if let Ok(mut tail) = thread_tail.lock() {
                                tail.push_str(&String::from_utf8_lossy(&buf[..n]));
                                // 只保留尾部 8KB，防止越攒越多
                                if tail.len() > 8192 {
                                    let cut = tail.len() - 4096;
                                    let cut = tail
                                        .char_indices()
                                        .map(|(i, _)| i)
                                        .find(|i| *i >= cut)
                                        .unwrap_or(cut);
                                    tail.drain(..cut);
                                }
                            }
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(_) => break,
                    }
                }
            })
            .ok();

        self.child = Some(child);
        self.stdout = Some(stdout);
        self.stderr_tail = stderr_tail;
        self.stderr_thread = handle;
        self.stop_flag = stop_flag;
        self.index = 0;
        Ok(())
    }

    /// 结束子进程并回收（幂等）。
    fn shutdown(&mut self) {
        self.stop_flag.store(true, Ordering::Relaxed);
        self.stdout = None;
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        if let Some(handle) = self.stderr_thread.take() {
            let _ = handle.join();
        }
    }

    /// 读取并拼装一帧；`Ok(None)` 表示正常结束。
    fn read_frame(&mut self) -> Result<Option<Vec<u8>>> {
        let Some(stdout) = self.stdout.as_mut() else {
            return Ok(None);
        };
        let len = self.info.frame_len();
        let mut buf = vec![0u8; len];
        let mut filled = 0usize;

        while filled < len {
            match stdout.read(&mut buf[filled..]) {
                Ok(0) => break,
                Ok(n) => filled += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    return Err(Error::Decode(format!(
                        "读取帧失败：{e}；ffmpeg 日志：{}",
                        self.stderr_text()
                    )));
                }
            }
        }

        if filled == 0 {
            let tail = self.stderr_text();
            if !tail.is_empty() {
                warn!("ffmpeg 结束时输出：{tail}");
            }
            return Ok(None);
        }
        if filled < len {
            // 半帧 = 文件坏或进程被杀；当结束处理，不要 panic。
            warn!("收到不完整帧（{filled}/{len} 字节），按结束处理");
            return Ok(None);
        }
        Ok(Some(buf))
    }

    /// 当前累积的 ffmpeg 错误日志尾部。
    pub fn stderr_text(&self) -> String {
        self.stderr_tail
            .lock()
            .map(|t| t.trim().to_string())
            .unwrap_or_default()
    }
}

impl FrameSource for FfmpegSource {
    fn info(&self) -> &VideoInfo {
        &self.info
    }

    fn next_frame(&mut self) -> Result<Option<Frame>> {
        let Some(rgba) = self.read_frame()? else {
            return Ok(None);
        };
        let frame = Frame {
            index: self.index,
            width: self.info.width,
            height: self.info.height,
            rgba,
        };
        self.index += 1;
        Ok(Some(frame))
    }

    fn rewind(&mut self) -> Result<()> {
        // livephoto 只有两三秒，重启进程比实现 seek 更简单也更不容易出错。
        // 真需要 seek（进度条）时再换 `-ss`，见 TODO P8。
        self.spawn()
    }
}

impl Drop for FfmpegSource {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// 目标输出尺寸：等比缩到长边 `max_edge` 以内，宽高都取偶数。
///
/// 为什么强制偶数：yuv420p 的色度是 2x2 下采样，奇数尺寸的缩放/转换在部分
/// ffmpeg 构建上会报错或产生半像素偏移；同时 GPU 纹理上传也更喜欢偶数。
fn target_size((w, h): (u32, u32), max_edge: u32) -> (u32, u32) {
    let max_edge = max_edge.max(2);
    let longest = w.max(h).max(1);
    let scale = (f64::from(max_edge) / f64::from(longest)).min(1.0);
    let scale_axis = |v: u32| -> u32 {
        let scaled = (f64::from(v) * scale).round() as u32;
        (scaled.max(2)) & !1
    };
    (scale_axis(w), scale_axis(h))
}

/// ffmpeg 接受 `24`、`29.97` 这类写法；整数帧率不要带小数点。
fn format_fps(fps: f32) -> String {
    if (fps.fract()).abs() < f32::EPSILON {
        format!("{}", fps as u32)
    } else {
        format!("{fps:.3}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_size_keeps_aspect_and_caps_long_edge() {
        assert_eq!(target_size((720, 1280), 1280), (720, 1280));
        assert_eq!(target_size((1080, 1920), 1280), (720, 1280));
        assert_eq!(target_size((1920, 1080), 1280), (1280, 720));
    }

    #[test]
    fn target_size_never_upscales() {
        assert_eq!(target_size((64, 64), 1280), (64, 64));
    }

    #[test]
    fn target_size_is_even() {
        let (w, h) = target_size((403, 719), 400);
        assert_eq!((w % 2, h % 2), (0, 0));
        assert_eq!((w, h), (224, 400));
    }

    #[test]
    fn fps_formatting() {
        assert_eq!(format_fps(24.0), "24");
        assert_eq!(format_fps(29.97), "29.970");
    }
}
