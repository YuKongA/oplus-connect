//! Platform keyboard/mouse inputs translated to the captured Windows KMS wire vocabulary.
use crate::kms_capture::CaptureEvent;
use oplus_connect_daemon::kms::input::InputEvent;
use smallvec::SmallVec;

#[derive(Default)]
pub struct InputMapper {
    motion: [f64; 2],
    scroll: [f64; 2],
}

impl InputMapper {
    pub fn reset(&mut self) {
        self.motion = [0.0; 2];
        self.scroll = [0.0; 2];
    }

    pub fn translate(&mut self, event: &CaptureEvent) -> SmallVec<InputEvent, 2> {
        match *event {
            CaptureEvent::Activated { pct_x, pct_y, .. } => {
                self.reset();
                SmallVec::from([InputEvent::Enter { pct_x, pct_y }])
            }
            CaptureEvent::Motion { dx, dy } => {
                let delta_x = accumulate(&mut self.motion[0], dx);
                let delta_y = accumulate(&mut self.motion[1], dy);
                if delta_x == 0 && delta_y == 0 {
                    return SmallVec::new();
                }
                SmallVec::from([InputEvent::Move { delta_x, delta_y }])
            }
            CaptureEvent::Scroll { dx, dy } => {
                // libei positive Y is down; Windows wheel positive Y is up.
                let delta_x = accumulate(&mut self.scroll[0], dx * 120.0);
                let delta_y = accumulate(&mut self.scroll[1], -dy * 120.0);
                if delta_x == 0 && delta_y == 0 {
                    return SmallVec::new();
                }
                SmallVec::from([InputEvent::Scroll { delta_x, delta_y }])
            }
            CaptureEvent::Button { code, pressed } => {
                match code {
                    0x110 => SmallVec::from([InputEvent::Button {
                        button_type: 0,
                        pressed,
                    }]),
                    0x111 => SmallVec::from([InputEvent::Button {
                        button_type: 1,
                        pressed,
                    }]),
                    0x112 => SmallVec::from([InputEvent::Button {
                        button_type: 2,
                        pressed,
                    }]),
                    0x113 | 0x116 => {
                        // Send mouse button 6 AND VK_ESCAPE (Android system Back key)
                        // so both browser history and all Android apps/settings respond to Back.
                        SmallVec::from([
                            InputEvent::Button {
                                button_type: 6,
                                pressed,
                            },
                            InputEvent::Key {
                                key_code: 0x1b,
                                modifier: 0,
                                pressed,
                            },
                        ])
                    }
                    0x114 | 0x115 => SmallVec::from([InputEvent::Button {
                        button_type: 8,
                        pressed,
                    }]),
                    other => {
                        tracing::debug!(code = other, pressed, "unmapped mouse button code");
                        SmallVec::new()
                    }
                }
            }
            CaptureEvent::Key { code, pressed } => {
                let Some(key_code) = windows_vk(code) else {
                    return SmallVec::new();
                };
                // Official captures send modifier keys as VK events, modifier=0.
                SmallVec::from([InputEvent::Key {
                    key_code,
                    modifier: 0,
                    pressed,
                }])
            }
            _ => SmallVec::new(),
        }
    }
}

fn accumulate(remainder: &mut f64, delta: f64) -> i32 {
    if !delta.is_finite() {
        return 0;
    }
    let total = (*remainder + delta).clamp(i32::MIN as f64, i32::MAX as f64);
    let integer = total.trunc();
    *remainder = total - integer;
    integer as i32
}

// Physical hardware scan codes mapped to Windows virtual keys, not Android keycodes.
// Every key, Escape included, belongs to the peer device while the pointer is there.
fn windows_vk(code: u32) -> Option<u8> {
    #[cfg(target_os = "macos")]
    {
        u16::try_from(code)
            .ok()
            .and_then(macos_keycode_to_windows_vk)
    }
    #[cfg(not(target_os = "macos"))]
    {
        evdev_to_windows_vk(code)
    }
}

