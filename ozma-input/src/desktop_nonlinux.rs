// SPDX-License-Identifier: AGPL-3.0-only
//! Non-Linux desktop HID injection sinks and translation tables.
//!
//! Provides platform-neutral USB HID usage (page `0x07`) translation tables for
//! Windows Virtual-Key (`VK_*`) codes and macOS `CGKeyCode` values, a shared
//! [`translate_desktop_event`] translator, a platform-neutral
//! [`RecordingDesktopSink`] for testing, and the OS-specific sinks:
//!
//! * [`WindowsSendInputSink`] on Windows (`SendInput` via `enigo`);
//! * [`MacOsCgEventSink`] on macOS (`CGEvent` via `core-graphics`).
//!
//! On targets where a sink is not supported, `open()` returns
//! [`codes::UNSUPPORTED`].

#[cfg(any(target_os = "windows", target_os = "macos"))]
use std::sync::Arc;
use std::sync::Mutex;

use ozma_protocol::input::{InputEvent, PointerButton};
use ozma_protocol::ApiError;

use crate::codes;
use crate::report::pointer_button_bit;
use crate::sink::{InputSink, SharedSink, SubmitReport};
use crate::state::HeldInput;

/// Target desktop platform for [`translate_desktop_event`] and
/// [`RecordingDesktopSink`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DesktopTarget {
    Windows,
    MacOs,
}

/// Translated desktop input operation produced from an [`InputEvent`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DesktopInputOp {
    /// Virtual key (`VK_*` on Windows, `CGKeyCode` on macOS) press or release.
    Key { code: u16, down: bool },
    /// Absolute pointer move.
    PointerAbsolute { x: i32, y: i32 },
    /// Relative pointer delta.
    PointerRelative { dx: i32, dy: i32 },
    /// Mouse button press or release.
    Button { button: PointerButton, down: bool },
    /// Scroll wheel delta.
    Wheel { dx: i32, dy: i32 },
    /// Release all held keys and buttons.
    ReleaseAll,
}

/// Windows Virtual-Key (`VK_*`) table indexed by USB HID keyboard usage
/// (page `0x07`).
const WINDOWS_VK_MAP: &[(u8, u16)] = &[
    // Letters A-Z -> VK_A (0x41) .. VK_Z (0x5A)
    (0x04, 0x41),
    (0x05, 0x42),
    (0x06, 0x43),
    (0x07, 0x44),
    (0x08, 0x45),
    (0x09, 0x46),
    (0x0A, 0x47),
    (0x0B, 0x48),
    (0x0C, 0x49),
    (0x0D, 0x4A),
    (0x0E, 0x4B),
    (0x0F, 0x4C),
    (0x10, 0x4D),
    (0x11, 0x4E),
    (0x12, 0x4F),
    (0x13, 0x50),
    (0x14, 0x51),
    (0x15, 0x52),
    (0x16, 0x53),
    (0x17, 0x54),
    (0x18, 0x55),
    (0x19, 0x56),
    (0x1A, 0x57),
    (0x1B, 0x58),
    (0x1C, 0x59),
    (0x1D, 0x5A),
    // Digits 1-9 -> 0x31..0x39, 0 -> 0x30
    (0x1E, 0x31),
    (0x1F, 0x32),
    (0x20, 0x33),
    (0x21, 0x34),
    (0x22, 0x35),
    (0x23, 0x36),
    (0x24, 0x37),
    (0x25, 0x38),
    (0x26, 0x39),
    (0x27, 0x30),
    // Control & whitespace
    (0x28, 0x0D), // VK_RETURN
    (0x29, 0x1B), // VK_ESCAPE
    (0x2A, 0x08), // VK_BACK
    (0x2B, 0x09), // VK_TAB
    (0x2C, 0x20), // VK_SPACE
    // OEM punctuation (US layout)
    (0x2D, 0xBD), // VK_OEM_MINUS
    (0x2E, 0xBB), // VK_OEM_PLUS
    (0x2F, 0xDB), // VK_OEM_4 ([)
    (0x30, 0xDD), // VK_OEM_6 (])
    (0x31, 0xDC), // VK_OEM_5 (\)
    (0x32, 0xDC), // Non-US # -> VK_OEM_5
    (0x33, 0xBA), // VK_OEM_1 (;)
    (0x34, 0xDE), // VK_OEM_7 (')
    (0x35, 0xC0), // VK_OEM_3 (`)
    (0x36, 0xBC), // VK_OEM_COMMA
    (0x37, 0xBE), // VK_OEM_PERIOD
    (0x38, 0xBF), // VK_OEM_2 (/)
    (0x39, 0x14), // VK_CAPITAL
    // F1-F12 -> VK_F1 (0x70) .. VK_F12 (0x7B)
    (0x3A, 0x70),
    (0x3B, 0x71),
    (0x3C, 0x72),
    (0x3D, 0x73),
    (0x3E, 0x74),
    (0x3F, 0x75),
    (0x40, 0x76),
    (0x41, 0x77),
    (0x42, 0x78),
    (0x43, 0x79),
    (0x44, 0x7A),
    (0x45, 0x7B),
    // System & navigation
    (0x46, 0x2C), // VK_SNAPSHOT
    (0x47, 0x91), // VK_SCROLL
    (0x48, 0x13), // VK_PAUSE
    (0x49, 0x2D), // VK_INSERT
    (0x4A, 0x24), // VK_HOME
    (0x4B, 0x21), // VK_PRIOR (PageUp)
    (0x4C, 0x2E), // VK_DELETE
    (0x4D, 0x23), // VK_END
    (0x4E, 0x22), // VK_NEXT (PageDown)
    (0x4F, 0x27), // VK_RIGHT
    (0x50, 0x25), // VK_LEFT
    (0x51, 0x28), // VK_DOWN
    (0x52, 0x26), // VK_UP
    (0x53, 0x90), // VK_NUMLOCK
    // Keypad
    (0x54, 0x6F), // VK_DIVIDE
    (0x55, 0x6A), // VK_MULTIPLY
    (0x56, 0x6D), // VK_SUBTRACT
    (0x57, 0x6B), // VK_ADD
    (0x58, 0x0D), // VK_RETURN (KP Enter)
    (0x59, 0x61), // VK_NUMPAD1
    (0x5A, 0x62), // VK_NUMPAD2
    (0x5B, 0x63), // VK_NUMPAD3
    (0x5C, 0x64), // VK_NUMPAD4
    (0x5D, 0x65), // VK_NUMPAD5
    (0x5E, 0x66), // VK_NUMPAD6
    (0x5F, 0x67), // VK_NUMPAD7
    (0x60, 0x68), // VK_NUMPAD8
    (0x61, 0x69), // VK_NUMPAD9
    (0x62, 0x60), // VK_NUMPAD0
    (0x63, 0x6E), // VK_DECIMAL
    (0x64, 0xE2), // VK_OEM_102
    (0x65, 0x5D), // VK_APPS
    // F13-F24 -> VK_F13 (0x7C) .. VK_F24 (0x87)
    (0x68, 0x7C),
    (0x69, 0x7D),
    (0x6A, 0x7E),
    (0x6B, 0x7F),
    (0x6C, 0x80),
    (0x6D, 0x81),
    (0x6E, 0x82),
    (0x6F, 0x83),
    (0x70, 0x84),
    (0x71, 0x85),
    (0x72, 0x86),
    (0x73, 0x87),
    // Media
    (0x7F, 0xAD), // VK_VOLUME_MUTE
    (0x80, 0xAF), // VK_VOLUME_UP
    (0x81, 0xAE), // VK_VOLUME_DOWN
    (0xB0, 0xB3), // VK_MEDIA_PLAY_PAUSE
    (0xB5, 0xB0), // VK_MEDIA_NEXT_TRACK
    (0xB6, 0xB1), // VK_MEDIA_PREV_TRACK
    (0xB7, 0xB2), // VK_MEDIA_STOP
    // Modifiers
    (0xE0, 0xA2), // VK_LCONTROL
    (0xE1, 0xA0), // VK_LSHIFT
    (0xE2, 0xA4), // VK_LMENU
    (0xE3, 0x5B), // VK_LWIN
    (0xE4, 0xA3), // VK_RCONTROL
    (0xE5, 0xA1), // VK_RSHIFT
    (0xE6, 0xA5), // VK_RMENU
    (0xE7, 0x5C), // VK_RWIN
];

