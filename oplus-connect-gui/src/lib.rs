pub mod assets;
pub mod cast_input;
pub mod cast_media;
pub mod cast_session;
pub mod cast_settings;
pub mod client;
mod diagnostic;
pub mod expand_cast_media;
pub mod expand_cast_session;
pub mod file_clipboard;
pub mod i18n;
pub mod icons;
pub mod kms_capture;
pub mod kms_input;
pub mod kms_session;
pub mod kms_settings;
mod output_geometry;
mod persisted;
mod settings;
pub mod state;
pub mod theme;
pub mod tray;
pub mod views;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod webrtc_net;

rust_i18n::i18n!("locales", fallback = "en");

/// Version shown in the title bar and settings.
pub const APP_VERSION: &str = concat!("v", env!("CARGO_PKG_VERSION"));

use client::DaemonClient;
use gpui_kit::*;
use i18n::{Locale, Message, tr};
use state::*;
use std::sync::LazyLock;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::net::UnixStream;
use tokio::runtime::Runtime;
use tokio::sync::mpsc;
use tracing::{info, warn};

pub static TOKIO_RT: LazyLock<Runtime> = LazyLock::new(|| {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("Failed to initialize Tokio runtime")
});

static IN_PROCESS_DAEMON: std::sync::LazyLock<
    tokio::sync::Mutex<Option<oplus_connect_daemon::DaemonHandle>>,
> = std::sync::LazyLock::new(|| tokio::sync::Mutex::new(None));

pub fn shutdown_in_process_daemon() {
    TOKIO_RT.block_on(async {
        tokio::join!(
            cast_session::shutdown(),
            kms_session::shutdown(),
            expand_cast_session::shutdown()
        );
        let mut handle = IN_PROCESS_DAEMON.lock().await;
        if let Some(h) = handle.take() {
            info!("Dropping in-process daemon handle and waiting for server cleanup...");
            drop(h);
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
    });
}

/// Opens or reattaches the main window without dropping active sharing sessions.
pub fn open_main_window(
    cx: &mut App,
    root: Option<Entity<RootView>>,
) -> Task<anyhow::Result<(AnyWindowHandle, Entity<RootView>)>> {
    let bounds = Bounds::centered(None, size(px(920.0), px(600.0)), cx);
    let traffic_light_position = {
        #[cfg(target_os = "macos")]
        {
            use views::components::{PAGE_HEADER_HEIGHT_PX, SIDEBAR_PADDING_X_PX};
            const MACOS_TRAFFIC_LIGHT_HEIGHT_PX: f32 = 14.0;
            Some(point(
                px(SIDEBAR_PADDING_X_PX * 2.0),
                px((PAGE_HEADER_HEIGHT_PX - MACOS_TRAFFIC_LIGHT_HEIGHT_PX) / 2.0),
            ))
        }
        #[cfg(not(target_os = "macos"))]
        {
            None
        }
    };
    let window_options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        window_min_size: Some(size(px(820.0), px(560.0))),
        window_decorations: (!cfg!(target_os = "macos")).then_some(WindowDecorations::Client),
        window_background: if cfg!(target_os = "linux") {
            WindowBackgroundAppearance::Transparent
        } else {
            WindowBackgroundAppearance::Opaque
        },
        app_id: Some("oplus-connect".into()),
        titlebar: Some(TitlebarOptions {
            title: Some(Locale::current(cx).text("app.title").into()),
            appears_transparent: true,
            traffic_light_position,
        }),
        focus: true,
        show: true,
        ..Default::default()
    };
    gpui_kit::open_window(window_options, cx, move |window, cx| {
        let entity = root.unwrap_or_else(|| cx.new(RootView::new));
        entity.update(cx, |view, cx| {
            window.focus(&view.focus_handle, cx);
            cx.observe_window_appearance(window, |_, window, cx| {
                theme::Theme::sync_for_window(window, cx);
                window.refresh();
            })
            .detach();
        });
        entity
    })
}

pub struct RootView {
    pub state: AppState,
    title_locale: Locale,
    focus_handle: FocusHandle,
    approval_modal: views::confirm_modal::ConfirmModal,
    active_toast: Option<(u64, Message)>,
    last_toast: Option<Message>,
    toast_generation: u64,
    toast_task: Option<Task<()>>,
    pub kms: kms_session::KmsViewState,
    kms_session: Option<kms_session::KmsSessionHandle>,
    pub expand_cast: expand_cast_session::ExpandCastViewState,
    expand_cast_session: Option<expand_cast_session::ExpandCastSessionHandle>,
    share_started_at: Option<Instant>,
    poll_guard: PollGuard,
    download_dir_sync: DownloadDirSync,
    known_device_writer: persisted::KnownDeviceWriter,
    _known_devices_quit: Subscription,
    cast_session: Option<cast_session::CastSessionHandle>,
    cast_window: Option<WindowHandle<views::cast_window::CastWindow>>,
    cast_frame_size: (u32, u32),
    cast_input: Option<cast_session::InputSender>,
    // Dropping the subscription would stop observing closes.
    _cast_window_closed: Option<Subscription>,
    settings_window: Option<settings::SettingsWindow>,
    settings_writer: settings::SettingsWriter,
    _settings_quit: Subscription,
}

// Poll faster until /status proves the daemon is serving.
const STARTUP_POLL_INTERVAL: Duration = Duration::from_millis(400);
const STEADY_POLL_INTERVAL: Duration = Duration::from_secs(2);
// 25 × 400 ms ≈ 10 s without a single successful /status reply.
const STARTUP_MAX_ATTEMPTS: u8 = 25;
// A transient IPC failure is not evidence that an established daemon stopped.
const DAEMON_MAX_CONSECUTIVE_FAILURES: u8 = 3;
const DOWNLOAD_DIR_MAX_RETRIES: u8 = 3;

#[derive(Default)]
struct DownloadDirSync {
    generation: u64,
    in_flight: bool,
    synced: bool,
    synced_at: Option<Instant>,
    retries_remaining: u8,
}

impl DownloadDirSync {
    fn arm_retries(&mut self) {
        self.synced = false;
        self.retries_remaining = DOWNLOAD_DIR_MAX_RETRIES;
    }

    fn begin(&mut self, now: Instant) -> u64 {
        self.generation = self.generation.wrapping_add(1);
        self.in_flight = true;
        self.synced_at = Some(now);
        self.generation
    }

    /// Returns `true` if `generation` is still the latest request.
    fn finish(&mut self, generation: u64, succeeded: bool, now: Instant) -> bool {
        if self.generation != generation {
            return false;
        }
        self.in_flight = false;
        self.synced_at = Some(now);
        if succeeded {
            self.synced = true;
            self.retries_remaining = 0;
        } else {
            self.synced = false;
            self.retries_remaining = self.retries_remaining.saturating_sub(1);
        }
        true
    }

    fn needs_push(&self) -> bool {
        !self.synced
    }

    fn should_retry(&self) -> bool {
        !self.in_flight && self.retries_remaining > 0
    }

    fn accepts_poll(&self, requested_at: Instant) -> bool {
        !self.in_flight
            && self
                .synced_at
                .is_none_or(|synced_at| requested_at > synced_at)
    }
}

#[derive(Default)]
struct PollGuard {
    consecutive_status_failures: u8,
}

impl PollGuard {
    // None means that this observation is inconclusive.
    fn observe_status(&mut self, running: Option<bool>) -> Option<bool> {
        match running {
            Some(running) => {
                self.consecutive_status_failures = 0;
                Some(running)
            }
            None => {
                self.consecutive_status_failures =
                    self.consecutive_status_failures.saturating_add(1);
                (self.consecutive_status_failures >= DAEMON_MAX_CONSECUTIVE_FAILURES)
                    .then_some(false)
            }
        }
    }
}

// A request begun before a share started can contain an older device list, even
// if its response arrives after a device-initiated share request was handled.
fn current_device_snapshot(
    devices: Result<Vec<DeviceInfo>, String>,
    requested_at: Instant,
    share_started_at: Option<Instant>,
) -> Option<Vec<DeviceInfo>> {
    devices
        .ok()
        .filter(|_| share_started_at.is_none_or(|started_at| requested_at > started_at))
}

fn device_missing(devices: &[DeviceInfo], device_id: &str) -> bool {
    !devices
        .iter()
        .any(|device| device.device_id.eq_ignore_ascii_case(device_id) && device.is_connected)
}

impl RootView {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let (tx, mut rx) = mpsc::channel::<AppEvent>(64);
        let saved_download_dir = persisted::load_download_dir();

