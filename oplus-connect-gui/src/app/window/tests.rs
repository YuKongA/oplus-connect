use super::manage_windows;
use crate::app::AppServices;
use crate::assets::LocalAssets;
use crate::persisted::Store;
use crate::state::{AppEvent, AppState, DeviceInfo, NavTab};
use crate::state::{CastPhase, DaemonPollSnapshot};
use crate::{RootView, i18n, theme};
use gpui_kit::{
    AnyWindowHandle, AppContext as _, HeadlessAppContext, KeyUpEvent, Keystroke, PlatformInput,
};
use std::sync::Arc;
use std::{
    cell::RefCell,
    rc::Rc,
    time::{Duration, Instant},
};
use tokio::sync::mpsc;

pub(in crate::app) fn test_app(render: bool) -> HeadlessAppContext {
    HeadlessAppContext::with_platform(
        gpui_kit::platform::current_platform(true).text_system(),
        Arc::new(LocalAssets::new()),
        move || {
            if render {
                gpui_kit::platform::current_headless_renderer()
            } else {
                Ok(None)
            }
        },
    )
}

pub(in crate::app) fn workspace(
    app: &mut HeadlessAppContext,
    store: &Store,
    state: AppState,
) -> gpui_kit::Entity<RootView> {
    app.update(|cx| {
        cx.new(|cx| {
            let services = AppServices::new(store.clone(), cx);
            RootView::from_state(state, services, cx)
        })
    })
}

pub(in crate::app) fn start_window(
    app: &mut HeadlessAppContext,
    store: &Store,
    root: &gpui_kit::Entity<RootView>,
) -> mpsc::UnboundedSender<crate::tray::TrayCommand> {
    let (tx, rx) = mpsc::unbounded_channel();
    app.update(|cx| {
        gpui_kit::init(cx);
        i18n::init_with_preference(store.load_language_preference(), cx);
        theme::Theme::init_with_mode(store.load_theme_mode(), cx);
        cx.set_reduce_motion(true);
        manage_windows(cx, root.clone(), tx.clone(), rx);
    });
    app.run_until_parked();
    tx
}

pub(in crate::app) fn key(
    app: &mut HeadlessAppContext,
    handle: AnyWindowHandle,
    text: &'static str,
) {
    app.update_window(handle, |_, window, cx| {
        let keystroke = Keystroke::parse(text).unwrap();
        window.dispatch_keystroke(keystroke.clone(), cx);
        window.dispatch_event(PlatformInput::KeyUp(KeyUpEvent { keystroke }), cx);
    })
    .unwrap();
    app.run_until_parked();
}

fn check_dialog_insets(
    app: &mut HeadlessAppContext,
    window: AnyWindowHandle,
    card: &'static str,
    button: &'static str,
) {
    use gpui_kit::{px, test::TestWindowExt as _};
    app.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let panel = window.find(card).bounds();
        let close = window.find(button).bounds();
        let top = close.top() - panel.top();
        let right = panel.right() - close.right();
        assert_eq!(top, right, "{button} must be centered in the corner");
        assert!(
            top > px(0.) && close.size.width == close.size.height && close.size.width >= px(24.)
        );
    })
    .unwrap();
}