/// macOS `CGKeyCode` table (`Carbon/HIToolbox/Events.h`, ANSI layout) indexed
/// by USB HID keyboard usage (page `0x07`).
const MACOS_CGKEYCODE_MAP: &[(u8, u16)] = &[
    // Letters A-Z
    (0x04, 0x00), // kVK_ANSI_A
    (0x05, 0x0B), // kVK_ANSI_B
    (0x06, 0x08), // kVK_ANSI_C
    (0x07, 0x02), // kVK_ANSI_D
    (0x08, 0x0E), // kVK_ANSI_E
    (0x09, 0x03), // kVK_ANSI_F
    (0x0A, 0x05), // kVK_ANSI_G
    (0x0B, 0x04), // kVK_ANSI_H
    (0x0C, 0x22), // kVK_ANSI_I
    (0x0D, 0x26), // kVK_ANSI_J
    (0x0E, 0x28), // kVK_ANSI_K
    (0x0F, 0x25), // kVK_ANSI_L
    (0x10, 0x2E), // kVK_ANSI_M
    (0x11, 0x2D), // kVK_ANSI_N
    (0x12, 0x1F), // kVK_ANSI_O
    (0x13, 0x23), // kVK_ANSI_P
    (0x14, 0x0C), // kVK_ANSI_Q
    (0x15, 0x0F), // kVK_ANSI_R
    (0x16, 0x01), // kVK_ANSI_S
    (0x17, 0x11), // kVK_ANSI_T
    (0x18, 0x20), // kVK_ANSI_U
    (0x19, 0x09), // kVK_ANSI_V
    (0x1A, 0x0D), // kVK_ANSI_W
    (0x1B, 0x07), // kVK_ANSI_X
    (0x1C, 0x10), // kVK_ANSI_Y
    (0x1D, 0x06), // kVK_ANSI_Z
    // Digits 1-9, 0
    (0x1E, 0x12), // kVK_ANSI_1
    (0x1F, 0x13), // kVK_ANSI_2
    (0x20, 0x14), // kVK_ANSI_3
    (0x21, 0x15), // kVK_ANSI_4
    (0x22, 0x17), // kVK_ANSI_5
    (0x23, 0x16), // kVK_ANSI_6
    (0x24, 0x1A), // kVK_ANSI_7
    (0x25, 0x1C), // kVK_ANSI_8
    (0x26, 0x19), // kVK_ANSI_9
    (0x27, 0x1D), // kVK_ANSI_0
    // Control & punctuation
    (0x28, 0x24), // kVK_Return
    (0x29, 0x35), // kVK_Escape
    (0x2A, 0x33), // kVK_Delete (Backspace)
    (0x2B, 0x30), // kVK_Tab
    (0x2C, 0x31), // kVK_Space
    (0x2D, 0x1B), // kVK_ANSI_Minus
    (0x2E, 0x18), // kVK_ANSI_Equal
    (0x2F, 0x21), // kVK_ANSI_LeftBracket
    (0x30, 0x1E), // kVK_ANSI_RightBracket
    (0x31, 0x2A), // kVK_ANSI_Backslash
    (0x33, 0x29), // kVK_ANSI_Semicolon
    (0x34, 0x27), // kVK_ANSI_Quote
    (0x35, 0x32), // kVK_ANSI_Grave
    (0x36, 0x2B), // kVK_ANSI_Comma
    (0x37, 0x2F), // kVK_ANSI_Period
    (0x38, 0x2C), // kVK_ANSI_Slash
    (0x39, 0x39), // kVK_CapsLock
    // F1-F12
    (0x3A, 0x7A), // kVK_F1
    (0x3B, 0x78), // kVK_F2
    (0x3C, 0x63), // kVK_F3
    (0x3D, 0x76), // kVK_F4
    (0x3E, 0x60), // kVK_F5
    (0x3F, 0x61), // kVK_F6
    (0x40, 0x62), // kVK_F7
    (0x41, 0x64), // kVK_F8
    (0x42, 0x65), // kVK_F9
    (0x43, 0x6D), // kVK_F10
    (0x44, 0x67), // kVK_F11
    (0x45, 0x6F), // kVK_F12
    // Navigation
    (0x49, 0x72), // kVK_Help (Insert)
    (0x4A, 0x73), // kVK_Home
    (0x4B, 0x74), // kVK_PageUp
    (0x4C, 0x75), // kVK_ForwardDelete
    (0x4D, 0x77), // kVK_End
    (0x4E, 0x79), // kVK_PageDown
    (0x4F, 0x7C), // kVK_RightArrow
    (0x50, 0x7B), // kVK_LeftArrow
    (0x51, 0x7D), // kVK_DownArrow
    (0x52, 0x7E), // kVK_UpArrow
    // Keypad
    (0x53, 0x47), // kVK_ANSI_KeypadClear
    (0x54, 0x4B), // kVK_ANSI_KeypadDivide
    (0x55, 0x43), // kVK_ANSI_KeypadMultiply
    (0x56, 0x4E), // kVK_ANSI_KeypadMinus
    (0x57, 0x45), // kVK_ANSI_KeypadPlus
    (0x58, 0x4C), // kVK_ANSI_KeypadEnter
    (0x59, 0x53), // kVK_ANSI_Keypad1
    (0x5A, 0x54), // kVK_ANSI_Keypad2
    (0x5B, 0x55), // kVK_ANSI_Keypad3
    (0x5C, 0x56), // kVK_ANSI_Keypad4
    (0x5D, 0x57), // kVK_ANSI_Keypad5
    (0x5E, 0x58), // kVK_ANSI_Keypad6
    (0x5F, 0x59), // kVK_ANSI_Keypad7
    (0x60, 0x5B), // kVK_ANSI_Keypad8
    (0x61, 0x5C), // kVK_ANSI_Keypad9
    (0x62, 0x52), // kVK_ANSI_Keypad0
    (0x63, 0x41), // kVK_ANSI_KeypadDecimal
    (0x64, 0x0A), // kVK_ISO_Section
    // F13-F20
    (0x68, 0x69), // kVK_F13
    (0x69, 0x6B), // kVK_F14
    (0x6A, 0x71), // kVK_F15
    (0x6B, 0x6A), // kVK_F16
    (0x6C, 0x40), // kVK_F17
    (0x6D, 0x4F), // kVK_F18
    (0x6E, 0x50), // kVK_F19
    (0x6F, 0x5A), // kVK_F20
    // Media
    (0x7F, 0x4A), // kVK_Mute
    (0x80, 0x48), // kVK_VolumeUp
    (0x81, 0x49), // kVK_VolumeDown
    // Modifiers
    (0xE0, 0x3B), // kVK_Control
    (0xE1, 0x38), // kVK_Shift
    (0xE2, 0x3A), // kVK_Option
    (0xE3, 0x37), // kVK_Command
    (0xE4, 0x3E), // kVK_RightControl
    (0xE5, 0x3C), // kVK_RightShift
    (0xE6, 0x3D), // kVK_RightOption
    (0xE7, 0x36), // kVK_RightCommand
];

