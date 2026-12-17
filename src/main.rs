//! Lilac 桌面应用入口：初始化 Tokio 运行时、加载 gpui-kit 资源并打开主窗口。

// Windows release 构建为 GUI 程序，不弹出控制台窗口。
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use gpui_kit::*;
use lilac::{app::LilacApp, assets::LilacAssets, runtime};

fn main() {
    let hardening = lilac_mem::harden_process();
    let _ = tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .try_init();
    tracing::debug!(?hardening, "user-mode process hardening applied");
    runtime::init();
    let app = gpui_kit::application().with_assets(LilacAssets);
    app.run(move |cx| {
        gpui_kit::init(cx);

        let bounds = Bounds::centered(None, size(px(1360.), px(860.)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions {
                title: Some("Lilac".into()),
                appears_transparent: false,
                traffic_light_position: None,
            }),
            window_min_size: Some(size(px(1024.), px(660.))),
            app_id: Some("lilac".into()),
            ..Default::default()
        };

        gpui_kit::open_window(options, cx, |window, cx| {
            cx.new(|cx| LilacApp::new(window, cx))
        })
        .detach_and_log_err(cx);
    });
}