#[test]
fn keyboard_navigation_settings_and_approval_after_tray_close() {
    // CI needs neither a display nor a GPU. For visual inspection use the real
    // WGPU renderer and save each state to an explicitly supplied directory.
    let screenshots =
        std::env::var_os("OPLUS_CONNECT_TEST_SCREENSHOTS").map(std::path::PathBuf::from);
    let directory = tempfile::tempdir().unwrap();
    let store = Store(directory.path().to_owned());
    let mut app = test_app(screenshots.is_some());
    let root = workspace(&mut app, &store, AppState::new());
    let tx = start_window(&mut app, &store, &root);
    let frame = |app: &mut HeadlessAppContext, name: &str| {
        app.run_until_parked();
        let handle = app.update(|cx| cx.windows()[0]);
        app.update_window(handle, |_, window, cx| window.draw(cx).clear(cx))
            .unwrap();
        if let Some(dir) = &screenshots {
            app.capture_screenshot(handle)
                .unwrap()
                .save(dir.join(format!("{name}.png")))
                .unwrap();
        }
        handle
    };
    let handle = frame(&mut app, "devices");
    for (button, expected) in [
        ("enter", NavTab::DeviceDetail),
        ("space", NavTab::Notifications),
        ("enter", NavTab::Clipboard),
        ("enter", NavTab::FileTransfer),
    ] {
        key(&mut app, handle, "tab");
        key(&mut app, handle, button);
        assert_eq!(app.update(|cx| root.read(cx).state.active_tab), expected);
    }
    key(&mut app, handle, "tab");
    key(&mut app, handle, "space");
    frame(&mut app, "settings");
    check_dialog_insets(
        &mut app,
        handle,
        "settings-modal-card",
        "settings-modal-close",
    );
    let scope = app.update(|cx| {
        let view = root.read(cx);
        assert!(view.state.settings_open);
        view.settings_window
            .as_ref()
            .unwrap()
            .panel
            .read(cx)
            .focus
            .clone()
    });
    for direction in ["tab", "shift-tab"] {
        key(&mut app, handle, direction);
        app.update_window(handle, |_, window, cx| {
            assert!(scope.contains_focused(window, cx))
        })
        .unwrap();
    }
    // Start from a fully open panel, then exercise a real closing transition.
    app.update(|cx| cx.set_reduce_motion(false));
    key(&mut app, handle, "escape");
    assert!(!app.update(|cx| root.read(cx).state.settings_open));
    key(&mut app, handle, "tab");
    app.update_window(handle, |_, window, cx| {
        assert!(!scope.contains_focused(window, cx))
    })
    .unwrap();
    app.update(|cx| cx.set_reduce_motion(true));
    tx.send(crate::tray::TrayCommand::ToggleMainWindow).unwrap();
    app.run_until_parked();
    assert!(app.update(|cx| cx.windows().is_empty()));
    root.update(&mut app, |view, cx| {
        let event = AppEvent::IpcMessage(serde_json::json!({
            "event": "onConnectRequested", "data": {
                "device_name":"Test Phone", "device_address":"192.0.2.1", "connection_id":"1"
            }
        }));
        assert!(view.handle_app_event(event, cx));
        cx.notify();
    });
    let reopened = frame(&mut app, "approval");
    check_dialog_insets(&mut app, reopened, "approval-content", "dismiss-connection");
    assert_ne!(handle.window_id(), reopened.window_id());
    assert_eq!(
        app.update(|cx| root.read(cx).state.active_tab),
        NavTab::FileTransfer
    );
    assert_eq!(app.update(|cx| cx.windows().len()), 1);
    key(&mut app, reopened, "tab");
    key(&mut app, reopened, "escape");
    assert!(app.update(|cx| root.read(cx).state.connection_request.is_some()));
}

