//! Windows 可执行图标：把 `assets/icons/icon.ico` 嵌进 exe，
//! 任务栏/标题栏/资源管理器即显示 logo。非 Windows 平台无操作。
#[cfg(windows)]
fn main() {
    if let Err(e) = winresource::WindowsResource::new()
        .set_icon("assets/icons/icon.ico")
        .compile()
    {
        eprintln!("icon resource compile failed: {e:#}");
        std::process::exit(1);
    }
}

#[cfg(not(windows))]
fn main() {}
