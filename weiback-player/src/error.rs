//! 播放内核的错误类型。
//!
//! 四类错误分开，是为了让 UI 能给出不同的话术：
//! `Locate` → “没找到解码器”（可引导用户设置路径）；
//! `Probe` / `Decode` → “这个文件播不了”（大概率是归档损坏，可提示重下）；
//! `Io` → 磁盘/进程层面的意外。
//!
//! # 为什么还有 [`Failure`]
//!
//! [`Error`] 是**构造期**的错误：`open()` 把它同步还给调用方，类型信息完整。
//! 播放中途的失败发生在解码线程里，调用方只能事后去问，这时再交出 `Error`
//! 就得处理跨线程所有权。所以内核把它压成 [`Failure`]（分类 + 现成文案）：
//! UI 按 [`FailureKind`] 选话术，日志拿 [`Failure::message`] 原文。
//!
//! 两层是同一 taxonomy，不会出现“启动失败有分类、中途失败只剩字符串”。

use std::path::PathBuf;

/// 播放内核的统一错误类型。
///
/// `#[non_exhaustive]`：新增一类失败（比如 DRM、编解码器缺失）时，
/// 调用方的 `match` 不会被判为穷尽，也就不会因为内核加错误类型而编译失败。
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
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

/// 失败的分类 —— 给 UI 选话术用的稳定维度。
///
/// 分类刻意只保留“用户会看到不同处理方式”的粒度：要不要引导用户配解码器
/// （[`Locate`](Self::Locate) / [`Binary`](Self::Binary)）、要不要提示文件坏了
/// （[`Probe`](Self::Probe) / [`Decode`](Self::Decode)）、还是别的意外
/// （[`Io`](Self::Io)）。
///
/// `#[non_exhaustive]`：以后细化分类时，UI 已有的 `_` 分支继续成立。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum FailureKind {
    /// 找不到可用的解码器。
    Locate,
    /// 探测阶段失败（读不出流信息）。
    Probe,
    /// 解码阶段失败（进程退出、帧不完整等）。
    Decode,
    /// 解码器存在但启动不了（缺 DLL、架构不符）。
    Binary,
    /// 文件/进程层面的 IO 意外。
    Io,
}

/// 播放中途失败的快照：分类 + 一句话原文。
///
/// 由 [`Player::failure`](crate::Player::failure) 交出，也可以从构造期的
/// [`Error`] 转换而来（`Failure::from(&err)`），这样“打开失败”和“播到一半失败”
/// 在 UI 侧走同一条文案路径。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    kind: FailureKind,
    message: String,
}

impl Failure {
    /// 失败分类（决定 UI 话术）。
    pub fn kind(&self) -> FailureKind {
        self.kind
    }

    /// 错误原文（给日志、或作为兜底文案）。
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl From<&Error> for Failure {
    fn from(error: &Error) -> Self {
        let kind = match error {
            Error::Locate { .. } => FailureKind::Locate,
            Error::Probe(_) => FailureKind::Probe,
            Error::Decode(_) => FailureKind::Decode,
            Error::Binary { .. } => FailureKind::Binary,
            Error::Io { .. } => FailureKind::Io,
        };
        Self {
            kind,
            message: error.to_string(),
        }
    }
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        Self::from(&error)
    }
}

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

    #[test]
    fn failure_maps_kind_and_keeps_message() {
        let f = Failure::from(&Error::Decode("半帧".into()));
        assert_eq!(f.kind(), FailureKind::Decode);
        assert_eq!(f.message(), "解码失败：半帧");

        let f = Failure::from(Error::Locate {
            tried: "env:WEIBACK_FFMPEG=/nope".into(),
        });
        assert_eq!(f.kind(), FailureKind::Locate, "UI 要靠它提示装解码器");
    }
}
