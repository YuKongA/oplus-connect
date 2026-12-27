use super::*;

/// Owned handles stop their workers on drop; the UI keeps only display state.
#[derive(Default)]
pub(super) struct Sessions {
    kms_session: Option<kms_session::KmsSessionHandle>,
    expand_cast_session: Option<expand_cast_session::ExpandCastSessionHandle>,
    pub(super) share_started_at: Option<Instant>,
    cast_session: Option<cast_session::CastSessionHandle>,
    cast_window: Option<WindowHandle<views::cast_window::CastWindow>>,
    cast_frame_size: (u32, u32),
    cast_input: Option<cast_session::InputSender>,
    cast_events: Option<Task<()>>,
    frames: Option<Task<()>>,
    kms_events: Option<Task<()>>,
    expand_events: Option<Task<()>>,
}

impl Sessions {
    fn start_cast(
        &mut self,
        device_id: String,
        allow_input: bool,
        state: &mut CastViewState,
        cx: &mut Context<RootView>,
    ) {
        self.share_started_at = Some(Instant::now());
        let generation = state.generation.wrapping_add(1);
        *state = CastViewState {
            device_id: device_id.clone(),
            generation,
            phase: CastPhase::Probing,
            detail: "session.cast.probing".into(),
        };
        let (tx, mut rx) = mpsc::channel(16);
        let (frame_tx, mut frame_rx) = cast_media::frame_channel();
        let (session, input) = cast_session::start(device_id, tx, frame_tx, allow_input);
        self.cast_input = Some(input);
        self.cast_session = Some(session);
        self.cast_events = Some(cx.spawn(async move |this, app| {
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
        }));
        self.frames = Some(cx.spawn(async move |this, app| {
            while let Some(frame) = frame_rx.recv().await {
                match this.update(app, |view, cx| {
                    view.present_cast_frame(generation, frame, cx)
                }) {
                    // One open at a time. The channel retains only the newest frame.
                    Ok(Some(opening)) => opening.await,
                    Ok(None) => {}
                    Err(_) => break,
                }
            }
        }));
    }

    fn close_window(&mut self, cx: &mut App) {
        if let Some(handle) = self.cast_window.take() {
            let _ = handle.update(cx, |_, window, _| window.remove_window());
        }
    }

    pub(super) fn window_closed(&mut self, id: WindowId, state: &mut CastViewState) -> bool {
        if self.cast_window.is_none_or(|w| w.window_id() != id) {
            return false;
        }
        self.cast_window = None;
        self.request_stop(state, false);
        true
    }

    fn request_stop(&mut self, state: &mut CastViewState, disconnected: bool) {
        if let Some(session) = &self.cast_session {
            if disconnected {
                session.abort();
            } else {
                session.stop();
            }
            state.phase = CastPhase::Stopping;
            state.detail = "session.cast.stopping".into();
        }
        self.cast_input = None;
    }

    pub(super) fn finish_cast(&mut self, cx: &mut App) {
        self.cast_session = None;
        self.cast_input = None;
        self.close_window(cx);
        // An in-flight open must still be awaited so we can close its window.
    }

    pub(super) fn shutdown(&mut self, state: &mut CastViewState, cx: &mut App) {
        self.request_stop(state, false);
        self.close_window(cx);
        self.stop_kms();
        self.stop_expand_cast();
    }

    fn stop_kms(&self) -> bool {
        let Some(session) = &self.kms_session else {
            return false;
        };
        session.stop();
        true
    }

    fn stop_expand_cast(&self) -> bool {
        let Some(session) = &self.expand_cast_session else {
            return false;
        };
        session.stop();
        true
    }
}

impl RootView {
    pub(super) fn sharing_active(&self) -> bool {
        self.kms.active() || self.expand_cast.active() || self.state.cast.active()
    }