const fn lookup_code(table: &[(u8, u16)], usage: u8) -> Option<u16> {
    let mut i = 0;
    while i < table.len() {
        if table[i].0 == usage {
            return Some(table[i].1);
        }
        i += 1;
    }
    None
}

/// Map a USB HID keyboard usage id (page `0x07`) to a Windows Virtual-Key
/// (`VK_*`) code.
pub const fn hid_usage_to_windows_vk(usage: u8) -> Option<u16> {
    lookup_code(WINDOWS_VK_MAP, usage)
}

/// Map a USB HID keyboard usage id (page `0x07`) to a macOS `CGKeyCode`.
pub const fn hid_usage_to_macos_cgkeycode(usage: u8) -> Option<u16> {
    lookup_code(MACOS_CGKEYCODE_MAP, usage)
}

/// Translate an [`InputEvent`] into a [`DesktopInputOp`] for `target`.
pub fn translate_desktop_event(
    target: DesktopTarget,
    event: &InputEvent,
) -> Result<DesktopInputOp, ApiError> {
    match event {
        InputEvent::Key { code, down, .. } => {
            let usage = u8::try_from(*code).map_err(|_| {
                ApiError::new(
                    codes::UNSUPPORTED,
                    format!("HID key usage out of range: 0x{code:x}"),
                )
            })?;
            let mapped = match target {
                DesktopTarget::Windows => hid_usage_to_windows_vk(usage),
                DesktopTarget::MacOs => hid_usage_to_macos_cgkeycode(usage),
            };
            let keycode = mapped.ok_or_else(|| {
                ApiError::new(
                    codes::UNSUPPORTED,
                    format!("unmapped HID key usage 0x{usage:02x} for {target:?}"),
                )
            })?;
            Ok(DesktopInputOp::Key {
                code: keycode,
                down: *down,
            })
        }
        InputEvent::PointerAbsolute { x, y, .. } => {
            Ok(DesktopInputOp::PointerAbsolute { x: *x, y: *y })
        }
        InputEvent::PointerRelative { dx, dy } => {
            Ok(DesktopInputOp::PointerRelative { dx: *dx, dy: *dy })
        }
        InputEvent::Button { button, down } => Ok(DesktopInputOp::Button {
            button: *button,
            down: *down,
        }),
        InputEvent::Wheel { dx, dy } => Ok(DesktopInputOp::Wheel { dx: *dx, dy: *dy }),
        InputEvent::ReleaseAll => Ok(DesktopInputOp::ReleaseAll),
        InputEvent::Touch { .. } | InputEvent::Pen { .. } | InputEvent::Clipboard { .. } => {
            Err(ApiError::new(
                codes::UNSUPPORTED,
                format!("event kind is not supported by {target:?} desktop sink"),
            ))
        }
    }
}

