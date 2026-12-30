use crate::RootView;
use crate::i18n::{Language, LanguagePreference, Locale, Message, tr};
use crate::kms_settings::{self, ExitDirection};
use crate::persisted::{self, ExpandCastSettings};
use crate::state::{
    BlockedNotificationApp, SettingsTab, SwitchSprings, TransitionSpeed, UiTransitions,
};
use crate::theme::{Theme, ThemeMode};
use crate::views::SettingsControls;
use crate::views::settings_view::SettingsView;
use gpui_kit::base::FocusTrapElement;
use gpui_kit::component::WindowExt;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::*;
use std::time::Instant;
use std::{io, sync::mpsc, thread};
use tokio::sync::mpsc as async_mpsc;

#[derive(Clone, Debug)]
enum Save {
    Tablet(ExpandCastSettings),
    Direction(ExitDirection),
    Language(LanguagePreference),
    Theme(ThemeMode),
    DownloadDir(Option<String>),
    NotificationBlocklist {
        apps: Vec<BlockedNotificationApp>,
        feedback_key: &'static str,
        app_name: String,
    },
    Cast {
        audio: bool,
        input: bool,
        h265: bool,
    },
}

impl Save {
    fn write(&self, store: &persisted::Store) -> io::Result<()> {
        match self {
            Self::Tablet(settings) => store.save_expand_cast_settings(*settings),
            Self::Direction(direction) => store.save_kms_direction(*direction),
            Self::Language(preference) => store.save_language_preference(*preference),
            Self::Theme(mode) => store.save_theme_mode(*mode),
            Self::DownloadDir(dir) => {
                if let Some(path) = dir {
                    oplus_connect_daemon::file_share::validate_download_dir(std::path::Path::new(
                        path,
                    ))
                    .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
                }
                store.save_download_dir(dir.as_deref())
            }
            Self::NotificationBlocklist { apps, .. } => store.save_notification_blocklist(apps),
            Self::Cast { audio, input, h265 } => store.save_cast_settings(*audio, *input, *h265),
        }
    }
}

// Both channels are FIFO. Always build the next commit from the latest requested
// snapshot, even when an earlier write is still in flight. Only successful writes
// become the settings that a new sharing session will use.
struct Pending<T> {
    latest: Option<T>,
    outstanding: usize,
}

impl<T> Default for Pending<T> {
    fn default() -> Self {
        Self {
            latest: None,
            outstanding: 0,
        }
    }
}

impl<T> Pending<T> {
    fn enqueue(&mut self, value: T) {
        self.latest = Some(value);
        self.outstanding += 1;
    }

    fn complete(&mut self) -> bool {
        self.outstanding -= 1;
        if self.outstanding == 0 {
            self.latest = None;
        }
        self.outstanding == 0
    }
}

type SaveResult = (Save, io::Result<()>);

pub(super) struct SettingsWriter {
    sender: Option<mpsc::Sender<Save>>,
    worker: Option<thread::JoinHandle<()>>,
    tablet: Pending<ExpandCastSettings>,
    direction: Pending<ExitDirection>,
    language: Pending<LanguagePreference>,
    download_dir: Pending<Option<String>>,
    blocklist: Pending<Vec<BlockedNotificationApp>>,
    cast_outstanding: usize,
}

