mod app;
mod components;
mod views;

use gpui_kit::AppContext;
use gpui_kit::component::Root;
use gpui_kit_assets::AllAssets;

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();

    // 注意：kit 默认的 `Assets` 只嵌入组件内部图标子集，
    // 侧边栏 Lucide 图标需要完整目录，用 `AllAssets`。
    let app = gpui_kit::application().with_assets(AllAssets);
    app.run(move |cx| {
        // 必须在任何 gpui-component 功能之前调用。
        gpui_kit::init(cx);

        let window_options = gpui_kit::WindowOptions {
            window_bounds: Some(gpui_kit::WindowBounds::centered(
                gpui_kit::size(gpui_kit::px(1280.), gpui_kit::px(800.)),
                cx,
            )),
            ..Default::default()
        };

        cx.spawn(async move |cx| {
            cx.open_window(window_options, |window, cx| {
                let view = cx.new(|cx| app::WeibackApp::new(window, cx));
                cx.new(|cx| Root::new(view, window, cx))
            })
            .expect("failed to open window");
        })
        .detach();
    });
}
