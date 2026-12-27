//! Reverse-control frames for the phone's cast data channel.
//!
//! Big-endian frames recovered from the official client's debug log:
//! 20-byte key frames, 34-byte touch frames, and 31-byte scroll frames.

use std::{
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, Instant},
};

/// `ACTION_DOWN`
pub const ACTION_DOWN: u8 = 0;
/// `ACTION_UP`
pub const ACTION_UP: u8 = 1;
/// `ACTION_MOVE` (pointer held)
pub const ACTION_MOVE: u8 = 2;
/// `ACTION_HOVER_MOVE` (pointer moving with no button)
pub const ACTION_HOVER_MOVE: u8 = 7;

const MAGIC: [u8; 4] = [0x81, 0x03, 0x01, 0x07];
const KEY_LEN: usize = 20;
const TOUCH_LEN: usize = 34;
const SCROLL_LEN: usize = 31;
const TIMESTAMP_LEN: usize = 8;
const TYPE_TOUCH: u16 = 0x20;
const TYPE_KEY: u16 = 0x0e;
const CLASS_TOUCH: u8 = 2;
const CLASS_KEY: u8 = 0;
pub(crate) const LOCK_DISPLAY: u32 = 996;
pub(crate) const KEYCODE_WAKE_LOCK_SCREEN: u32 = 338;

/// Android `META_SHIFT_ON | META_SHIFT_LEFT_ON`.
pub const META_SHIFT: u32 = 0x41;
/// Android `META_ALT_ON | META_ALT_LEFT_ON`.
pub const META_ALT: u32 = 0x12;
/// Android `META_CTRL_ON | META_CTRL_LEFT_ON`.
pub const META_CTRL: u32 = 0x3000;

/// Android `KEYCODE_HOME`.
pub const KEYCODE_HOME: u8 = 3;
/// Android `KEYCODE_BACK`.
pub const KEYCODE_BACK: u8 = 4;
/// Android `KEYCODE_APP_SWITCH`.
pub const KEYCODE_APP_SWITCH: u8 = 187;

/// Height of the cast window's three-button navigation bar below the picture.
pub const NAV_BAR_HEIGHT: f32 = 44.0;

// One budget for all peers, starting at revocation, not at worker teardown.
const INPUT_DRAIN_TIMEOUT: Duration = Duration::from_millis(250);

#[derive(Clone, Copy, PartialEq, Eq)]
enum ControlMode {
    Disabled,
    Paused,
    Enabled,
    Stopping(Instant),
    Aborted,
}

struct ControlState {
    mode: ControlMode,
    epoch: u64,
}

impl ControlState {
    fn finished(&self) -> bool {
        matches!(self.mode, ControlMode::Stopping(_) | ControlMode::Aborted)
    }

    fn abort(&mut self) {
        self.epoch += 1;
        self.mode = ControlMode::Aborted;
    }
}

/// One gate per cast session, shared by the UI, signaling and media workers.
/// Only the nonblocking data-channel write runs under this lock, never an RPC.
#[derive(Clone)]
pub(crate) struct ControlPermission(Arc<Mutex<ControlState>>);

pub(crate) struct InputPermit {
    permission: ControlPermission,
    epoch: u64,
}

impl ControlPermission {
    pub(crate) fn new(enabled: bool) -> Self {
        Self(Arc::new(Mutex::new(ControlState {
            mode: if enabled {
                ControlMode::Enabled
            } else {
                ControlMode::Disabled
            },
            epoch: 0,
        })))
    }

