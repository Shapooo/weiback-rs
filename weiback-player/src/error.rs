//! 播放内核的错误类型。
//!
//! 四类错误分开，是为了让 UI 能给出不同的话术：
//! `Locate` → “没找到解码器”（可引导用户设置路径）；
//! `Probe` / `Decode` → “这个文件播不了”（大概率是归档损坏，可提示重下）；
//! `Io` → 磁盘/进程层面的意外。

use std::path::PathBuf;

/// 播放内核的统一错误类型。
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// 找不到可用的 ffmpeg。
    #[error("找不到可用的 ffmpeg（已尝试：{tried}）；可用 WEIBACK_FFMPEG 环境变量指定")]
    Locate { tried: String },

    /// 探测阶段（`ffmpeg -i`）失败或无法解析流信息。
    #[error("无法解析视频信息：{0}")]
    Probe(String),

    /// 解码阶段失败（子进程退出、帧长度不符等）。
    #[error("解码失败：{0}")]
    Decode(String),

    /// 磁盘上有这个文件，但**启动不了**。
    ///
    /// 最常见的原因是放了 shared 构建的 `ffmpeg.exe` 却没带同目录的
    /// `avcodec-XX.dll` / `avformat-XX.dll` 等。Windows 加载器只会给出一个
    /// “找不到模块”的码，不告诉你是哪个 —— 所以这里主动把提示补上。
    #[error("无法启动 ffmpeg（{path}）：{detail}")]
    Binary { path: PathBuf, detail: String },

    /// 文件/进程 IO 错误。
    #[error("IO 错误（{path}）：{source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

impl Error {
    pub(crate) fn io(path: impl Into<PathBuf>, source: std::io::Error) -> Self {
        Error::Io {
            path: path.into(),
            source,
        }
    }

    /// 把“启动子进程失败”翻译成能指导用户的错误。
    pub(crate) fn binary(path: impl Into<PathBuf>, source: &std::io::Error) -> Self {
        let mut detail = source.to_string();
        match source.raw_os_error() {
            // ERROR_MOD_NOT_FOUND
            Some(126) => detail.push_str(
                "；常见原因：这是 shared 构建，缺同目录的 avcodec-*.dll / avformat-*.dll（见 weiback-player/assets/ffmpeg/README.md）",
            ),
            // ERROR_BAD_EXE_FORMAT
            Some(193) => detail.push_str("；常见原因：架构不符或文件损坏"),
            _ => {}
        }
        Error::Binary {
            path: path.into(),
            detail,
        }
    }
}

/// 播放内核的 `Result` 别名。
pub type Result<T> = std::result::Result<T, Error>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binary_error_hints_missing_dlls() {
        // ERROR_MOD_NOT_FOUND：shared 构建缺 DLL 时 Windows 给的码
        let io = std::io::Error::from_raw_os_error(126);
        let msg = Error::binary("C:/x/ffmpeg.exe", &io).to_string();
        assert!(msg.contains("avcodec-*.dll"), "应提示缺少 DLL：{msg}");
        assert!(msg.contains("ffmpeg.exe"));
    }

    #[test]
    fn binary_error_passes_through_other_codes() {
        let io = std::io::Error::from_raw_os_error(2);
        let msg = Error::binary("C:/x/ffmpeg.exe", &io).to_string();
        assert!(!msg.contains("avcodec"), "不该乱猜原因：{msg}");
    }
}