fn update_held_for_key(held: &mut HeldInput, usage: u8, down: bool) -> bool {
    if down {
        held.keys.insert(usage)
    } else {
        held.keys.remove(&usage)
    }
}

fn update_held_for_button(held: &mut HeldInput, button: PointerButton, down: bool) -> bool {
    let bit = pointer_button_bit(button);
    let was_set = held.buttons & bit != 0;
    if down {
        held.buttons |= bit;
        !was_set
    } else {
        held.buttons &= !bit;
        was_set
    }
}

fn held_buttons(buttons: u8) -> Vec<PointerButton> {
    [
        PointerButton::Left,
        PointerButton::Right,
        PointerButton::Middle,
        PointerButton::Back,
        PointerButton::Forward,
    ]
    .into_iter()
    .filter(|button| buttons & pointer_button_bit(*button) != 0)
    .collect()
}

/// Platform-neutral desktop sink that translates [`InputEvent`]s for a
/// [`DesktopTarget`] and records the resulting [`DesktopInputOp`] stream.
pub struct RecordingDesktopSink {
    target: DesktopTarget,
    inner: Mutex<RecordingDesktopInner>,
}

#[derive(Default)]
struct RecordingDesktopInner {
    held: HeldInput,
    ops: Vec<DesktopInputOp>,
}

impl RecordingDesktopSink {
    /// Create a recording desktop sink targeting `target`.
    pub fn new(target: DesktopTarget) -> Self {
        Self {
            target,
            inner: Mutex::new(RecordingDesktopInner::default()),
        }
    }

    /// Snapshot of all translated operations recorded so far.
    pub fn ops(&self) -> Vec<DesktopInputOp> {
        self.inner
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .ops
            .clone()
    }
}

impl InputSink for RecordingDesktopSink {
    fn submit_report(&self, event: &InputEvent) -> Result<SubmitReport, ApiError> {
        let op = translate_desktop_event(self.target, event)?;
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let state_changed = match event {
            InputEvent::Key { code, down, .. } => {
                update_held_for_key(&mut inner.held, *code as u8, *down)
            }
            InputEvent::Button { button, down } => {
                update_held_for_button(&mut inner.held, *button, *down)
            }
            InputEvent::ReleaseAll => {
                let had_state = !inner.held.is_empty();
                inner.held = HeldInput::default();
                had_state
            }
            _ => true,
        };
        inner.ops.push(op);
        Ok(SubmitReport {
            reports_written: 1,
            state_changed,
        })
    }

    fn release_all(&self) -> Result<(), ApiError> {
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let keys: Vec<u8> = inner.held.keys.iter().copied().collect();
        for usage in keys {
            let code = match self.target {
                DesktopTarget::Windows => hid_usage_to_windows_vk(usage),
                DesktopTarget::MacOs => hid_usage_to_macos_cgkeycode(usage),
            };
            if let Some(code) = code {
                inner.ops.push(DesktopInputOp::Key { code, down: false });
            }
        }
        for button in held_buttons(inner.held.buttons) {
            inner.ops.push(DesktopInputOp::Button {
                button,
                down: false,
            });
        }
        inner.held = HeldInput::default();
        Ok(())
    }

    fn held(&self) -> HeldInput {
        self.inner
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .held
            .clone()
    }
}

/// Windows `SendInput` desktop input sink.
///
/// On Windows it opens an `enigo::Enigo` injector and translates
/// [`InputEvent`]s via [`hid_usage_to_windows_vk`]. On non-Windows targets
/// [`WindowsSendInputSink::open`] returns [`codes::UNSUPPORTED`].
pub struct WindowsSendInputSink {
    #[cfg(target_os = "windows")]
    inner: Mutex<WindowsInner>,
    #[cfg(not(target_os = "windows"))]
    _private: (),
}

#[cfg(target_os = "windows")]
struct WindowsInner {
    enigo: enigo::Enigo,
    held: HeldInput,
}

