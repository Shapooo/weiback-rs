//! ffmpeg 可执行文件的定位。
//!
//! 设计原则：**只找“我们自己的那一份”**，绝不查 `PATH`。
//!
//! 理由：用户机器上可能装着另一个版本的 ffmpeg（甚至是个包装脚本），
//! 一旦用错，行为差异极难复现（少个解码器 / 参数不认 / 输出格式不同）。
//! 宁可明确报错，也不要“有时能播有时不能”。
//!
//! 查找顺序（先命中先用）：
//! 1. `WEIBACK_FFMPEG` 环境变量（开发/调试逃生口）
//! 2. `weiback-player/assets/ffmpeg/<os>-<arch>/ffmpeg[.exe]`（仅 debug 构建；
//!    `cargo run` 时不必手动拷贝二进制）
//! 3. 可执行文件同目录（Windows/Linux 安装包布局）
//! 4. macOS `.app/Contents/Resources/ffmpeg`
//! 5. `/usr/lib/weiback/ffmpeg`、`/usr/local/lib/weiback/ffmpeg`（Linux 包布局）

use std::path::{Path, PathBuf};

use crate::error::{Error, Result};

/// 命中的是第几条规则（用于日志与排障）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinarySource {
    /// `WEIBACK_FFMPEG` 环境变量。
    EnvOverride,
    /// 开发期 crate 内 assets。
    DevAssets,
    /// 与主程序同目录。
    BesideExe,
    /// macOS `.app/Contents/Resources`。
    MacBundle,
    /// 系统库目录（Linux 包布局）。
    SystemLib,
}

impl BinarySource {
    /// 便于日志输出。
    pub fn as_str(self) -> &'static str {
        match self {
            BinarySource::EnvOverride => "env:WEIBACK_FFMPEG",
            BinarySource::DevAssets => "dev-assets",
            BinarySource::BesideExe => "beside-exe",
            BinarySource::MacBundle => "mac-bundle",
            BinarySource::SystemLib => "system-lib",
        }
    }
}

/// 定位结果。
#[derive(Debug, Clone)]
pub struct FfmpegBinary {
    /// 二进制路径。
    pub path: PathBuf,
    /// 由哪条规则命中。
    pub source: BinarySource,
}

const FFMPEG_NAME: &str = if cfg!(windows) {
    "ffmpeg.exe"
} else {
    "ffmpeg"
};

/// 平台目录名，与 `assets/ffmpeg/<os>-<arch>/` 约定一致。
pub fn platform_key() -> String {
    format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
}

/// 按顺序列出**所有**候选路径（排障时直接打印给人看）。
pub fn candidates() -> Vec<(BinarySource, PathBuf)> {
    let mut out = Vec::new();

    if let Some(p) = std::env::var_os("WEIBACK_FFMPEG") {
        out.push((BinarySource::EnvOverride, PathBuf::from(p)));
    }

    // 只在 debug 构建里认源码树里的 assets：release 产物不应该依赖构建机路径。
    #[cfg(debug_assertions)]
    out.push((
        BinarySource::DevAssets,
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("assets/ffmpeg")
            .join(platform_key())
            .join(FFMPEG_NAME),
    ));

    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        out.push((BinarySource::BesideExe, dir.join(FFMPEG_NAME)));
        // .app/Contents/MacOS/weiback → ../Resources/ffmpeg
        out.push((
            BinarySource::MacBundle,
            dir.join("../Resources").join(FFMPEG_NAME),
        ));
    }

    #[cfg(unix)]
    for dir in ["/usr/lib/weiback", "/usr/local/lib/weiback"] {
        out.push((BinarySource::SystemLib, Path::new(dir).join(FFMPEG_NAME)));
    }

    out
}

/// 从候选列表里取第一个真实存在的文件。
fn pick(cands: Vec<(BinarySource, PathBuf)>) -> Option<FfmpegBinary> {
    cands
        .into_iter()
        .find(|(_, path)| path.is_file())
        .map(|(source, path)| FfmpegBinary { path, source })
}

/// 定位 ffmpeg；找不到时返回 [`Error::Locate`]，里面带上所有尝试过的路径。
pub fn locate_ffmpeg() -> Result<FfmpegBinary> {
    let cands = candidates();
    let tried = cands
        .iter()
        .map(|(src, p)| format!("{}={}", src.as_str(), p.display()))
        .collect::<Vec<_>>()
        .join("; ");

    let found = pick(cands).ok_or(Error::Locate { tried })?;
    tracing::debug!(
        "ffmpeg located: {} ({})",
        found.path.display(),
        found.source.as_str()
    );
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pick_returns_first_existing() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("nope/ffmpeg");
        let real = dir.path().join("ffmpeg");
        std::fs::write(&real, b"fake").unwrap();

        let found = pick(vec![
            (BinarySource::EnvOverride, missing.clone()),
            (BinarySource::BesideExe, real.clone()),
            (BinarySource::SystemLib, missing),
        ])
        .expect("second candidate exists");

        assert_eq!(found.path, real);
        assert_eq!(found.source, BinarySource::BesideExe);
    }

    #[test]
    fn pick_none_when_all_missing() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("ffmpeg");
        assert!(pick(vec![(BinarySource::BesideExe, missing)]).is_none());
    }

    #[test]
    fn platform_key_shape() {
        let key = platform_key();
        assert!(key.contains('-'), "platform key should be os-arch: {key}");
    }
}