    fn state(&self) -> MutexGuard<'_, ControlState> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn enabled(&self) -> bool {
        self.state().mode == ControlMode::Enabled
    }

    pub(crate) fn allowed(&self) -> bool {
        matches!(
            self.state().mode,
            ControlMode::Enabled | ControlMode::Paused
        )
    }

    pub(crate) fn stop(&self) {
        let mut state = self.state();
        if !state.finished() {
            state.epoch += 1;
            state.mode = ControlMode::Stopping(Instant::now() + INPUT_DRAIN_TIMEOUT);
        }
    }

    pub(crate) fn abort(&self) {
        self.state().abort();
    }

    /// An unexpected exit must invalidate queued commands before peer teardown,
    /// but a local shutdown or queue overflow already has a drain in progress.
    pub(crate) fn abort_if_running(&self) {
        let mut state = self.state();
        if !state.finished() {
            state.abort();
        }
    }

    pub(crate) fn set_preference(&self, enabled: bool) {
        let mut state = self.state();
        if state.finished() {
            return;
        }
        if enabled {
            state.mode = ControlMode::Enabled;
        } else {
            state.epoch += 1;
            state.mode = ControlMode::Disabled;
        }
    }

    pub(crate) fn toggle_pause(&self) {
        let mut state = self.state();
        match state.mode {
            ControlMode::Enabled => {
                state.epoch += 1;
                state.mode = ControlMode::Paused;
            }
            ControlMode::Paused => state.mode = ControlMode::Enabled,
            ControlMode::Disabled | ControlMode::Stopping(_) | ControlMode::Aborted => {}
        }
    }

    pub(crate) fn permit(&self) -> Option<InputPermit> {
        let state = self.state();
        (state.mode == ControlMode::Enabled).then(|| InputPermit {
            permission: self.clone(),
            epoch: state.epoch,
        })
    }
}

pub(crate) enum InputWrite {
    Command,
    Release,
}

impl InputPermit {
    pub(crate) fn stop(&self) {
        self.permission.stop();
    }

    pub(crate) fn drain_deadline(&self) -> Option<Instant> {
        match self.permission.state().mode {
            ControlMode::Stopping(deadline) => Some(deadline),
            _ => None,
        }
    }

    pub(crate) fn is_current(&self) -> bool {
        self.permission.state().epoch == self.epoch
    }

    /// Serialize str0m acceptance with revocation. A release can outlive its
    /// epoch, but a failed transport write ends even an in-progress drain.
    pub(crate) fn submit<T, E>(
        &self,
        kind: InputWrite,
        write: impl FnOnce() -> Result<T, E>,
    ) -> Result<Option<T>, E> {
        let mut state = self.permission.state();
        let allowed = match kind {
            InputWrite::Command => state.epoch == self.epoch,
            InputWrite::Release => match state.mode {
                ControlMode::Aborted => false,
                ControlMode::Stopping(deadline) => Instant::now() < deadline,
                _ => true,
            },
        };
        if !allowed {
            return Ok(None);
        }
        let result = write();
        if result.is_err() {
            state.abort();
        }
        result.map(Some)
    }
}

/// Encoded UIBC payload with inline space for the ODMF timestamp. Only the
/// encoders below can construct frames, so routing can rely on their layout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputFrame {
    bytes: [u8; TOUCH_LEN + TIMESTAMP_LEN],
    len: usize,
}

impl InputFrame {
    fn new(len: usize) -> Self {
        Self {
            bytes: [0; TOUCH_LEN + TIMESTAMP_LEN],
            len,
        }
    }

    fn set_display(&mut self, display: u32) {
        self.bytes[self.len - 4..self.len].copy_from_slice(&display.to_be_bytes());
    }

    fn display(&self) -> u32 {
        u32::from_be_bytes(self.bytes[self.len - 4..self.len].try_into().unwrap())
    }

    pub(crate) fn timestamped(mut self, millis: u64) -> impl AsRef<[u8]> + Send + 'static {
        self.bytes[self.len..self.len + TIMESTAMP_LEN].copy_from_slice(&millis.to_be_bytes());
        self.len += TIMESTAMP_LEN;
        self
    }
}

