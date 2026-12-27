use gpui_kit::*;
use oplus_connect_gui::assets::LocalAssets;
use oplus_connect_gui::tray::TrayCommand;
use tracing::info;
use tracing_subscriber::Layer as _;
use tracing_subscriber::layer::SubscriberExt as _;
use tracing_subscriber::util::SubscriberInitExt as _;

#[cfg(target_os = "macos")]
#[derive(Clone, PartialEq, Action)]
#[action(namespace = oplus_connect, no_json)]
struct Quit;

fn main() {
    #[cfg(target_os = "linux")]
    oplus_connect_gui::file_clipboard::run_clipboard_worker_if_requested();
    let level = oplus_connect_daemon::log_level_from_env();
    // Keep OPLUS_CONNECT_LOG=debug/trace focused on our crates instead of
    // dumping thousands of naga/wgpu shader compilation debug lines.
    let filter = tracing_subscriber::filter::Targets::new()
        .with_default(level.min(tracing_subscriber::filter::LevelFilter::INFO))
        .with_target("oplus_connect_daemon", level)
        .with_target("oplus_connect_gui", level);
    tracing_subscriber::registry()
        .with(tracing_subscriber::fmt::layer().with_filter(filter))
        .init();
    info!("Starting OPLUS CONNECT GUI (GPUI Kit)");

    let (tray_tx, tray_rx) = tokio::sync::mpsc::unbounded_channel();
    let reopen_tx = tray_tx.clone();

    let app = gpui_kit::application()
        .with_quit_mode(QuitMode::Explicit)
        .with_assets(LocalAssets::new());
    app.on_reopen(move |_cx| {
        let _ = reopen_tx.send(TrayCommand::ShowMainWindow);
    });
    app.run(move |cx: &mut App| {
        gpui_kit::init(cx);
        let (locale, locale_updates) = oplus_connect_gui::i18n::init(cx);
        oplus_connect_gui::theme::Theme::init(cx);
        #[cfg(target_os = "macos")]
        {
            cx.on_action(|_: &Quit, cx| cx.quit());
            cx.bind_keys([KeyBinding::new("cmd-q", Quit, None)]);
            cx.set_menus(vec![Menu {
                name: locale.text("app.title").into(),
                items: vec![MenuItem::action(locale.text("tray.quit"), Quit)],
                disabled: false,
            }]);
        }
        oplus_connect_gui::tray::start(tray_tx.clone(), locale, locale_updates);

        oplus_connect_gui::run_windows(cx, tray_tx, tray_rx);
    });
    info!("OPLUS CONNECT GUI exiting, shutting down in-process daemon...");
    oplus_connect_gui::shutdown_in_process_daemon();
}