/// Linux evdev keycode to Windows VK mapping.
#[cfg_attr(target_os = "macos", allow(dead_code))]
pub(crate) fn evdev_to_windows_vk(code: u32) -> Option<u8> {
    Some(match code {
        1 => 0x1b,
        2..=10 => b'1' + (code - 2) as u8,
        11 => b'0',
        12 => 0xbd,
        13 => 0xbb,
        14 => 0x08,
        15 => 0x09,
        16 => b'Q',
        17 => b'W',
        18 => b'E',
        19 => b'R',
        20 => b'T',
        21 => b'Y',
        22 => b'U',
        23 => b'I',
        24 => b'O',
        25 => b'P',
        26 => 0xdb,
        27 => 0xdd,
        28 | 96 => 0x0d,
        29 => 0xa2,
        30 => b'A',
        31 => b'S',
        32 => b'D',
        33 => b'F',
        34 => b'G',
        35 => b'H',
        36 => b'J',
        37 => b'K',
        38 => b'L',
        39 => 0xba,
        40 => 0xde,
        41 => 0xc0,
        42 => 0xa0,
        43 => 0xdc,
        44 => b'Z',
        45 => b'X',
        46 => b'C',
        47 => b'V',
        48 => b'B',
        49 => b'N',
        50 => b'M',
        51 => 0xbc,
        52 => 0xbe,
        53 => 0xbf,
        54 => 0xa1,
        55 => 0x6a,
        56 => 0xa4,
        57 => 0x20,
        58 => 0x14,
        59..=68 => 0x70 + (code - 59) as u8,
        69 => 0x90,
        70 => 0x91,
        71 => 0x67,
        72 => 0x68,
        73 => 0x69,
        74 => 0x6d,
        75 => 0x64,
        76 => 0x65,
        77 => 0x66,
        78 => 0x6b,
        79 => 0x61,
        80 => 0x62,
        81 => 0x63,
        82 => 0x60,
        83 => 0x6e,
        87 => 0x7a,
        88 => 0x7b,
        97 => 0xa3,
        98 => 0x6f,
        99 => 0x2c,
        100 => 0xa5,
        102 => 0x24,
        103 => 0x26,
        104 => 0x21,
        105 => 0x25,
        106 => 0x27,
        107 => 0x23,
        108 => 0x28,
        109 => 0x22,
        110 => 0x2d,
        111 => 0x2e,
        119 => 0x13,
        125 => 0x5b,
        126 => 0x5c,
        127 => 0x5d,
        _ => return None,
    })
}

