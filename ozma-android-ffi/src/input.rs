// SPDX-License-Identifier: AGPL-3.0-only
//! Mobile touch, trackpad, keyboard, and BIOS macro translation to
//! canonical [`ozma_protocol::input::InputEvent`] values.

use ozma_protocol::ids::DisplayId;
use ozma_protocol::input::{InputEvent, KeyModifiers, PointerButton};
use serde::{Deserialize, Serialize};

/// USB HID boot keyboard usage codes for common KVM/BIOS macros.
pub mod hid_key {
    pub const ESCAPE: u32 = 0x29;
    pub const TAB: u32 = 0x2B;
    pub const F2: u32 = 0x3B;
    pub const F12: u32 = 0x45;
    pub const DELETE: u32 = 0x4C;
    pub const LEFT_CTRL: u32 = 0xE0;
    pub const LEFT_ALT: u32 = 0xE2;
}

/// Active pointer interaction mode on the mobile KVM surface.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PointerMode {
    /// Touch coordinates map directly to absolute display coordinates.
    #[default]
    DirectTouch,
    /// Touch movement produces relative pointer deltas; two-finger movement scrolls.
    Trackpad,
    /// Input is suppressed; viewer cannot inject pointer or keyboard events.
    ViewOnly,
}

/// Touch gesture phase from Android `MotionEvent`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TouchAction {
    Down,
    Move,
    Up,
    Cancel,
    Scroll,
}

/// Normalized mobile touch/trackpad event passed from Kotlin/JNI or C-ABI.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MobileTouchEvent {
    pub action: TouchAction,
    /// Normalized `[0.0, 1.0]` X coordinate in `DirectTouch`, or relative delta X in `Trackpad`/`Scroll`.
    pub x: f32,
    /// Normalized `[0.0, 1.0]` Y coordinate in `DirectTouch`, or relative delta Y in `Trackpad`/`Scroll`.
    pub y: f32,
    /// Number of active touch pointers (defaults to `1`).
    #[serde(default = "default_pointer_count")]
    pub pointer_count: u8,
    /// Optional explicit pointer button (used for tap/click events).
    #[serde(default)]
    pub button: Option<PointerButton>,
}

const fn default_pointer_count() -> u8 {
    1
}

/// Mobile key event with HID usage code and modifier mask.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MobileKeyEvent {
    pub code: u32,
    pub down: bool,
    #[serde(default)]
    pub modifiers: u8,
}

/// One-shot / sticky modifier state managed by the mobile KVM toolbar.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StickyModifiers {
    bits: u8,
}

impl StickyModifiers {
    pub const fn new() -> Self {
        Self { bits: 0 }
    }

    pub fn bits(self) -> u8 {
        self.bits
    }

    pub fn toggle(&mut self, bit: u8) {
        self.bits ^= bit;
    }

    pub fn set(&mut self, bit: u8, active: bool) {
        if active {
            self.bits |= bit;
        } else {
            self.bits &= !bit;
        }
    }

    pub fn clear(&mut self) {
        self.bits = 0;
    }

    pub fn to_key_modifiers(self) -> KeyModifiers {
        KeyModifiers::new(self.bits)
    }
}

/// Predefined KVM / BIOS macro key sequences.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BiosMacro {
    CtrlAltDel,
    EnterBios,
    BootMenu,
    AltTab,
    Escape,
}