        // Start the embedded daemon; only /status proves it is ready.
        {
            let tx = tx.clone();
            let initial_download_dir = saved_download_dir.clone();
            TOKIO_RT.spawn(async move {
                let daemon_state = oplus_connect_daemon::state::AppState::new();
                if let Some(dir) = initial_download_dir
                    && let Err(error) = daemon_state
                        .file_share
                        .set_download_dir(Some(std::path::PathBuf::from(dir)))
                {
                    warn!("Ignoring persisted download directory: {error}");
                }
                let result = match oplus_connect_daemon::start_daemon_service(daemon_state).await {
                    Ok(Some(handle)) => {
                        *IN_PROCESS_DAEMON.lock().await = Some(handle);
                        Ok(())
                    }
                    // Another daemon instance already owns the runtime directory.
                    Ok(None) => Ok(()),
                    Err(error) => Err(error.to_string()),
                };
                let _ = tx.send(AppEvent::DaemonStartup(result)).await;
            });
        }

        let mut state = AppState::new();
        let (cast_audio, cast_input, cast_h265) = persisted::load_cast_settings();
        state.cast_audio = cast_audio;
        state.cast_input = cast_input;
        state.cast_h265 = cast_h265;
        state.expand_cast_settings = persisted::load_expand_cast_settings();
        cast_settings::set_audio(cast_audio);
        cast_settings::set_input(cast_input);
        cast_settings::set_h265(cast_h265);
        kms_settings::set_direction(persisted::load_kms_direction());
        state.download_dir_setting = saved_download_dir;
        let settings_writer = settings::SettingsWriter::new(cx);
        state.daemon_starting = true;
        let mut view = Self {
            state,
            title_locale: Locale::current(cx),
            focus_handle: cx.focus_handle(),
            approval_modal: Default::default(),
            active_toast: None,
            last_toast: None,
            toast_generation: 0,
            toast_task: None,
            kms: kms_session::KmsViewState::default(),
            kms_session: None,
            expand_cast: expand_cast_session::ExpandCastViewState::default(),
            expand_cast_session: None,
            share_started_at: None,
            poll_guard: PollGuard::default(),
            download_dir_sync: DownloadDirSync::default(),
            known_device_writer: persisted::KnownDeviceWriter::new(),
            _known_devices_quit: cx.on_app_quit(|view, cx| {
                view.flush_known_devices(cx);
                view.known_device_writer.finish();
                async {}
            }),
            cast_session: None,
            cast_window: None,
            cast_frame_size: (0, 0),
            cast_input: None,
            _cast_window_closed: None,
            settings_window: None,
            settings_writer,
            _settings_quit: cx.on_app_quit(|view, cx| {
                view.close_settings_controls(cx);
                view.settings_writer.finish();
                async {}
            }),
        };
        // The cast window carries the app's own close button, so closing it
        // must end the cast instead of leaving a session with no picture.
        let weak = cx.entity().downgrade();
        view._cast_window_closed = Some(cx.on_window_closed(move |app, window_id| {
            // Closing the cast window from inside a RootView update re-enters
            // the same entity borrow, so react on the next effect instead.
            let weak = weak.clone();
            app.defer(move |app| {
                let _ = weak.update(app, |view, cx| {
                    if view
                        .settings_window
                        .as_ref()
                        .is_some_and(|s| s.id == window_id)
                    {
                        view.close_settings_controls(cx);
                    }
                    if view.cast_window.map(|handle| handle.window_id()) == Some(window_id) {
                        view.cast_window = None;
                        view.stop_cast_session();
                        cx.notify();
                    }
                });
            });
        }));