impl AsRef<[u8]> for InputFrame {
    fn as_ref(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
}

/// Keep each key (including repeats) and touch gesture on the display where
/// its down event was forwarded. A release without a forwarded down is dropped.
#[derive(Default)]
pub(crate) struct InputRouter {
    keys: smallvec::SmallVec<(u32, u32), 8>,
    // Retain only the latest forwarded coordinates, never queued motion.
    touch: Option<InputFrame>,
}

impl InputRouter {
    pub(crate) fn route(&mut self, mut frame: InputFrame, locked: bool) -> Option<InputFrame> {
        let current = if locked { LOCK_DISPLAY } else { 0 };
        let display = match frame.bytes[6] {
            CLASS_KEY => {
                let keycode = u32::from_be_bytes(frame.bytes[8..12].try_into().unwrap());
                let held = self.keys.iter().position(|&(code, _)| code == keycode);
                match (frame.bytes[7] == ACTION_DOWN, held) {
                    (true, Some(index)) => self.keys[index].1,
                    (true, None) => {
                        self.keys.push((keycode, current));
                        current
                    }
                    (false, Some(index)) => self.keys.swap_remove(index).1,
                    (false, None) => return None,
                }
            }
            CLASS_TOUCH => match frame.bytes[10] {
                ACTION_DOWN => self.touch.as_ref().map_or(current, InputFrame::display),
                ACTION_MOVE => self.touch.as_ref()?.display(),
                ACTION_UP => self.touch.take()?.display(),
                ACTION_HOVER_MOVE if locked => return None,
                _ => current,
            },
            _ => current,
        };
        frame.set_display(display);
        if frame.bytes[6] == CLASS_TOUCH && matches!(frame.bytes[10], ACTION_DOWN | ACTION_MOVE) {
            self.touch = Some(frame.clone());
        }
        Some(frame)
    }

    pub(crate) fn has_held_input(&self) -> bool {
        self.touch.is_some() || !self.keys.is_empty()
    }