impl BiosMacro {
    /// Expands the macro into a balanced sequence of [`InputEvent::Key`] presses and releases.
    pub fn to_input_events(self) -> Vec<InputEvent> {
        match self {
            Self::CtrlAltDel => {
                let mods = KeyModifiers::new(KeyModifiers::LEFT_CTRL | KeyModifiers::LEFT_ALT);
                vec![
                    InputEvent::Key {
                        code: hid_key::LEFT_CTRL,
                        down: true,
                        modifiers: KeyModifiers::new(KeyModifiers::LEFT_CTRL),
                    },
                    InputEvent::Key {
                        code: hid_key::LEFT_ALT,
                        down: true,
                        modifiers: mods,
                    },
                    InputEvent::Key {
                        code: hid_key::DELETE,
                        down: true,
                        modifiers: mods,
                    },
                    InputEvent::Key {
                        code: hid_key::DELETE,
                        down: false,
                        modifiers: mods,
                    },
                    InputEvent::Key {
                        code: hid_key::LEFT_ALT,
                        down: false,
                        modifiers: KeyModifiers::new(KeyModifiers::LEFT_CTRL),
                    },
                    InputEvent::Key {
                        code: hid_key::LEFT_CTRL,
                        down: false,
                        modifiers: KeyModifiers::default(),
                    },
                ]
            }
            Self::EnterBios => single_key_tap(hid_key::F2),
            Self::BootMenu => single_key_tap(hid_key::F12),
            Self::AltTab => {
                let alt = KeyModifiers::new(KeyModifiers::LEFT_ALT);
                vec![
                    InputEvent::Key {
                        code: hid_key::LEFT_ALT,
                        down: true,
                        modifiers: alt,
                    },
                    InputEvent::Key {
                        code: hid_key::TAB,
                        down: true,
                        modifiers: alt,
                    },
                    InputEvent::Key {
                        code: hid_key::TAB,
                        down: false,
                        modifiers: alt,
                    },
                    InputEvent::Key {
                        code: hid_key::LEFT_ALT,
                        down: false,
                        modifiers: KeyModifiers::default(),
                    },
                ]
            }
            Self::Escape => single_key_tap(hid_key::ESCAPE),
        }
    }
}

fn single_key_tap(code: u32) -> Vec<InputEvent> {
    vec![
        InputEvent::Key {
            code,
            down: true,
            modifiers: KeyModifiers::default(),
        },
        InputEvent::Key {
            code,
            down: false,
            modifiers: KeyModifiers::default(),
        },
    ]
}

/// Stateful mobile input translator for a single KVM session.
#[derive(Clone, Debug)]
pub struct InputTranslator {
    pub mode: PointerMode,
    pub display_id: Option<DisplayId>,
    pub target_width: u32,
    pub target_height: u32,
    pub trackpad_sensitivity: f32,
    pub sticky_modifiers: StickyModifiers,
}

impl InputTranslator {
    pub fn new(mode: PointerMode, target_width: u32, target_height: u32) -> Self {
        Self {
            mode,
            display_id: None,
            target_width,
            target_height,
            trackpad_sensitivity: 1.0,
            sticky_modifiers: StickyModifiers::new(),
        }
    }

    pub fn with_display_id(mut self, display_id: impl Into<String>) -> Self {
        self.display_id = Some(DisplayId::new(display_id));
        self
    }

    /// Translates a mobile touch/trackpad gesture into canonical [`InputEvent`]s.
    pub fn translate_touch(&self, event: &MobileTouchEvent) -> Vec<InputEvent> {
        translate_touch_with_config(
            self.mode,
            self.target_width,
            self.target_height,
            self.trackpad_sensitivity,
            self.display_id.clone(),
            event,
        )
    }

    /// Translates a mobile key event, merging active [`StickyModifiers`].
    ///
    /// Returns `None` when in [`PointerMode::ViewOnly`].
    pub fn translate_key(&mut self, event: &MobileKeyEvent) -> Option<InputEvent> {
        if self.mode == PointerMode::ViewOnly {
            return None;
        }
        let combined = KeyModifiers::new(event.modifiers | self.sticky_modifiers.bits());
        if !event.down {
            self.sticky_modifiers.clear();
        }
        Some(InputEvent::Key {
            code: event.code,
            down: event.down,
            modifiers: combined,
        })
    }

    /// Expands a [`BiosMacro`], returning an empty vector in [`PointerMode::ViewOnly`].
    pub fn translate_macro(&self, macro_kind: BiosMacro) -> Vec<InputEvent> {
        if self.mode == PointerMode::ViewOnly {
            return Vec::new();
        }
        macro_kind.to_input_events()
    }
}

