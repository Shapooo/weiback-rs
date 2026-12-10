//! 手工验证小工具：不需要 UI 就能确认“解码器 + 探测 + 帧流”这条链是通的。
//!
//! ```bash
//! # 先把 ffmpeg 放进 weiback-player/assets/ffmpeg/<os>-<arch>/
//! cargo run -p weiback-player --example probe -- "C:/path/to/clip.mov"
//! ```
//!
//! 输出包含：命中的 ffmpeg 路径、探测到的规格、逐帧字节数一致性，以及
//! “取完一次完整播放”的耗时 —— 用来判断解码速度是否够（应远快于实时）。

use std::time::Instant;

use weiback_player::{FfmpegSource, FrameSource, SourceOptions, locate_ffmpeg, probe::probe_file};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let Some(input) = std::env::args().nth(1) else {
        eprintln!("用法：probe <视频文件>");
        std::process::exit(2);
    };

    let bin = locate_ffmpeg()?;
    println!(
        "ffmpeg: {}（命中规则 {}）",
        bin.path.display(),
        bin.source.as_str()
    );

    let probe = probe_file(&bin.path, input.as_ref())?;
    println!(
        "探测: {}x{} rotation={} duration={:?} oriented={:?}",
        probe.width,
        probe.height,
        probe.rotation,
        probe.duration,
        probe.oriented()
    );

    let opts = SourceOptions::default();
    let started = Instant::now();
    let mut source = FfmpegSource::open(&input, opts)?;
    let info = *source.info();
    println!(
        "输出: {}x{} @ {}fps（每帧 {} 字节，frame_period={:?}）",
        info.width,
        info.height,
        info.fps,
        info.frame_len(),
        info.frame_period()
    );

    let mut count = 0u64;
    let mut bytes = 0usize;
    while let Some(frame) = source.next_frame()? {
        assert_eq!(frame.rgba().len(), info.frame_len(), "帧长度应恒定");
        bytes += frame.rgba().len();
        count += 1;
    }
    let elapsed = started.elapsed();

    println!(
        "共 {} 帧 / {:.2} MiB，总耗时 {:?}（实时播放需 {:?}）",
        count,
        bytes as f64 / (1024.0 * 1024.0),
        elapsed,
        info.frame_period() * count as u32
    );
    if elapsed > info.frame_period() * count as u32 {
        println!("警告：解码慢于实时，UI 侧会掉帧（考虑降低 max_edge 或 fps）");
    }
    Ok(())
}