#[test]
fn recipient_keyboard_selection_revalidates_the_original_identity() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store(directory.path().to_owned());
    let screenshots =
        std::env::var_os("OPLUS_CONNECT_TEST_SCREENSHOTS").map(std::path::PathBuf::from);
    let mut app = test_app(screenshots.is_some());
    let mut state = AppState::new();
    state.active_tab = NavTab::FileTransfer;
    for id in ["a", "b"] {
        state.known_devices.push(DeviceInfo {
            device_id: id.into(),
            device_name: format!("Phone {id}"),
            is_connected: true,
            ..Default::default()
        });
        state.file_share_ready_devices.push(id.into());
    }
    let root = workspace(&mut app, &store, state);
    let _tx = start_window(&mut app, &store, &root);
    let handle = app.update(|cx| cx.windows()[0]);
    assert_ne!(app.update(|cx| cx.active_window()), Some(handle));
    let selected = Rc::new(RefCell::new(Vec::new()));
    let open = |app: &mut HeadlessAppContext| {
        let selected = selected.clone();
        app.update_window(handle, |_, window, cx| {
            root.update(cx, |view, cx| {
                view.choose_recipient(window, cx, move |_, id, _| selected.borrow_mut().push(id));
                assert!(!view.workspace_interactive());
                view.choose_recipient(window, cx, |_, _, _| panic!("nested selection"));
            });
        })
        .unwrap();
        app.run_until_parked();
        app.update_window(handle, |_, window, cx| {
            window.draw(cx).clear(cx);
            assert!(
                root.read(cx)
                    .recipient
                    .as_ref()
                    .unwrap()
                    .focus
                    .contains_focused(window, cx)
            );
        })
        .unwrap();
    };
    open(&mut app);
    if let Some(dir) = screenshots {
        app.capture_screenshot(handle)
            .unwrap()
            .save(dir.join("recipients.png"))
            .unwrap();
    }
    key(&mut app, handle, "escape");
    assert!(selected.borrow().is_empty());
    app.update_window(handle, |_, window, cx| {
        assert!(root.read(cx).focus_handle.is_focused(window))
    })
    .unwrap();
    open(&mut app);
    key(&mut app, handle, "tab");
    key(&mut app, handle, "tab");
    key(&mut app, handle, "enter");
    assert_eq!(&*selected.borrow(), &["b"]);
    open(&mut app);
    key(&mut app, handle, "tab");
    root.update(&mut app, |view, cx| {
        view.state.mark_device_disconnected("a");
        cx.notify()
    });
    key(&mut app, handle, "space");
    assert!(app.update(|cx| root.read(cx).workspace_interactive()));
    assert_eq!(&*selected.borrow(), &["b"]);
    root.update(&mut app, |view, _| {
        view.state
            .known_devices
            .iter_mut()
            .find(|d| d.device_id == "a")
            .unwrap()
            .is_connected = true;
    });
    open(&mut app);
    root.update(&mut app,|view,cx| {
        view.handle_app_event(AppEvent::IpcMessage(serde_json::json!({
            "event":"onConnectRequested","data":{"device_address":"192.0.2.1","connection_id":"request"}
        })),cx);
        cx.notify();
    });
    app.run_until_parked();
    app.update_window(handle, |_, window, cx| {
        window.draw(cx).clear(cx);
        assert!(root.read(cx).recipient.is_none());
        assert!(root.read(cx).state.connection_request.is_some());
    })
    .unwrap();
    assert_eq!(app.update(|cx| cx.active_window()), Some(handle));
    assert_eq!(&*selected.borrow(), &["b"]);
}

#[test]
fn empty_poll_started_before_a_phone_request_preserves_the_share() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store(directory.path().to_owned());
    let mut app = test_app(false);
    let root = workspace(&mut app, &store, AppState::new());
    root.update(&mut app, |view, cx| {
        let started = Instant::now();
        view.state.remember_connected_device(DeviceInfo {
            device_id: "phone".into(),
            is_connected: true,
            device_type: "phone".into(),
            ..Default::default()
        });
        view.sessions.share_started_at = Some(started);
        view.state.cast.device_id = "phone".into();
        view.state.cast.phase = CastPhase::Starting;
        view.handle_app_event(
            AppEvent::DaemonPolled(Box::new(DaemonPollSnapshot {
                devices_requested_at: started - Duration::from_millis(1),
                transfers_requested_at: started,
                devices: Ok(vec![]),
                remote: Ok(None),
                status: Err("offline".into()),
                discovered_devices: Ok(vec![]),
                file_transfers: Err("offline".into()),
            })),
            cx,
        );
        assert!(view.state.known_devices[0].is_connected);
        assert_eq!(view.state.cast.phase, CastPhase::Starting);
    });
}

fn save_frame(app: &mut HeadlessAppContext, handle: AnyWindowHandle, name: &str) {
    app.run_until_parked();
    app.update_window(handle, |_, window, cx| window.draw(cx).clear(cx))
        .unwrap();
    if let Some(dir) = std::env::var_os("OPLUS_CONNECT_TEST_SCREENSHOTS") {
        app.capture_screenshot(handle)
            .unwrap()
            .save(std::path::PathBuf::from(dir).join(format!("{name}.png")))
            .unwrap();
    }
}

fn visual_app() -> HeadlessAppContext {
    test_app(std::env::var_os("OPLUS_CONNECT_TEST_SCREENSHOTS").is_some())
}