/// Stateless touch translation helper used by both [`InputTranslator`] and the C-ABI FFI.
pub fn translate_touch_with_config(
    mode: PointerMode,
    target_width: u32,
    target_height: u32,
    trackpad_sensitivity: f32,
    display_id: Option<DisplayId>,
    event: &MobileTouchEvent,
) -> Vec<InputEvent> {
    match mode {
        PointerMode::ViewOnly => Vec::new(),
        PointerMode::DirectTouch => {
            let x = scale_normalized(event.x, target_width);
            let y = scale_normalized(event.y, target_height);
            let button = event.button.unwrap_or(PointerButton::Left);

            match event.action {
                TouchAction::Down => vec![
                    InputEvent::PointerAbsolute { display_id, x, y },
                    InputEvent::Button { button, down: true },
                ],
                TouchAction::Move => vec![InputEvent::PointerAbsolute { display_id, x, y }],
                TouchAction::Up => vec![
                    InputEvent::PointerAbsolute { display_id, x, y },
                    InputEvent::Button {
                        button,
                        down: false,
                    },
                ],
                TouchAction::Cancel => vec![InputEvent::ReleaseAll],
                TouchAction::Scroll => {
                    let dx = sanitize_delta(event.x, 1.0);
                    let dy = sanitize_delta(event.y, 1.0);
                    if dx == 0 && dy == 0 {
                        Vec::new()
                    } else {
                        vec![InputEvent::Wheel { dx, dy }]
                    }
                }
            }
        }
        PointerMode::Trackpad => {
            let sensitivity = if trackpad_sensitivity.is_finite() && trackpad_sensitivity > 0.0 {
                trackpad_sensitivity
            } else {
                1.0
            };

            match event.action {
                TouchAction::Down => event
                    .button
                    .map(|button| vec![InputEvent::Button { button, down: true }])
                    .unwrap_or_default(),
                TouchAction::Up => event
                    .button
                    .map(|button| {
                        vec![InputEvent::Button {
                            button,
                            down: false,
                        }]
                    })
                    .unwrap_or_default(),
                TouchAction::Move => {
                    let dx = sanitize_delta(event.x, sensitivity);
                    let dy = sanitize_delta(event.y, sensitivity);
                    if dx == 0 && dy == 0 {
                        return Vec::new();
                    }
                    if event.pointer_count >= 2 {
                        vec![InputEvent::Wheel { dx, dy }]
                    } else {
                        vec![InputEvent::PointerRelative { dx, dy }]
                    }
                }
                TouchAction::Scroll => {
                    let dx = sanitize_delta(event.x, sensitivity);
                    let dy = sanitize_delta(event.y, sensitivity);
                    if dx == 0 && dy == 0 {
                        Vec::new()
                    } else {
                        vec![InputEvent::Wheel { dx, dy }]
                    }
                }
                TouchAction::Cancel => vec![InputEvent::ReleaseAll],
            }
        }
    }
}

fn clamp_unit(value: f32) -> f32 {
    if !value.is_finite() {
        return 0.0;
    }
    value.clamp(0.0, 1.0)
}

fn scale_normalized(norm: f32, target_dim: u32) -> i32 {
    if target_dim == 0 {
        return 0;
    }
    let max_coord = target_dim.min(i32::MAX as u32) as i32;
    let scaled = (clamp_unit(norm) * max_coord as f32).round();
    (scaled as i32).clamp(0, max_coord)
}