impl SettingsWriter {
    pub(super) fn new(store: persisted::Store, cx: &mut Context<RootView>) -> Self {
        let (writer, mut results) = Self::start(move |save| save.write(&store));
        cx.spawn(async move |this, app| {
            while let Some((save, result)) = results.recv().await {
                if this
                    .update(app, |view, cx| {
                        view.settings_saved(save, result, cx);
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        writer
    }

    fn start(
        mut write: impl FnMut(&Save) -> io::Result<()> + Send + 'static,
    ) -> (Self, async_mpsc::UnboundedReceiver<SaveResult>) {
        let (sender, requests) = mpsc::channel();
        let (done, results) = async_mpsc::unbounded_channel();
        let worker = thread::spawn(move || {
            for save in requests {
                let result = write(&save);
                if let Err(error) = &result {
                    tracing::warn!(?save, %error, "Cannot persist settings");
                }
                // Even if the GUI is already gone, drain all accepted commits.
                let _ = done.send((save, result));
            }
        });
        (
            Self {
                sender: Some(sender),
                worker: Some(worker),
                tablet: Pending::default(),
                direction: Pending::default(),
                language: Pending::default(),
                download_dir: Pending::default(),
                blocklist: Pending::default(),
                cast_outstanding: 0,
            },
            results,
        )
    }

    fn submit(&mut self, save: Save) {
        match &save {
            Save::Tablet(value) => self.tablet.enqueue(*value),
            Save::Direction(value) => self.direction.enqueue(*value),
            Save::Language(value) => self.language.enqueue(*value),
            Save::Theme(_) => {}
            Save::DownloadDir(value) => self.download_dir.enqueue(value.clone()),
            Save::NotificationBlocklist { apps, .. } => self.blocklist.enqueue(apps.clone()),
            Save::Cast { .. } => self.cast_outstanding += 1,
        }
        self.sender
            .as_ref()
            .expect("settings writer is open")
            .send(save)
            .expect("settings writer stopped");
    }

    pub(super) fn saving_download_dir(&self) -> bool {
        self.download_dir.latest.is_some()
    }

    pub(super) fn desired_blocklist(
        &self,
        saved: &[BlockedNotificationApp],
    ) -> Vec<BlockedNotificationApp> {
        self.blocklist
            .latest
            .clone()
            .unwrap_or_else(|| saved.to_vec())
    }

    pub(super) fn desired_tablet(&self, saved: ExpandCastSettings) -> ExpandCastSettings {
        self.tablet.latest.unwrap_or(saved)
    }

    fn request_tablet(&mut self, saved: ExpandCastSettings, next: ExpandCastSettings) {
        if next != self.desired_tablet(saved) {
            self.submit(Save::Tablet(next));
        }
    }

    fn finish_tablet(
        &mut self,
        saved: &mut ExpandCastSettings,
        feedback: &mut Option<Message>,
        attempted: ExpandCastSettings,
        result: io::Result<()>,
    ) -> bool {
        if result.is_ok() {
            *saved = attempted;
        }
        // A later complete snapshot includes any edits that still need saving.
        // Only roll back after the last outstanding snapshot fails.
        if !self.tablet.complete() {
            return false;
        }
        *feedback = result
            .err()
            .map(|e| Message::with_detail("settings.feedback.tablet_save_failed", e.to_string()));
        feedback.is_some()
    }

    pub(super) fn finish(&mut self) {
        // Only final shutdown waits for disk. GPUI gives async quit callbacks
        // a short timeout, so don't leave the final fsync in a detached task.
        self.sender.take();
        if let Some(worker) = self.worker.take()
            && worker.join().is_err()
        {
            tracing::error!("Settings writer panicked");
        }
    }
}

impl Drop for SettingsWriter {
    fn drop(&mut self) {
        self.finish();
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Number {
    Fps,
    Bitrate,
}

impl Number {
    fn parse(self, text: &str) -> Result<u32, &'static str> {
        let (range, message) = match self {
            Self::Fps => (
                persisted::FPS_MIN..=persisted::FPS_MAX,
                "settings.validation.fps",
            ),
            Self::Bitrate => (
                persisted::BITRATE_MIN..=persisted::BITRATE_MAX,
                "settings.validation.bitrate",
            ),
        };
        text.parse::<u32>()
            .ok()
            .filter(|value| range.contains(value))
            .ok_or(message)
    }

    fn value(self, s: ExpandCastSettings) -> u32 {
        match self {
            Self::Fps => s.fps,
            Self::Bitrate => s.bitrate_kbps,
        }
    }

    fn set(self, s: &mut ExpandCastSettings, value: u32) {
        match self {
            Self::Fps => s.fps = value,
            Self::Bitrate => s.bitrate_kbps = value,
        }
    }
}

struct NumberDraft {
    last_commit: Option<u32>,
    validation: Option<&'static str>,
}

impl NumberDraft {
    fn event(&mut self, field: Number, text: &str, event: &InputEvent) -> Option<u32> {
        let value = field.parse(text);
        self.validation = value.as_ref().err().copied();
        if matches!(event, InputEvent::Change) {
            // Even an equivalent spelling (e.g. 060) is a new draft that a
            // previous save's failure must not overwrite.
            self.last_commit = None;
        }
        let value = value.ok()?;
        match event {
            // Explicit Enter also lets the user retry a failed write. The
            // pending/confirmed comparison downstream filters unchanged values.
            InputEvent::PressEnter { .. } => {}
            InputEvent::Blur if self.last_commit != Some(value) => {}
            _ => return None,
        }
        self.last_commit = Some(value);
        Some(value)
    }
}

pub(super) struct SettingsWindow {
    pub(super) window: AnyWindowHandle,
    pub(super) panel: Entity<SettingsPanel>,
    _actions: Subscription,
}

impl SettingsWindow {
    pub(super) fn dismiss_language_menu(&self, cx: &mut App) {
        if self.panel.read(cx).language_menu_open {
            let _ = self.window.update(cx, |_, window, cx| {
                self.panel
                    .update(cx, |panel, cx| panel.dismiss_language_menu(window, cx));
            });
        }
    }

    fn restore_failed_numbers(
        &self,
        attempted: ExpandCastSettings,
        saved: ExpandCastSettings,
        cx: &mut App,
    ) {
        let _ = self.window.update(cx, |_, window, cx| {
            self.panel.update(cx, |panel, cx| {
                for field in [Number::Fps, Number::Bitrate] {
                    let i = field as usize;
                    let confirmed = field.value(saved);
                    let failed = field.value(attempted);
                    let draft = &mut panel.drafts[i];
                    if failed != confirmed && draft.last_commit == Some(failed) {
                        // set_value is silent. Reset the blur gate in the same
                        // update so a later close cannot resubmit a failed value.
                        panel.numbers[i].update(cx, |input, cx| {
                            input.set_value(confirmed.to_string(), window, cx);
                        });
                        draft.last_commit = Some(confirmed);
                    }
                }
            });
        });
    }
}

pub(crate) const LANGUAGES: [(LanguagePreference, &str); 3] = [
    (LanguagePreference::System, "settings.language.system"),
    (LanguagePreference::English, "settings.language.english"),
    (
        LanguagePreference::SimplifiedChinese,
        "settings.language.simplified_chinese",
    ),
];

pub(crate) fn language_index(language: LanguagePreference) -> usize {
    LANGUAGES
        .iter()
        .position(|(preference, _)| *preference == language)
        .expect("every language has a menu entry")
}

#[derive(Clone, Copy)]
pub(crate) enum SettingsAction {
    Close,
    Theme(ThemeMode),
    Language(LanguagePreference),
    Codec(bool),
    Direction(ExitDirection),
    ToggleInput,
    ToggleAudio,
    ToggleAdaptive,
    ChooseDirectory,
    ResetDirectory,
    Number(Number, u32),
}

impl EventEmitter<SettingsAction> for SettingsPanel {}

/// Local controls and draft lifetimes belong to the window, not the daemon.
pub(crate) struct SettingsPanel {
    root: WeakEntity<RootView>,
    pub(super) focus: FocusHandle,
    restore: Option<WeakFocusHandle>,
    pub(crate) tab: SettingsTab,
    pub(crate) language_menu_open: bool,
    pub(super) language_trigger: FocusHandle,
    language_scope: FocusHandle,
    language_options: [FocusHandle; LANGUAGES.len()],
    _focus_lost: Subscription,
    numbers: [Entity<InputState>; 2],
    drafts: [NumberDraft; 2],
    _events: [Subscription; 2],
    switches: SwitchSprings,
    transitions: UiTransitions,
}

impl SettingsPanel {
    fn new(
        root: WeakEntity<RootView>,
        settings: ExpandCastSettings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut number = |field: Number| {
            let value = field.value(settings);
            let state = cx.new(|cx| InputState::new(window, cx).default_value(value.to_string()));
            let events = cx.subscribe(&state, move |panel, state, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Focus) {
                    return;
                }
                let draft = &mut panel.drafts[field as usize];
                let old_error = draft.validation;
                if let Some(value) = draft.event(field, &state.read(cx).value(), event) {
                    cx.emit(SettingsAction::Number(field, value));
                }
                if old_error != draft.validation {
                    cx.notify();
                }
            });
            (
                state,
                events,
                NumberDraft {
                    last_commit: Some(value),
                    validation: None,
                },
            )
        };
        let (fps, fps_events, fps_draft) = number(Number::Fps);
        let (bitrate, bitrate_events, bitrate_draft) = number(Number::Bitrate);
        Self {
            root,
            focus: cx.focus_handle(),
            restore: None,
            tab: Default::default(),
            language_menu_open: false,
            language_trigger: cx.focus_handle().tab_stop(true),
            language_scope: cx.focus_handle(),
            language_options: std::array::from_fn(|_| cx.focus_handle().tab_stop(true)),
            _focus_lost: cx.on_focus_lost(window, Self::recover_focus),
            numbers: [fps, bitrate],
            drafts: [fps_draft, bitrate_draft],
            _events: [fps_events, bitrate_events],
            switches: Default::default(),
            transitions: Default::default(),
        }
    }

    fn recover_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.root.upgrade() else {
            return;
        };
        let view = root.read(cx);
        if !view.state.settings_open || view.state.connection_request.is_some() {
            return;
        }
        let fallback = if self.language_menu_open {
            &self.language_options[language_index(view.desired_language(cx))]
        } else {
            &self.focus
        };
        if !window.has_active_dialog(cx) {
            fallback.focus(window, cx);
        }
    }

    pub(crate) fn open_language_menu(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.language_menu_open = true;
        self.language_options[index].focus(window, cx);
        cx.notify();
    }

    pub(crate) fn dismiss_language_menu(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !std::mem::take(&mut self.language_menu_open) {
            return false;
        }
        self.language_trigger.focus(window, cx);
        cx.notify();
        true
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        if key == "escape" {
            cx.stop_propagation();
            if !self.dismiss_language_menu(window, cx) {
                self.close(window, cx);
            }
        } else if self.language_menu_open {
            // Enter and Space already synthesize a click on the focused row.
            let options = &self.language_options;
            let Some(index) = options.iter().position(|option| option.is_focused(window)) else {
                return;
            };
            let next = match key {
                "up" => (index + options.len() - 1) % options.len(),
                "down" => (index + 1) % options.len(),
                "home" => 0,
                "end" => options.len() - 1,
                _ => return,
            };
            cx.stop_propagation();
            options[next].focus(window, cx);
        }
    }

    pub(crate) fn update_switches(
        &mut self,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut SwitchSprings) -> bool,
    ) {
        if change(&mut self.switches) {
            cx.notify();
        }
    }

    pub(crate) fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.language_menu_open = false;
        self.switches.release_interactions(Instant::now());
        let previous = self
            .restore
            .take()
            .and_then(|focus| focus.upgrade())
            .or_else(|| {
                self.root
                    .upgrade()
                    .map(|root| root.read(cx).focus_handle.clone())
            });
        if let Some(focus) = previous {
            focus.focus(window, cx);
        }
        cx.emit(SettingsAction::Close);
    }

    // Window removal and process shutdown can skip InputEvent::Blur. Commit
    // synchronously through the same draft gate before the writer drains.
    fn flush(&mut self, next: &mut ExpandCastSettings, cx: &App) {
        for field in [Number::Fps, Number::Bitrate] {
            let i = field as usize;
            let text = self.numbers[i].read(cx).value();
            if let Some(value) = self.drafts[i].event(field, &text, &InputEvent::Blur) {
                field.set(next, value);
            }
        }
    }
}

impl RootView {
    pub(super) fn save_cast_preferences(&mut self) {
        self.services.settings.submit(Save::Cast {
            audio: self.state.cast_audio,
            input: self.state.cast_input,
            h265: self.state.cast_h265,
        });
    }