#[test]
fn file_progress_repaints_live_rows_without_rebuilding_static_regions() {
    use oplus_connect_daemon::file_share::FileTransferRecord;
    let dir = tempfile::tempdir().unwrap();
    let store = Store(dir.path().to_owned());
    let mut app = visual_app();
    let mut state = AppState::new();
    state.active_tab = NavTab::FileTransfer;
    state.known_devices.push(DeviceInfo {
        device_id: "phone".into(),
        device_name: "Phone".into(),
        is_connected: true,
        ..Default::default()
    });
    state.file_share_ready_devices.push("phone".into());
    let mut record = FileTransferRecord::new(
        "live".into(),
        "phone".into(),
        "outgoing",
        "sending",
        vec!["Video.mp4".into()],
        100,
        None,
    );
    for i in 0..50 {
        let mut done = record.clone();
        done.id = i.to_string();
        done.files = vec![format!("Image-{i}.jpg")];
        done.state = "done".into();
        state.transfers.apply_event(done, |_| {});
    }
    state
        .transfers
        .apply_event(record.clone(), |_| unreachable!());
    let root = workspace(&mut app, &store, state);
    let _tx = start_window(&mut app, &store, &root);
    let handle = app.update(|cx| cx.windows()[0]);
    save_frame(&mut app, handle, "file-initial");
    let counts =
        |app: &mut HeadlessAppContext| app.update(|cx| root.read(cx).regions.render_counts(cx));
    let before = counts(&mut app);
    assert!(before.iter().all(|n| *n > 0));
    let start = Instant::now();
    for sent in 1..=12 {
        record.transferred_bytes = sent * 5;
        root.update(&mut app, |view, cx| {
            view.handle_app_event(AppEvent::Transfer(record.clone()), cx);
        });
        app.update_window(handle, |_, window, cx| window.draw(cx).clear(cx))
            .unwrap();
    }
    let elapsed = start.elapsed();
    let after = counts(&mut app);
    eprintln!("12 progress frames (50 history rows): {before:?} -> {after:?}, {elapsed:?}");
    assert_eq!(after, [before[0], before[1], before[2] + 12, before[3]]);
    save_frame(&mut app, handle, "file-progress");
    record.state = "done".into();
    record.transferred_bytes = 100;
    root.update(&mut app, |view, cx| {
        view.handle_app_event(AppEvent::Transfer(record), cx);
    });
    save_frame(&mut app, handle, "file-finished");
    assert!(counts(&mut app)[3] > after[3]);
}

