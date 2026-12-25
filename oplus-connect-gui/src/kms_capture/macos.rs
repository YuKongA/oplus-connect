//! Native macOS global input capture via `CGEventTap` + `CGAssociateMouseAndMouseCursorPosition`.
//!
//! Monitors the configured outer desktop edge (`ExitDirection::Left` or `Right`).
//! When the pointer pushes across that edge while armed, cursor motion is detached
//! from the local pointer (`CGAssociateMouseAndMouseCursorPosition(false)`) and all
//! mouse, wheel, and keyboard events are suppressed locally and forwarded to the tablet.
//! A `Drop` guard unconditionally restores cursor association on every exit path.

use super::{CaptureEvent, ReturnRequest, capture_idle_release};
use crate::kms_settings::ExitDirection;
use anyhow::{Context, Result, anyhow, ensure};
use core::ffi::c_void;
use core::ptr::{self, NonNull};
use objc2_core_foundation::{
    CFBoolean, CFDictionary, CFMachPort, CFRetained, CFRunLoop, CFString, CGPoint, CGRect,
    kCFBooleanTrue, kCFRunLoopCommonModes, kCFTypeDictionaryKeyCallBacks,
    kCFTypeDictionaryValueCallBacks,
};
use objc2_core_graphics::{
    CGAssociateMouseAndMouseCursorPosition, CGDirectDisplayID, CGDisplayBounds, CGError, CGEvent,
    CGEventField, CGEventFlags, CGEventMask, CGEventTapLocation, CGEventTapOptions,
    CGEventTapPlacement, CGEventTapProxy, CGEventType, CGGetActiveDisplayList,
    CGWarpMouseCursorPosition,
};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::thread;
use std::time::{Duration, Instant};
use tokio::sync::{Notify, mpsc, watch};

const MAX_DISPLAYS: usize = 32;
const EDGE_TOLERANCE_PX: f64 = 1.0;

// macOS hardware keycodes for modifier keys and Escape (HIToolbox Events.h).
const KVK_ESCAPE: u16 = 0x35;
const KVK_RIGHT_COMMAND: u16 = 0x36;
const KVK_LEFT_COMMAND: u16 = 0x37;
const KVK_LEFT_SHIFT: u16 = 0x38;
const KVK_CAPS_LOCK: u16 = 0x39;
const KVK_LEFT_OPTION: u16 = 0x3A;
const KVK_LEFT_CONTROL: u16 = 0x3B;
const KVK_RIGHT_SHIFT: u16 = 0x3C;
const KVK_RIGHT_OPTION: u16 = 0x3D;
const KVK_RIGHT_CONTROL: u16 = 0x3E;

// Device-dependent modifier flag bits from IOKit `IOLLEvent.h`.
const NX_DEVICELCTLKEYMASK: u64 = 0x0000_0001;
const NX_DEVICELSHIFTKEYMASK: u64 = 0x0000_0002;
const NX_DEVICERSHIFTKEYMASK: u64 = 0x0000_0004;
const NX_DEVICELCMDKEYMASK: u64 = 0x0000_0008;
const NX_DEVICERCMDKEYMASK: u64 = 0x0000_0010;
const NX_DEVICELALTKEYMASK: u64 = 0x0000_0020;
const NX_DEVICERALTKEYMASK: u64 = 0x0000_0040;
const NX_DEVICERCTLKEYMASK: u64 = 0x0000_2000;

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    static kAXTrustedCheckOptionPrompt: *const CFString;
    fn AXIsProcessTrusted() -> bool;
    fn AXIsProcessTrustedWithOptions(options: *const CFDictionary) -> bool;
}