/// macOS `CGKeyCode` (`kVK_*` from HIToolbox `Events.h`) to Windows VK mapping.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn macos_keycode_to_windows_vk(code: u16) -> Option<u8> {
    Some(match code {
        // ANSI letters
        0x00 => b'A',
        0x01 => b'S',
        0x02 => b'D',
        0x03 => b'F',
        0x04 => b'H',
        0x05 => b'G',
        0x06 => b'Z',
        0x07 => b'X',
        0x08 => b'C',
        0x09 => b'V',
        0x0B => b'B',
        0x0C => b'Q',
        0x0D => b'W',
        0x0E => b'E',
        0x0F => b'R',
        0x10 => b'Y',
        0x11 => b'T',
        0x1F => b'O',
        0x20 => b'U',
        0x22 => b'I',
        0x23 => b'P',
        0x25 => b'L',
        0x26 => b'J',
        0x28 => b'K',
        0x2D => b'N',
        0x2E => b'M',
        // Digits
        0x12 => b'1',
        0x13 => b'2',
        0x14 => b'3',
        0x15 => b'4',
        0x17 => b'5',
        0x16 => b'6',
        0x1A => b'7',
        0x1C => b'8',
        0x19 => b'9',
        0x1D => b'0',
        // Punctuation & symbols
        0x18 => 0xbb, // Equal / Plus
        0x1B => 0xbd, // Minus
        0x1E => 0xdd, // RightBracket
        0x21 => 0xdb, // LeftBracket
        0x27 => 0xde, // Quote
        0x29 => 0xba, // Semicolon
        0x2A => 0xdc, // Backslash
        0x2B => 0xbc, // Comma
        0x2C => 0xbf, // Slash
        0x2F => 0xbe, // Period
        0x32 => 0xc0, // Grave
        // Control & editing
        0x24 | 0x4C => 0x0d, // Return / KeypadEnter
        0x30 => 0x09,        // Tab
        0x31 => 0x20,        // Space
        0x33 => 0x08,        // Delete (Backspace)
        0x35 => 0x1b,        // Escape
        // Modifiers
        0x36 => 0x5c, // RightCommand -> VK_RWIN
        0x37 => 0x5b, // Command (Left) -> VK_LWIN
        0x38 => 0xa0, // Shift (Left) -> VK_LSHIFT
        0x39 => 0x14, // CapsLock -> VK_CAPITAL
        0x3A => 0xa4, // Option (Left) -> VK_LMENU
        0x3B => 0xa2, // Control (Left) -> VK_LCONTROL
        0x3C => 0xa1, // RightShift -> VK_RSHIFT
        0x3D => 0xa5, // RightOption -> VK_RMENU
        0x3E => 0xa3, // RightControl -> VK_RCONTROL
        // Keypad
        0x41 => 0x6e, // KeypadDecimal
        0x43 => 0x6a, // KeypadMultiply
        0x45 => 0x6b, // KeypadPlus
        0x47 => 0x90, // KeypadClear -> VK_NUMLOCK
        0x4B => 0x6f, // KeypadDivide
        0x4E => 0x6d, // KeypadMinus
        0x52 => 0x60, // Keypad0
        0x53 => 0x61, // Keypad1
        0x54 => 0x62, // Keypad2
        0x55 => 0x63, // Keypad3
        0x56 => 0x64, // Keypad4
        0x57 => 0x65, // Keypad5
        0x58 => 0x66, // Keypad6
        0x59 => 0x67, // Keypad7
        0x5B => 0x68, // Keypad8
        0x5C => 0x69, // Keypad9
        // Function keys
        0x7A => 0x70, // F1
        0x78 => 0x71, // F2
        0x63 => 0x72, // F3
        0x76 => 0x73, // F4
        0x60 => 0x74, // F5
        0x61 => 0x75, // F6
        0x62 => 0x76, // F7
        0x64 => 0x77, // F8
        0x65 => 0x78, // F9
        0x6D => 0x79, // F10
        0x67 => 0x7a, // F11
        0x6F => 0x7b, // F12
        // Navigation
        0x72 => 0x2d, // Help -> VK_INSERT
        0x73 => 0x24, // Home
        0x74 => 0x21, // PageUp
        0x75 => 0x2e, // ForwardDelete -> VK_DELETE
        0x77 => 0x23, // End
        0x79 => 0x22, // PageDown
        0x7B => 0x25, // LeftArrow
        0x7C => 0x27, // RightArrow
        0x7D => 0x28, // DownArrow
        0x7E => 0x26, // UpArrow
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_fractional_motion_and_resets_on_new_capture() {
        let mut mapper = InputMapper::default();
        assert!(
            mapper
                .translate(&CaptureEvent::Motion { dx: 0.6, dy: -0.4 })
                .is_empty()
        );
        assert_eq!(
            mapper
                .translate(&CaptureEvent::Motion { dx: 0.6, dy: -0.8 })
                .as_slice(),
            &[InputEvent::Move {
                delta_x: 1,
                delta_y: -1
            }]
        );
        mapper.reset();
        assert!(
            mapper
                .translate(&CaptureEvent::Motion { dx: 0.9, dy: -0.9 })
                .is_empty()
        );
    }

    #[test]
    fn maps_scroll_direction_and_modifiers_to_captured_wire_values() {
        let mut mapper = InputMapper::default();
        assert_eq!(
            mapper
                .translate(&CaptureEvent::Scroll { dx: 0.0, dy: 1.0 })
                .as_slice(),
            &[InputEvent::Scroll {
                delta_x: 0,
                delta_y: -120
            }]
        );
        let (lshift_code, o_code, esc_code) = if cfg!(target_os = "macos") {
            (0x38, 0x1F, 0x35)
        } else {
            (42, 24, 1)
        };
        assert_eq!(
            mapper
                .translate(&CaptureEvent::Key {
                    code: lshift_code,
                    pressed: true
                })
                .as_slice(),
            &[InputEvent::Key {
                key_code: 160,
                modifier: 0,
                pressed: true
            }]
        );
        assert_eq!(
            mapper
                .translate(&CaptureEvent::Key {
                    code: o_code,
                    pressed: false
                })
                .as_slice(),
            &[InputEvent::Key {
                key_code: 79,
                modifier: 0,
                pressed: false
            }]
        );
        assert_eq!(
            mapper
                .translate(&CaptureEvent::Key {
                    code: esc_code,
                    pressed: true
                })
                .as_slice(),
            &[InputEvent::Key {
                key_code: 0x1b,
                modifier: 0,
                pressed: true
            }]
        );
        assert_eq!(
            mapper
                .translate(&CaptureEvent::Key {
                    code: esc_code,
                    pressed: false
                })
                .as_slice(),
            &[InputEvent::Key {
                key_code: 0x1b,
                modifier: 0,
                pressed: false
            }]
        );
        assert_eq!(
            mapper
                .translate(&CaptureEvent::Button {
                    code: 0x112,
                    pressed: true
                })
                .as_slice(),
            &[InputEvent::Button {
                button_type: 2,
                pressed: true
            }]
        );
        assert_eq!(
            mapper
                .translate(&CaptureEvent::Button {
                    code: 0x113,
                    pressed: true
                })
                .as_slice(),
            &[
                InputEvent::Button {
                    button_type: 6,
                    pressed: true
                },
                InputEvent::Key {
                    key_code: 0x1b,
                    modifier: 0,
                    pressed: true
                },
            ]
        );
        assert_eq!(
            mapper
                .translate(&CaptureEvent::Button {
                    code: 0x114,
                    pressed: true
                })
                .as_slice(),
            &[InputEvent::Button {
                button_type: 8,
                pressed: true
            }]
        );
        assert!(
            mapper
                .translate(&CaptureEvent::Button {
                    code: 0x117,
                    pressed: true
                })
                .is_empty()
        );
    }

    #[test]
    fn evdev_and_macos_tables_cover_letters_modifiers_and_navigation() {
        assert_eq!(evdev_to_windows_vk(42), Some(0xa0));
        assert_eq!(evdev_to_windows_vk(24), Some(b'O'));
        assert_eq!(evdev_to_windows_vk(1), Some(0x1b));

        assert_eq!(macos_keycode_to_windows_vk(0x00), Some(b'A'));
        assert_eq!(macos_keycode_to_windows_vk(0x06), Some(b'Z'));
        assert_eq!(macos_keycode_to_windows_vk(0x12), Some(b'1'));
        assert_eq!(macos_keycode_to_windows_vk(0x1D), Some(b'0'));
        assert_eq!(macos_keycode_to_windows_vk(0x24), Some(0x0d));
        assert_eq!(macos_keycode_to_windows_vk(0x33), Some(0x08));
        assert_eq!(macos_keycode_to_windows_vk(0x35), Some(0x1b));
        assert_eq!(macos_keycode_to_windows_vk(0x37), Some(0x5b));
        assert_eq!(macos_keycode_to_windows_vk(0x36), Some(0x5c));
        assert_eq!(macos_keycode_to_windows_vk(0x38), Some(0xa0));
        assert_eq!(macos_keycode_to_windows_vk(0x3C), Some(0xa1));
        assert_eq!(macos_keycode_to_windows_vk(0x3A), Some(0xa4));
        assert_eq!(macos_keycode_to_windows_vk(0x3D), Some(0xa5));
        assert_eq!(macos_keycode_to_windows_vk(0x3B), Some(0xa2));
        assert_eq!(macos_keycode_to_windows_vk(0x3E), Some(0xa3));
        assert_eq!(macos_keycode_to_windows_vk(0x7A), Some(0x70));
        assert_eq!(macos_keycode_to_windows_vk(0x6F), Some(0x7b));
        assert_eq!(macos_keycode_to_windows_vk(0x7B), Some(0x25));
        assert_eq!(macos_keycode_to_windows_vk(0x7E), Some(0x26));
        assert_eq!(macos_keycode_to_windows_vk(0x7C), Some(0x27));
        assert_eq!(macos_keycode_to_windows_vk(0x7D), Some(0x28));
        assert_eq!(macos_keycode_to_windows_vk(0xFF), None);
    }
}
