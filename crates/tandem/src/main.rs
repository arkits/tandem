//! Tandem desktop app.

mod app;
mod assets;
mod chrome_signin;
mod desktop;
mod google_signin;
mod hub;
mod images;
mod platform;
mod settings;
mod style;
mod tray;
mod widgets;

use tandem_core::{Config, Core};

fn main() -> anyhow::Result<()> {
    let data_dir = std::env::var_os("TANDEM_DATA_DIR")
        .map(std::path::PathBuf::from)
        .or_else(Config::default_data_dir)
        .ok_or_else(|| anyhow::anyhow!("no data directory"))?;
    std::fs::create_dir_all(&data_dir)?;

    // Launched from Finder there's no terminal, so log to tandem.log instead.
    let filter = tracing_subscriber::EnvFilter::try_from_env("TANDEM_LOG")
        .unwrap_or_else(|_| "info,gpui=warn".into());
    let log_file = (!std::io::IsTerminal::is_terminal(&std::io::stderr()))
        .then(|| std::fs::File::create(data_dir.join("tandem.log")).ok())
        .flatten();
    match log_file {
        Some(f) => tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_ansi(false)
            .with_writer(std::sync::Mutex::new(f))
            .init(),
        None => tracing_subscriber::fmt().with_env_filter(filter).init(),
    }

    let prefs = settings::Settings::load(data_dir.join("settings.json"));

    let flags = std::sync::Arc::new(desktop::Flags::default());
    flags.set(&prefs);
    let mut config = Config {
        data_dir: Some(data_dir),
        name: prefs.device_name.clone(),
        desktop: Some(std::sync::Arc::new(desktop::MacDesktop::new(flags.clone()))),
        ..Config::default()
    };
    config.gm_fake = std::env::var_os("TANDEM_GM_FAKE").is_some();
    if std::env::var_os("TANDEM_NO_DISCOVERY").is_some() {
        config.enable_mdns = false;
        config.enable_udp = false;
    }
    let (core, events) = Core::start(config)?;
    if let Some(peer) = std::env::var("TANDEM_PEER")
        .ok()
        .and_then(|p| p.parse().ok())
    {
        core.connect_to(peer, None);
    }

    let application = gpui_kit::application().with_assets(assets::Assets);
    // Clicking the Dock icon with no windows open brings the main window back.
    application.on_reopen(app::open_main);
    application.run(move |cx| {
        gpui_kit::init(cx);
        cx.set_global(prefs);
        cx.set_global(settings::CoreHandle(core.clone()));
        cx.set_global(settings::DesktopFlags(flags.clone()));
        app::bind_keys(cx);
        platform::init_notifications();
        hub::start(events, cx);
        settings::apply(cx);
        tray::install(cx);
        app::open_main(cx);
    });
    Ok(())
}