#[test]
fn language_menu_returns_focus_and_does_not_steal_approval() {
    use gpui_kit::{MouseButton, MouseDownEvent, MouseUpEvent, point, px};
    let dir = tempfile::tempdir().unwrap();
    let store = Store(dir.path().to_owned());
    let mut app = visual_app();
    let root = workspace(&mut app, &store, AppState::new());
    let _tx = start_window(&mut app, &store, &root);
    let handle = app.update(|cx| cx.windows()[0]);
    let panel = app
        .update_window(handle, |_, window, cx| {
            root.update(cx, |view, cx| {
                view.show_settings(window, cx);
                view.settings_window.as_ref().unwrap().panel.clone()
            })
        })
        .unwrap();
    save_frame(&mut app, handle, "settings-general");
    let assert_trigger = |app: &mut HeadlessAppContext| {
        app.update_window(handle, |_, window, cx| {
            assert!(!panel.read(cx).language_menu_open);
            assert!(panel.read(cx).language_trigger.is_focused(window));
        })
        .unwrap()
    };
    app.update_window(handle, |_, window, cx| {
        panel.read(cx).language_trigger.clone().focus(window, cx)
    })
    .unwrap();
    key(&mut app, handle, "enter");
    save_frame(&mut app, handle, "language");
    app.update_window(handle, |_, window, cx| {
        assert!(panel.read(cx).language_menu_open);
        assert!(!panel.read(cx).language_trigger.is_focused(window));
        window.blur(cx);
    })
    .unwrap();
    app.run_until_parked();
    key(&mut app, handle, "down");
    key(&mut app, handle, "enter");
    assert_trigger(&mut app);
    assert_eq!(
        app.update(|cx| root.read(cx).desired_language(cx)),
        i18n::LanguagePreference::English
    );
    key(&mut app, handle, "enter");
    key(&mut app, handle, "escape");
    assert_trigger(&mut app);
    key(&mut app, handle, "space");
    app.update_window(handle, |_, window, cx| {
        assert!(panel.read(cx).language_menu_open);
        window.draw(cx).clear(cx);
        let position = point(px(50.), px(120.));
        window.dispatch_event(
            PlatformInput::MouseDown(MouseDownEvent {
                position,
                button: MouseButton::Left,
                click_count: 1,
                first_mouse: false,
                modifiers: Default::default(),
            }),
            cx,
        );
        window.dispatch_event(
            PlatformInput::MouseUp(MouseUpEvent {
                position,
                button: MouseButton::Left,
                click_count: 1,
                modifiers: Default::default(),
            }),
            cx,
        );
    })
    .unwrap();
    app.run_until_parked();
    assert_trigger(&mut app);
    app.update_window(handle, |_, window, cx| window.blur(cx))
        .unwrap();
    app.run_until_parked();
    app.update_window(handle, |_, window, cx| {
        assert!(panel.read(cx).focus.contains_focused(window, cx));
        panel.read(cx).language_trigger.clone().focus(window, cx);
    })
    .unwrap();
    key(&mut app, handle, "enter");
    root.update(&mut app,|view,cx| {
        view.handle_app_event(AppEvent::IpcMessage(serde_json::json!({"event":"onConnectRequested","data":{"device_address":"192.0.2.1","connection_id":"request"}})),cx);
        cx.notify();
    });
    save_frame(&mut app, handle, "language-approval");
    app.update_window(handle, |_, window, cx| {
        assert!(root.read(cx).state.connection_request.is_some());
        assert!(!panel.read(cx).language_menu_open);
        assert!(!panel.read(cx).focus.contains_focused(window, cx));
    })
    .unwrap();
}

#[test]
fn a_single_recipient_still_requires_review_and_cancellation_releases_images() {
    use base64::Engine;
    let dir = tempfile::tempdir().unwrap();
    let stage = tempfile::tempdir().unwrap();
    let store = Store(dir.path().to_owned());
    let mut app = visual_app();
    let mut state = AppState::new();
    state.active_tab = NavTab::FileTransfer;
    state.known_devices.push(DeviceInfo {
        device_id: "p".into(),
        device_name: "Test phone".into(),
        is_connected: true,
        ..Default::default()
    });
    state.file_share_ready_devices.push("p".into());
    let root = workspace(&mut app, &store, state);
    let _tx = start_window(&mut app, &store, &root);
    let handle = app.update(|cx| cx.windows()[0]);
    let png = base64::engine::general_purpose::STANDARD
        .decode(crate::icons::TEST_PNG)
        .unwrap();
    app.update_window(handle, |_, window, cx| {
        root.update(cx, |view, cx| {
            view.review_clipboard_images(vec![png; 5], stage.path(), window, cx)
        });
    })
    .unwrap();
    save_frame(&mut app, handle, "clipboard-first");
    app.update_window(handle, |_, window, cx| {
        root.update(cx, |view, cx| {
            view.finish_recipient(Some(0), window, cx);
            assert!(
                view.recipient.is_some(),
                "must not submit a partially reviewed batch"
            );
        })
    })
    .unwrap();
    key(&mut app, handle, "tab");
    key(&mut app, handle, "enter");
    save_frame(&mut app, handle, "clipboard-last");
    assert!(app.update(|cx| root.read(cx).recipient.as_ref().unwrap().ready(cx)));
    key(&mut app, handle, "escape");
    assert!(app.update(|cx| root.read(cx).workspace_interactive()));
    app.run_until_parked();
    assert!(std::fs::read_dir(stage.path()).unwrap().next().is_none());
}