        let cache = TOKIO_RT.spawn_blocking(persisted::load_known_devices);
        cx.spawn(async move |this, app| {
            // Producers subscribe immediately; replay their queued events only
            // after restoring the offline cache so it cannot overwrite a live peer.
            match cache.await {
                Ok(devices) if !devices.is_empty() => {
                    if this
                        .update(app, |view, cx| {
                            view.state.known_devices = devices;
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
                        view.flush_known_devices(cx);
                        if changed {
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();

        Self::start_daemon_poller(tx.clone());
        Self::start_event_stream_listener(tx);

        view
    }

    pub fn focus_root(&self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus_handle, cx);
    }

    pub fn close_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.state.language_menu_open = false;
        self.state.settings_open = false;
        self.focus_root(window, cx);
        cx.notify();
    }

    pub fn toggle_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.state.settings_open = !self.state.settings_open;
        self.state.language_menu_open = false;
        self.state.clear_confirm();
        self.focus_root(window, cx);
        cx.notify();
    }

    pub fn start_kms(&mut self, device_id: String, cx: &mut Context<Self>) {
        if self.kms.active()
            || self.expand_cast.active()
            || self.state.cast.active()
            || !self.state.known_devices.iter().any(|device| {
                device.device_id == device_id && device.is_connected && device.kms_capable()
            })
        {
            return;
        }
        self.share_started_at = Some(Instant::now());
        let generation = self.kms.generation.wrapping_add(1);
        self.kms = kms_session::KmsViewState {
            device_id: device_id.clone(),
            generation,
            phase: kms_session::KmsPhase::Preparing,
            detail: "session.kms.permission".into(),
        };
        let (tx, mut rx) = mpsc::channel(16);
        self.kms_session = Some(kms_session::start(device_id, tx));
        cx.spawn(async move |this, app| {
            while let Some(event) = rx.recv().await {
                if this
                    .update(app, |view, cx| {
                        use kms_session::{KmsEvent, KmsPhase};
                        if view.kms.generation != generation || !view.kms.active() {
                            return;
                        }
                        if view.kms.phase == KmsPhase::Stopping
                            && !matches!(event, KmsEvent::Closed | KmsEvent::Error(_))
                        {
                            return;
                        }
                        match event {
                            KmsEvent::Phase(phase) => {
                                view.kms.phase = phase;
                                view.kms.detail = match phase {
                                    KmsPhase::Waiting => "session.kms.waiting",
                                    KmsPhase::Armed => "session.kms.armed",
                                    KmsPhase::Sharing => "session.kms.sharing",
                                    _ => "session.kms.preparing",
                                }
                                .into();
                            }
                            KmsEvent::Closed => {
                                view.kms_session = None;
                                view.kms.phase = KmsPhase::Idle;
                                view.kms.detail = "session.kms.stopped".into();
                            }
                            KmsEvent::Error(error) => {
                                view.kms_session = None;
                                view.kms.phase = KmsPhase::Failed;
                                view.kms.detail = error.clone();
                                view.state.set_toast(error);
                            }
                        }
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        cx.notify();
    }

    pub fn stop_kms(&mut self, cx: &mut Context<Self>) {
        if let Some(session) = &self.kms_session {
            session.stop();
            self.kms.phase = kms_session::KmsPhase::Stopping;
            self.kms.detail = "session.kms.stopping".into();
            cx.notify();
        }
    }
    pub fn start_expand_cast(&mut self, device_id: String, mode: u8, cx: &mut Context<Self>) {
        self.start_expand_cast_with_mode(device_id, Some(mode), cx);
    }

    fn start_expand_cast_with_mode(
        &mut self,
        device_id: String,
        mode: Option<u8>,
        cx: &mut Context<Self>,
    ) {
        if self.expand_cast.active()
            || self.kms.active()
            || self.state.cast.active()
            || !self.state.known_devices.iter().any(|device| {
                device.device_id == device_id
                    && device.is_connected
                    && device.kind() == DeviceKind::Tablet
            })
        {
            return;
        }
        self.share_started_at = Some(Instant::now());
        let generation = self.expand_cast.generation.wrapping_add(1);
        self.expand_cast = expand_cast_session::ExpandCastViewState {
            device_id: device_id.clone(),
            mode,
            generation,
            phase: expand_cast_session::ExpandCastPhase::Preparing,
            detail: match mode {
                Some(1) => "session.screen.preparing_extend",
                Some(2) => "session.screen.preparing_mirror",
                _ => "session.screen.preparing",
            }
            .into(),
            width: 2016,
            height: 1344,
        };
        let (tx, mut rx) = mpsc::channel(16);
        self.expand_cast_session = Some(expand_cast_session::start(
            device_id,
            tx,
            self.state.expand_cast_settings,
            mode,
        ));
        cx.spawn(async move |this, app| {
            while let Some(event) = rx.recv().await {
                if this
                    .update(app, |view, cx| {
                        use expand_cast_session::{ExpandCastEvent, ExpandCastPhase};
                        if view.expand_cast.generation != generation || !view.expand_cast.active() {
                            return;
                        }
                        if view.expand_cast.phase == ExpandCastPhase::Stopping
                            && !matches!(event, ExpandCastEvent::Closed | ExpandCastEvent::Error(_))
                        {
                            return;
                        }
                        match event {
                            ExpandCastEvent::Phase(phase) => {
                                view.expand_cast.phase = phase;
                                view.expand_cast.detail = match (phase, view.expand_cast.mode) {
                                    (ExpandCastPhase::WaitingForTablet, Some(1)) => {
                                        "session.screen.waiting_extend"
                                    }
                                    (ExpandCastPhase::WaitingForTablet, Some(2)) => {
                                        "session.screen.waiting_mirror"
                                    }
                                    (ExpandCastPhase::WaitingForTablet, _) => {
                                        "session.screen.waiting"
                                    }
                                    (ExpandCastPhase::Streaming, Some(1)) => {
                                        "session.screen.streaming_extend"
                                    }
                                    (ExpandCastPhase::Streaming, Some(2)) => {
                                        "session.screen.streaming_mirror"
                                    }
                                    (ExpandCastPhase::Streaming, _) => "session.screen.streaming",
                                    (ExpandCastPhase::Stopping, _) => "session.screen.stopping",
                                    _ => "session.screen.preparing",
                                }
                                .into();
                            }
                            ExpandCastEvent::Resolution(w, h) => {
                                view.expand_cast.width = w;
                                view.expand_cast.height = h;
                            }
                            ExpandCastEvent::Closed => {
                                view.expand_cast_session = None;
                                view.expand_cast.phase = ExpandCastPhase::Idle;
                                view.expand_cast.detail = "session.screen.stopped".into();
                            }
                            ExpandCastEvent::Error(error) => {
                                view.expand_cast_session = None;
                                view.expand_cast.phase = ExpandCastPhase::Failed;
                                view.expand_cast.detail = error.clone();
                                view.state.set_toast(error);
                            }
                        }
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        cx.notify();
    }

    pub fn stop_expand_cast(&mut self, cx: &mut Context<Self>) {
        if let Some(session) = &self.expand_cast_session {
            session.stop();
            self.expand_cast.phase = expand_cast_session::ExpandCastPhase::Stopping;
            self.expand_cast.detail = "session.screen.stopping".into();
            cx.notify();
        }
    }

    pub fn start_cast(&mut self, device_id: String, cx: &mut Context<Self>) {
        if self.state.cast.active()
            || self.kms.active()
            || self.expand_cast.active()
            || !self.state.known_devices.iter().any(|device| {
                device.device_id == device_id
                    && device.is_connected
                    && device.kind() == DeviceKind::Phone
            })
        {
            return;
        }
        let generation = self.state.cast.generation.wrapping_add(1);
        self.state.cast = CastViewState {
            device_id: device_id.clone(),
            generation,
            phase: CastPhase::Probing,
            detail: "session.cast.probing".into(),
        };
        let (tx, mut rx) = mpsc::channel(16);
        let (frame_tx, mut frame_rx) = cast_media::frame_channel();
        let (session, input) = cast_session::start(device_id, tx, frame_tx);
        self.cast_input = Some(input);
        self.cast_session = Some(session);
        cx.spawn(async move |this, app| {
            while let Some(event) = rx.recv().await {
                if this
                    .update(app, |view, cx| {
                        if view.handle_app_event(AppEvent::CastChanged { generation, event }, cx) {
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        cx.spawn(async move |this, app| {
            while let Some(frame) = frame_rx.recv().await {
                match this.update(app, |view, cx| {
                    view.present_cast_frame(generation, frame, cx)
                }) {
                    // The frame channel retains only the newest frame while the
                    // window opens. Await here so this session opens one window.
                    Ok(Some(opening)) => opening.await,
                    Ok(None) => {}
                    Err(_) => break,
                }
            }
        })
        .detach();
        cx.notify();
    }

    /// Paint the newest decoded frame in the cast window, opening it on the
    /// first frame so the window appears only when there is something to show.
    fn present_cast_frame(
        &mut self,
        generation: u64,
        frame: crate::cast_media::VideoFrame,
        cx: &mut Context<Self>,
    ) -> Option<Task<()>> {
        if !self.state.cast.accepts_frames(generation) || self.cast_session.is_none() {
            return None;
        }
        let (width, height) = (frame.width, frame.height);
        let resized = self.cast_frame_size != (width, height);
        if let Some(handle) = self.cast_window {
            let updated = handle.update(cx, |view, window, cx| {
                if resized {
                    let visible = window
                        .display(cx)
                        .or_else(|| cx.primary_display())
                        .map(|display| display.visible_bounds().size);
                    window.resize(cast_window_size(width, height, visible));
                }
                view.set_frame(frame, window, cx);
            });
            if updated.is_ok() {
                self.cast_frame_size = (width, height);
                return None;
            }
            // A user-closed window must not be recreated before its deferred
            // close notification arrives.
            self.cast_window = None;
            self.stop_cast_session();
            return None;
        }
        let options = self.cast_window_options(width, height, cx);
        let input = self.cast_input.clone();
        let opening = cx.open_window(options, move |_window, cx| {
            cx.new(|cx| views::cast_window::CastWindow::new(input, cx))
        });
        Some(cx.spawn(async move |this, app| {
            let cast = match opening.await {
                Ok(cast) => cast,
                Err(error) => {
                    tracing::warn!("cannot open cast window: {error:#}");
                    return;
                }
            };
            let attached = this.update(app, |view, cx| {
                if !view.state.cast.accepts_frames(generation) || view.cast_session.is_none() {
                    return false;
                }
                let input_enabled = view.state.cast_input;
                if cast
                    .update(cx, |view, window, cx| {
                        view.set_input_enabled(input_enabled);
                        view.set_frame(frame, window, cx);
                    })
                    .is_err()
                {
                    view.stop_cast_session();
                    return false;
                }
                view.cast_window = Some(cast);
                view.cast_frame_size = (width, height);
                true
            });
            if !matches!(attached, Ok(true)) {
                let _ = cast.update(app, |_, window, _| window.remove_window());
            }
        }))
    }

    fn cast_window_options(
        &self,
        width: u32,
        height: u32,
        cx: &mut Context<Self>,
    ) -> WindowOptions {
        // The titlebar and navigation bar are drawn inside the window, so the
        // window is that much taller than the picture; otherwise `Contain`
        // letterboxes it. Clamp against the display's visible bounds so macOS
        // does not shrink height independently of width and introduce sidebars.
        let visible = cx
            .primary_display()
            .map(|display| display.visible_bounds().size);
        let bounds = Bounds::centered(None, cast_window_size(width, height, visible), cx);
        let traffic_light_position = {
            #[cfg(target_os = "macos")]
            {
                const MACOS_TRAFFIC_LIGHT_HEIGHT_PX: f32 = 14.0;
                Some(point(
                    px(14.0),
                    px(
                        (views::cast_window::CAST_TOP_BAR_HEIGHT - MACOS_TRAFFIC_LIGHT_HEIGHT_PX)
                            / 2.0,
                    ),
                ))
            }
            #[cfg(not(target_os = "macos"))]
            {
                None
            }
        };
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_decorations: (!cfg!(target_os = "macos")).then_some(WindowDecorations::Client),
            window_background: WindowBackgroundAppearance::Transparent,
            app_id: Some("oplus-connect-cast".into()),
            titlebar: Some(TitlebarOptions {
                title: Some(Locale::current(cx).text("app.cast_title").into()),
                appears_transparent: true,
                traffic_light_position,
            }),
            focus: true,
            show: true,
            ..Default::default()
        }
    }

    fn close_cast_window(&mut self, cx: &mut Context<Self>) {
        if let Some(handle) = self.cast_window.take() {
            let _ = handle.update(cx, |_, window, _| window.remove_window());
        }
    }

    /// Persist and apply a cast switch from the settings page.
    pub fn set_cast_audio(&mut self, enabled: bool) {
        self.state.cast_audio = enabled;
        cast_settings::set_audio(enabled);
        self.save_cast_preferences();
    }

    pub fn set_cast_input(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if let Some(handle) = self.cast_window {
            let _ = handle.update(cx, |view, _, _| view.set_input_enabled(enabled));
        }
        self.state.cast_input = enabled;
        cast_settings::set_input(enabled);
        self.save_cast_preferences();
    }

    pub fn set_cast_h265(&mut self, enabled: bool) {
        self.state.cast_h265 = enabled;
        cast_settings::set_h265(enabled);
        self.save_cast_preferences();
    }

    pub fn stop_cast(&mut self, cx: &mut Context<Self>) {
        self.stop_cast_session();
        self.close_cast_window(cx);
    }

    fn stop_cast_session(&mut self) {
        self.cast_input = None;
        if let Some(session) = &self.cast_session {
            session.stop();
            self.state.cast.phase = CastPhase::Stopping;
            self.state.cast.detail = "session.cast.stopping".into();
        }
    }

    fn start_daemon_poller(tx: mpsc::Sender<AppEvent>) {
        let client = DaemonClient::new();

        TOKIO_RT.spawn(async move {
            loop {
                let devices_requested_at = Instant::now();
                let status = client.get_status().await.map_err(|e| e.to_string());
                let reachable = status.is_ok();
                let mut devices = client.get_devices().await.map_err(|e| e.to_string());
                let mut remote = client.get_remote_device().await.map_err(|e| e.to_string());
                let mut discovered_devices = if reachable {
                    client
                        .get_discovered_devices()
                        .await
                        .map_err(|e| e.to_string())
                } else {
                    Err("daemon unavailable".to_string())
                };
                let file_transfers = if reachable {
                    client.get_file_transfers().await.map_err(|e| e.to_string())
                } else {
                    Err("daemon unavailable".to_string())
                };
                if devices.as_ref().is_ok_and(|list| !list.is_empty())
                    || matches!(remote, Ok(Some(_)))
                    || discovered_devices
                        .as_ref()
                        .is_ok_and(|list| !list.is_empty())
                {
                    let Ok(local) =
                        tokio::task::spawn_blocking(state::LocalDeviceInfo::discover).await
                    else {
                        warn!("Device identity lookup failed");
                        continue;
                    };
                    if let Ok(list) = &mut devices {
                        list.retain_mut(|d| local.sanitize_device(d));
                    }
                    if let Ok(details) = &mut remote {
                        local.sanitize_remote(details);
                    }
                    if let Ok(list) = &mut discovered_devices {
                        list.retain(|d| local.sanitize_discovered(d));
                    }
                }

                if tx
                    .send(AppEvent::DaemonPolled(Box::new(DaemonPollSnapshot {
                        status,
                        devices,
                        devices_requested_at,
                        remote,
                        discovered_devices,
                        file_transfers,
                    })))
                    .await
                    .is_err()
                {
                    break;
                }

                let interval = if reachable {
                    STEADY_POLL_INTERVAL
                } else {
                    STARTUP_POLL_INTERVAL
                };
                tokio::time::sleep(interval).await;
            }
        });
    }

    async fn requested_device(id: &str, kind: DeviceKind) -> Option<DeviceInfo> {
        let mut peer = DaemonClient::new()
            .get_devices()
            .await
            .ok()?
            .into_iter()
            .find(|d| d.is_connected && d.kind() == kind && d.device_id.eq_ignore_ascii_case(id))?;
        let local = tokio::task::spawn_blocking(state::LocalDeviceInfo::discover)
            .await
            .ok()?;
        local.sanitize_device(&mut peer).then_some(peer)
    }

    fn start_event_stream_listener(tx: mpsc::Sender<AppEvent>) {
        TOKIO_RT.spawn(async move {
            let mut warned = false;
            let mut icons = icons::NotificationIcons::default();
            loop {
                if tx.is_closed() {
                    return;
                }
                let Some(socket_path) = DaemonClient::event_socket_path() else {
                    if !warned {
                        warned = true;
                        warn!("No private daemon IPC directory; retrying in 3s...");
                    }
                    tokio::time::sleep(Duration::from_secs(3)).await;
                    continue;
                };
                match UnixStream::connect(&socket_path).await {
                    Ok(stream) => {
                        info!("Connected to IPC event stream at {:?}", socket_path);
                        let reader = BufReader::new(stream);
                        let mut lines = reader.lines();

                        loop {
                            let line = tokio::select! {
                                _ = tx.closed() => return,
                                line = lines.next_line() => line,
                            };
                            let Ok(Some(line)) = line else { break };
                            let trimmed = line.trim();
                            if trimmed.is_empty() {
                                continue;
                            }

                            if let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed) {
                                let event = if val.get("event").and_then(|event| event.as_str())
                                    == Some("tablet_share_request")
                                {
                                    let Some(id) = val
                                        .get("device_id")
                                        .and_then(|id| id.as_str())
                                        .filter(|id| !id.is_empty())
                                    else {
                                        continue;
                                    };
                                    let Some(mode @ 0..=2) =
                                        val.get("mode").and_then(|mode| mode.as_u64())
                                    else {
                                        continue;
                                    };
                                    let Some(device) =
                                        Self::requested_device(id, DeviceKind::Tablet).await
                                    else {
                                        continue;
                                    };
                                    AppEvent::TabletShareRequest {
                                        device,
                                        mode: mode as u8,
                                    }
                                } else if val.get("event").and_then(|event| event.as_str())
                                    == Some("phone_cast_request")
                                {
                                    let Some(id) = val
                                        .get("device_id")
                                        .and_then(|id| id.as_str())
                                        .filter(|id| !id.is_empty())
                                    else {
                                        continue;
                                    };
                                    let Some(device) =
                                        Self::requested_device(id, DeviceKind::Phone).await
                                    else {
                                        continue;
                                    };
                                    AppEvent::PhoneCastRequest { device }
                                } else if val.get("event").and_then(|event| event.as_str())
                                    == Some("discovered_devices_updated")
                                {
                                    let Some(mut list) = val
                                        .get("data")
                                        .and_then(|data| data.get("devices"))
                                        .and_then(|devices| {
                                            serde_json::from_value::<Vec<DiscoveredDevice>>(
                                                devices.clone(),
                                            )
                                            .ok()
                                        })
                                    else {
                                        continue;
                                    };
                                    if !list.is_empty() {
                                        let Ok(local) = tokio::task::spawn_blocking(
                                            state::LocalDeviceInfo::discover,
                                        )
                                        .await
                                        else {
                                            continue;
                                        };
                                        list.retain(|d| local.sanitize_discovered(d));
                                    }
                                    AppEvent::DiscoveredDevices(list)
                                } else if val.get("event").and_then(|event| event.as_str())
                                    == Some("notification_callback")
                                {
                                    let Some(data) = val.get("data") else {
                                        continue;
                                    };
                                    let icon = data["icon"].as_str().and_then(|encoded| {
                                        let image = icons.decode(encoded);
                                        if image.is_none() {
                                            warn!(
                                                "Invalid notification icon ({} bytes base64)",
                                                encoded.len()
                                            );
                                        }
                                        image
                                    });
                                    // Decode before enqueue, on the ordered background stream:
                                    // neither source buffers nor late icon jobs reach the UI.
                                    AppEvent::Notification(NotificationRecord {
                                        id: uuid::Uuid::new_v4().to_string().into(),
                                        key: data["key"].as_str().unwrap_or_default().into(),
                                        label: data["label"].as_str().unwrap_or_default().into(),
                                        title: data["title"].as_str().unwrap_or_default().into(),
                                        content: data["content"]
                                            .as_str()
                                            .unwrap_or_default()
                                            .into(),
                                        icon,
                                        timestamp: chrono::Local::now(),
                                    })
                                } else {
                                    AppEvent::IpcMessage(val)
                                };
                                if tx.send(event).await.is_err() {
                                    return;
                                }
                            }
                        }
                        // Expirations can be lost across a stream outage.
                        if tx.send(AppEvent::EventStreamDisconnected).await.is_err() {
                            return;
                        }
                    }
                    Err(err) => {
                        warn!("Cannot connect to event stream: {}. Retrying in 3s...", err);
                    }
                }
                tokio::time::sleep(Duration::from_secs(3)).await;
            }
        });
    }

    fn flush_known_devices(&mut self, _cx: &mut Context<Self>) {
        if self.state.known_devices_dirty
            && self.known_device_writer.submit(&self.state.known_devices)
        {
            self.state.known_devices_dirty = false;
        }
    }

    pub fn forget_device(&mut self, device_id: String, cx: &mut Context<Self>) {
        let before = self.state.known_devices.len();
        self.state
            .known_devices
            .retain(|device| !device.device_id.eq_ignore_ascii_case(&device_id));
        if self.state.known_devices.len() == before {
            return;
        }
        self.state.known_devices_dirty = true;
        self.flush_known_devices(cx);
        self.state.set_toast("device.forgotten");
        cx.notify();
    }

    pub fn trigger_device_discovery(&mut self, cx: &mut Context<Self>) {
        if self.state.discovery_refreshing {
            return;
        }
        self.state.discovery_refreshing = true;
        self.state.set_toast("devices.scanning");
        cx.notify();
        cx.spawn(async move |this, app| {
            let result = DaemonClient::new().trigger_discovery().await;
            if let Err(error) = result {
                let _ = this.update(app, |view, cx| {
                    view.state.discovery_refreshing = false;
                    view.state.set_toast(Message::with_detail(
                        "devices.scan_failed",
                        error.to_string(),
                    ));
                    cx.notify();
                });
                return;
            }
            app.background_executor()
                .timer(Duration::from_millis(1200))
                .await;
            let _ = this.update(app, |view, cx| {
                view.state.discovery_refreshing = false;
                cx.notify();
            });
        })
        .detach();
    }

    fn preferred_connected_device_id(&self) -> Option<String> {
        self.state
            .resolved_file_transfer_target()
            .map(|d| d.device_id.clone())
    }

    pub fn send_paths_to_device(
        &mut self,
        device_id: Option<String>,
        paths: Vec<std::path::PathBuf>,
        cleanup_after_send: bool,
        cx: &mut Context<Self>,
    ) {
        if paths.is_empty() {
            return;
        }
        let target_device = device_id.or_else(|| self.preferred_connected_device_id());
        if target_device.is_none() {
            if cleanup_after_send {
                for path in &paths {
                    let _ = std::fs::remove_file(path);
                }
            }
            self.state.set_toast("file_share.connect_first");
            cx.notify();
            return;
        }

        let count = paths.len();
        let cleanup_paths = if cleanup_after_send {
            paths.clone()
        } else {
            Vec::new()
        };
        cx.spawn(async move |this, app| {
            let client = DaemonClient::new();
            let result = client
                .send_files(target_device.as_deref(), &paths, cleanup_after_send)
                .await;
            if result.is_err() && !cleanup_paths.is_empty() {
                for path in cleanup_paths {
                    let _ = std::fs::remove_file(path);
                }
            }
            let _ = this.update(app, |view, cx| {
                let locale = Locale::current(cx);
                match result {
                    Ok(_) => {
                        if count == 1 {
                            view.state.set_toast("file_share.sending_one");
                        } else {
                            view.state.set_toast(tr!(
                                locale,
                                "file_share.sending_many",
                                count = count
                            ));
                        }
                    }
                    Err(error) => {
                        view.state.set_toast(Message::with_detail(
                            "file_share.send_failed",
                            error.to_string(),
                        ));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn pick_and_send_files(
        &mut self,
        device_id: String,
        directories: bool,
        cx: &mut Context<Self>,
    ) {
        let locale = Locale::current(cx);
        let prompt = locale.text(if directories {
            "file_share.pick_folder_prompt"
        } else {
            "file_share.pick_files_prompt"
        });
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: !directories,
            directories,
            multiple: true,
            prompt: Some(prompt.into()),
        });
        cx.spawn(async move |this, app| {
            let picked = receiver.await;
            let _ = this.update(app, |view, cx| match picked {
                Ok(Ok(Some(paths))) if !paths.is_empty() => {
                    view.send_paths_to_device(Some(device_id), paths, false, cx);
                }
                Ok(Ok(_)) => {}
                Ok(Err(error)) => {
                    view.state.set_toast(Message::with_detail(
                        "file_share.picker_failed",
                        error.to_string(),
                    ));
                    cx.notify();
                }
                Err(_) => {}
            });
        })
        .detach();
    }

    pub fn send_clipboard_image(&mut self, device_id: Option<String>, cx: &mut Context<Self>) {
        let target_device = device_id.or_else(|| self.preferred_connected_device_id());
        if target_device.is_none() {
            self.state.set_toast("file_share.connect_first_image");
            cx.notify();
            return;
        }
        let native = file_clipboard::extract_from_gpui(cx.read_from_clipboard());
        cx.spawn(async move |this, app| {
            let staged: anyhow::Result<Option<(Vec<std::path::PathBuf>, bool)>> = app
                .background_executor()
                .spawn(async move {
                    let payload = native.or_else(file_clipboard::read_fallback_from_system);
                    match payload {
                        Some(file_clipboard::ClipboardPayload::Image { bytes, extension }) => {
                            let path = file_clipboard::write_temp_image(&bytes, extension)?;
                            Ok(Some((vec![path], true)))
                        }
                        Some(file_clipboard::ClipboardPayload::Paths(paths)) => {
                            Ok(Some((paths, false)))
                        }
                        None => Ok(None),
                    }
                })
                .await;

            let _ = this.update(app, |view, cx| match staged {
                Ok(Some((paths, cleanup))) => {
                    view.send_paths_to_device(target_device, paths, cleanup, cx);
                }
                Ok(None) => {
                    view.state.set_toast("file_share.no_clipboard_image");
                    cx.notify();
                }
                Err(error) => {
                    view.state.set_toast(Message::with_detail(
                        "file_share.prepare_image_failed",
                        error.to_string(),
                    ));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn handle_dropped_paths(&mut self, paths: Vec<std::path::PathBuf>, cx: &mut Context<Self>) {
        let existing: Vec<std::path::PathBuf> =
            paths.into_iter().filter(|path| path.exists()).collect();
        if existing.is_empty() {
            return;
        }
        self.send_paths_to_device(None, existing, false, cx);
    }

    pub fn cancel_file_transfer(&mut self, task_id: String, cx: &mut Context<Self>) {
        cx.spawn(async move |this, app| {
            let client = DaemonClient::new();
            let result = client.cancel_file_transfer(&task_id).await;
            let _ = this.update(app, |view, cx| {
                if let Err(error) = result {
                    view.state.set_toast(Message::with_detail(
                        "file_share.cancel_failed",
                        error.to_string(),
                    ));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(crate) fn push_download_dir_to_daemon(
        &mut self,
        notify_error: bool,
        cx: &mut Context<Self>,
    ) {
        let setting = self.state.download_dir_setting.clone();
        let generation = self.download_dir_sync.begin(Instant::now());
        cx.spawn(async move |this, app| {
            let result = DaemonClient::new()
                .set_download_dir(setting.as_deref())
                .await;
            let _ = this.update(app, |view, cx| {
                if !view
                    .download_dir_sync
                    .finish(generation, result.is_ok(), Instant::now())
                {
                    return;
                }
                match result {
                    Ok(dir) => view.state.download_dir = Some(dir),
                    Err(error) if notify_error => view.state.set_toast(Message::with_detail(
                        "settings.feedback.download_dir_failed",
                        error.to_string(),
                    )),
                    Err(error) => warn!("Failed to apply download directory to daemon: {error}"),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn pick_download_dir(&mut self, cx: &mut Context<Self>) {
        let prompt = Locale::current(cx).text("settings.file_share.pick_prompt");
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(prompt.into()),
        });
        cx.spawn(async move |this, app| {
            let picked = receiver.await;
            let _ = this.update(app, |view, cx| match picked {
                Ok(Ok(Some(paths))) if !paths.is_empty() => match paths[0].to_str() {
                    Some(dir) => view.set_download_dir(Some(dir.to_owned()), cx),
                    None => {
                        view.state.set_toast(Message::with_detail(
                            "settings.feedback.download_dir_failed",
                            "Selected path is not valid UTF-8",
                        ));
                        cx.notify();
                    }
                },
                Ok(Ok(_)) => {}
                Ok(Err(error)) => {
                    view.state.set_toast(Message::with_detail(
                        "file_share.picker_failed",
                        error.to_string(),
                    ));
                    cx.notify();
                }
                Err(_) => {}
            });
        })
        .detach();
    }

    pub fn open_download_dir(&mut self, cx: &mut Context<Self>) {
        let Some(dir) = self.state.download_dir.as_deref() else {
            return;
        };
        let path = std::path::Path::new(dir);
        let _ = std::fs::create_dir_all(path);
        cx.open_with_system(path);
    }

    pub fn handle_app_event(&mut self, event: AppEvent, cx: &mut Context<Self>) -> bool {
        match event {
            AppEvent::DaemonPolled(poll) => {
                let DaemonPollSnapshot {
                    status,
                    devices,
                    devices_requested_at,
                    remote,
                    discovered_devices,
                    file_transfers,
                } = *poll;
                let mut changed = false;
                let share_started_at = if self.kms.active() || self.expand_cast.active() {
                    self.share_started_at
                } else {
                    None
                };
                let current_poll =
                    share_started_at.is_none_or(|started_at| devices_requested_at > started_at);
                let running = if current_poll {
                    let observation =
                        status.as_ref().ok().map(|st| st.running).or_else(|| {
                            (self.state.daemon_running && devices.is_ok()).then_some(true)
                        });
                    self.poll_guard.observe_status(observation)
                } else {
                    None
                };
                if status.is_ok() {
                    // /status is the only proof that startup finished.
                    self.state.daemon_startup_failures = 0;
                    if self.state.daemon_starting {
                        self.state.daemon_starting = false;
                        changed = true;
                    }
                } else {
                    if self.state.daemon_starting {
                        self.state.daemon_startup_failures =
                            self.state.daemon_startup_failures.saturating_add(1);
                        if self.state.daemon_startup_failures >= STARTUP_MAX_ATTEMPTS {
                            self.state.daemon_starting = false;
                            self.state.set_toast("daemon.startup_timeout");
                            changed = true;
                        }
                    }
                }
                if let Some(running) = running
                    && self.state.daemon_running != running
                {
                    self.state.daemon_running = running;
                    if running {
                        self.download_dir_sync.arm_retries();
                        self.push_download_dir_to_daemon(false, cx);
                    }
                    changed = true;
                } else if self.state.daemon_running && self.download_dir_sync.should_retry() {
                    self.push_download_dir_to_daemon(false, cx);
                }
                if running == Some(false) && self.kms.active() {
                    self.stop_kms(cx);
                    changed = true;
                }
                if running == Some(false) && self.expand_cast.active() {
                    self.stop_expand_cast(cx);
                    changed = true;
                }

                let snapshot =
                    current_device_snapshot(devices, devices_requested_at, share_started_at);
                let complete = snapshot.is_some();
                if current_poll {
                    changed |= self.state.reconcile_devices(snapshot, remote);
                }
                if let Ok(discovered) = discovered_devices {
                    changed |= self.state.reconcile_discovered_devices(discovered);
                }
                changed |= self.state.reconcile_file_transfers(
                    file_transfers,
                    self.download_dir_sync.accepts_poll(devices_requested_at),
                );
                // Only a complete list proves absence. The newer remote response
                // may already have reconnected a peer that was missing from it.
                if complete {
                    if self.expand_cast.active()
                        && device_missing(&self.state.known_devices, &self.expand_cast.device_id)
                    {
                        self.stop_expand_cast(cx);
                        changed = true;
                    }
                    if self.kms.active()
                        && device_missing(&self.state.known_devices, &self.kms.device_id)
                    {
                        self.stop_kms(cx);
                        changed = true;
                    }
                    if self.state.cast.active()
                        && device_missing(&self.state.known_devices, &self.state.cast.device_id)
                    {
                        self.stop_cast(cx);
                        changed = true;
                    }
                }

                if self
                    .state
                    .connect_pending
                    .as_deref()
                    .is_some_and(|pending| !device_missing(&self.state.known_devices, pending))
                {
                    self.state.connect_pending = None;
                    self.state.set_toast("device.connected");
                    changed = true;
                }
                changed
            }
            AppEvent::DiscoveredDevices(devices) => {
                self.state.reconcile_discovered_devices(devices)
            }
            AppEvent::PhoneCastRequest { device } => {
                let device_id = device.device_id.clone();
                let known_changed = self.state.remember_connected_device(device);
                if self.state.cast.active() && self.state.cast.device_id == device_id {
                    return known_changed;
                }
                if self.state.cast.active() || self.kms.active() || self.expand_cast.active() {
                    self.state.set_toast("session.cast.incoming_busy");
                    return true;
                }
                self.state.set_toast("session.cast.incoming");
                self.start_cast(device_id, cx);
                true
            }
            AppEvent::TabletShareRequest { device, mode } => {
                let device_id = device.device_id.clone();
                let known_changed = self.state.remember_connected_device(device);
                let duplicate = if mode == 0 {
                    self.kms.active() && self.kms.device_id == device_id
                } else {
                    self.expand_cast.active()
                        && self.expand_cast.device_id == device_id
                        && self.expand_cast.mode == Some(mode)
                };
                if duplicate {
                    return known_changed;
                }
                if self.kms.active() || self.expand_cast.active() || self.state.cast.active() {
                    self.state.set_toast("session.screen.incoming_busy");
                    return true;
                }
                if mode == 0 {
                    self.state.set_toast("session.kms.incoming");
                    self.start_kms(device_id, cx);
                } else if mode == 1 && !cfg!(target_os = "linux") {
                    self.state.set_toast("session.screen.extend_unsupported");
                } else {
                    self.state.set_toast(if mode == 1 {
                        "session.screen.incoming_extend"
                    } else {
                        "session.screen.incoming_mirror"
                    });
                    self.start_expand_cast_with_mode(device_id, Some(mode), cx);
                }
                true
            }
            AppEvent::Notification(record) => {
                if let Some(icon) = &record.icon {
                    icon.attach(cx);
                }
                self.state.add_notification_record(record);
                true
            }
            AppEvent::IpcMessage(val) => {
                let req_data = if val
                    .get("payload")
                    .and_then(|p| p.get("event"))
                    .and_then(|e| e.as_str())
                    == Some("onConnectRequested")
                {
                    val.get("payload").and_then(|p| p.get("data"))
                } else if val.get("event").and_then(|e| e.as_str()) == Some("onConnectRequested") {
                    val.get("data")
                } else {
                    None
                };

                if let Some(data) = req_data {
                    let req = ConnectionRequest {
                        device_name: data["device_name"]
                            .as_str()
                            .map(str::trim)
                            .filter(|name| !name.is_empty())
                            .unwrap_or_default()
                            .to_string(),
                        device_type: data["device_type"].as_str().unwrap_or_default().to_string(),
                        connect_type: data["connect_type"].as_str().unwrap_or("wlan").to_string(),
                        device_address: data["device_address"]
                            .as_str()
                            .unwrap_or_default()
                            .to_string(),
                        device_lan_address: data["device_lan_address"]
                            .as_str()
                            .map(str::to_string)
                            .filter(|address| !address.is_empty()),
                        connection_id: data["connection_id"]
                            .as_str()
                            .unwrap_or_default()
                            .to_string(),
                    };
                    info!("Incoming connection approval request: {:?}", req);
                    return self.state.receive_approval(req);
                }

                let event_type = val
                    .get("event")
                    .and_then(|e| e.as_str())
                    .unwrap_or_default();
                match event_type {
                    "clipboard_callback" => {
                        if let Some(content) = val.get("content").and_then(|c| c.as_str()) {
                            return self.state.add_clipboard_record(
                                content,
                                val["source"].as_str() == Some("local"),
                                val["device_id"].as_str(),
                                val["device_name"].as_str(),
                            );
                        }
                    }
                    "file_transfer_update" => {
                        if let Some(data) = val.get("data").cloned()
                            && let Ok(item) = serde_json::from_value::<FileTransferItem>(data)
                        {
                            let previous_state = self
                                .state
                                .file_transfers
                                .iter()
                                .find(|existing| existing.id == item.id)
                                .map(|existing| existing.state.clone());
                            let state_changed =
                                previous_state.as_deref() != Some(item.state.as_str());
                            let updated = self.state.upsert_file_transfer(item.clone());
                            if state_changed {
                                let locale = Locale::current(cx);
                                let label = summarize_transfer_files(&item.files, locale);
                                match item.state.as_str() {
                                    "done" if item.direction == "outgoing" => {
                                        self.state.set_toast(tr!(
                                            locale,
                                            "file_share.sent_done",
                                            files = label
                                        ));
                                    }
                                    "done" => {
                                        let dest = item
                                            .destination_dir
                                            .as_deref()
                                            .unwrap_or("Downloads/OPlusConnect");
                                        self.state.set_toast(tr!(
                                            locale,
                                            "file_share.saved_done",
                                            files = label,
                                            dest = dest
                                        ));
                                    }
                                    "failed" => {
                                        let reason = item
                                            .error
                                            .as_deref()
                                            .unwrap_or(locale.text("file_share.status_failed"));
                                        self.state.set_toast(Message::with_detail(
                                            "file_share.transfer_failed",
                                            reason,
                                        ));
                                    }
                                    "cancelled" => {
                                        self.state.set_toast("file_share.transfer_cancelled");
                                    }
                                    _ => {}
                                }
                            }
                            return updated || state_changed;
                        }
                    }
                    "notification_deleted" => {
                        if let Some(key) = val["data"]["key"].as_str() {
                            self.state.delete_notification_by_key(key);
                            return true;
                        }
                    }
                    "connect_failed" | "connect_connected" => {
                        let data = &val["data"];
                        if !data["device_id"]
                            .as_str()
                            .is_some_and(|id| self.state.take_pending_connect(id))
                        {
                            return false;
                        }
                        if event_type == "connect_failed" {
                            let message = if let Some(error) = diagnostic::reverse_reason(data) {
                                diagnostic::message(diagnostic::context(
                                    "device.connection_failed",
                                    error,
                                ))
                            } else {
                                "device.connection_failed_unknown".into()
                            };
                            self.state.set_toast(message);
                        } else {
                            self.state.set_toast("device.connected");
                        }
                        return true;
                    }
                    "connect_request_expired" | "connect_request_resolved" => {
                        let data = &val["data"];
                        let (Some(address), Some(id)) = (
                            data["device_address"].as_str(),
                            data["connection_id"].as_str(),
                        ) else {
                            return false;
                        };
                        let closed = self.state.close_approval(address, id);
                        if closed && event_type == "connect_request_expired" {
                            self.state.set_toast("device.request_expired");
                        }
                        return closed;
                    }
                    "disconnect_callback" => {
                        let Some(id) = val["data"]["device_id"].as_str() else {
                            return false;
                        };
                        if id.eq_ignore_ascii_case(&self.state.cast.device_id) {
                            self.stop_cast(cx);
                        }
                        if id.eq_ignore_ascii_case(&self.kms.device_id) {
                            self.stop_kms(cx);
                        }
                        if id.eq_ignore_ascii_case(&self.expand_cast.device_id) {
                            self.stop_expand_cast(cx);
                        }
                        self.state.mark_device_disconnected(id);
                        self.state.set_toast("device.disconnected");
                        return true;
                    }
                    _ => {}
                }
                false
            }
            AppEvent::Toast(msg) => {
                self.state.set_toast(msg);
                true
            }
            AppEvent::DaemonStartup(result) => {
                if let Err(error) = result {
                    self.state.daemon_starting = false;
                    self.state.daemon_running = false;
                    self.state
                        .set_toast(Message::with_detail("daemon.startup_failed", error));
                    true
                } else {
                    // Keep showing the startup status until /status answers.
                    false
                }
            }
            AppEvent::EventStreamDisconnected => {
                let closed = self.state.connection_request.take().is_some();
                if self.state.connect_pending.take().is_some() {
                    self.state.set_toast("device.connection_unconfirmed");
                    return true;
                }
                closed
            }
            AppEvent::CastChanged { generation, event } => {
                if generation != self.state.cast.generation || !self.state.cast.active() {
                    return false;
                }
                if self.state.cast.phase == CastPhase::Stopping
                    && !matches!(event, CastEvent::Closed | CastEvent::Error(_))
                {
                    return false;
                }
                match event {
                    CastEvent::Phase(phase) => {
                        self.state.cast.phase = phase;
                        self.state.cast.detail = match phase {
                            CastPhase::Probing => "session.cast.probing",
                            CastPhase::Starting => "session.cast.starting",
                            CastPhase::Waiting => "session.cast.waiting",
                            CastPhase::Negotiating => "session.cast.negotiating",
                            _ => "session.cast.changed",
                        }
                        .into();
                    }
                    CastEvent::Displaying { width, height } => {
                        self.state.cast.phase = CastPhase::Displaying;
                        self.state.cast.detail = Message::Resolution { width, height };
                    }
                    CastEvent::Error(error) => {
                        self.cast_session = None;
                        self.cast_input = None;
                        self.close_cast_window(cx);
                        self.state.cast.phase = CastPhase::Failed;
                        self.state.cast.detail = error;
                    }
                    CastEvent::Closed => {
                        self.cast_session = None;
                        self.cast_input = None;
                        self.close_cast_window(cx);
                        self.state.cast.phase = CastPhase::Idle;
                        self.state.cast.detail = "session.cast.stopped".into();
                    }
                }
                true
            }
        }
    }
}

impl Drop for RootView {
    fn drop(&mut self) {
        if let Some(session) = &self.kms_session {
            session.stop();
        }
    }
}

impl Render for RootView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let locale = Locale::current(cx);
        let palette = theme::Theme::sync_for_window(window, cx);
        if self.title_locale != locale {
            self.title_locale = locale;
            window.set_window_title(locale.text("app.title"));
        }
        if let Some(message) = self.state.toast_message.take() {
            self.toast_generation = self.toast_generation.wrapping_add(1);
            let generation = self.toast_generation;
            self.last_toast = Some(message.clone());
            self.active_toast = Some((generation, message));
            let executor = cx.background_executor().clone();
            self.toast_task = Some(cx.spawn(async move |this, app| {
                executor.timer(Duration::from_millis(2800)).await;
                let _ = this.update(app, |view, cx| {
                    if view
                        .active_toast
                        .as_ref()
                        .is_some_and(|(id, _)| *id == generation)
                    {
                        view.active_toast = None;
                        cx.notify();
                    }
                });
            }));
        }

        let now = Instant::now();
        let active_toolbar = if self.state.active_tab == NavTab::DeviceDetail
            && !self.state.device_actions_collapsed
        {
            self.state
                .resolved_hub_device_id()
                .map(|id| format!("toolbar:{id}"))
        } else {
            None
        };
        self.state.ui_transitions.sync_exclusive_prefix(
            "toolbar:",
            active_toolbar.as_deref(),
            TransitionSpeed::Popover,
            now,
        );
        self.state.ui_transitions.set_target(
            "modal:settings",
            self.state.settings_open,
            TransitionSpeed::Modal,
            now,
        );
        let lang_open = self.state.settings_open
            && self.state.language_menu_open
            && self.state.settings_tab == SettingsTab::General;
        self.state.ui_transitions.set_target(
            "popover:settings-lang",
            lang_open,
            TransitionSpeed::Popover,
            now,
        );
        self.state.ui_transitions.set_target(
            "modal:approval",
            self.state.connection_request.is_some()
                && !gpui_kit::component::WindowExt::has_active_dialog(window, cx),
            TransitionSpeed::Modal,
            now,
        );
        self.state.ui_transitions.set_target(
            "popover:toast",
            self.active_toast.is_some(),
            TransitionSpeed::Popover,
            now,
        );
        if self.state.active_tab != NavTab::DeviceDetail || self.state.settings_open {
            self.state.ui_transitions.clear_prefix("hover:");
        }
        let adaptive = self
            .settings_writer
            .desired_tablet(self.state.expand_cast_settings)
            .adaptive_bitrate;
        self.state
            .switch_springs
            .sync_checked("toggle-cast-input", self.state.cast_input, now);
        self.state
            .switch_springs
            .sync_checked("toggle-cast-audio", self.state.cast_audio, now);
        self.state
            .switch_springs
            .sync_checked("toggle-expand-cast-adaptive", adaptive, now);
        if !self.state.settings_open {
            self.state.switch_springs.release_interactions(now);
        }
        let animating = self.state.ui_transitions.step(now) | self.state.switch_springs.step(now);
        if animating {
            window.request_animation_frame();
        }
        if self.active_toast.is_none()
            && self.state.ui_transitions.progress("popover:toast") <= 0.01
        {
            self.last_toast = None;
        }

        self.prepare_settings_controls(window, cx);
        let approval_t = self.state.ui_transitions.progress("modal:approval");
        let approval = self.approval_modal.render(
            self.state.connection_request.as_ref(),
            approval_t,
            palette,
            window,
            cx,
        );
        let direction = self.desired_direction();
        let language = self.desired_language(cx);
        let download_dir_setting = self.desired_download_dir();
        let controls = self.settings_window.as_ref().map(|s| {
            s.controls(
                self.settings_writer
                    .desired_tablet(self.state.expand_cast_settings)
                    .adaptive_bitrate,
                direction,
                language,
                download_dir_setting,
            )
        });
        let toast = self
            .active_toast
            .as_ref()
            .map(|(_, msg)| msg)
            .or(self.last_toast.as_ref())
            .map(|msg| msg.render(locale))
            .filter(|s| !s.is_empty());

        let inner = views::components::inner_window_radii(window, cx);
        div()
            .id("root-drop-zone")
            .relative()
            .track_focus(&self.focus_handle)
            .size_full()
            .overflow_hidden()
            .rounded_tl(inner.top_left)
            .rounded_tr(inner.top_right)
            .rounded_bl(inner.bottom_left)
            .rounded_br(inner.bottom_right)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" {
                    if this.state.confirm_action.take().is_some() {
                        cx.notify();
                    } else if this.state.language_menu_open {
                        this.state.language_menu_open = false;
                        cx.notify();
                    } else if this.state.settings_open {
                        this.close_settings(window, cx);
                    } else if !this.state.device_actions_collapsed
                        && this.state.selected_device_id.is_some()
                    {
                        this.state.device_actions_collapsed = true;
                        cx.notify();
                    }
                }
            }))
            .drag_over::<ExternalPaths>(move |style, _, _, _| {
                style.border_2().border_color(palette.accent)
            })
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _window, cx| {
                this.handle_dropped_paths(paths.paths().to_vec(), cx);
            }))
            .child(views::MainContainer::render(
                views::MainViewProps {
                    state: &self.state,
                    kms: &self.kms,
                    expand_cast: &self.expand_cast,
                    controls,
                    palette,
                    toast,
                },
                window,
                cx,
            ))
            .children(approval)
    }
}

/// Outer window size for a phone-sized picture, including the titlebar and
/// navigation bar, bounded to the current display's visible frame so the OS
/// never clamps height independently of width and creates sidebars.
fn cast_window_size(width: u32, height: u32, visible: Option<Size<Pixels>>) -> Size<Pixels> {
    const MAX_VIDEO_HEIGHT: f32 = 900.0;
    const MIN_VIDEO_EDGE: f32 = 240.0;
    const SCREEN_MARGIN: f32 = 24.0;
    let chrome_width = views::cast_window::CAST_BEZEL_PAD_X * 2.0;
    let chrome_height = views::cast_window::CAST_TOP_BAR_HEIGHT + crate::cast_input::NAV_BAR_HEIGHT;
    let (max_video_w, max_video_h) = match visible {
        Some(area) => (
            (f32::from(area.width) - chrome_width - SCREEN_MARGIN).max(MIN_VIDEO_EDGE),
            (f32::from(area.height) - chrome_height - SCREEN_MARGIN)
                .clamp(MIN_VIDEO_EDGE, MAX_VIDEO_HEIGHT),
        ),
        None => (f32::INFINITY, MAX_VIDEO_HEIGHT),
    };
    let w = width.max(1) as f32;
    let h = height.max(1) as f32;
    let scale = (max_video_h / h).min(max_video_w / w).min(1.0);
    let video_w = (w * scale).round().max(1.0);
    let video_h = (h * scale).round().max(1.0);
    size(px(video_w + chrome_width), px(video_h + chrome_height))
}

pub(crate) fn summarize_transfer_files(files: &[String], locale: Locale) -> String {
    match files.len() {
        0 => locale.text("file_share.files_fallback").to_string(),
        1 => files[0].clone(),
        n => tr!(
            locale,
            "file_share.files_and_more",
            first = files[0],
            rest = n - 1,
            count = n
        ),
    }
}

#[cfg(test)]
mod polling_tests {
    use super::{
        DAEMON_MAX_CONSECUTIVE_FAILURES, DOWNLOAD_DIR_MAX_RETRIES, DownloadDirSync, PollGuard,
        current_device_snapshot, device_missing,
    };
    use crate::state::{AppState, DeviceInfo};
    use std::time::{Duration, Instant};

    fn device(id: &str, device_type: &str, connected: bool) -> DeviceInfo {
        DeviceInfo {
            device_id: id.into(),
            device_type: device_type.into(),
            is_connected: connected,
            ..Default::default()
        }
    }

    fn tablet(id: &str, connected: bool) -> DeviceInfo {
        device(id, "tablet", connected)
    }

    #[test]
    fn keyboard_mouse_sharing_accepts_only_tablets() {
        assert!(!device("phone-1", "phone", true).kms_capable());
        assert!(tablet("tablet-1", true).kms_capable());
        assert!(!device("unknown-1", "unknown", true).kms_capable());
        assert!(!device("empty-1", "", true).kms_capable());
    }

    #[test]
    fn status_failure_is_transient_but_repeated_failure_stops_sharing() {
        let mut guard = PollGuard::default();
        assert_eq!(guard.observe_status(Some(true)), Some(true));
        assert_eq!(guard.observe_status(None), None);
        assert_eq!(guard.observe_status(Some(true)), Some(true));
        for _ in 1..DAEMON_MAX_CONSECUTIVE_FAILURES {
            assert_eq!(guard.observe_status(None), None);
        }
        assert_eq!(guard.observe_status(None), Some(false));
        assert_eq!(guard.observe_status(Some(true)), Some(true));
        assert_eq!(guard.observe_status(None), None);
        assert_eq!(guard.observe_status(Some(false)), Some(false));
        assert_eq!(guard.observe_status(None), None);
    }

    #[test]
    fn stale_snapshot_cannot_stop_new_share_or_mark_device_offline() {
        let start = Instant::now();
        let before = start - Duration::from_millis(1);
        let after = start + Duration::from_millis(1);
        let mut state = AppState::new();
        state.remember_connected_device(tablet("tablet-1", true));

        // The request began before the share but its empty response arrived later.
        let stale = current_device_snapshot(Ok(vec![]), before, Some(start));
        assert!(stale.is_none());
        assert!(state.known_devices[0].is_connected);
        assert!(current_device_snapshot(Ok(vec![]), start, Some(start)).is_none());
        assert!(current_device_snapshot(Err("unavailable".into()), after, Some(start)).is_none());

        let connected =
            current_device_snapshot(Ok(vec![tablet("tablet-1", true)]), after, Some(start))
                .unwrap();
        assert!(!device_missing(&connected, "tablet-1"));
        state.reconcile_devices(Some(connected), Ok(None));
        assert!(state.known_devices[0].is_connected);

        // A fresh snapshot is authoritative, including an explicitly offline
        // entry or an empty list; genuine disconnects must stop the share.
        let offline =
            current_device_snapshot(Ok(vec![tablet("tablet-1", false)]), after, Some(start))
                .unwrap();
        assert!(device_missing(&offline, "tablet-1"));
        let missing = current_device_snapshot(Ok(vec![]), after, Some(start)).unwrap();
        assert!(device_missing(&missing, "tablet-1"));
        state.reconcile_devices(Some(missing.clone()), Ok(None));
        assert!(!state.known_devices[0].is_connected);

        // A later share must not accept a snapshot from the preceding one.
        let restarted = after + Duration::from_millis(1);
        assert!(current_device_snapshot(Ok(missing), after, Some(restarted)).is_none());
        assert!(current_device_snapshot(Ok(vec![]), before, None).is_some());
    }

    #[test]
    fn download_dir_sync_guards_generations_polls_and_retries() {
        let mut sync = DownloadDirSync::default();
        let t0 = Instant::now();
        let t1 = t0 + Duration::from_millis(10);
        let t2 = t0 + Duration::from_millis(20);
        let t3 = t0 + Duration::from_millis(30);

        assert!(sync.needs_push());
        assert!(sync.accepts_poll(t0));

        sync.arm_retries();
        let g1 = sync.begin(t1);
        assert!(!sync.accepts_poll(t2));
        assert!(!sync.should_retry());

        // A newer request supersedes g1; g1 finishing late must be ignored.
        let g2 = sync.begin(t2);
        assert!(!sync.finish(g1, true, t2));
        assert!(sync.in_flight);

        // Failed request decrements retries and allows retrying on the next poll.
        assert!(sync.finish(g2, false, t2));
        assert!(sync.needs_push());
        assert!(sync.should_retry());
        assert!(!sync.accepts_poll(t1));
        assert!(!sync.accepts_poll(t2));
        assert!(sync.accepts_poll(t3));

        // Exhausting retries stops automatic retries until re-armed.
        for _ in 1..DOWNLOAD_DIR_MAX_RETRIES {
            let g = sync.begin(t2);
            assert!(sync.finish(g, false, t2));
        }
        assert!(!sync.should_retry());
        assert!(sync.needs_push());

        // Re-arming and succeeding clears retries and marks synced.
        sync.arm_retries();
        let g = sync.begin(t2);
        assert!(sync.finish(g, true, t2));
        assert!(!sync.needs_push());
        assert!(!sync.should_retry());
    }

    #[test]
    fn cast_window_size_fits_visible_display_without_sidebars() {
        let chrome_w = super::views::cast_window::CAST_BEZEL_PAD_X * 2.0;
        let chrome_h =
            super::views::cast_window::CAST_TOP_BAR_HEIGHT + crate::cast_input::NAV_BAR_HEIGHT;
        // Typical MacBook visible frame (excluding menu bar + Dock): 1512x860.
        let visible = super::size(super::px(1512.0), super::px(860.0));
        let portrait = super::cast_window_size(718, 1560, Some(visible));
        assert!(f32::from(portrait.height) <= 860.0);
        let video_h = f32::from(portrait.height) - chrome_h;
        let expected_w = (video_h * 718.0 / 1560.0).round() + chrome_w;
        assert!((f32::from(portrait.width) - expected_w).abs() <= 1.0);

        // Landscape phone rotated on the same display must also fit width and preserve aspect.
        let landscape = super::cast_window_size(1560, 718, Some(visible));
        assert!(f32::from(landscape.width) <= 1512.0);
        assert!(f32::from(landscape.height) <= 860.0);
        let land_video_h = f32::from(landscape.height) - chrome_h;
        let expected_land_w = (land_video_h * 1560.0 / 718.0).round() + chrome_w;
        assert!((f32::from(landscape.width) - expected_land_w).abs() <= 1.0);
    }
}
