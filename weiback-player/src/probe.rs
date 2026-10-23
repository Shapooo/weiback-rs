//! 流信息探测：只为了拿到三样东西 —— 尺寸、旋转、时长。
//!
//! 为什么不用 ffprobe：那意味着再分发一个可执行文件（体积翻倍），而我们需要的
//! 信息在 `ffmpeg -i` 打到 stderr 的“Stream #0:0: Video: ...”这行里全都有。
//! 代价是要写文本解析 —— 但 ffmpeg 的这行输出十几年没变过，且解析逻辑可以单测
//! （不需要真的二进制），所以这个取舍划算。
//!
//! 另一个容易忽略的点：**display matrix（旋转）**。手机拍的视频常常是
//! “1920x1080 + 旋转 90°”，实际显示应是 1080x1920。ffmpeg 解码时会按元数据
//! 自动旋转，于是输出尺寸与我们探测到的原始尺寸**互换**。不处理的话，
//! 竖屏 live 图会被压扁成横的。

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use crate::cmd::ffmpeg_command;
use crate::error::{Error, Result};

/// `ffmpeg -i` 探测结果（原始规格，未做任何缩放决策）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Probe {
    /// 编码尺寸的宽（未考虑旋转）。
    pub width: u32,
    /// 编码尺寸的高（未考虑旋转）。
    pub height: u32,
    /// 显示旋转角，已归一化到 `[0, 360)`。
    pub rotation: i32,
    /// 时长；`Duration: N/A` 或解析不到时为 `None`。
    pub duration: Option<Duration>,
}

impl Probe {
    /// 旋转是否交换横竖（90° / 270°）。
    pub fn swaps_axes(&self) -> bool {
        self.rotation.rem_euclid(180) == 90
    }

    /// 摆正之后的显示尺寸。
    pub fn oriented(&self) -> (u32, u32) {
        if self.swaps_axes() {
            (self.height, self.width)
        } else {
            (self.width, self.height)
        }
    }
}

/// 跑一次 `ffmpeg -i <input>` 并解析 stderr。
///
/// 注意：这个命令**注定失败**（没给输出文件，ffmpeg 打印完信息就以非零码退出），
/// 所以这里不看退出码，只看 stderr 里的流信息。
pub fn probe_file(bin: &Path, input: &Path) -> Result<Probe> {
    // 先自己判存在：否则 ffmpeg 的报错要靠解析 stderr 才能看懂，
    // 而 UI 更需要一句“文件不在了”（存量归档被删/移动是很常见的情况）。
    if !input.is_file() {
        return Err(Error::io(
            input,
            std::io::Error::new(std::io::ErrorKind::NotFound, "视频文件不存在"),
        ));
    }

    let output = ffmpeg_command(bin)
        .arg("-i")
        .arg(input)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| Error::binary(bin, &e))?;

    let stderr = String::from_utf8_lossy(&output.stderr);
    parse_probe(&stderr)
}

/// 解析 `ffmpeg -i` 的 stderr 文本。
pub fn parse_probe(stderr: &str) -> Result<Probe> {
    let line = stderr
        .lines()
        .find(|l| l.contains("Video:"))
        .ok_or_else(|| Error::Probe(snippet(stderr, "未找到视频流")))?;

    let (width, height) =
        find_dims(line).ok_or_else(|| Error::Probe(snippet(line, "无法解析视频尺寸")))?;

    if width < 16 || height < 16 || width > 16384 || height > 16384 {
        return Err(Error::Probe(format!("尺寸不合理：{width}x{height}")));
    }

    Ok(Probe {
        width,
        height,
        rotation: find_rotation(stderr),
        duration: find_duration(stderr),
    })
}

/// 截断文本，避免把整段 ffmpeg 输出塞进错误信息。
fn snippet(text: &str, prefix: &str) -> String {
    let tail: String = text.chars().take(240).collect();
    format!("{prefix}：{tail}")
}

/// 在 `123x456` 这种片段里取宽高。
///
/// 不能简单用 `split('x')`：同一行里还有 `(avc1 / 0x31637661)` 这类十六进制串，
/// 以及 `SAR 1:1 DAR 9:16`。所以要求 **两侧都是 2~5 位十进制数字**，
/// 且数值在一个合理范围内（排除 `0x31637661` 这类）。
fn find_dims(text: &str) -> Option<(u32, u32)> {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if !bytes[i].is_ascii_digit() {
            i += 1;
            continue;
        }
        let w_start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        let w_digits = i - w_start;
        if !(2..=5).contains(&w_digits) || i >= bytes.len() || bytes[i] != b'x' {
            continue;
        }
        let h_start = i + 1;
        let mut j = h_start;
        while j < bytes.len() && bytes[j].is_ascii_digit() {
            j += 1;
        }
        let h_digits = j - h_start;
        if !(2..=5).contains(&h_digits) {
            continue;
        }
        let (Ok(w), Ok(h)) = (
            text[w_start..i].parse::<u32>(),
            text[h_start..j].parse::<u32>(),
        ) else {
            continue;
        };
        if (16..=16384).contains(&w) && (16..=16384).contains(&h) {
            return Some((w, h));
        }
        i = j;
    }
    None
}