fn sanitize_delta(delta: f32, sensitivity: f32) -> i32 {
    if !delta.is_finite() {
        return 0;
    }
    let scaled = (delta * sensitivity).round();
    scaled.clamp(-32_768.0, 32_768.0) as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_touch_clamps_and_scales_coordinates() {
        let translator =
            InputTranslator::new(PointerMode::DirectTouch, 1920, 1080).with_display_id("disp-0");

        let events = translator.translate_touch(&MobileTouchEvent {
            action: TouchAction::Down,
            x: 1.5,
            y: -0.25,
            pointer_count: 1,
            button: None,
        });

        assert_eq!(
            events,
            vec![
                InputEvent::PointerAbsolute {
                    display_id: Some(DisplayId::new("disp-0")),
                    x: 1920,
                    y: 0,
                },
                InputEvent::Button {
                    button: PointerButton::Left,
                    down: true,
                },
            ]
        );
    }

    #[test]
    fn direct_touch_handles_non_finite_coordinates() {
        let translator = InputTranslator::new(PointerMode::DirectTouch, 1280, 720);
        let events = translator.translate_touch(&MobileTouchEvent {
            action: TouchAction::Move,
            x: f32::NAN,
            y: f32::INFINITY,
            pointer_count: 1,
            button: None,
        });
        assert_eq!(
            events,
            vec![InputEvent::PointerAbsolute {
                display_id: None,
                x: 0,
                y: 0,
            }]
        );
    }

    #[test]
    fn trackpad_emits_relative_and_two_finger_scroll() {
        let translator = InputTranslator::new(PointerMode::Trackpad, 1920, 1080);

        let move_events = translator.translate_touch(&MobileTouchEvent {
            action: TouchAction::Move,
            x: 12.4,
            y: -7.6,
            pointer_count: 1,
            button: None,
        });
        assert_eq!(
            move_events,
            vec![InputEvent::PointerRelative { dx: 12, dy: -8 }]
        );

        let scroll_events = translator.translate_touch(&MobileTouchEvent {
            action: TouchAction::Move,
            x: 0.0,
            y: -24.0,
            pointer_count: 2,
            button: None,
        });
        assert_eq!(scroll_events, vec![InputEvent::Wheel { dx: 0, dy: -24 }]);
    }

    #[test]
    fn view_only_suppresses_all_input() {
        let mut translator = InputTranslator::new(PointerMode::ViewOnly, 1920, 1080);
        assert!(translator
            .translate_touch(&MobileTouchEvent {
                action: TouchAction::Down,
                x: 0.5,
                y: 0.5,
                pointer_count: 1,
                button: None,
            })
            .is_empty());
        assert!(translator
            .translate_key(&MobileKeyEvent {
                code: 0x04,
                down: true,
                modifiers: 0,
            })
            .is_none());
        assert!(translator.translate_macro(BiosMacro::CtrlAltDel).is_empty());
    }

    #[test]
    fn sticky_modifiers_apply_and_clear_on_release() {
        let mut translator = InputTranslator::new(PointerMode::DirectTouch, 1920, 1080);
        translator.sticky_modifiers.toggle(KeyModifiers::LEFT_CTRL);

        let down = translator
            .translate_key(&MobileKeyEvent {
                code: 0x06, // 'c'
                down: true,
                modifiers: 0,
            })
            .unwrap();
        assert_eq!(
            down,
            InputEvent::Key {
                code: 0x06,
                down: true,
                modifiers: KeyModifiers::new(KeyModifiers::LEFT_CTRL),
            }
        );

        let up = translator
            .translate_key(&MobileKeyEvent {
                code: 0x06,
                down: false,
                modifiers: 0,
            })
            .unwrap();
        assert_eq!(
            up,
            InputEvent::Key {
                code: 0x06,
                down: false,
                modifiers: KeyModifiers::new(KeyModifiers::LEFT_CTRL),
            }
        );
        assert_eq!(translator.sticky_modifiers.bits(), 0);
    }

    #[test]
    fn ctrl_alt_del_macro_is_balanced() {
        let events = BiosMacro::CtrlAltDel.to_input_events();
        assert_eq!(events.len(), 6);
        assert!(matches!(
            events.first(),
            Some(InputEvent::Key {
                code: hid_key::LEFT_CTRL,
                down: true,
                ..
            })
        ));
        assert!(matches!(
            events.last(),
            Some(InputEvent::Key {
                code: hid_key::LEFT_CTRL,
                down: false,
                ..
            })
        ));
    }
}
