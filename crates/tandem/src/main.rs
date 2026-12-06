//! Tandem desktop app.

mod app;
mod images;
mod platform;
mod style;

use gpui_kit::*;
use tandem_core::{Config, Core};

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_env("TANDEM_LOG").unwrap_or_else(|_| "warn".into()))
        .init();

    let data_dir = std::env::var_os("TANDEM_DATA_DIR")
        .map(Into::into)
        .or_else(Config::default_data_dir);
    let mut config = Config { data_dir, ..Config::default() };
    if std::env::var_os("TANDEM_NO_DISCOVERY").is_some() {
        config.enable_mdns = false;
        config.enable_udp = false;
    }
    let (core, events) = Core::start(config)?;
    if let Some(peer) = std::env::var("TANDEM_PEER").ok().and_then(|p| p.parse().ok()) {
        core.connect_to(peer, None);
    }

    gpui_kit::application().run(move |cx| {
        gpui_kit::init(cx);
        app::bind_keys(cx);
        let dark = matches!(cx.window_appearance(), WindowAppearance::Dark | WindowAppearance::VibrantDark);
        let style = style::Style::new(style::StyleKind::LiquidGlass, dark);
        cx.set_global(style.clone());

        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size(px(1180.), px(780.)), cx))),
            titlebar: Some(TitlebarOptions {
                title: Some("Tandem".into()),
                appears_transparent: true,
                traffic_light_position: Some(point(px(20.), px(22.))),
            }),
            window_background: style.window_background,
            window_min_size: Some(size(px(820.), px(520.))),
            app_id: Some("dev.tandem.Tandem".into()),
            ..Default::default()
        };
        let core = core.clone();
        gpui_kit::open_window(options, cx, move |window, cx| {
            cx.new(|cx| app::TandemApp::new(core, events, window, cx))
        })
        .expect("failed to open window");
        cx.activate(true);
    });
    Ok(())
}