    pub(crate) fn desired_direction(&self) -> ExitDirection {
        self.services
            .settings
            .direction
            .latest
            .unwrap_or_else(kms_settings::direction)
    }

    pub fn set_kms_direction(&mut self, value: ExitDirection, cx: &mut Context<Self>) {
        if value != self.desired_direction() {
            self.services.settings.submit(Save::Direction(value));
            cx.notify();
        }
    }

    pub(crate) fn desired_language(&self, cx: &App) -> LanguagePreference {
        self.services
            .settings
            .language
            .latest
            .unwrap_or_else(|| Language::preference(cx))
    }

    pub(crate) fn set_language_preference(
        &mut self,
        preference: LanguagePreference,
        cx: &mut Context<Self>,
    ) {
        if preference != self.desired_language(cx) {
            self.services.settings.submit(Save::Language(preference));
            cx.notify();
        }
    }

    pub(crate) fn desired_download_dir(&self) -> Option<&str> {
        match &self.services.settings.download_dir.latest {
            Some(pending) => pending.as_deref(),
            None => self.state.download_dir_setting.as_deref(),
        }
    }

    pub fn reset_download_dir(&mut self, cx: &mut Context<Self>) {
        self.set_download_dir(None, cx);
    }

    pub(crate) fn set_download_dir(&mut self, dir: Option<String>, cx: &mut Context<Self>) {
        if dir.as_deref() == self.desired_download_dir() {
            if self.download_dir_sync.pending() && !self.services.settings.saving_download_dir() {
                self.download_dir_sync.arm_retries(true);
                self.push_download_dir_to_daemon(cx);
            }
            return;
        }
        self.services.settings.submit(Save::DownloadDir(dir));
        cx.notify();
    }

