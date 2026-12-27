use super::{
    ExpandCastSettings, InputEvent, Number, NumberDraft, Save, SettingsWriter, async_mpsc, io, mpsc,
};

#[test]
fn validate_each_change_commit_once_on_enter_or_blur() {
    let mut draft = NumberDraft {
        last_commit: Some(30),
        validation: None,
    };
    let field = Number::Fps;
    let enter = InputEvent::PressEnter {
        secondary: false,
        shift: false,
    };
    for text in ["", "0", "145", "4.5"] {
        assert_eq!(draft.event(field, text, &InputEvent::Change), None);
        assert!(draft.validation.is_some());
        assert_eq!(draft.event(field, text, &enter), None);
    }
    for text in ["1", "14", "144"] {
        assert_eq!(draft.event(field, text, &InputEvent::Change), None);
        assert_eq!(draft.validation, None);
    }
    assert_eq!(draft.event(field, "144", &enter), Some(144));
    assert_eq!(draft.event(field, "144", &InputEvent::Blur), None);
    assert_eq!(draft.event(field, "60", &InputEvent::Blur), Some(60));
    assert_eq!(draft.event(field, "060", &InputEvent::Blur), None);
    assert_eq!(draft.event(field, "", &InputEvent::Change), None);
    assert_eq!(draft.event(field, "60", &InputEvent::Change), None);
    assert_eq!(draft.event(field, "60", &InputEvent::Blur), Some(60));
    for (text, ok) in [
        ("499", false),
        ("500", true),
        ("50000", true),
        ("50001", false),
    ] {
        assert_eq!(Number::Bitrate.parse(text).is_ok(), ok);
    }
}

#[test]
fn rapid_commits_compose_and_quit_drains_after_failure() {
    let (release, blocked) = mpsc::channel();
    let mut first_write = Some(blocked);
    let (mut writer, mut results) = SettingsWriter::start(move |save| {
        if let Some(gate) = first_write.take() {
            gate.recv().unwrap();
        }
        match save {
            Save::Tablet(s) if s.fps == 45 && s.bitrate_kbps == 500 => {
                Err(io::Error::other("full"))
            }
            _ => Ok(()),
        }
    });
    let initial = ExpandCastSettings::default();
    let first = ExpandCastSettings { fps: 45, ..initial };
    writer.request_tablet(initial, first);
    writer.request_tablet(initial, first); // Repeated Enter during a write.
    let second = ExpandCastSettings {
        bitrate_kbps: 500,
        ..writer.desired_tablet(initial)
    };
    writer.request_tablet(initial, second);
    let third = ExpandCastSettings {
        fps: 90,
        ..writer.desired_tablet(initial)
    };
    writer.request_tablet(initial, third);
    release.send(()).unwrap();
    writer.finish();
    let mut saved = initial;
    let mut feedback = None;
    for (expected, ok) in [(first, true), (second, false), (third, true)] {
        let (Save::Tablet(snapshot), result) = results.try_recv().unwrap() else {
            panic!()
        };
        assert_eq!(snapshot, expected);
        assert_eq!(result.is_ok(), ok);
        assert!(!writer.finish_tablet(&mut saved, &mut feedback, snapshot, result));
        assert!(feedback.is_none());
        assert_eq!(writer.desired_tablet(saved), third);
    }
    assert_eq!(saved.bitrate_kbps, 500);
    assert!(matches!(
        results.try_recv(),
        Err(async_mpsc::error::TryRecvError::Disconnected)
    ));
}

#[test]
fn final_failure_falls_back_to_last_confirmed_snapshot() {
    let initial = ExpandCastSettings::default();
    let first = ExpandCastSettings { fps: 45, ..initial };
    let (mut writer, mut results) = SettingsWriter::start(move |save| match save {
        Save::Tablet(s) if *s == initial => Err(io::Error::other("disk full")),
        _ => Ok(()),
    });
    writer.request_tablet(initial, first);
    writer.request_tablet(initial, initial); // Revert while first write is outstanding.
    writer.finish();
    let mut applied = initial;
    let mut feedback = None;
    for expected in [first, initial] {
        let (Save::Tablet(snapshot), result) = results.try_recv().unwrap() else {
            panic!()
        };
        assert_eq!(snapshot, expected);
        assert_eq!(
            writer.finish_tablet(&mut applied, &mut feedback, snapshot, result),
            expected == initial
        );
    }
    assert_eq!(applied, first);
    assert_eq!(writer.desired_tablet(applied), first);
    assert!(
        feedback
            .unwrap()
            .render(crate::i18n::Locale::English)
            .contains("disk full")
    );
}