/// 取显示旋转角。
///
/// 新版 ffmpeg 打在 side data 里：`displaymatrix: rotation of -90.00 degrees`；
/// 老版本/某些封装是 `rotate          : 90`。两种都认。
fn find_rotation(stderr: &str) -> i32 {
    if let Some(pos) = stderr.find("rotation of ")
        && let Some(deg) = parse_leading_f32(&stderr[pos + "rotation of ".len()..])
    {
        return normalize_degrees(deg);
    }
    for line in stderr.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        if key.trim() == "rotate"
            && let Ok(deg) = value.trim().parse::<f32>()
        {
            return normalize_degrees(deg);
        }
    }
    0
}

/// 从字符串开头读一个浮点数（`-90.00 degrees` → `-90.0`）。
fn parse_leading_f32(text: &str) -> Option<f32> {
    let mut end = 0;
    for (idx, ch) in text.char_indices() {
        if ch.is_ascii_digit() || ch == '-' || ch == '+' || ch == '.' {
            end = idx + ch.len_utf8();
        } else {
            break;
        }
    }
    text[..end].parse::<f32>().ok()
}

/// 归一化到 `[0, 360)`，并对齐到 90 的倍数。
fn normalize_degrees(deg: f32) -> i32 {
    let quadrant = (deg / 90.0).round() as i32;
    quadrant.rem_euclid(4) * 90
}

/// 取时长（`Duration: 00:00:02.44, start: ...`）。
fn find_duration(stderr: &str) -> Option<Duration> {
    let rest = stderr.split("Duration: ").nth(1)?;
    let token = rest.split(',').next()?.trim();
    parse_hms(token)
}

/// 解析 `HH:MM:SS.ss`。
fn parse_hms(token: &str) -> Option<Duration> {
    let mut parts = token.split(':');
    let h: f64 = parts.next()?.parse().ok()?;
    let m: f64 = parts.next()?.parse().ok()?;
    let s: f64 = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    let secs = h * 3600.0 + m * 60.0 + s;
    (secs.is_finite() && secs >= 0.0).then(|| Duration::from_secs_f64(secs))
}

#[cfg(test)]
mod tests {
    use super::*;

    const PORTRAIT: &str = r#"Input #0, mov,mp4,m4a,3gp,3g2,mj2, from 'clip.mov':
  Metadata:
    major_brand     : qt
  Duration: 00:00:02.44, start: 0.000000, bitrate: 3755 kb/s
  Stream #0:0[0x1](und): Video: h264 (High) (avc1 / 0x31637661), yuv420p(tv, bt709, progressive), 720x1280 [SAR 1:1 DAR 9:16], 3569 kb/s, 30 fps, 30 tbr, 15360 tbn (default)
  Stream #0:1[0x2](und): Audio: aac (LC) (mp4a / 0x6134706D), 44100 Hz, stereo, fltp, 64 kb/s (default)
"#;

    #[test]
    fn parses_size_duration() {
        let p = parse_probe(PORTRAIT).unwrap();
        assert_eq!((p.width, p.height), (720, 1280));
        assert_eq!(p.rotation, 0);
        assert_eq!(p.duration, Some(Duration::from_secs_f64(2.44)));
        assert_eq!(p.oriented(), (720, 1280));
    }

    #[test]
    fn ignores_hex_codec_tags() {
        // 0x31637661 两侧不是“2~5 位十进制”，不能被误判成尺寸。
        assert_eq!(find_dims("(avc1 / 0x31637661), yuv420p"), None);
        assert_eq!(
            find_dims("1080x1920 [SAR 1:1 DAR 9:16]"),
            Some((1080, 1920))
        );
    }

    #[test]
    fn rotation_swaps_axes() {
        let with_rotation =
            format!("{PORTRAIT}    Side data:\n      displaymatrix: rotation of -90.00 degrees\n");
        let p = parse_probe(&with_rotation).unwrap();
        assert_eq!(p.rotation, 270);
        assert!(p.swaps_axes());
        assert_eq!(p.oriented(), (1280, 720));
    }

    #[test]
    fn rotation_legacy_tag() {
        let text = format!("{PORTRAIT}    rotate          : 90\n");
        assert_eq!(parse_probe(&text).unwrap().rotation, 90);
    }

    #[test]
    fn duration_na_is_none() {
        let text =
            "  Duration: N/A, start: 0.000000, bitrate: N/A\n  Stream #0:0: Video: h264, 640x480\n";
        assert_eq!(parse_probe(text).unwrap().duration, None);
    }

    #[test]
    fn no_video_stream_is_an_error() {
        let text = "Input #0, mp3:\n  Stream #0:0: Audio: mp3, 44100 Hz\n";
        assert!(matches!(parse_probe(text), Err(Error::Probe(_))));
    }
}
