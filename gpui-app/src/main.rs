mod app;
mod backend;
mod components;
mod config;
mod views;

use gpui_kit::AppContext;
use gpui_kit::component::Root;
use gpui_kit::component::scroll::ScrollbarMode;
use gpui_kit::component::theme::Theme;
use gpui_kit_assets::AllAssets;

fn main() {
    // 日志等级约定：error=后端/基础设施失败，warn=输入校验失败或未实现功能，
    // info=用户发起的关键操作已提交/完成，debug=状态流转与生命周期。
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
            backend::BackendStatus::Running { .. } => tracing::info!("backend running"),
            backend::BackendStatus::Error { message } => {
                tracing::error!("backend init failed: {message}")
            }
            backend::BackendStatus::Uninitialized => {}
        }

        // TODO(阶段 4)：任务/下载中关闭确认。gpui-pre 无窗口关闭 veto API
        //（点 X 直接关进程，做不了 Tauri 版 `onCloseRequested` 拦截），待框架支持。
        let window_options = gpui_kit::WindowOptions {
            window_bounds: Some(gpui_kit::WindowBounds::centered(
                gpui_kit::size(gpui_kit::px(1280.), gpui_kit::px(800.)),
                cx,
            )),
            ..Default::default()
        };

        cx.spawn(async move |cx| {
            cx.open_window(window_options, |window, cx| {
                let view = cx.new(|cx| {
                    app::WeibackApp::new(window, cx, init.status.clone())
                });
                let monitor = view.read(cx).task_monitor();
                if let Some(rx) = init.event_rx.take() {
                    backend::spawn_event_pump(
                        rx,
                        monitor.clone(),
                        window.window_handle(),
                        cx,
                    );
                }
                // 启动初始同步：开窗时已有进行中任务直接补进状态栏。
                backend::spawn_initial_sync(init.client.clone(), monitor.clone(), cx);
                // 完成行淡出：定时推进 opacity 并重渲染（无 fading 行时空转）。
                backend::spawn_fade_ticker(monitor, cx);
                cx.new(|cx| Root::new(view, window, cx))
            })
            .expect("failed to open window");
        })
        .detach();
    });
}
