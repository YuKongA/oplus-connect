use super::*;

/// Production wiring is deliberately separate from window creation. A preview
/// or a test can exercise the real workers without starting the daemon or
/// resolving a user configuration path.
pub(super) struct AppServices {
    pub(super) devices: persisted::KnownDeviceWriter,
    pub(super) settings: settings::SettingsWriter,
    live: Option<DaemonUpdates>,
    _quit: Subscription,
}

// Polling, reconnecting and foreground dispatch share one owner. GPUI drops
// its Task on cancellation; Tokio JoinHandles would otherwise detach.
struct DaemonUpdates {
    poller: tokio::task::JoinHandle<()>,
    stream: tokio::task::JoinHandle<()>,
    _dispatch: Task<()>,
}

impl Drop for DaemonUpdates {
    fn drop(&mut self) {
        self.poller.abort();
        self.stream.abort();
    }
}

impl AppServices {
    pub(super) fn new(store: persisted::Store, cx: &mut Context<RootView>) -> Self {
        Self {
            devices: persisted::KnownDeviceWriter::new(&store),
            settings: settings::SettingsWriter::new(store, cx),
            live: None,
            _quit: cx.on_app_quit(|view, cx| {
                view.services.live = None;
                view.sessions.shutdown(&mut view.state.cast, cx);
                view.close_settings_controls(cx);
                view.flush_known_devices();
                view.services.devices.finish();
                view.services.settings.finish();
                async {}
            }),
        }
    }
}

pub(super) fn start(cx: &mut Context<RootView>) -> RootView {
    let store = persisted::Store::user();
    let mut state = AppState::new();
    (state.cast_audio, state.cast_input, state.cast_h265) = store.load_cast_settings();
    state.expand_cast_settings = store.load_expand_cast_settings();
    state.download_dir_setting = store.load_download_dir();
    state.notification_blocklist = store.load_notification_blocklist();
    state.daemon_starting = true;
    cast_settings::set_audio(state.cast_audio);
    cast_settings::set_h265(state.cast_h265);
    kms_settings::set_direction(store.load_kms_direction());

    let (tx, mut rx) = mpsc::channel::<AppEvent>(64);
    daemon::start_service(tx.clone(), state.download_dir_setting.clone());
    let mut services = AppServices::new(store.clone(), cx);
    let cache = TOKIO_RT.spawn_blocking(move || store.load_known_devices());
    let dispatch = cx.spawn(async move |this, app| {
        // Subscribe immediately, but restore offline devices before replaying
        // events so a slow cache read never overwrites a live connection.
        match cache.await {
            Ok(devices) if !devices.is_empty() => {
                if this
                    .update(app, |view, cx| {
                        view.state.restore_devices(devices);
                        cx.notify();
                    })
                    .is_err()
                {
                    return;
                }
            }
            Ok(_) => {}
            Err(error) => warn!("Device cache loader failed: {error}"),
        }
        while let Some(event) = rx.recv().await {
            if this
                .update(app, |view, cx| {
                    let changed = view.handle_app_event(event, cx);
                    view.flush_known_devices();
                    if changed {
                        cx.notify();
                    }
                })
                .is_err()
            {
                break;
            }
        }
    });
    services.live = Some(DaemonUpdates {
        poller: daemon::start_daemon_poller(tx.clone()),
        stream: daemon::start_event_stream_listener(tx),
        _dispatch: dispatch,
    });
    RootView::from_state(state, services, cx)
}