#[cfg(target_os = "linux")]
#[test]
fn failed_tablet_save_restores_inputs_without_clobbering_new_edits() {
    use super::{SettingsAction, SettingsTab};
    use crate::app::window::tests::{start_window, test_app, workspace};
    use crate::{persisted::Store, state::AppState};
    use gpui_kit::HeadlessAppContext;

    let directory = tempfile::tempdir().unwrap();
    let store = Store(directory.path().to_owned());
    let mut app = test_app(false);
    let initial = ExpandCastSettings {
        fps: 30,
        bitrate_kbps: 6000,
        adaptive_bitrate: true,
    };
    let mut state = AppState::new();
    state.expand_cast_settings = initial;
    let root = workspace(&mut app, &store, state);
    let _tx = start_window(&mut app, &store, &root);
    let handle = app.update(|cx| cx.windows()[0]);
    let output = store.clone();
    let (writer, mut results) = SettingsWriter::start(move |save| match save {
        Save::Tablet(settings) if settings.fps == 60 || settings.bitrate_kbps == 500 => {
            Err(io::Error::other("disk full"))
        }
        _ => save.write(&output),
    });
    root.update(&mut app, |view, _| view.services.settings = writer);

    let open = |app: &mut HeadlessAppContext| {
        app.update_window(handle, |_, window, cx| {
            root.update(cx, |view, cx| view.show_settings(window, cx));
        })
        .unwrap();
        let panel = app.update(|cx| {
            root.read(cx)
                .settings_window
                .as_ref()
                .unwrap()
                .panel
                .clone()
        });
        panel.update(app, |panel, cx| {
            panel.tab = SettingsTab::Sharing;
            cx.notify();
        });
        panel
    };
    let panel = open(&mut app);
    let inputs = app.update(|cx| panel.read(cx).numbers.clone());
    let edit = |app: &mut HeadlessAppContext, field: Number, text: &'static str, enter: bool| {
        app.update_window(handle, |_, window, cx| {
            inputs[field as usize].update(cx, |input, cx| {
                input.set_value(text, window, cx);
                cx.emit(InputEvent::Change);
                if enter {
                    cx.emit(InputEvent::PressEnter {
                        secondary: false,
                        shift: false,
                    });
                }
            });
        })
        .unwrap();
    };
    // Hold back completion until the next edit, just as a slow disk can.
    let mut finish = |app: &mut HeadlessAppContext, success: bool| {
        assert!(app.update(|cx| root.read(cx).services.settings.tablet.latest.is_some()));
        let (save, result) = results.blocking_recv().unwrap();
        assert_eq!(result.is_ok(), success);
        root.update(app, |view, cx| view.settings_saved(save, result, cx));
    };

    edit(&mut app, Number::Fps, "60", true);
    finish(&mut app, false);
    edit(&mut app, Number::Bitrate, "500", true);
    finish(&mut app, false);
    panel.update(&mut app, |_, cx| cx.emit(SettingsAction::ToggleAdaptive));
    finish(&mut app, true);
    app.update_window(handle, |_, window, cx| {
        panel.update(cx, |panel, cx| panel.close(window, cx))
    })
    .unwrap();
    let reopened = open(&mut app);
    app.update(|cx| {
        let numbers = &reopened.read(cx).numbers;
        assert_eq!(&*numbers[0].read(cx).value(), "30");
        assert_eq!(&*numbers[1].read(cx).value(), "6000");
        let saved = ExpandCastSettings {
            adaptive_bitrate: false,
            ..initial
        };
        assert_eq!(root.read(cx).state.expand_cast_settings, saved);
        assert_eq!(store.load_expand_cast_settings(), saved);
    });

    edit(&mut app, Number::Bitrate, "500", true);
    edit(&mut app, Number::Bitrate, "950", false);
    finish(&mut app, false);
    app.update(|cx| assert_eq!(&*inputs[1].read(cx).value(), "950"));
    inputs[1].update(&mut app, |_, cx| cx.emit(InputEvent::Blur));
    finish(&mut app, true);
    assert_eq!(store.load_expand_cast_settings().bitrate_kbps, 950);
}