#[test]
fn cast_failure_survives_closed_and_can_be_reopened_from_the_keyboard() {
    use crate::state::CastEvent;
    use gpui_kit::component::WindowExt as _;
    let dir = tempfile::tempdir().unwrap();
    let store = Store(dir.path().to_owned());
    let mut app = visual_app();
    let mut state = AppState::new();
    state.known_devices.push(DeviceInfo {
        device_id: "p".into(),
        device_name: "Test Phone".into(),
        device_type: "phone".into(),
        is_connected: true,
        ..Default::default()
    });
    state.cast.device_id = "p".into();
    state.cast.phase = CastPhase::Starting;
    state.device_actions_collapsed = true;
    let root = workspace(&mut app, &store, state);
    let _tx = start_window(&mut app, &store, &root);
    let handle = app.update(|cx| cx.windows()[0]);
    root.update(&mut app, |view, cx| {
        let generation = view.state.cast.generation;
        let event = |event| AppEvent::CastChanged { generation, event };
        assert!(view.handle_app_event(
            event(CastEvent::Error("Media connection timed out".into())),
            cx
        ));
        assert!(!view.handle_app_event(event(CastEvent::Closed), cx));
        assert_eq!(view.state.cast.phase, CastPhase::Failed);
        assert_eq!(
            view.state
                .cast
                .detail
                .render(i18n::Locale::English)
                .as_str(),
            "Media connection timed out"
        );
        cx.notify();
    });
    save_frame(&mut app, handle, "cast-failed");
    // Four pages, settings, the phone and its warning button.
    for _ in 0..7 {
        key(&mut app, handle, "tab");
    }
    key(&mut app, handle, "enter");
    save_frame(&mut app, handle, "cast-details");
    assert!(
        app.update_window(handle, |_, window, cx| {
            use gpui_kit::{component::ActiveTheme as _, test::TestWindowExt as _};
            window.render_frame(cx);
            assert_eq!(cx.theme().overlay.a, 0.0);
            let _ = window.find("dialog-modal-scrim");
            window.has_active_dialog(cx)
        })
        .unwrap()
    );
    key(&mut app, handle, "tab");
    key(&mut app, handle, "space");
    assert!(
        !app.update_window(handle, |_, window, cx| window.has_active_dialog(cx))
            .unwrap()
    );
    key(&mut app, handle, "enter");
    assert!(
        app.update_window(handle, |_, window, cx| window.has_active_dialog(cx))
            .unwrap()
    );
    key(&mut app, handle, "escape");
    assert!(
        !app.update_window(handle, |_, window, cx| window.has_active_dialog(cx))
            .unwrap()
    );
    root.update(&mut app, |view, cx| {
        view.state.cast.phase = CastPhase::Stopping;
        let generation = view.state.cast.generation;
        view.handle_app_event(
            AppEvent::CastChanged {
                generation,
                event: CastEvent::Error("cancelled".into()),
            },
            cx,
        );
        assert_eq!(view.state.cast.phase, CastPhase::Idle);
        view.state.cast.phase = CastPhase::Starting;
        view.fail_cast(
            i18n::Message::with_detail("session.cast.open_failed", "display unavailable"),
            cx,
        );
        assert!(!view.handle_app_event(
            AppEvent::CastChanged {
                generation,
                event: CastEvent::Closed
            },
            cx
        ));
        assert_eq!(view.state.cast.phase, CastPhase::Failed);
    });
}

#[test]
fn shutdown_drains_both_writers_into_the_injected_directory() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store(directory.path().to_owned());
    let mut app = test_app(false);
    let root = workspace(&mut app, &store, AppState::new());
    root.update(&mut app, |view, _| {
        view.state.remember_connected_device(DeviceInfo {
            device_id: "test-device".into(),
            is_connected: true,
            ..Default::default()
        });
        view.state.cast_audio = false;
        view.save_cast_preferences();
    });
    // Keep the entity alive until GPUI's real shutdown observer has run.
    drop(app);
    let devices: Vec<DeviceInfo> = serde_json::from_slice(
        &std::fs::read(directory.path().join("known-devices.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(devices[0].device_id, "test-device");
    assert_eq!(store.load_cast_settings(), (false, true, true));
}
