//! 后端接入层的错误类型。
//!
//! 取代原先"所有错误都压成 `String`"的做法：调用方需要区分"后端停了"、
//! "超时"、"panic" 和"业务错误"，因为处置方式完全不同（重试 / 提示重启 /
//! 展示原始错误）。`Display` 直接面向用户。

use std::fmt;

pub type BackendResult<T> = Result<T, BackendError>;

#[derive(Debug)]
pub enum BackendError {
    /// 通道关闭：actor 已退出（应用正在退出，或初始化失败）。
    Stopped,
    /// 单次操作超过其超时预算。`&'static str` 是操作名。
    Timeout(&'static str),
    /// 串行车道操作执行中 panic，已被 actor 捕获；`Core` 内部状态可能不一致，需重启。
    Crashed(&'static str),
    /// 并行（隔离）车道操作执行中 panic，已被捕获；与 `Core` 可变状态共享无关，
    /// 后端整体仍可用，不需要重启。
    Panicked(&'static str),
    /// `Core` 返回的业务错误（网络、数据库、解析……）。配置落盘失败也走这条
    /// （`weiback::error::Error::ConfigError`），因为处置方式相同：把原文给用户看。
    Backend(weiback::error::Error),
    /// 回包类型与请求不符（内部契约被破坏，正常不会发生）。
    Protocol,
}

impl fmt::Display for BackendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Stopped => write!(f, "后端已停止"),
            Self::Timeout(op) => write!(f, "后端操作超时（{op}）"),
            Self::Crashed(op) => write!(f, "{op} 执行时后端崩溃，请重启应用"),
            Self::Panicked(op) => write!(f, "{op} 执行时发生内部错误"),
            Self::Backend(e) => write!(f, "{e}"),
            Self::Protocol => write!(f, "后端返回了非预期的结果类型"),
        }
    }
}

impl std::error::Error for BackendError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Backend(e) => Some(e),
            _ => None,
        }
    }
}

impl From<weiback::error::Error> for BackendError {
    fn from(e: weiback::error::Error) -> Self {
        Self::Backend(e)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 显示文本是给用户看的：三种"非业务"错误必须能自查原因。
    #[test]
    fn display_is_self_describing() {
        assert_eq!(BackendError::Stopped.to_string(), "后端已停止");
        assert!(
            BackendError::Timeout("QueryPosts")
                .to_string()
                .contains("QueryPosts")
        );
        assert!(
            BackendError::Crashed("QueryPosts")
                .to_string()
                .contains("重启")
        );
        let panicked = BackendError::Panicked("GetPictureBlob").to_string();
        assert!(panicked.contains("GetPictureBlob"));
        assert!(panicked.contains("内部错误"));
        assert!(!panicked.contains("重启"));
        assert_eq!(
            BackendError::Protocol.to_string(),
            "后端返回了非预期的结果类型"
        );
    }
}
