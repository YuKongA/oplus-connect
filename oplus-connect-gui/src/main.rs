use gpui_kit::*;
use oplus_connect_gui::assets::LocalAssets;
use oplus_connect_gui::tray::TrayCommand;
use tracing::{info, warn};
use tracing_subscriber::Layer as _;
use tracing_subscriber::layer::SubscriberExt as _;
use tracing_subscriber::util::SubscriberInitExt as _;

#[cfg(target_os = "macos")]
#[derive(Clone, PartialEq, Action)]
#[action(namespace = oplus_connect, no_json)]
struct Quit;

fn main() {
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

    let (tray_tx, mut tray_rx) = tokio::sync::mpsc::unbounded_channel();
    let reopen_tx = tray_tx.clone();

    let app = gpui_kit::application()
        .with_quit_mode(QuitMode::Explicit)
        .with_assets(LocalAssets::new());
    app.on_reopen(move |_cx| {
        let _ = reopen_tx.send(TrayCommand::ShowMainWindow);
    });
    app.run(move |cx: &mut App| {
        gpui_kit::init(cx);
        oplus_connect_gui::theme::Theme::init(cx);

        let (locale, locale_updates) = oplus_connect_gui::i18n::init(cx);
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
        oplus_connect_gui::tray::start(tray_tx, locale, locale_updates);

        let startup = oplus_connect_gui::open_main_window(cx, None);
        cx.spawn(async move |app| {
            // Keep the root alive while the main window is closed to the tray.
            let (mut window, root) = match startup.await {
                Ok(opened) => opened,
                Err(error) => {
                    warn!("cannot open main window: {error:#}");
                    app.update(|cx| cx.quit());
                    return;
                }
            };
            app.update(|cx| cx.activate(true));

            while let Some(command) = tray_rx.recv().await {
                if matches!(command, TrayCommand::Quit) {
                    app.update(|cx| cx.quit());
                    break;
                }
                let toggle = matches!(command, TrayCommand::ToggleMainWindow);
                let existing = app.update(|cx| {
                    window.update(cx, |_, window, _| {
                        if toggle && window.is_visible() {
                            window.remove_window();
                            false
                        } else {
                            window.activate_window();
                            true
                        }
                    })
                });
                let activate = match existing {
                    Ok(activate) => activate,
                    Err(_) => {
                        let opening = app.update(|cx| {
                            oplus_connect_gui::open_main_window(cx, Some(root.clone()))
                        });
                        match opening.await {
                            Ok((opened, _)) => {
                                window = opened;
                                true
                            }
                            Err(error) => {
                                warn!("cannot reopen main window: {error:#}");
                                false
                            }
                        }
                    }
                };
                if activate {
                    app.update(|cx| cx.activate(true));
                }
            }
        })
        .detach();
    });

    info!("OPLUS CONNECT GUI exiting, shutting down in-process daemon...");
    oplus_connect_gui::shutdown_in_process_daemon();
}