    pub(crate) fn release_one(&mut self) -> Option<InputFrame> {
        if let Some(mut touch) = self.touch.take() {
            touch.bytes[10] = ACTION_UP;
            return Some(touch);
        }
        self.keys
            .pop()
            .map(|(code, display)| key_for_display(code, 0, false, display))
    }
}

/// Touch in `width`x`height` pixel space.
///
/// The phone reads the pointer record at 12..26 and then a tail of
/// `width u16`, `height u16`, `displayId u32` from the last 8 payload bytes, so
/// the payload must be 34 bytes; a 24-byte frame made it read x/y as the tail.
pub fn touch(action: u8, x: i32, y: i32, width: u32, height: u32) -> InputFrame {
    let mut frame = InputFrame::new(TOUCH_LEN);
    let out = &mut frame.bytes;
    out[..4].copy_from_slice(&MAGIC);
    out[4..6].copy_from_slice(&TYPE_TOUCH.to_be_bytes());
    out[6] = CLASS_TOUCH;
    out[10] = action;
    out[11] = 1;
    out[16..20].copy_from_slice(&x.to_be_bytes());
    out[20..24].copy_from_slice(&y.to_be_bytes());
    out[26..28].copy_from_slice(&(width.min(u16::MAX as u32) as u16).to_be_bytes());
    out[28..30].copy_from_slice(&(height.min(u16::MAX as u32) as u16).to_be_bytes());
    frame
}

/// Key press (`pressed`) or release with the Android keycode and meta state.
pub fn key(keycode: u32, meta: u32, pressed: bool) -> InputFrame {
    key_for_display(keycode, meta, pressed, 0)
}

pub(crate) fn key_for_display(keycode: u32, meta: u32, pressed: bool, display: u32) -> InputFrame {
    let mut frame = InputFrame::new(KEY_LEN);
    let out = &mut frame.bytes;
    out[..4].copy_from_slice(&MAGIC);
    out[4..6].copy_from_slice(&TYPE_KEY.to_be_bytes());
    out[6] = CLASS_KEY;
    out[7] = u8::from(!pressed);
    out[8..12].copy_from_slice(&keycode.to_be_bytes());
    out[12..16].copy_from_slice(&meta.to_be_bytes());
    out[16..20].copy_from_slice(&display.to_be_bytes());
    frame
}

/// Wheel event: pointer position, its coordinate space, then the two scroll
/// axis values (the phone applies them through `MotionEvent.ACTION_SCROLL`).
pub fn scroll(delta_x: i32, delta_y: i32, x: i32, y: i32, width: u32, height: u32) -> InputFrame {
    let mut frame = InputFrame::new(SCROLL_LEN);
    let out = &mut frame.bytes;
    out[..4].copy_from_slice(&MAGIC);
    out[4..6].copy_from_slice(&TYPE_KEY.to_be_bytes());
    out[6] = 0x03; // event type 3 = scroll
    out[7..11].copy_from_slice(&x.to_be_bytes());
    out[11..15].copy_from_slice(&y.to_be_bytes());
    out[15..17].copy_from_slice(&(width.min(u16::MAX as u32) as u16).to_be_bytes());
    out[17..19].copy_from_slice(&(height.min(u16::MAX as u32) as u16).to_be_bytes());
    out[19..23].copy_from_slice(&delta_x.to_be_bytes());
    out[23..27].copy_from_slice(&delta_y.to_be_bytes());
    frame
}

/// Android keycode for a GPUI keystroke key name.
pub fn android_keycode(key: &str) -> Option<u8> {
    let lower = key.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    if bytes.len() == 1 && bytes[0].is_ascii_lowercase() {
        return Some(bytes[0] - b'a' + 29);
    }
    if bytes.len() == 1 && bytes[0].is_ascii_digit() {
        return Some(bytes[0] - b'0' + 7);
    }
    match lower.as_str() {
        "space" => Some(62),
        "enter" => Some(66),
        "backspace" => Some(67),
        "tab" => Some(61),
        "escape" => Some(111),
        "delete" => Some(112),
        "shift" => Some(59),
        "control" => Some(113),
        "alt" => Some(57),
        "up" => Some(19),
        "down" => Some(20),
        "left" => Some(21),
        "right" => Some(22),
        "minus" | "-" => Some(69),
        "equal" | "=" => Some(70),
        "comma" | "," => Some(55),
        "period" | "." => Some(56),
        "slash" | "/" => Some(76),
        "semicolon" | ";" => Some(74),
        "quote" | "'" => Some(75),
        "backslash" | "\\" => Some(73),
        "left_bracket" | "[" => Some(71),
        "right_bracket" | "]" => Some(72),
        "backquote" | "`" => Some(68),
        _ => None,
    }
}

/// Android meta state for held modifiers.
pub fn meta_state(shift: bool, control: bool, alt: bool) -> u32 {
    (if shift { META_SHIFT } else { 0 })
        | (if control { META_CTRL } else { 0 })
        | (if alt { META_ALT } else { 0 })
}

const MODIFIER_KEYS: [(u32, u8); 3] = [(META_SHIFT, 59), (META_CTRL, 113), (META_ALT, 57)];

pub(crate) struct KeyboardState {
    held: [bool; 256],
    modifiers: u32,
}

impl Default for KeyboardState {
    fn default() -> Self {
        Self {
            held: [false; 256],
            modifiers: 0,
        }
    }
}

impl KeyboardState {
    pub fn modifiers_changed(&mut self, meta: u32, mut emit: impl FnMut(InputFrame)) {
        for (bit, code) in MODIFIER_KEYS {
            let pressed = meta & bit != 0;
            if pressed != (self.modifiers & bit != 0) {
                emit(key(code.into(), meta, pressed));
            }
        }
        self.modifiers = meta;
    }

