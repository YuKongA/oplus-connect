use super::TrayCommand;
use crate::i18n::Locale;
use dispatch2::DispatchQueue;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{
    AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel,
};
use objc2_app_kit::{
    NSImage, NSMenu, NSMenuItem, NSSquareStatusItemLength, NSStatusBar, NSStatusItem,
};
use objc2_foundation::{NSData, NSObject, NSSize, NSString};
use std::cell::RefCell;
use std::sync::mpsc::Receiver;
use tokio::sync::mpsc::UnboundedSender;

const TRAY_ICON_PNG: &[u8] = include_bytes!("../../assets/logo.png");

struct TrayMenuTargetIvars {
    commands: UnboundedSender<TrayCommand>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = TrayMenuTargetIvars]
    struct TrayMenuTarget;

    impl TrayMenuTarget {
        #[unsafe(method(showMainWindow:))]
        fn show_main_window(&self, _sender: Option<&AnyObject>) {
            let _ = self.ivars().commands.send(TrayCommand::ShowMainWindow);
        }

        #[unsafe(method(quitApp:))]
        fn quit_app(&self, _sender: Option<&AnyObject>) {
            let _ = self.ivars().commands.send(TrayCommand::Quit);
        }
    }
);

impl TrayMenuTarget {
    fn new(commands: UnboundedSender<TrayCommand>, mtm: MainThreadMarker) -> Retained<Self> {
        let this = mtm
            .alloc::<Self>()
            .set_ivars(TrayMenuTargetIvars { commands });
        // SAFETY: `NSObject::init` initializes the newly allocated object.
        unsafe { msg_send![super(this), init] }
    }
}

struct MacTrayState {
    item: Retained<NSStatusItem>,
    _target: Retained<TrayMenuTarget>,
    show_item: Retained<NSMenuItem>,
    quit_item: Retained<NSMenuItem>,
}

thread_local! {
    static TRAY_STATE: RefCell<Option<MacTrayState>> = const { RefCell::new(None) };
}

fn install_status_item(commands: UnboundedSender<TrayCommand>, locale: Locale) {
    let Some(mtm) = MainThreadMarker::new() else {
        tracing::warn!("macOS status bar setup must run on the main thread");
        return;
    };

    let status_bar = NSStatusBar::systemStatusBar();
    let item = status_bar.statusItemWithLength(NSSquareStatusItemLength);
    if let Some(button) = item.button(mtm) {
        let data = NSData::with_bytes(TRAY_ICON_PNG);
        if let Some(image) = NSImage::initWithData(NSImage::alloc(), &data) {
            image.setSize(NSSize::new(18.0, 18.0));
            button.setImage(Some(&image));
        } else {
            button.setTitle(&NSString::from_str("OC"));
        }
        button.setToolTip(Some(&NSString::from_str(locale.text("app.title"))));
    }

    let target = TrayMenuTarget::new(commands, mtm);
    let menu = NSMenu::new(mtm);
    let empty_key = NSString::from_str("");

    // SAFETY: `showMainWindow:` and `quitApp:` are valid selectors on `TrayMenuTarget`.
    let show_item = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            mtm.alloc(),
            &NSString::from_str(locale.text("tray.show")),
            Some(sel!(showMainWindow:)),
            &empty_key,
        )
    };
    // SAFETY: `target` is retained in `MacTrayState` for the lifetime of the menu item.
    unsafe { show_item.setTarget(Some(&target)) };

    // SAFETY: `quitApp:` is a valid selector on `TrayMenuTarget`.
    let quit_item = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            mtm.alloc(),
            &NSString::from_str(locale.text("tray.quit")),
            Some(sel!(quitApp:)),
            &empty_key,
        )
    };
    // SAFETY: `target` is retained in `MacTrayState` for the lifetime of the menu item.
    unsafe { quit_item.setTarget(Some(&target)) };

    menu.addItem(&show_item);
    menu.addItem(&NSMenuItem::separatorItem(mtm));
    menu.addItem(&quit_item);
    item.setMenu(Some(&menu));

    TRAY_STATE.with(|slot| {
        *slot.borrow_mut() = Some(MacTrayState {
            item,
            _target: target,
            show_item,
            quit_item,
        });
    });
}

fn update_locale(locale: Locale) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    TRAY_STATE.with(|slot| {
        let borrow = slot.borrow();
        let Some(state) = borrow.as_ref() else {
            return;
        };
        state
            .show_item
            .setTitle(&NSString::from_str(locale.text("tray.show")));
        state
            .quit_item
            .setTitle(&NSString::from_str(locale.text("tray.quit")));
        if let Some(button) = state.item.button(mtm) {
            button.setToolTip(Some(&NSString::from_str(locale.text("app.title"))));
        }
    });
}

/// Installs the macOS menu bar item on the main queue and listens for locale changes.
pub fn start(commands: UnboundedSender<TrayCommand>, locale: Locale, updates: Receiver<Locale>) {
    DispatchQueue::main().exec_async(move || {
        install_status_item(commands, locale);
    });

    std::thread::Builder::new()
        .name("oplus-connect-tray".into())
        .spawn(move || {
            for locale in updates {
                DispatchQueue::main().exec_async(move || {
                    update_locale(locale);
                });
            }
        })
        .expect("failed to start macOS tray locale thread");
}