/// Check macOS Accessibility permission, optionally prompting the user with the
/// system System Settings dialog if permission has not yet been granted.
fn ensure_accessibility_permission() -> Result<()> {
    // SAFETY: `AXIsProcessTrusted` takes no pointers and is thread-safe.
    if unsafe { AXIsProcessTrusted() } {
        return Ok(());
    }
    // Prompt the user once via the standard macOS Accessibility prompt.
    let trusted = unsafe {
        let key: *const c_void = kAXTrustedCheckOptionPrompt.cast();
        let val_ref: Option<&CFBoolean> = kCFBooleanTrue;
        if let Some(val_ref) = val_ref
            && !key.is_null()
        {
            let mut keys = [key];
            let mut vals = [ptr::from_ref(val_ref).cast::<c_void>()];
            if let Some(dict) = CFDictionary::new(
                None,
                keys.as_mut_ptr(),
                vals.as_mut_ptr(),
                1,
                &kCFTypeDictionaryKeyCallBacks,
                &kCFTypeDictionaryValueCallBacks,
            ) {
                AXIsProcessTrustedWithOptions(ptr::from_ref(&*dict))
            } else {
                AXIsProcessTrusted()
            }
        } else {
            AXIsProcessTrusted()
        }
    };
    if !trusted {
        return Err(crate::diagnostic::error(
            "diagnostics.kms.accessibility_permission_denied",
        ));
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct ZoneBounds {
    left: f64,
    right: f64,
    top: f64,
    bottom: f64,
}

#[derive(Clone, Debug, PartialEq)]
struct Desktop {
    left: f64,
    top: f64,
    right: f64,
    bottom: f64,
    width: u32,
    height: u32,
    direction: ExitDirection,
    edge_zones: Vec<ZoneBounds>,
}

impl Desktop {
    fn from_display_rects(rects: &[CGRect], direction: ExitDirection) -> Result<Self> {
        ensure!(!rects.is_empty(), "No active macOS displays found");
        let mut left = f64::INFINITY;
        let mut top = f64::INFINITY;
        let mut right = f64::NEG_INFINITY;
        let mut bottom = f64::NEG_INFINITY;
        for rect in rects {
            ensure!(
                rect.size.width > 0.0 && rect.size.height > 0.0,
                "CoreGraphics returned an empty display rectangle"
            );
            left = left.min(rect.origin.x);
            top = top.min(rect.origin.y);
            right = right.max(rect.origin.x + rect.size.width);
            bottom = bottom.max(rect.origin.y + rect.size.height);
        }
        let width = ((right - left).round() as i64)
            .try_into()
            .context("Desktop width exceeds capture range")?;
        let height = ((bottom - top).round() as i64)
            .try_into()
            .context("Desktop height exceeds capture range")?;
        ensure!(width > 0 && height > 0, "Desktop dimensions are empty");

        let mut edge_zones = Vec::new();
        for rect in rects {
            let r_left = rect.origin.x;
            let r_right = rect.origin.x + rect.size.width;
            let r_top = rect.origin.y;
            let r_bottom = rect.origin.y + rect.size.height - 1.0;
            let is_edge = match direction {
                ExitDirection::Left => (r_left - left).abs() <= EDGE_TOLERANCE_PX,
                ExitDirection::Right => (r_right - right).abs() <= EDGE_TOLERANCE_PX,
            };
            if is_edge {
                edge_zones.push(ZoneBounds {
                    left: r_left,
                    right: (r_right - 1.0).max(r_left),
                    top: r_top,
                    bottom: r_bottom.max(r_top),
                });
            }
        }
        ensure!(
            !edge_zones.is_empty(),
            "No configured outer desktop edge is available"
        );
        Ok(Self {
            left,
            top,
            right,
            bottom,
            width,
            height,
            direction,
            edge_zones,
        })
    }

    /// Detect whether the cursor is pushing against the configured outer edge.
    fn edge_hit(&self, cursor: (f64, f64), dx: f64) -> Option<(ZoneBounds, (f64, f64))> {
        let crossed = match self.direction {
            ExitDirection::Left => cursor.0 <= self.left + EDGE_TOLERANCE_PX && dx < 0.0,
            ExitDirection::Right => cursor.0 >= self.right - 1.0 - EDGE_TOLERANCE_PX && dx > 0.0,
        };
        if !crossed {
            return None;
        }
        let zone = self.edge_zones.iter().copied().find(|z| {
            cursor.1 >= z.top - EDGE_TOLERANCE_PX && cursor.1 <= z.bottom + EDGE_TOLERANCE_PX
        })?;
        Some((zone, self.entry_position(cursor)))
    }

    fn entry_position(&self, cursor: (f64, f64)) -> (f64, f64) {
        let y = ((cursor.1 - self.top) / f64::from(self.height)).clamp(0.0, 1.0);
        let x = match self.direction {
            ExitDirection::Left => 1.0,
            ExitDirection::Right => 0.0,
        };
        (x, y)
    }

    fn return_position(&self, zone: ZoneBounds, pct_y: f64) -> (f64, f64) {
        let y = (self.top + pct_y.clamp(0.0, 1.0) * f64::from(self.height))
            .clamp(zone.top, zone.bottom);
        let x = match self.direction {
            ExitDirection::Left => (zone.left + 7.0).min(zone.right),
            ExitDirection::Right => (zone.right + 1.0 - 7.0).max(zone.left),
        };
        (x, y)
    }
}

fn query_active_display_rects() -> Result<Vec<CGRect>> {
    let mut ids = [0 as CGDirectDisplayID; MAX_DISPLAYS];
    let mut count = 0u32;
    // SAFETY: `ids` has capacity `MAX_DISPLAYS` and `count` is a valid out-pointer.
    let err = unsafe { CGGetActiveDisplayList(MAX_DISPLAYS as u32, ids.as_mut_ptr(), &mut count) };
    ensure!(
        err == CGError::Success,
        "CGGetActiveDisplayList failed ({err:?})"
    );
    let rects = ids[..(count as usize).min(MAX_DISPLAYS)]
        .iter()
        .map(|&id| CGDisplayBounds(id))
        .collect();
    Ok(rects)
}

/// Map macOS `CGEventFlags` + modifier hardware `CGKeyCode` to pressed state.
fn modifier_key_pressed(keycode: u16, flags: CGEventFlags) -> Option<bool> {
    let raw = flags.0;
    Some(match keycode {
        KVK_LEFT_SHIFT => {
            if (raw & (NX_DEVICELSHIFTKEYMASK | NX_DEVICERSHIFTKEYMASK)) != 0 {
                (raw & NX_DEVICELSHIFTKEYMASK) != 0
            } else {
                flags.contains(CGEventFlags::MaskShift)
            }
        }
        KVK_RIGHT_SHIFT => {
            if (raw & (NX_DEVICELSHIFTKEYMASK | NX_DEVICERSHIFTKEYMASK)) != 0 {
                (raw & NX_DEVICERSHIFTKEYMASK) != 0
            } else {
                flags.contains(CGEventFlags::MaskShift)
            }
        }
        KVK_LEFT_CONTROL => {
            if (raw & (NX_DEVICELCTLKEYMASK | NX_DEVICERCTLKEYMASK)) != 0 {
                (raw & NX_DEVICELCTLKEYMASK) != 0
            } else {
                flags.contains(CGEventFlags::MaskControl)
            }
        }
        KVK_RIGHT_CONTROL => {
            if (raw & (NX_DEVICELCTLKEYMASK | NX_DEVICERCTLKEYMASK)) != 0 {
                (raw & NX_DEVICERCTLKEYMASK) != 0
            } else {
                flags.contains(CGEventFlags::MaskControl)
            }
        }
        KVK_LEFT_OPTION => {
            if (raw & (NX_DEVICELALTKEYMASK | NX_DEVICERALTKEYMASK)) != 0 {
                (raw & NX_DEVICELALTKEYMASK) != 0
            } else {
                flags.contains(CGEventFlags::MaskAlternate)
            }
        }
        KVK_RIGHT_OPTION => {
            if (raw & (NX_DEVICELALTKEYMASK | NX_DEVICERALTKEYMASK)) != 0 {
                (raw & NX_DEVICERALTKEYMASK) != 0
            } else {
                flags.contains(CGEventFlags::MaskAlternate)
            }
        }
        KVK_LEFT_COMMAND => {
            if (raw & (NX_DEVICELCMDKEYMASK | NX_DEVICERCMDKEYMASK)) != 0 {
                (raw & NX_DEVICELCMDKEYMASK) != 0
            } else {
                flags.contains(CGEventFlags::MaskCommand)
            }
        }
        KVK_RIGHT_COMMAND => {
            if (raw & (NX_DEVICELCMDKEYMASK | NX_DEVICERCMDKEYMASK)) != 0 {
                (raw & NX_DEVICERCMDKEYMASK) != 0
            } else {
                flags.contains(CGEventFlags::MaskCommand)
            }
        }
        KVK_CAPS_LOCK => flags.contains(CGEventFlags::MaskAlphaShift),
        _ => return None,
    })
}

/// Map macOS `CGEventType` + `MouseEventButtonNumber` to canonical evdev-compatible button codes.
fn map_mouse_button(event_type: CGEventType, button_number: i64) -> Option<(u32, bool)> {
    match event_type {
        CGEventType::LeftMouseDown => Some((0x110, true)),
        CGEventType::LeftMouseUp => Some((0x110, false)),
        CGEventType::RightMouseDown => Some((0x111, true)),
        CGEventType::RightMouseUp => Some((0x111, false)),
        CGEventType::OtherMouseDown | CGEventType::OtherMouseUp => {
            let pressed = event_type == CGEventType::OtherMouseDown;
            let code = match button_number {
                2 => 0x112, // Middle
                3 => 0x113, // Back
                4 => 0x114, // Forward
                _ => return None,
            };
            Some((code, pressed))
        }
        _ => None,
    }
}

/// Convert macOS scroll event fields to fractional wheel steps (positive right / positive down).
fn map_scroll_deltas(continuous: bool, axis1: f64, axis2: f64) -> (f64, f64) {
    if continuous {
        (-axis2 / 15.0, -axis1 / 15.0)
    } else {
        (-axis2, -axis1)
    }
}

#[derive(Clone, Copy, Debug)]
struct ActiveCapture {
    id: u64,
    zone: ZoneBounds,
    last_input_at: Instant,
}

struct CaptureState {
    desktop: Desktop,
    events: mpsc::Sender<CaptureEvent>,
    armed: AtomicBool,
    active: Mutex<Option<ActiveCapture>>,
    next_id: Mutex<u64>,
    ctrl_held: AtomicBool,
    alt_held: AtomicBool,
    fatal_error: Mutex<Option<String>>,
    fatal_notify: Notify,
    /// Raw `CFMachPort` pointer (valid only while tap thread is alive) for timeout re-enable.
    tap_port: Mutex<Option<CFRetained<CFMachPort>>>,
}

// SAFETY: `CFMachPort` inside `tap_port` is only accessed through Apple's thread-safe
// `CGEventTapEnable` and released when the tap thread tears down.
unsafe impl Send for CaptureState {}
unsafe impl Sync for CaptureState {}

impl CaptureState {
    fn emit(&self, event: CaptureEvent) -> bool {
        match self.events.try_send(event) {
            Ok(()) => true,
            Err(err) => {
                let msg = match err {
                    mpsc::error::TrySendError::Full(_) => {
                        "Input capture event queue overflowed; stopping to avoid stuck input"
                    }
                    mpsc::error::TrySendError::Closed(_) => "Input capture consumer disconnected",
                };
                let mut fatal = self.fatal_error.lock().unwrap_or_else(|e| e.into_inner());
                if fatal.is_none() {
                    *fatal = Some(msg.to_owned());
                }
                drop(fatal);
                // Immediately restore local cursor control instead of waiting for the async loop.
                self.armed.store(false, Ordering::Release);
                self.release(None, 0.5, false);
                self.fatal_notify.notify_one();
                false
            }
        }
    }

    fn activate(&self, zone: ZoneBounds, entry: (f64, f64)) {
        let mut active = self.active.lock().unwrap_or_else(|e| e.into_inner());
        if active.is_some() {
            return;
        }
        let mut next = self.next_id.lock().unwrap_or_else(|e| e.into_inner());
        *next = next.wrapping_add(1).max(1);
        let id = *next;
        // Detach physical mouse deltas from local cursor position while controlling the tablet.
        let _ = CGAssociateMouseAndMouseCursorPosition(false);
        *active = Some(ActiveCapture {
            id,
            zone,
            last_input_at: Instant::now(),
        });
        drop(active);
        let _ = self.emit(CaptureEvent::Activated {
            activation: id,
            pct_x: entry.0,
            pct_y: entry.1,
        });
    }

    /// Release active capture, unconditionally restore cursor association, warp the cursor
    /// inward from the edge, and notify the session.
    fn release(&self, expected_id: Option<u64>, pct_y: f64, emit_event: bool) -> bool {
        let mut active = self.active.lock().unwrap_or_else(|e| e.into_inner());
        let Some(current) = *active else {
            return false;
        };
        if let Some(expected) = expected_id
            && current.id != expected
        {
            return false;
        }
        *active = None;
        drop(active);

        self.ctrl_held.store(false, Ordering::Release);
        self.alt_held.store(false, Ordering::Release);

        let (x, y) = self.desktop.return_position(current.zone, pct_y);
        let _ = CGWarpMouseCursorPosition(CGPoint::new(x, y));
        let _ = CGAssociateMouseAndMouseCursorPosition(true);
        if emit_event {
            let _ = self.emit(CaptureEvent::Deactivated);
        }
        true
    }

    fn touch_input(&self) {
        if let Some(active) = self
            .active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_mut()
        {
            active.last_input_at = Instant::now();
        }
    }
}

/// Ensures cursor association is always restored even if the tap thread unwinds or exits early.
struct CursorRestoreGuard;

impl Drop for CursorRestoreGuard {
    fn drop(&mut self) {
        let _ = CGAssociateMouseAndMouseCursorPosition(true);
    }
}

unsafe extern "C-unwind" fn event_tap_callback(
    _proxy: CGEventTapProxy,
    event_type: CGEventType,
    event: NonNull<CGEvent>,
    user_info: *mut c_void,
) -> *mut CGEvent {
    if user_info.is_null() {
        return event.as_ptr();
    }
    // SAFETY: `user_info` is a leaked `Arc<CaptureState>` kept alive until after `CFRunLoopRun`
    // exits and the tap is invalidated.
    let state = unsafe { &*(user_info as *const CaptureState) };

    if matches!(
        event_type,
        CGEventType::TapDisabledByTimeout | CGEventType::TapDisabledByUserInput
    ) {
        tracing::warn!(
            ?event_type,
            "macOS CGEventTap disabled by system; re-enabling"
        );
        if let Some(port) = state
            .tap_port
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            CGEvent::tap_enable(port, true);
        }
        return event.as_ptr();
    }

    let ev_ref = unsafe { event.as_ref() };
    let is_active = state
        .active
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .is_some();

    if !is_active {
        if !state.armed.load(Ordering::Acquire) {
            return event.as_ptr();
        }
        if matches!(
            event_type,
            CGEventType::MouseMoved
                | CGEventType::LeftMouseDragged
                | CGEventType::RightMouseDragged
                | CGEventType::OtherMouseDragged
        ) {
            let loc = CGEvent::location(Some(ev_ref));
            let dx = CGEvent::double_value_field(Some(ev_ref), CGEventField::MouseEventDeltaX);
            if let Some((zone, entry)) = state.desktop.edge_hit((loc.x, loc.y), dx) {
                state.activate(zone, entry);
                return ptr::null_mut();
            }
        }
        return event.as_ptr();
    }

    // Active capture: forward input to the tablet and suppress local delivery.
    state.touch_input();
    match event_type {
        CGEventType::MouseMoved
        | CGEventType::LeftMouseDragged
        | CGEventType::RightMouseDragged
        | CGEventType::OtherMouseDragged => {
            let dx = CGEvent::double_value_field(Some(ev_ref), CGEventField::MouseEventDeltaX);
            let dy = CGEvent::double_value_field(Some(ev_ref), CGEventField::MouseEventDeltaY);
            if dx != 0.0 || dy != 0.0 {
                state.emit(CaptureEvent::Motion { dx, dy });
            }
        }
        CGEventType::LeftMouseDown
        | CGEventType::LeftMouseUp
        | CGEventType::RightMouseDown
        | CGEventType::RightMouseUp
        | CGEventType::OtherMouseDown
        | CGEventType::OtherMouseUp => {
            let button_number =
                CGEvent::integer_value_field(Some(ev_ref), CGEventField::MouseEventButtonNumber);
            if let Some((code, pressed)) = map_mouse_button(event_type, button_number) {
                state.emit(CaptureEvent::Button { code, pressed });
            }
        }
        CGEventType::ScrollWheel => {
            let continuous = CGEvent::integer_value_field(
                Some(ev_ref),
                CGEventField::ScrollWheelEventIsContinuous,
            ) != 0;
            let (axis1, axis2) = if continuous {
                (
                    CGEvent::double_value_field(
                        Some(ev_ref),
                        CGEventField::ScrollWheelEventPointDeltaAxis1,
                    ),
                    CGEvent::double_value_field(
                        Some(ev_ref),
                        CGEventField::ScrollWheelEventPointDeltaAxis2,
                    ),
                )
            } else {
                (
                    CGEvent::integer_value_field(
                        Some(ev_ref),
                        CGEventField::ScrollWheelEventDeltaAxis1,
                    ) as f64,
                    CGEvent::integer_value_field(
                        Some(ev_ref),
                        CGEventField::ScrollWheelEventDeltaAxis2,
                    ) as f64,
                )
            };
            let (dx, dy) = map_scroll_deltas(continuous, axis1, axis2);
            if dx != 0.0 || dy != 0.0 {
                state.emit(CaptureEvent::Scroll { dx, dy });
            }
        }
        CGEventType::KeyDown | CGEventType::KeyUp => {
            let keycode =
                CGEvent::integer_value_field(Some(ev_ref), CGEventField::KeyboardEventKeycode)
                    as u16;
            let pressed = event_type == CGEventType::KeyDown;
            if pressed
                && CGEvent::integer_value_field(Some(ev_ref), CGEventField::KeyboardEventAutorepeat)
                    != 0
            {
                return ptr::null_mut();
            }
            if keycode == KVK_ESCAPE
                && pressed
                && state.ctrl_held.load(Ordering::Acquire)
                && state.alt_held.load(Ordering::Acquire)
            {
                tracing::warn!("emergency host escape shortcut (Ctrl+Alt+Escape) triggered");
                state.release(None, 0.5, true);
                return ptr::null_mut();
            }
            state.emit(CaptureEvent::Key {
                code: u32::from(keycode),
                pressed,
            });
        }
        CGEventType::FlagsChanged => {
            let keycode =
                CGEvent::integer_value_field(Some(ev_ref), CGEventField::KeyboardEventKeycode)
                    as u16;
            let flags = CGEvent::flags(Some(ev_ref));
            state
                .ctrl_held
                .store(flags.contains(CGEventFlags::MaskControl), Ordering::Release);
            state.alt_held.store(
                flags.contains(CGEventFlags::MaskAlternate),
                Ordering::Release,
            );
            if let Some(pressed) = modifier_key_pressed(keycode, flags) {
                state.emit(CaptureEvent::Key {
                    code: u32::from(keycode),
                    pressed,
                });
            }
        }
        _ => {}
    }
    ptr::null_mut()
}

fn event_tap_mask() -> CGEventMask {
    let types = [
        CGEventType::MouseMoved,
        CGEventType::LeftMouseDown,
        CGEventType::LeftMouseUp,
        CGEventType::LeftMouseDragged,
        CGEventType::RightMouseDown,
        CGEventType::RightMouseUp,
        CGEventType::RightMouseDragged,
        CGEventType::OtherMouseDown,
        CGEventType::OtherMouseUp,
        CGEventType::OtherMouseDragged,
        CGEventType::ScrollWheel,
        CGEventType::KeyDown,
        CGEventType::KeyUp,
        CGEventType::FlagsChanged,
    ];
    types
        .into_iter()
        .fold(0u64, |mask, ty| mask | (1u64 << ty.0))
}

struct SendRunLoop(CFRetained<CFRunLoop>);

// SAFETY: `CFRunLoopStop` and `CFRunLoopWakeUp` are documented thread-safe by Apple.
unsafe impl Send for SendRunLoop {}

async fn cancelled(cancel: &mut watch::Receiver<bool>) {
    loop {
        if *cancel.borrow_and_update() {
            return;
        }
        if cancel.changed().await.is_err() {
            return;
        }
    }
}

pub async fn run(
    events: mpsc::Sender<CaptureEvent>,
    mut cancel: watch::Receiver<bool>,
    mut enabled: watch::Receiver<bool>,
    direction: ExitDirection,
    mut return_rx: watch::Receiver<Option<ReturnRequest>>,
) -> Result<()> {
    if *cancel.borrow() {
        return Ok(());
    }
    ensure_accessibility_permission()?;

    let initial_rects = query_active_display_rects()?;
    let desktop = Desktop::from_display_rects(&initial_rects, direction)?;
    let ready_width = desktop.width;
    let ready_height = desktop.height;

    let state = Arc::new(CaptureState {
        desktop,
        events: events.clone(),
        armed: AtomicBool::new(false),
        active: Mutex::new(None),
        next_id: Mutex::new(0),
        ctrl_held: AtomicBool::new(false),
        alt_held: AtomicBool::new(false),
        fatal_error: Mutex::new(None),
        fatal_notify: Notify::new(),
        tap_port: Mutex::new(None),
    });

    let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<Result<SendRunLoop>>(1);
    let tap_state = Arc::clone(&state);
    let tap_thread = thread::Builder::new()
        .name("oplus-kms-macos".into())
        .spawn(move || {
            let _cursor_guard = CursorRestoreGuard;
            let user_info = Arc::into_raw(Arc::clone(&tap_state)) as *mut c_void;
            // SAFETY: `user_info` stays valid until reclaimed after `CFRunLoop::run()` returns.
            let Some(tap) = (unsafe {
                CGEvent::tap_create(
                    CGEventTapLocation::HIDEventTap,
                    CGEventTapPlacement::HeadInsertEventTap,
                    CGEventTapOptions::Default,
                    event_tap_mask(),
                    Some(event_tap_callback),
                    user_info,
                )
            }) else {
                // Reclaim leaked `Arc` since tap was never registered.
                unsafe { drop(Arc::from_raw(user_info as *const CaptureState)) };
                let _ = ready_tx.send(Err(crate::diagnostic::error(
                    "diagnostics.kms.event_tap_failed",
                )));
                return;
            };

            let Some(source) = CFMachPort::new_run_loop_source(None, Some(&tap), 0) else {
                tap.invalidate();
                unsafe { drop(Arc::from_raw(user_info as *const CaptureState)) };
                let _ = ready_tx.send(Err(anyhow!(
                    "failed to create CFRunLoopSource for event tap"
                )));
                return;
            };
            let Some(run_loop) = CFRunLoop::current() else {
                tap.invalidate();
                unsafe { drop(Arc::from_raw(user_info as *const CaptureState)) };
                let _ = ready_tx.send(Err(anyhow!("failed to obtain thread CFRunLoop")));
                return;
            };

            *tap_state.tap_port.lock().unwrap_or_else(|e| e.into_inner()) = Some(tap.clone());
            // SAFETY: `kCFRunLoopCommonModes` is a constant Apple framework symbol.
            run_loop.add_source(Some(&source), unsafe { kCFRunLoopCommonModes });
            CGEvent::tap_enable(&tap, true);

            let _ = ready_tx.send(Ok(SendRunLoop(run_loop.clone())));
            CFRunLoop::run();

            CGEvent::tap_enable(&tap, false);
            run_loop.remove_source(Some(&source), unsafe { kCFRunLoopCommonModes });
            tap.invalidate();
            *tap_state.tap_port.lock().unwrap_or_else(|e| e.into_inner()) = None;
            tap_state.release(None, 0.5, false);
            // SAFETY: tap is invalidated and removed from the run loop, so the callback can
            // never fire again; reclaim the raw `Arc` reference.
            unsafe { drop(Arc::from_raw(user_info as *const CaptureState)) };
        })
        .context("spawning macOS KMS event tap thread")?;

    let run_loop = match ready_rx.recv() {
        Ok(Ok(rl)) => rl,
        Ok(Err(err)) => {
            let _ = tap_thread.join();
            return Err(err);
        }
        Err(_) => {
            let _ = tap_thread.join();
            return Err(anyhow!("macOS KMS event tap thread exited during startup"));
        }
    };

    events
        .try_send(CaptureEvent::Ready {
            width: ready_width,
            height: ready_height,
        })
        .map_err(|_| anyhow!("Input capture consumer disconnected"))?;

    let idle_release = capture_idle_release();
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut tick_count = 0u64;

    let result = loop {
        if !state.armed.load(Ordering::Acquire) && *enabled.borrow_and_update() {
            state.armed.store(true, Ordering::Release);
        }
        if let Some(fatal) = state
            .fatal_error
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        {
            break Err(anyhow!(fatal));
        }

        tokio::select! {
            biased;
            _ = cancelled(&mut cancel) => break Ok(()),
            _ = state.fatal_notify.notified() => {
                let msg = state
                    .fatal_error
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone()
                    .unwrap_or_else(|| "Input capture stopped unexpectedly".to_owned());
                break Err(anyhow!(msg));
            }
            _ = events.closed() => break Err(anyhow!("Input capture consumer disconnected")),
            changed = enabled.changed() => {
                if changed.is_err() {
                    break Err(anyhow!("device capture enable gate disconnected"));
                }
                let current = *enabled.borrow_and_update();
                if state.armed.load(Ordering::Acquire) && !current {
                    break Err(anyhow!("device capture enable gate was revoked"));
                }
                if current {
                    state.armed.store(true, Ordering::Release);
                }
            }
            changed = return_rx.changed() => {
                if changed.is_err() {
                    break Err(anyhow!("device return control disconnected"));
                }
                if let Some(request) = *return_rx.borrow_and_update() {
                    ensure!(
                        request.pct_x.is_finite() && request.pct_y.is_finite(),
                        "device return request contained invalid coordinates"
                    );
                    state.release(Some(request.activation), request.pct_y, true);
                }
            }
            _ = tick.tick() => {
                tick_count = tick_count.wrapping_add(1);
                if let Some(limit) = idle_release {
                    let timed_out = state
                        .active
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .as_ref()
                        .is_some_and(|a| a.last_input_at.elapsed() >= limit);
                    if timed_out {
                        tracing::warn!("releasing macOS capture after prolonged input silence");
                        state.release(None, 0.5, true);
                    }
                }
                // Detect display topology changes every 5 seconds.
                if tick_count.is_multiple_of(5)
                    && let Ok(rects) = query_active_display_rects()
                    && rects != initial_rects
                {
                    break Err(crate::diagnostic::error(
                        "diagnostics.kms.display_layout_changed",
                    ));
                }
            }
        }
    };

    // Always restore cursor association and shut down the CFRunLoop cleanly.
    state.armed.store(false, Ordering::Release);
    state.release(None, 0.5, false);
    run_loop.0.stop();
    run_loop.0.wake_up();
    let _ = tap_thread.join();
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc2_core_foundation::CGSize;

    fn rect(x: f64, y: f64, w: f64, h: f64) -> CGRect {
        CGRect::new(CGPoint::new(x, y), CGSize::new(w, h))
    }

    #[test]
    fn edge_detection_and_return_coordinates_match_single_and_multi_display() {
        let displays = [
            rect(-1920.0, -200.0, 1920.0, 1080.0),
            rect(0.0, 0.0, 1280.0, 720.0),
        ];
        let left = Desktop::from_display_rects(&displays, ExitDirection::Left).unwrap();
        let right = Desktop::from_display_rects(&displays, ExitDirection::Right).unwrap();

        assert_eq!(left.width, 3200);
        assert_eq!(left.height, 1080);
        assert_eq!(left.edge_zones.len(), 1);
        assert_eq!(right.edge_zones.len(), 1);

        // Moving left at far-left edge triggers; moving right does not.
        assert!(left.edge_hit((-1920.0, 340.0), 1.0).is_none());
        let (lzone, lentry) = left.edge_hit((-1920.0, 340.0), -2.0).unwrap();
        assert_eq!(lentry, (1.0, 0.5));
        assert_eq!(left.return_position(lzone, 0.5), (-1913.0, 340.0));

        // Internal seam (x=0) must NOT trigger left exit.
        assert!(left.edge_hit((0.0, 340.0), -2.0).is_none());

        // Moving right at far-right edge triggers and return clamps to triggering display's Y range.
        let (rzone, rentry) = right.edge_hit((1279.0, 340.0), 3.0).unwrap();
        assert_eq!(rentry, (0.0, 0.5));
        assert_eq!(right.return_position(rzone, 0.0), (1273.0, 0.0));
        assert_eq!(right.return_position(rzone, 1.0), (1273.0, 719.0));
    }

    #[test]
    fn maps_macos_modifier_flags_per_side() {
        let lshift = CGEventFlags(CGEventFlags::MaskShift.0 | NX_DEVICELSHIFTKEYMASK);
        let rshift = CGEventFlags(CGEventFlags::MaskShift.0 | NX_DEVICERSHIFTKEYMASK);
        assert_eq!(modifier_key_pressed(KVK_LEFT_SHIFT, lshift), Some(true));
        assert_eq!(modifier_key_pressed(KVK_RIGHT_SHIFT, lshift), Some(false));
        assert_eq!(modifier_key_pressed(KVK_RIGHT_SHIFT, rshift), Some(true));
        assert_eq!(modifier_key_pressed(KVK_LEFT_SHIFT, rshift), Some(false));
        assert_eq!(
            modifier_key_pressed(KVK_LEFT_SHIFT, CGEventFlags::empty()),
            Some(false)
        );
        assert_eq!(
            modifier_key_pressed(KVK_CAPS_LOCK, CGEventFlags::MaskAlphaShift),
            Some(true)
        );
        assert_eq!(modifier_key_pressed(0x00, lshift), None);
    }

    #[test]
    fn maps_macos_mouse_buttons_and_scroll_directions() {
        assert_eq!(
            map_mouse_button(CGEventType::LeftMouseDown, 0),
            Some((0x110, true))
        );
        assert_eq!(
            map_mouse_button(CGEventType::RightMouseUp, 1),
            Some((0x111, false))
        );
        assert_eq!(
            map_mouse_button(CGEventType::OtherMouseDown, 2),
            Some((0x112, true))
        );
        assert_eq!(
            map_mouse_button(CGEventType::OtherMouseDown, 3),
            Some((0x113, true))
        );
        assert_eq!(
            map_mouse_button(CGEventType::OtherMouseUp, 4),
            Some((0x114, false))
        );
        assert_eq!(map_mouse_button(CGEventType::OtherMouseDown, 7), None);

        // macOS positive axis1 is scroll UP -> canonical positive dy is scroll DOWN.
        assert_eq!(map_scroll_deltas(false, 1.0, 0.0), (0.0, -1.0));
        assert_eq!(map_scroll_deltas(true, -15.0, -30.0), (2.0, 1.0));
    }

    #[test]
    fn queries_live_macos_active_display_list() {
        let rects = query_active_display_rects().unwrap();
        assert!(!rects.is_empty());
        let desktop = Desktop::from_display_rects(&rects, ExitDirection::Left).unwrap();
        assert!(desktop.width > 0 && desktop.height > 0);
    }
}