impl WindowsSendInputSink {
    /// Open a Windows `SendInput` injector.
    pub fn open() -> Result<Self, ApiError> {
        #[cfg(target_os = "windows")]
        {
            let enigo = enigo::Enigo::new(&enigo::Settings::default()).map_err(|error| {
                ApiError::new(
                    codes::INPUT_UNAVAILABLE,
                    format!("failed to initialize Windows SendInput: {error}"),
                )
            })?;
            Ok(Self {
                inner: Mutex::new(WindowsInner {
                    enigo,
                    held: HeldInput::default(),
                }),
            })
        }
        #[cfg(not(target_os = "windows"))]
        {
            Err(ApiError::new(
                codes::UNSUPPORTED,
                "WindowsSendInputSink is only supported on Windows",
            ))
        }
    }
}

impl InputSink for WindowsSendInputSink {
    fn submit_report(&self, event: &InputEvent) -> Result<SubmitReport, ApiError> {
        #[cfg(target_os = "windows")]
        {
            use enigo::{Axis, Button, Coordinate, Direction, Keyboard, Mouse};

            let op = translate_desktop_event(DesktopTarget::Windows, event)?;
            let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            match (op, event) {
                (DesktopInputOp::Key { code: vk, down }, InputEvent::Key { code, .. }) => {
                    let dir = if down {
                        Direction::Press
                    } else {
                        Direction::Release
                    };
                    inner
                        .enigo
                        .key(enigo::Key::Other(u32::from(vk)), dir)
                        .map_err(|e| {
                            ApiError::new(codes::INPUT_UNAVAILABLE, format!("SendInput key: {e}"))
                        })?;
                    let changed = update_held_for_key(&mut inner.held, *code as u8, down);
                    Ok(SubmitReport {
                        reports_written: 1,
                        state_changed: changed,
                    })
                }
                (DesktopInputOp::PointerAbsolute { x, y }, _) => {
                    inner.enigo.move_mouse(x, y, Coordinate::Abs).map_err(|e| {
                        ApiError::new(codes::INPUT_UNAVAILABLE, format!("SendInput move abs: {e}"))
                    })?;
                    Ok(SubmitReport {
                        reports_written: 1,
                        state_changed: true,
                    })
                }
                (DesktopInputOp::PointerRelative { dx, dy }, _) => {
                    inner
                        .enigo
                        .move_mouse(dx, dy, Coordinate::Rel)
                        .map_err(|e| {
                            ApiError::new(
                                codes::INPUT_UNAVAILABLE,
                                format!("SendInput move rel: {e}"),
                            )
                        })?;
                    Ok(SubmitReport {
                        reports_written: 1,
                        state_changed: true,
                    })
                }
                (DesktopInputOp::Button { button, down }, _) => {
                    let btn = match button {
                        PointerButton::Left => Button::Left,
                        PointerButton::Right => Button::Right,
                        PointerButton::Middle => Button::Middle,
                        PointerButton::Back => Button::Back,
                        PointerButton::Forward => Button::Forward,
                    };
                    let dir = if down {
                        Direction::Press
                    } else {
                        Direction::Release
                    };
                    inner.enigo.button(btn, dir).map_err(|e| {
                        ApiError::new(codes::INPUT_UNAVAILABLE, format!("SendInput button: {e}"))
                    })?;
                    let changed = update_held_for_button(&mut inner.held, button, down);
                    Ok(SubmitReport {
                        reports_written: 1,
                        state_changed: changed,
                    })
                }
                (DesktopInputOp::Wheel { dx, dy }, _) => {
                    if dy != 0 {
                        inner.enigo.scroll(dy, Axis::Vertical).map_err(|e| {
                            ApiError::new(
                                codes::INPUT_UNAVAILABLE,
                                format!("SendInput scroll v: {e}"),
                            )
                        })?;
                    }
                    if dx != 0 {
                        inner.enigo.scroll(dx, Axis::Horizontal).map_err(|e| {
                            ApiError::new(
                                codes::INPUT_UNAVAILABLE,
                                format!("SendInput scroll h: {e}"),
                            )
                        })?;
                    }
                    Ok(SubmitReport {
                        reports_written: 1,
                        state_changed: true,
                    })
                }
                (DesktopInputOp::ReleaseAll, _) => {
                    release_windows_held(&mut inner);
                    Ok(SubmitReport {
                        reports_written: 1,
                        state_changed: true,
                    })
                }
                _ => unreachable!("translate_desktop_event matches input event variants"),
            }
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = event;
            Err(ApiError::new(
                codes::UNSUPPORTED,
                "WindowsSendInputSink is only supported on Windows",
            ))
        }
    }

    fn release_all(&self) -> Result<(), ApiError> {
        #[cfg(target_os = "windows")]
        {
            let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            release_windows_held(&mut inner);
            Ok(())
        }
        #[cfg(not(target_os = "windows"))]
        {
            Ok(())
        }
    }

    fn held(&self) -> HeldInput {
        #[cfg(target_os = "windows")]
        {
            self.inner
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .held
                .clone()
        }
        #[cfg(not(target_os = "windows"))]
        {
            HeldInput::default()
        }
    }
}

#[cfg(target_os = "windows")]
fn release_windows_held(inner: &mut WindowsInner) {
    use enigo::{Button, Direction, Keyboard, Mouse};
    let keys: Vec<u8> = inner.held.keys.iter().copied().collect();
    for usage in keys {
        if let Some(vk) = hid_usage_to_windows_vk(usage) {
            let _ = inner
                .enigo
                .key(enigo::Key::Other(u32::from(vk)), Direction::Release);
        }
    }
    for button in held_buttons(inner.held.buttons) {
        let btn = match button {
            PointerButton::Left => Button::Left,
            PointerButton::Right => Button::Right,
            PointerButton::Middle => Button::Middle,
            PointerButton::Back => Button::Back,
            PointerButton::Forward => Button::Forward,
        };
        let _ = inner.enigo.button(btn, Direction::Release);
    }
    inner.held = HeldInput::default();
}