    pub(super) fn request_notification_blocklist(
        &mut self,
        next: Vec<BlockedNotificationApp>,
        feedback_key: &'static str,
        app_name: String,
    ) {
        let saved = self.state.notification_blocklist.clone();
        if next == self.services.settings.desired_blocklist(&saved) {
            return;
        }
        self.services.settings.submit(Save::NotificationBlocklist {
            apps: next,
            feedback_key,
            app_name,
        });
    }

    fn settings_saved(&mut self, save: Save, result: io::Result<()>, cx: &mut Context<Self>) {
        match save {
            Save::Tablet(value) => {
                let rollback = self.services.settings.finish_tablet(
                    &mut self.state.expand_cast_settings,
                    &mut self.state.expand_cast_settings_feedback,
                    value,
                    result,
                );
                if rollback && let Some(controls) = &self.settings_window {
                    controls.restore_failed_numbers(value, self.state.expand_cast_settings, cx);
                }
            }
            Save::Direction(value) => {
                let latest = self.services.settings.direction.complete();
                if result.is_ok() {
                    kms_settings::set_direction(value);
                }
                if latest {
                    match result {
                        Ok(()) => self.toast(cx, "settings.feedback.direction_saved"),
                        Err(e) => self.toast(
                            cx,
                            Message::with_detail(
                                "settings.feedback.direction_save_failed",
                                e.to_string(),
                            ),
                        ),
                    }
                }
            }
            Save::Language(preference) => {
                let latest = self.services.settings.language.complete();
                match result {
                    Ok(()) => Language::apply(preference, cx),
                    Err(e) if latest => self.toast(
                        cx,
                        Message::with_detail(
                            "settings.feedback.language_save_failed",
                            e.to_string(),
                        ),
                    ),
                    Err(_) => {}
                }
            }
            Save::Theme(_) => {
                if let Err(error) = result {
                    tracing::warn!(%error, "Cannot persist theme preference");
                }
            }
            Save::DownloadDir(attempted) => {
                let latest = self.services.settings.download_dir.complete();
                match result {
                    Ok(()) => {
                        self.state.download_dir_setting = attempted;
                        self.download_dir_sync.arm_retries(true);
                    }
                    Err(error) if latest => self.toast(
                        cx,
                        Message::with_detail(
                            "settings.feedback.download_dir_failed",
                            error.to_string(),
                        ),
                    ),
                    Err(_) => {}
                }
                if latest {
                    // If the final save failed, apply the last successful one.
                    self.push_download_dir_to_daemon(cx);
                }
            }
            Save::NotificationBlocklist {
                apps,
                feedback_key,
                app_name,
            } => {
                let latest = self.services.settings.blocklist.complete();
                match result {
                    Ok(()) => {
                        self.state.notification_blocklist = apps;
                        self.state.blocked_icons.borrow_mut().clear();
                        self.state.refresh_notification_visibility();
                        if latest {
                            self.sync_notification_blocklist_to_daemon(cx);
                            self.toast(cx, tr!(Locale::current(cx), feedback_key, app = app_name));
                        }
                    }
                    Err(error) if latest => {
                        self.toast(
                            cx,
                            Message::with_detail(
                                "settings.feedback.notification_blocklist_failed",
                                error.to_string(),
                            ),
                        );
                        self.sync_notification_blocklist_to_daemon(cx);
                    }
                    Err(_) => {}
                }
            }
            Save::Cast { .. } => {
                self.services.settings.cast_outstanding -= 1;
                if self.services.settings.cast_outstanding == 0
                    && let Err(e) = result
                {
                    self.toast(
                        cx,
                        Message::with_detail("settings.feedback.cast_save_failed", e.to_string()),
                    );
                }
            }
        }
    }

