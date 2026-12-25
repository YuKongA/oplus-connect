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

const TRAY_ICON_PNG: &[u8] = include_bytes!("../../assets/app-icon.png");

/// Extract the crisp inner hexagon glyph from `app-icon.png` as a monochrome
/// alpha-mask PNG suitable for a macOS `NSImage` template icon (`setTemplate(true)`).
fn build_tray_template_png(source_png: &[u8]) -> Option<Vec<u8>> {
    use image::imageops::FilterType;
    use image::{ImageFormat, Rgba, RgbaImage};
    use std::io::Cursor;

    let decoded = image::load_from_memory_with_format(source_png, ImageFormat::Png)
        .ok()?
        .to_rgba8();
    let (w, h) = decoded.dimensions();
    let mut mask = RgbaImage::new(w, h);
    let mut min_x = w;
    let mut min_y = h;
    let mut max_x = 0u32;
    let mut max_y = 0u32;

    for (x, y, px) in decoded.enumerate_pixels() {
        let [r, _g, b, a] = px.0;
        if a > 0 && b > r {
            let cov = (f32::from(b - r) / 140.0).clamp(0.0, 1.0) * (f32::from(a) / 255.0);
            let alpha = (cov * 255.0).round() as u8;
            if alpha > 2 {
                mask.put_pixel(x, y, Rgba([0, 0, 0, alpha]));
                if alpha > 16 {
                    min_x = min_x.min(x);
                    min_y = min_y.min(y);
                    max_x = max_x.max(x);
                    max_y = max_y.max(y);
                }
            }
        }
    }

    if min_x > max_x || min_y > max_y {
        return None;
    }

    let bw = max_x - min_x + 1;
    let bh = max_y - min_y + 1;
    // Add ~15% optical margin so the glyph weight matches standard macOS menu bar icons.
    let side = ((bw.max(bh) as f32) * 1.15).round() as u32;
    let ox = (side - bw) / 2;
    let oy = (side - bh) / 2;
    let mut canvas = RgbaImage::new(side, side);
    for y in 0..bh {
        for x in 0..bw {
            canvas.put_pixel(ox + x, oy + y, *mask.get_pixel(min_x + x, min_y + y));
        }
    }

    // 64x64 covers up to 3x Retina displays crisply when drawn at 18x18 pt.
    let resized = image::imageops::resize(&canvas, 64, 64, FilterType::Lanczos3);
    let mut out = Vec::new();
    resized
        .write_to(&mut Cursor::new(&mut out), ImageFormat::Png)
        .ok()?;
    Some(out)
}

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
        let icon_bytes = build_tray_template_png(TRAY_ICON_PNG);
        let data = NSData::with_bytes(icon_bytes.as_deref().unwrap_or(TRAY_ICON_PNG));
        if let Some(image) = NSImage::initWithData(NSImage::alloc(), &data) {
            image.setSize(NSSize::new(18.0, 18.0));
            if icon_bytes.is_some() {
                image.setTemplate(true);
            }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tray_template_icon_extracts_monochrome_hollow_glyph() {
        let bytes = build_tray_template_png(TRAY_ICON_PNG).expect("template png generated");
        let img = image::load_from_memory_with_format(&bytes, image::ImageFormat::Png)
            .unwrap()
            .to_rgba8();
        assert_eq!(img.dimensions(), (64, 64));
        // Outer corners and center diamond cutout must be transparent.
        assert_eq!(img.get_pixel(0, 0).0[3], 0);
        assert_eq!(img.get_pixel(63, 63).0[3], 0);
        assert_eq!(img.get_pixel(32, 32).0[3], 0);
        // Left and right ribbon bodies must be opaque monochrome black (for NSImage template).
        let left = img.get_pixel(16, 32).0;
        let right = img.get_pixel(48, 32).0;
        assert_eq!(left, [0, 0, 0, 255]);
        assert_eq!(right, [0, 0, 0, 255]);
    }
}