/// macOS `CGEvent` desktop input sink.
///
/// On macOS it posts keyboard, mouse, and scroll events through CoreGraphics
/// (`CGEvent`). On non-macOS targets [`MacOsCgEventSink::open`] returns
/// [`codes::UNSUPPORTED`].
pub struct MacOsCgEventSink {
    #[cfg(target_os = "macos")]
    inner: Mutex<MacOsInner>,
    #[cfg(not(target_os = "macos"))]
    _private: (),
}

#[cfg(target_os = "macos")]
struct MacOsInner {
    held: HeldInput,
    cursor: core_graphics::geometry::CGPoint,
}

impl MacOsCgEventSink {
    /// Open a macOS `CGEvent` input sink.
    pub fn open() -> Result<Self, ApiError> {
        #[cfg(target_os = "macos")]
        {
            use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};
            // Verify CoreGraphics event source creation succeeds (requires
            // WindowServer / Accessibility access).
            CGEventSource::new(CGEventSourceStateID::HIDSystemState).map_err(|_| {
                ApiError::new(
                    codes::INPUT_UNAVAILABLE,
                    "failed to initialize macOS CGEventSource",
                )
            })?;
            Ok(Self {
                inner: Mutex::new(MacOsInner {
                    held: HeldInput::default(),
                    cursor: core_graphics::geometry::CGPoint::new(0.0, 0.0),
                }),
            })
        }
        #[cfg(not(target_os = "macos"))]
        {
            Err(ApiError::new(
                codes::UNSUPPORTED,
                "MacOsCgEventSink is only supported on macOS",
            ))
        }
    }
}

impl InputSink for MacOsCgEventSink {
    fn submit_report(&self, event: &InputEvent) -> Result<SubmitReport, ApiError> {
        #[cfg(target_os = "macos")]
        {
            use core_graphics::event::{
                CGEvent, CGEventTapLocation, CGEventType, CGMouseButton, EventField,
            };
            use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};
            use core_graphics::geometry::CGPoint;

            let op = translate_desktop_event(DesktopTarget::MacOs, event)?;
            let source =
                CGEventSource::new(CGEventSourceStateID::HIDSystemState).map_err(|_| {
                    ApiError::new(
                        codes::INPUT_UNAVAILABLE,
                        "failed to create macOS CGEventSource",
                    )
                })?;
            let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());

            match (op, event) {
                (
                    DesktopInputOp::Key {
                        code: keycode,
                        down,
                    },
                    InputEvent::Key { code, .. },
                ) => {
                    let ev = CGEvent::new_keyboard_event(source, keycode, down).map_err(|_| {
                        ApiError::new(codes::INPUT_UNAVAILABLE, "CGEvent keyboard creation failed")
                    })?;
                    ev.post(CGEventTapLocation::HID);
                    let changed = update_held_for_key(&mut inner.held, *code as u8, down);
                    Ok(SubmitReport {
                        reports_written: 1,
                        state_changed: changed,
                    })
                }
                (DesktopInputOp::PointerAbsolute { x, y }, _) => {
                    let point = CGPoint::new(f64::from(x), f64::from(y));
                    inner.cursor = point;
                    let ev = CGEvent::new_mouse_event(
                        source,
                        CGEventType::MouseMoved,
                        point,
                        CGMouseButton::Left,
                    )
                    .map_err(|_| {
                        ApiError::new(codes::INPUT_UNAVAILABLE, "CGEvent mouse move failed")
                    })?;
                    ev.post(CGEventTapLocation::HID);
                    Ok(SubmitReport {
                        reports_written: 1,
                        state_changed: true,
                    })
                }
                (DesktopInputOp::PointerRelative { dx, dy }, _) => {
                    let point = CGPoint::new(
                        inner.cursor.x + f64::from(dx),
                        inner.cursor.y + f64::from(dy),
                    );
                    inner.cursor = point;
                    let ev = CGEvent::new_mouse_event(
                        source,
                        CGEventType::MouseMoved,
                        point,
                        CGMouseButton::Left,
                    )
                    .map_err(|_| {
                        ApiError::new(codes::INPUT_UNAVAILABLE, "CGEvent mouse move rel failed")
                    })?;
                    ev.set_integer_value_field(EventField::MOUSE_EVENT_DELTA_X, i64::from(dx));
                    ev.set_integer_value_field(EventField::MOUSE_EVENT_DELTA_Y, i64::from(dy));
                    ev.post(CGEventTapLocation::HID);
                    Ok(SubmitReport {
                        reports_written: 1,
                        state_changed: true,
                    })
                }
                (DesktopInputOp::Button { button, down }, _) => {
                    let (ev_type, cg_btn) = macos_button_mapping(button, down);
                    let ev = CGEvent::new_mouse_event(source, ev_type, inner.cursor, cg_btn)
                        .map_err(|_| {
                            ApiError::new(codes::INPUT_UNAVAILABLE, "CGEvent mouse button failed")
                        })?;
                    if matches!(button, PointerButton::Back | PointerButton::Forward) {
                        let btn_num = if button == PointerButton::Back { 3 } else { 4 };
                        ev.set_integer_value_field(EventField::MOUSE_EVENT_BUTTON_NUMBER, btn_num);
                    }
                    ev.post(CGEventTapLocation::HID);
                    let changed = update_held_for_button(&mut inner.held, button, down);
                    Ok(SubmitReport {
                        reports_written: 1,
                        state_changed: changed,
                    })
                }
                (DesktopInputOp::Wheel { dx, dy }, _) => {
                    let ev = CGEvent::new(source).map_err(|_| {
                        ApiError::new(codes::INPUT_UNAVAILABLE, "CGEvent scroll failed")
                    })?;
                    ev.set_type(CGEventType::ScrollWheel);
                    ev.set_integer_value_field(EventField::SCROLL_WHEEL_EVENT_IS_CONTINUOUS, 0);
                    ev.set_integer_value_field(
                        EventField::SCROLL_WHEEL_EVENT_DELTA_AXIS_1,
                        i64::from(dy),
                    );
                    ev.set_integer_value_field(
                        EventField::SCROLL_WHEEL_EVENT_DELTA_AXIS_2,
                        i64::from(dx),
                    );
                    ev.post(CGEventTapLocation::HID);
                    Ok(SubmitReport {
                        reports_written: 1,
                        state_changed: true,
                    })
                }
                (DesktopInputOp::ReleaseAll, _) => {
                    release_macos_held(&mut inner);
                    Ok(SubmitReport {
                        reports_written: 1,
                        state_changed: true,
                    })
                }
                _ => unreachable!("translate_desktop_event matches input event variants"),
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = event;
            Err(ApiError::new(
                codes::UNSUPPORTED,
                "MacOsCgEventSink is only supported on macOS",
            ))
        }
    }

    fn release_all(&self) -> Result<(), ApiError> {
        #[cfg(target_os = "macos")]
        {
            let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            release_macos_held(&mut inner);
            Ok(())
        }
        #[cfg(not(target_os = "macos"))]
        {
            Ok(())
        }
    }

    fn held(&self) -> HeldInput {
        #[cfg(target_os = "macos")]
        {
            self.inner
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .held
                .clone()
        }
        #[cfg(not(target_os = "macos"))]
        {
            HeldInput::default()
        }
    }
}