    pub(crate) fn desired_adaptive(&self) -> bool {
        self.services
            .settings
            .desired_tablet(self.state.expand_cast_settings)
            .adaptive_bitrate
    }

    pub(crate) fn show_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.workspace_interactive() {
            return;
        }
        let handle = window.window_handle();
        if self
            .settings_window
            .as_ref()
            .is_some_and(|s| s.window != handle)
        {
            self.close_settings_controls(cx);
        }
        let controls = self.settings_window.get_or_insert_with(|| {
            let desired = self
                .services
                .settings
                .desired_tablet(self.state.expand_cast_settings);
            let root = cx.entity().downgrade();
            let panel = cx.new(|cx| SettingsPanel::new(root, desired, window, cx));
            let actions = cx.subscribe(&panel, |view, _, action: &SettingsAction, cx| {
                if view.state.settings_open {
                    view.apply_settings(*action, cx);
                }
            });
            SettingsWindow {
                window: handle,
                panel,
                _actions: actions,
            }
        });
        controls.panel.update(cx, |panel, cx| {
            panel.restore = window.focused(cx).map(|focus| focus.downgrade());
            panel.focus.focus(window, cx);
        });
        self.state.settings_open = true;
        self.state.clear_confirm();
        cx.notify();
    }

    fn apply_settings(&mut self, action: SettingsAction, cx: &mut Context<Self>) {
        match action {
            SettingsAction::Close => {
                self.flush_settings_drafts(cx);
                self.state.settings_open = false;
            }
            SettingsAction::Theme(mode) => self.services.settings.submit(Save::Theme(mode)),
            SettingsAction::Language(preference) => self.set_language_preference(preference, cx),
            SettingsAction::Direction(direction) => self.set_kms_direction(direction, cx),
            SettingsAction::Codec(h265) => {
                if self.state.cast_h265 != h265 {
                    self.set_cast_h265(h265);
                }
            }
            SettingsAction::ToggleInput => {
                let next = !self.state.cast_input;
                self.set_cast_input(next, cx);
                self.toast(
                    cx,
                    if next {
                        "settings.feedback.input_on"
                    } else {
                        "settings.feedback.input_off"
                    },
                );
            }
            SettingsAction::ToggleAudio => {
                let next = !self.state.cast_audio;
                self.set_cast_audio(next);
                self.toast(
                    cx,
                    if next {
                        "settings.feedback.audio_on"
                    } else {
                        "settings.feedback.audio_off"
                    },
                );
            }
            SettingsAction::ChooseDirectory => self.pick_download_dir(cx),
            SettingsAction::ResetDirectory => self.reset_download_dir(cx),
            SettingsAction::ToggleAdaptive | SettingsAction::Number(..) => {
                let saved = self.state.expand_cast_settings;
                let mut next = self.services.settings.desired_tablet(saved);
                if let SettingsAction::Number(field, value) = action {
                    field.set(&mut next, value);
                } else {
                    next.adaptive_bitrate = !next.adaptive_bitrate;
                }
                self.services.settings.request_tablet(saved, next);
            }
        }
        cx.notify();
    }