    pub fn key_changed(
        &mut self,
        code: Option<u8>,
        mut meta: u32,
        pressed: bool,
        mut emit: impl FnMut(InputFrame),
    ) {
        if let Some((bit, _)) = MODIFIER_KEYS
            .iter()
            .copied()
            .find(|(_, modifier)| Some(*modifier) == code)
        {
            if pressed {
                meta |= bit;
            } else {
                meta &= !bit;
            }
            self.modifiers_changed(meta, emit);
            return;
        }
        if pressed {
            self.modifiers_changed(meta, &mut emit);
        }
        if let Some(code) = code {
            let held = &mut self.held[usize::from(code)];
            if pressed || *held {
                emit(key(code.into(), meta, pressed));
                *held = pressed;
            }
        }
        if !pressed {
            self.modifiers_changed(meta, emit);
        }
    }

    pub fn release(&mut self, mut emit: impl FnMut(InputFrame)) {
        for (code, held) in self.held.iter_mut().enumerate() {
            if *held {
                emit(key(code as u32, 0, false));
                *held = false;
            }
        }
        self.modifiers_changed(0, emit);
    }
}

/// Picture rectangle inside the window: the picture keeps its aspect ratio, so
/// the offset is the letterbox margin when the window is not the phone's shape.
/// `titlebar` and `bottom` are window chrome and reduce the available height.
pub fn picture_rect(
    window: (f32, f32),
    titlebar: f32,
    bottom: f32,
    phone: (u32, u32),
) -> (f32, f32, f32) {
    let (window_width, window_height) = window;
    let content_height = (window_height - titlebar - bottom).max(1.0);
    let phone_width = phone.0.max(1) as f32;
    let phone_height = phone.1.max(1) as f32;
    let scale = (window_width / phone_width).min(content_height / phone_height);
    let left = (window_width - phone_width * scale) / 2.0;
    let top = titlebar + (content_height - phone_height * scale) / 2.0;
    (left, top, scale.max(f32::MIN_POSITIVE))
}

/// Window point to phone pixel, clamped to the picture.
pub fn to_phone(
    position: (f32, f32),
    window: (f32, f32),
    titlebar: f32,
    bottom: f32,
    phone: (u32, u32),
) -> (i32, i32) {
    let (left, top, scale) = picture_rect(window, titlebar, bottom, phone);
    let x = ((position.0 - left) / scale).round();
    let y = ((position.1 - top) / scale).round();
    (
        x.clamp(0.0, (phone.0.saturating_sub(1)) as f32) as i32,
        y.clamp(0.0, (phone.1.saturating_sub(1)) as f32) as i32,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modifier_events_and_key_events_emit_one_transition() {
        let mut keyboard = KeyboardState::default();
        let mut frames = Vec::new();
        keyboard.modifiers_changed(META_CTRL, |frame| frames.push(frame));
        keyboard.key_changed(Some(113), META_CTRL, true, |frame| frames.push(frame));
        keyboard.key_changed(Some(113), 0, false, |frame| frames.push(frame));
        keyboard.modifiers_changed(0, |frame| frames.push(frame));
        assert_eq!(frames, vec![key(113, META_CTRL, true), key(113, 0, false)]);
    }

    #[test]
    fn focus_loss_releases_keys_and_modifiers_only_once() {
        let mut keyboard = KeyboardState::default();
        let mut frames = Vec::new();
        keyboard.key_changed(Some(50), META_CTRL, true, |frame| frames.push(frame));
        keyboard.release(|frame| frames.push(frame));
        keyboard.release(|frame| frames.push(frame));
        keyboard.key_changed(Some(50), 0, false, |frame| frames.push(frame));
        assert_eq!(
            frames,
            vec![
                key(113, META_CTRL, true),
                key(50, META_CTRL, true),
                key(50, 0, false),
                key(113, 0, false),
            ]
        );
    }

    #[test]
    fn modifier_changes_release_without_a_mapped_key() {
        let mut keyboard = KeyboardState::default();
        let mut frames = Vec::new();
        keyboard.key_changed(Some(59), 0, true, |frame| frames.push(frame));
        keyboard.key_changed(None, 0, false, |frame| frames.push(frame));
        assert_eq!(frames, vec![key(59, META_SHIFT, true), key(59, 0, false)]);
    }

    #[test]
    fn ordinary_key_repeats_preserve_one_final_release() {
        let mut keyboard = KeyboardState::default();
        let mut frames = Vec::new();
        keyboard.key_changed(Some(29), 0, true, |frame| frames.push(frame));
        keyboard.key_changed(Some(29), 0, true, |frame| frames.push(frame));
        keyboard.key_changed(Some(29), 0, false, |frame| frames.push(frame));
        keyboard.release(|frame| frames.push(frame));
        assert_eq!(
            frames,
            vec![key(29, 0, true), key(29, 0, true), key(29, 0, false)]
        );
    }

    #[test]
    fn touch_frame_matches_captured_bytes() {
        // Documented example: ACTION_HOVER_MOVE at (468, 1370) plus the tail the
        // phone reads its coordinate space from.
        assert_eq!(
            touch(ACTION_HOVER_MOVE, 468, 1370, 720, 1560).as_ref(),
            &[
                0x81, 0x03, 0x01, 0x07, 0x00, 0x20, 0x02, 0x00, 0x00, 0x00, 0x07, 0x01, 0x00, 0x00,
                0x00, 0x00, 0x00, 0x00, 0x01, 0xD4, 0x00, 0x00, 0x05, 0x5A, 0x00, 0x00, 0x02, 0xD0,
                0x06, 0x18, 0x00, 0x00, 0x00, 0x00,
            ]
        );
    }

    #[test]
    fn key_frame_matches_captured_bytes() {
        // A normal Shift+C uses a 14-byte body and the default display.
        assert_eq!(
            key(31, META_SHIFT, true).as_ref(),
            &[
                0x81, 0x03, 0x01, 0x07, 0x00, 0x0E, 0x00, 0x00, 0x00, 0x00, 0x00, 0x1F, 0x00, 0x00,
                0x00, 0x41, 0x00, 0x00, 0x00, 0x00,
            ]
        );
        assert_eq!(key(31, META_SHIFT, false).as_ref()[7], 1);
    }

    #[test]
    fn held_keys_keep_their_display_across_lock_changes_and_repeats() {
        let mut router = InputRouter::default();
        let mut route = |code, pressed, locked| {
            router
                .route(key(code, 0, pressed), locked)
                .map(|frame| frame.display())
        };
        assert_eq!(route(59, true, false), Some(0));
        assert_eq!(route(8, true, true), Some(LOCK_DISPLAY));
        assert_eq!(route(59, true, true), Some(0));
        assert_eq!(route(8, true, false), Some(LOCK_DISPLAY));
        assert_eq!(route(59, false, true), Some(0));
        assert_eq!(route(8, false, false), Some(LOCK_DISPLAY));
        assert_eq!(route(8, false, false), None);
        assert_eq!(route(59, true, true), Some(LOCK_DISPLAY));
    }

    #[test]
    fn touch_gestures_keep_their_display_and_new_gestures_follow_current_lock() {
        let mut router = InputRouter::default();
        let mut route = |action, locked| {
            router
                .route(touch(action, 2, 3, 100, 200), locked)
                .map(|frame| frame.display())
        };
        assert_eq!(route(ACTION_MOVE, false), None);
        assert_eq!(route(ACTION_DOWN, true), Some(LOCK_DISPLAY));
        assert_eq!(route(ACTION_MOVE, false), Some(LOCK_DISPLAY));
        assert_eq!(route(ACTION_UP, false), Some(LOCK_DISPLAY));
        assert_eq!(route(ACTION_DOWN, false), Some(0));
        assert_eq!(route(ACTION_MOVE, true), Some(0));
        assert_eq!(route(ACTION_UP, true), Some(0));
        assert_eq!(route(ACTION_UP, true), None);
        assert_eq!(route(ACTION_HOVER_MOVE, true), None);
        assert_eq!(route(ACTION_HOVER_MOVE, false), Some(0));
        assert_eq!(
            router
                .route(scroll(0, 1, 2, 3, 100, 200), true)
                .unwrap()
                .display(),
            LOCK_DISPLAY
        );
        assert_eq!(
            router
                .route(scroll(0, 1, 2, 3, 100, 200), false)
                .unwrap()
                .display(),
            0
        );
    }

    #[test]
    fn lock_screen_wake_key_keeps_its_high_byte_on_both_actions() {
        let down = key_for_display(KEYCODE_WAKE_LOCK_SCREEN, 0, true, LOCK_DISPLAY);
        let up = key_for_display(KEYCODE_WAKE_LOCK_SCREEN, 0, false, LOCK_DISPLAY);
        assert_eq!(
            down.as_ref(),
            &[
                0x81, 3, 1, 7, 0, 14, 0, 0, 0, 0, 1, 82, 0, 0, 0, 0, 0, 0, 3, 228
            ]
        );
        assert_eq!(up.as_ref()[7], 1);
        assert_eq!(down.as_ref()[8..], up.as_ref()[8..]);
    }

    #[test]
    fn wire_timestamp_follows_each_exact_payload() {
        let mut router = InputRouter::default();
        let millis = 0x0102_0304_0506_0708_u64;
        for (frame, wire_len) in [
            (key(8, 0, true), 28),
            (touch(ACTION_DOWN, 2, 3, 100, 200), 42),
            (scroll(0, 1, 2, 3, 100, 200), 39),
        ] {
            let frame = router.route(frame, true).unwrap();
            let wire = frame.timestamped(millis);
            assert_eq!(wire.as_ref().len(), wire_len);
            assert_eq!(wire.as_ref()[wire_len - 12..wire_len - 8], [0, 0, 3, 228]);
            assert_eq!(wire.as_ref()[wire_len - 8..], millis.to_be_bytes());
        }
    }

    #[test]
    fn keycodes_follow_the_android_table() {
        assert_eq!(android_keycode("a"), Some(29));
        assert_eq!(android_keycode("Z"), Some(54));
        assert_eq!(android_keycode("0"), Some(7));
        assert_eq!(android_keycode("9"), Some(16));
        assert_eq!(android_keycode("-"), Some(69));
        assert_eq!(android_keycode("shift"), Some(59));
        assert_eq!(android_keycode("unknown-key"), None);
    }

    #[test]
    fn phone_coordinates_map_through_the_picture_rect() {
        // A 720x1560 phone in a 720-wide window: no letterbox, titlebar above.
        assert_eq!(
            to_phone(
                (360.0, 34.0 + 780.0),
                (720.0, 34.0 + 1560.0),
                34.0,
                0.0,
                (720, 1560)
            ),
            (360, 780)
        );
        // Outside the picture clamps instead of sending negative coordinates.
        assert_eq!(
            to_phone((0.0, 0.0), (720.0, 34.0 + 1560.0), 34.0, 0.0, (720, 1560)),
            (0, 0)
        );
        // Excluding the navigation bar keeps the phone mapping unchanged.
        assert_eq!(
            to_phone(
                (360.0, 34.0 + 780.0),
                (720.0, 34.0 + 1560.0 + NAV_BAR_HEIGHT),
                34.0,
                NAV_BAR_HEIGHT,
                (720, 1560)
            ),
            (360, 780)
        );
        // A bar-shrunk picture area letterboxes instead of cropping.
        assert_eq!(
            picture_rect(
                (720.0, 34.0 + 780.0 + NAV_BAR_HEIGHT),
                34.0,
                NAV_BAR_HEIGHT,
                (720, 1560)
            ),
            (180.0, 34.0, 0.5)
        );
    }
}