#[cfg(target_os = "macos")]
fn macos_button_mapping(
    button: PointerButton,
    down: bool,
) -> (
    core_graphics::event::CGEventType,
    core_graphics::event::CGMouseButton,
) {
    use core_graphics::event::{CGEventType, CGMouseButton};
    match (button, down) {
        (PointerButton::Left, true) => (CGEventType::LeftMouseDown, CGMouseButton::Left),
        (PointerButton::Left, false) => (CGEventType::LeftMouseUp, CGMouseButton::Left),
        (PointerButton::Right, true) => (CGEventType::RightMouseDown, CGMouseButton::Right),
        (PointerButton::Right, false) => (CGEventType::RightMouseUp, CGMouseButton::Right),
        (PointerButton::Middle | PointerButton::Back | PointerButton::Forward, true) => {
            (CGEventType::OtherMouseDown, CGMouseButton::Center)
        }
        (PointerButton::Middle | PointerButton::Back | PointerButton::Forward, false) => {
            (CGEventType::OtherMouseUp, CGMouseButton::Center)
        }
    }
}

#[cfg(target_os = "macos")]
fn release_macos_held(inner: &mut MacOsInner) {
    use core_graphics::event::{CGEvent, CGEventTapLocation};
    use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};
    if let Ok(source) = CGEventSource::new(CGEventSourceStateID::HIDSystemState) {
        let keys: Vec<u8> = inner.held.keys.iter().copied().collect();
        for usage in keys {
            if let Some(keycode) = hid_usage_to_macos_cgkeycode(usage) {
                if let Ok(ev) = CGEvent::new_keyboard_event(source.clone(), keycode, false) {
                    ev.post(CGEventTapLocation::HID);
                }
            }
        }
        for button in held_buttons(inner.held.buttons) {
            let (ev_type, cg_btn) = macos_button_mapping(button, false);
            if let Ok(ev) = CGEvent::new_mouse_event(source.clone(), ev_type, inner.cursor, cg_btn)
            {
                ev.post(CGEventTapLocation::HID);
            }
        }
    }
    inner.held = HeldInput::default();
}

