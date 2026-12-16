mod acl;
mod app;
mod backend;
mod close_guard;
mod components;
mod config;
mod media;
mod nav;
mod prefs;
mod runtime;
mod ui_bridge;
mod views;

use gpui_kit::AppContext;
use gpui_kit::component::Root;
use gpui_kit::component::scroll::ScrollbarMode;
use gpui_kit::component::theme::Theme;
use gpui_kit_assets::AllAssets;

gpui_kit::actions!(weiback, [Quit]);

/// X11 窗口图标 + 应用归组：macOS/Windows 走包与 exe 图标，
/// `WindowOptions::icon` 仅 X11 生效，其它平台编译掉解码开销。
#[cfg(target_os = "linux")]
fn window_icon() -> Option<std::sync::Arc<image::RgbaImage>> {
    let bytes = include_bytes!("../assets/icons/icon.png");
    image::load_from_memory(bytes)
        .ok()
        .map(|img| std::sync::Arc::new(img.to_rgba8()))
}

fn main() {
    // 日志等级约定：error=后端/基础设施失败，warn=输入校验失败或可恢复异常
    //（降级启动、需重启才生效的变更），info=用户发起的关键操作已提交/完成，
    // debug=状态流转与生命周期。
    // 默认：第三方依赖只收 warn（含 gpui 自身），weiback 与本程序（weiback_gpui）
    // 走 info；可用 RUST_LOG 覆盖（如 RUST_LOG=debug）。
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "warn,weiback=info,weiback_gpui=info".into()),
        )
        .init();

    // 注意：kit 默认的 `Assets` 只嵌入组件内部图标子集，
    // 侧边栏 Lucide 图标需要完整目录，用 `AllAssets`。
    let app = gpui_kit::application().with_assets(AllAssets);
    app.run(move |cx| {
        // 必须在任何 gpui-component 功能之前调用。
        gpui_kit::init(cx);
        // 滚动条常显（默认只在滚动时淡入淡出）。
        Theme::set_scrollbar_mode(ScrollbarMode::Scrolling, cx);

        // 后端 Actor 初始化：失败只记状态，UI 仍可打开（各视图调用时再上屏错误）。
        let mut init = backend::init_backend(cx);
        match &init.status {
            backend::BackendStatus::Running => tracing::info!("backend running"),
            backend::BackendStatus::Crashed => tracing::error!("backend crashed"),
            backend::BackendStatus::Error { message } => {
                tracing::error!("backend init failed: {message}")
            }
        }

        // 关闭拦截：空闲直接退，有 pending 任务/下载先弹确认框
        //（对标 Tauri 版 `App.tsx` 的 `onCloseRequested`）。
        cx.bind_keys([
            #[cfg(target_os = "macos")]
            gpui_kit::KeyBinding::new("cmd-q", Quit, None),
            #[cfg(not(target_os = "macos"))]
            gpui_kit::KeyBinding::new("alt-f4", Quit, None),
        ]);
        cx.on_action(|_: &Quit, cx: &mut gpui_kit::App| {
            let pending = cx
                .try_global::<close_guard::CloseGuard>()
                .is_some_and(|g| g.has_pending(cx));
            if !pending {
                cx.quit();
            } else if let Some(handle) = cx.active_window() {
                let _ = handle.update(cx, |_, window, cx| {
                    close_guard::open_close_confirm(window, cx);
                });
            }
        });

        // 单窗口：最后一个窗口关闭即退出（有 pending 时前面已被 veto 拦下）。
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();

        // `mut` 只在 linux 分支里用到。
        #[cfg_attr(not(target_os = "linux"), allow(unused_mut))]
        let mut window_options = gpui_kit::WindowOptions {
            window_bounds: Some(gpui_kit::WindowBounds::centered(
                None,
                gpui_kit::size(gpui_kit::px(1280.), gpui_kit::px(800.)),
                cx,
            )),
            ..Default::default()
        };
        #[cfg(target_os = "linux")]
        {
            window_options.icon = window_icon();
            window_options.app_id = Some("com.weiback.app".to_string());
        }

        cx.spawn(async move |cx| {
            cx.open_window(window_options, move |window, cx| {
                let view = cx.new(|cx| app::WeibackApp::new(window, cx));
                let monitor = view.read(cx).task_monitor();
                // 关闭 veto：同步判 pending，忙则弹框并返回 false（同步回调内不能 await）。
                close_guard::init_close_guard(cx, monitor.clone());
                window.on_window_should_close(cx, |window, cx| {
                    let pending =
                        cx.read_global(|g: &close_guard::CloseGuard, cx| g.has_pending(cx));
                    if !pending {
                        return true;
                    }
                    close_guard::open_close_confirm(window, cx);
                    false
                });
                if let Some(rx) = init.event_rx.take() {
                    ui_bridge::spawn_event_pump(rx, monitor.clone(), window.window_handle(), cx);
                }
                // 启动初始同步：开窗时已有进行中任务直接补进状态栏。
                ui_bridge::spawn_initial_sync(init.client.clone(), monitor.clone(), cx);
                // 完成行淡出：定时推进 opacity 并重渲染（无 fading 行时空转）。
                ui_bridge::spawn_fade_ticker(monitor, cx);
                cx.new(|cx| Root::new(view, window, cx))
            })
            .await
            .expect("failed to open window");
        })
        .detach();
    });
}