    fn flush_settings_drafts(&mut self, cx: &mut Context<Self>) {
        if let Some(controls) = &self.settings_window {
            let saved = self.state.expand_cast_settings;
            let mut next = self.services.settings.desired_tablet(saved);
            controls
                .panel
                .update(cx, |panel, cx| panel.flush(&mut next, cx));
            self.services.settings.request_tablet(saved, next);
        }
    }

    pub(super) fn close_settings_controls(&mut self, cx: &mut Context<Self>) {
        if self.state.settings_open {
            self.flush_settings_drafts(cx);
        }
        self.settings_window = None;
        self.state.settings_open = false;
    }
}

impl Render for SettingsPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(root) = self.root.upgrade() else {
            return div().absolute().into_any_element();
        };
        let now = Instant::now();
        let open = root.read(cx).state.settings_open;
        self.transitions
            .set_target("settings", open, TransitionSpeed::Modal, now);
        self.transitions.set_target(
            "language",
            open && self.language_menu_open && self.tab == SettingsTab::General,
            TransitionSpeed::Popover,
            now,
        );
        self.transitions.animate(now, window, cx);
        let progress = self.transitions.progress("settings");
        let palette = Theme::palette(window, cx);
        if !open {
            // Only the dimming layer fades out. No inputs, tab stops, shortcuts
            // or focus trap survive the frame in which focus returns.
            return if progress > 0.01 {
                crate::views::components::modal_scrim(palette, progress, window, cx)
                    .into_any_element()
            } else {
                div().absolute().into_any_element()
            };
        }
        let view = root.read(cx);
        let state = &view.state;
        let adaptive = view.desired_adaptive();
        self.switches
            .sync_checked("toggle-cast-input", state.cast_input, now);
        self.switches
            .sync_checked("toggle-cast-audio", state.cast_audio, now);
        self.switches
            .sync_checked("toggle-expand-cast-adaptive", adaptive, now);
        if cx.reduce_motion() {
            self.switches.settle();
        } else if self.switches.step(now) {
            window.request_animation_frame();
        }
        let controls = SettingsControls {
            tab: self.tab,
            language_menu_open: self.language_menu_open,
            language_trigger: &self.language_trigger,
            language_scope: &self.language_scope,
            language_options: &self.language_options,
            kms_direction: view.desired_direction(),
            language: view.desired_language(cx),
            download_dir_setting: view.desired_download_dir(),
            saving_download_dir: view.services.settings.saving_download_dir(),
            expand_cast_fps: &self.numbers[0],
            expand_cast_bitrate: &self.numbers[1],
            adaptive,
            switches: &self.switches,
            language_progress: self.transitions.progress("language"),
            validation: self.drafts.each_ref().map(|draft| draft.validation),
        };
        let panel = SettingsView::render(state, controls, progress, palette, window, cx);
        div()
            .absolute()
            .inset_0()
            .child(panel)
            .on_key_down(cx.listener(Self::key_down))
            .focus_trap("settings-scope", &self.focus)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests;
