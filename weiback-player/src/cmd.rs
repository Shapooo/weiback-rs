//! 构造 ffmpeg 命令的公共入口。
//!
//! 两个容易漏掉、但漏了就会出问题的细节集中在这里：
//!
//! 1. **`-nostdin`**：ffmpeg 默认会读 stdin。GUI 进程里 stdin 可能是个奇怪的句柄，
//!    ffmpeg 有可能卡在读入上。显式关掉，顺便避免它把我们的输入当交互命令。
//! 2. **Windows 上的 `CREATE_NO_WINDOW`**：GUI 程序（`windows_subsystem = "windows"`）
//!    拉起控制台程序时，系统会**弹一个黑色控制台窗口**再关掉。用户看到的就是
//!    “点一下 live 图，闪了一下黑框”。必须带这个创建标志。

use std::path::Path;
use std::process::{Command, Stdio};

/// 构造一个 ffmpeg 命令：stdin 关闭、不弹窗。
pub(crate) fn ffmpeg_command(bin: &Path) -> Command {
    let mut cmd = Command::new(bin);
    cmd.stdin(Stdio::null());
    cmd.arg("-nostdin").arg("-hide_banner");

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        /// 不创建控制台窗口。
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    cmd
}