/// Open the host platform's native desktop input sink (`WindowsSendInputSink`
/// on Windows, `MacOsCgEventSink` on macOS).
pub fn open_desktop_input_sink() -> Result<SharedSink, ApiError> {
    #[cfg(target_os = "windows")]
    {
        WindowsSendInputSink::open().map(|sink| Arc::new(sink) as SharedSink)
    }
    #[cfg(target_os = "macos")]
    {
        MacOsCgEventSink::open().map(|sink| Arc::new(sink) as SharedSink)
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        Err(ApiError::new(
            codes::UNSUPPORTED,
            "native non-Linux desktop input sink is only supported on Windows and macOS",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ozma_protocol::input::KeyModifiers;

    #[test]
    fn windows_vk_translation_covers_keys_and_modifiers() {
        assert_eq!(hid_usage_to_windows_vk(0x04), Some(0x41)); // A
        assert_eq!(hid_usage_to_windows_vk(0x1D), Some(0x5A)); // Z
        assert_eq!(hid_usage_to_windows_vk(0x1E), Some(0x31)); // 1
        assert_eq!(hid_usage_to_windows_vk(0x27), Some(0x30)); // 0
        assert_eq!(hid_usage_to_windows_vk(0x28), Some(0x0D)); // Enter
        assert_eq!(hid_usage_to_windows_vk(0x3A), Some(0x70)); // F1
        assert_eq!(hid_usage_to_windows_vk(0x45), Some(0x7B)); // F12
        assert_eq!(hid_usage_to_windows_vk(0xE0), Some(0xA2)); // LCtrl
        assert_eq!(hid_usage_to_windows_vk(0xE7), Some(0x5C)); // RWin
        assert_eq!(hid_usage_to_windows_vk(0xFF), None);
    }

    #[test]
    fn macos_cgkeycode_translation_covers_keys_and_modifiers() {
        assert_eq!(hid_usage_to_macos_cgkeycode(0x04), Some(0x00)); // A
        assert_eq!(hid_usage_to_macos_cgkeycode(0x1D), Some(0x06)); // Z
        assert_eq!(hid_usage_to_macos_cgkeycode(0x1E), Some(0x12)); // 1
        assert_eq!(hid_usage_to_macos_cgkeycode(0x27), Some(0x1D)); // 0
        assert_eq!(hid_usage_to_macos_cgkeycode(0x28), Some(0x24)); // Return
        assert_eq!(hid_usage_to_macos_cgkeycode(0x3A), Some(0x7A)); // F1
        assert_eq!(hid_usage_to_macos_cgkeycode(0x45), Some(0x6F)); // F12
        assert_eq!(hid_usage_to_macos_cgkeycode(0xE0), Some(0x3B)); // LCtrl
        assert_eq!(hid_usage_to_macos_cgkeycode(0xE3), Some(0x37)); // LCmd
        assert_eq!(hid_usage_to_macos_cgkeycode(0xFF), None);
    }

    #[test]
    fn translate_desktop_event_handles_key_mouse_wheel_and_rejections() {
        let key_down = InputEvent::Key {
            code: 0x04,
            down: true,
            modifiers: KeyModifiers::default(),
        };
        assert_eq!(
            translate_desktop_event(DesktopTarget::Windows, &key_down).unwrap(),
            DesktopInputOp::Key {
                code: 0x41,
                down: true
            }
        );
        assert_eq!(
            translate_desktop_event(DesktopTarget::MacOs, &key_down).unwrap(),
            DesktopInputOp::Key {
                code: 0x00,
                down: true
            }
        );

        let abs = InputEvent::PointerAbsolute {
            x: 640,
            y: 480,
            display_id: None,
        };
        assert_eq!(
            translate_desktop_event(DesktopTarget::Windows, &abs).unwrap(),
            DesktopInputOp::PointerAbsolute { x: 640, y: 480 }
        );

        let rel = InputEvent::PointerRelative { dx: -12, dy: 8 };
        assert_eq!(
            translate_desktop_event(DesktopTarget::MacOs, &rel).unwrap(),
            DesktopInputOp::PointerRelative { dx: -12, dy: 8 }
        );

        let btn = InputEvent::Button {
            button: PointerButton::Right,
            down: true,
        };
        assert_eq!(
            translate_desktop_event(DesktopTarget::Windows, &btn).unwrap(),
            DesktopInputOp::Button {
                button: PointerButton::Right,
                down: true
            }
        );

        let wheel = InputEvent::Wheel { dx: 1, dy: -3 };
        assert_eq!(
            translate_desktop_event(DesktopTarget::MacOs, &wheel).unwrap(),
            DesktopInputOp::Wheel { dx: 1, dy: -3 }
        );

        let out_of_range = InputEvent::Key {
            code: 0x200,
            down: true,
            modifiers: KeyModifiers::default(),
        };
        assert_eq!(
            translate_desktop_event(DesktopTarget::Windows, &out_of_range)
                .unwrap_err()
                .code,
            codes::UNSUPPORTED
        );

        let clipboard = InputEvent::Clipboard {
            text: "secret".into(),
        };
        assert_eq!(
            translate_desktop_event(DesktopTarget::MacOs, &clipboard)
                .unwrap_err()
                .code,
            codes::UNSUPPORTED
        );
    }

    #[test]
    fn recording_desktop_sink_tracks_held_state_and_releases_cleanly() {
        let sink = RecordingDesktopSink::new(DesktopTarget::MacOs);
        sink.submit(&InputEvent::Key {
            code: 0x04, // A -> 0x00
            down: true,
            modifiers: KeyModifiers::default(),
        })
        .unwrap();
        sink.submit(&InputEvent::Button {
            button: PointerButton::Left,
            down: true,
        })
        .unwrap();
        sink.submit(&InputEvent::PointerAbsolute {
            x: 100,
            y: 200,
            display_id: None,
        })
        .unwrap();
        sink.submit(&InputEvent::Wheel { dx: 0, dy: 2 }).unwrap();

        assert!(sink.held().has_key(0x04));
        assert!(sink.held().has_button(PointerButton::Left));

        sink.release_all().unwrap();
        assert!(sink.held().is_empty());

        let ops = sink.ops();
        assert_eq!(
            ops,
            vec![
                DesktopInputOp::Key {
                    code: 0x00,
                    down: true
                },
                DesktopInputOp::Button {
                    button: PointerButton::Left,
                    down: true
                },
                DesktopInputOp::PointerAbsolute { x: 100, y: 200 },
                DesktopInputOp::Wheel { dx: 0, dy: 2 },
                DesktopInputOp::Key {
                    code: 0x00,
                    down: false
                },
                DesktopInputOp::Button {
                    button: PointerButton::Left,
                    down: false
                },
            ]
        );
    }

    #[test]
    fn non_target_desktop_sinks_return_typed_unsupported() {
        #[cfg(not(target_os = "windows"))]
        assert_eq!(
            WindowsSendInputSink::open().err().unwrap().code,
            codes::UNSUPPORTED
        );
        #[cfg(not(target_os = "macos"))]
        assert_eq!(
            MacOsCgEventSink::open().err().unwrap().code,
            codes::UNSUPPORTED
        );
        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        assert_eq!(
            open_desktop_input_sink().err().unwrap().code,
            codes::UNSUPPORTED
        );
    }
}
