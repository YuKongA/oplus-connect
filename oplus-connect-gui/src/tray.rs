use crate::i18n::Locale;
use std::sync::mpsc::Receiver;
use tokio::sync::mpsc::UnboundedSender;

pub enum TrayCommand {
    ToggleMainWindow,
    ShowMainWindow,
    Quit,
}

struct Tray {
    commands: UnboundedSender<TrayCommand>,
    locale: Locale,
}

impl ksni::Tray for Tray {
    fn id(&self) -> String {
        "oplus-connect".into()
    }

    fn icon_name(&self) -> String {
        "oplus-connect".into()
    }

    fn title(&self) -> String {
        self.locale.text("app.title").into()
    }

    fn activate(&mut self, _x: i32, _y: i32, _xdg_token: Option<String>) {
        let _ = self.commands.send(TrayCommand::ToggleMainWindow);
    }
    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        use ksni::menu::{MenuItem, StandardItem};

        vec![
            StandardItem {
                label: self.locale.text("tray.show").into(),
                activate: Box::new(|tray: &mut Tray, _| {
                    let _ = tray.commands.send(TrayCommand::ShowMainWindow);
                }),
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            StandardItem {
                label: self.locale.text("tray.quit").into(),
                activate: Box::new(|tray: &mut Tray, _| {
                    let _ = tray.commands.send(TrayCommand::Quit);
                }),
                ..Default::default()
            }
            .into(),
        ]
    }
}

/// Starts the tray service and forwards menu actions to GPUI.
pub fn start(commands: UnboundedSender<TrayCommand>, locale: Locale, updates: Receiver<Locale>) {
    std::thread::Builder::new()
        .name("oplus-connect-tray".into())
        .spawn(move || {
            use ksni::blocking::TrayMethods;

            let tray = Tray { commands, locale };
            match tray.spawn() {
                Ok(handle) => {
                    for locale in updates {
                        if handle.update(|tray| tray.locale = locale).is_none() {
                            break;
                        }
                    }
                }
                Err(error) => {
                    tracing::warn!("system tray unavailable: {error}");
                }
            }
        })
        .expect("failed to start system tray thread");
}