    pub fn start_kms(&mut self, device_id: String, cx: &mut Context<Self>) {
        if self.sharing_active()
            || !self.state.known_devices.iter().any(|device| {
                device.device_id == device_id && device.is_connected && device.kms_capable()
            })
        {
            return;
        }
        self.sessions.share_started_at = Some(Instant::now());
        let generation = self.kms.generation.wrapping_add(1);
        self.kms = kms_session::KmsViewState {
            device_id: device_id.clone(),
            generation,
            phase: kms_session::KmsPhase::Preparing,
            detail: "session.kms.permission".into(),
        };
        let (tx, mut rx) = mpsc::channel(16);
        self.sessions.kms_session = Some(kms_session::start(device_id, tx));
        self.sessions.kms_events = Some(cx.spawn(async move |this, app| {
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
                                view.sessions.kms_session = None;
                                view.kms.phase = KmsPhase::Idle;
                                view.kms.detail = "session.kms.stopped".into();
                            }
                            KmsEvent::Error(error) => {
                                view.sessions.kms_session = None;
                                view.kms.phase = KmsPhase::Failed;
                                view.kms.detail = error.clone();
                                view.toast(cx, error);
                            }
                        }
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        }));
        cx.notify();
    }

    pub fn stop_kms(&mut self, cx: &mut Context<Self>) {
        if self.sessions.stop_kms() {
            self.kms.phase = kms_session::KmsPhase::Stopping;
            self.kms.detail = "session.kms.stopping".into();
            cx.notify();
        }
    }
    pub fn start_expand_cast(&mut self, device_id: String, mode: u8, cx: &mut Context<Self>) {
        self.start_expand_cast_with_mode(device_id, Some(mode), cx);
    }

    pub(super) fn start_expand_cast_with_mode(
        &mut self,
        device_id: String,
        mode: Option<u8>,
        cx: &mut Context<Self>,
    ) {
        if self.sharing_active()
            || !self.state.known_devices.iter().any(|device| {
                device.device_id == device_id
                    && device.is_connected
                    && device.kind() == DeviceKind::Tablet
            })
        {
            return;
        }
        self.sessions.share_started_at = Some(Instant::now());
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
        self.sessions.expand_cast_session = Some(expand_cast_session::start(
            device_id,
            tx,
            self.state.expand_cast_settings,
            mode,
        ));
        self.sessions.expand_events = Some(cx.spawn(async move |this, app| {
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
                                view.sessions.expand_cast_session = None;
                                view.expand_cast.phase = ExpandCastPhase::Idle;
                                view.expand_cast.detail = "session.screen.stopped".into();
                            }
                            ExpandCastEvent::Error(error) => {
                                view.sessions.expand_cast_session = None;
                                view.expand_cast.phase = ExpandCastPhase::Failed;
                                view.expand_cast.detail = error.clone();
                                view.toast(cx, error);
                            }
                        }
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        }));
        cx.notify();
    }

    pub fn stop_expand_cast(&mut self, cx: &mut Context<Self>) {
        if self.sessions.stop_expand_cast() {
            self.expand_cast.phase = expand_cast_session::ExpandCastPhase::Stopping;
            self.expand_cast.detail = "session.screen.stopping".into();
            cx.notify();
        }
    }

    pub fn start_cast(&mut self, device_id: String, cx: &mut Context<Self>) {
        if self.sharing_active()
            || !self.state.known_devices.iter().any(|device| {
                device.device_id == device_id
                    && device.is_connected
                    && device.kind() == DeviceKind::Phone
            })
        {
            return;
        }
        self.sessions
            .start_cast(device_id, self.state.cast_input, &mut self.state.cast, cx);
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
        if !self.state.cast.accepts_frames(generation) || self.sessions.cast_session.is_none() {
            return None;
        }
        let (width, height) = (frame.width, frame.height);
        let resized = self.sessions.cast_frame_size != (width, height);
        if let Some(handle) = self.sessions.cast_window {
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
                self.sessions.cast_frame_size = (width, height);
                return None;
            }
            // A user-closed window must not be recreated before its deferred
            // close notification arrives.
            self.sessions.cast_window = None;
            self.stop_cast(cx);
            cx.notify();
            return None;
        }
        let options = self.cast_window_options(width, height, cx);
        let input = self.sessions.cast_input.clone()?;
        let opening = cx.open_window(options, move |_window, cx| {
            cx.new(|cx| views::cast_window::CastWindow::new(input, cx))
        });
        Some(cx.spawn(async move |this, app| {
            let cast = match opening.await {
                Ok(cast) => cast,
                Err(error) => {
                    tracing::warn!("cannot open cast window: {error:#}");
                    let _ = this.update(app, |view, cx| {
                        if view.state.cast.accepts_frames(generation) {
                            view.fail_cast(
                                Message::with_detail("session.cast.open_failed", error.to_string()),
                                cx,
                            );
                            cx.notify();
                        }
                    });
                    return;
                }
            };
            let attached = this.update(app, |view, cx| {
                if !view.state.cast.accepts_frames(generation)
                    || view.sessions.cast_session.is_none()
                {
                    return false;
                }
                if cast
                    .update(cx, |view, window, cx| {
                        view.set_frame(frame, window, cx);
                    })
                    .is_err()
                {
                    view.stop_cast(cx);
                    cx.notify();
                    return false;
                }
                view.sessions.cast_window = Some(cast);
                view.sessions.cast_frame_size = (width, height);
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

    pub(super) fn fail_cast(&mut self, error: Message, cx: &mut Context<Self>) {
        self.sessions.finish_cast(cx);
        self.state.cast.phase = CastPhase::Failed;
        self.state.cast.detail = error.clone();
        self.toast(
            cx,
            Message::with_detail(
                "session.cast.failed",
                error.render(Locale::current(cx)).to_string(),
            ),
        );
    }

    /// Persist and apply a cast switch from the settings page.
    pub fn set_cast_audio(&mut self, enabled: bool) {
        self.state.cast_audio = enabled;
        cast_settings::set_audio(enabled);
        self.save_cast_preferences();
    }

    pub fn set_cast_input(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if let Some(handle) = self.sessions.cast_window {
            let _ = handle.update(cx, |view, _, cx| view.set_input_preference(enabled, cx));
        } else if let Some(input) = &self.sessions.cast_input {
            input.set_preference(enabled);
        }
        self.state.cast_input = enabled;
        self.save_cast_preferences();
    }

    pub fn set_cast_h265(&mut self, enabled: bool) {
        self.state.cast_h265 = enabled;
        cast_settings::set_h265(enabled);
        self.save_cast_preferences();
    }

    pub fn stop_cast(&mut self, cx: &mut Context<Self>) {
        self.sessions.request_stop(&mut self.state.cast, false);
        self.sessions.close_window(cx);
    }

    pub(super) fn abort_cast(&mut self, cx: &mut Context<Self>) {
        self.sessions.request_stop(&mut self.state.cast, true);
        self.sessions.close_window(cx);
    }
}
/// Outer window size for a phone-sized picture, including the titlebar and
/// navigation bar, bounded to the current display's visible frame so the OS
/// never clamps height independently of width and creates sidebars.
pub(super) fn cast_window_size(
    width: u32,
    height: u32,
    visible: Option<Size<Pixels>>,
) -> Size<Pixels> {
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
