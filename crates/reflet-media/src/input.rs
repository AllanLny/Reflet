//! Gamepad input mapped to the protocol controller state.
//!
//! On macOS the backend reads IOHID input reports directly, the same path the
//! official Remote Play app uses; gilrs covers other
//! platforms and acts as a fallback until the first HID report arrives.
//!
//! The console expects the raw DualSense convention where the Y axis is
//! negative when the stick is pushed up. Deadzone and int16 conversion live in
//! `reflet-core::input_mapping` so they stay identical everywhere.

use gilrs::{Axis, Button, EventType, Gilrs};
use reflet_core::feedback::{
    self, ControllerState, CROSS, DPAD_DOWN, DPAD_LEFT, DPAD_RIGHT, DPAD_UP, L1, L2, L3, MOON,
    OPTIONS, PS, PYRAMID, R1, R2, R3, SHARE, TOUCHPAD,
};
use reflet_core::input_mapping::{apply_deadzone, axis_to_int16};

#[cfg(any(target_os = "macos", target_os = "windows"))]
mod hid;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub mod service;
#[cfg(target_os = "macos")]
pub use macos::GamepadInput;
#[cfg(target_os = "macos")]
pub use service::{access_status, request_access, ControllerService, InputEvent};
#[cfg(target_os = "windows")]
mod windows;
#[cfg(target_os = "windows")]
pub use windows::{ControllerService, InputEvent};

/// Maps a standard pad button to the protocol bit, if tracked.
pub fn button_bit(button: Button) -> Option<u32> {
    Some(match button {
        Button::South => CROSS,
        Button::East => MOON,
        Button::West => feedback::BOX,
        Button::North => PYRAMID,
        Button::DPadLeft => DPAD_LEFT,
        Button::DPadRight => DPAD_RIGHT,
        Button::DPadUp => DPAD_UP,
        Button::DPadDown => DPAD_DOWN,
        Button::LeftTrigger => L1,
        Button::RightTrigger => R1,
        Button::LeftTrigger2 => L2,
        Button::RightTrigger2 => R2,
        Button::LeftThumb => L3,
        Button::RightThumb => R3,
        Button::Start => OPTIONS,
        Button::Select => SHARE,
        Button::Mode => PS,
        _ => return None,
    })
}

/// Live gilrs-backed gamepad reader.
///
/// Non-macOS platforms use it directly; macOS uses it only when the IOHID
/// backend cannot open or has not received a report yet.
pub struct GilrsGamepadInput {
    gilrs: Gilrs,
    state: ControllerState,
    left_raw: (f64, f64),
    right_raw: (f64, f64),
}

impl GilrsGamepadInput {
    /// Opens gilrs, returning `None` when the platform backend is unavailable.
    pub fn new() -> Option<Self> {
        Gilrs::new().ok().map(|gilrs| Self {
            gilrs,
            state: ControllerState::default(),
            left_raw: (0.0, 0.0),
            right_raw: (0.0, 0.0),
        })
    }

    /// Name of the active pad, for logs.
    pub fn active_name(&self) -> Option<String> {
        self.gilrs
            .gamepads()
            .find(|(_, pad)| pad.is_connected())
            .map(|(_, pad)| format!("{:?}", pad.name()))
    }

    /// Applies a console output event. gilrs has no portable DualSense
    /// output path, so this is a no-op on non-macOS backends.
    pub fn apply_output(&mut self, _event: reflet_core::feedback::ControllerOutput) {}

    /// Drains pending events and returns the current state.
    pub fn poll(&mut self) -> ControllerState {
        while let Some(event) = self.gilrs.next_event() {
            match event.event {
                EventType::ButtonPressed(button, _) => {
                    if let Some(bit) = button_bit(button) {
                        self.state.buttons |= bit;
                    }
                    match button {
                        Button::LeftTrigger2 => self.state.l2 = 255,
                        Button::RightTrigger2 => self.state.r2 = 255,
                        _ => {}
                    }
                }
                EventType::ButtonReleased(button, _) => {
                    if let Some(bit) = button_bit(button) {
                        self.state.buttons &= !bit;
                    }
                    match button {
                        Button::LeftTrigger2 => self.state.l2 = 0,
                        Button::RightTrigger2 => self.state.r2 = 0,
                        _ => {}
                    }
                }
                EventType::AxisChanged(axis, value, _) => self.apply_axis(axis, value),
                _ => {}
            }
        }
        self.state
    }

    fn apply_axis(&mut self, axis: Axis, value: f32) {
        let value = f64::from(value);
        match axis {
            Axis::LeftStickX => {
                self.left_raw.0 = value;
                self.update_left_stick();
            }
            Axis::LeftStickY => {
                // The console expects negative Y for "up".
                self.left_raw.1 = -value;
                self.update_left_stick();
            }
            Axis::RightStickX => {
                self.right_raw.0 = value;
                self.update_right_stick();
            }
            Axis::RightStickY => {
                self.right_raw.1 = -value;
                self.update_right_stick();
            }
            Axis::LeftZ | Axis::RightZ => {
                let scaled = (value.clamp(0.0, 1.0) * 255.0) as u8;
                let threshold = reflet_core::input_mapping::TRIGGER_THRESHOLD;
                if matches!(axis, Axis::LeftZ) {
                    self.state.l2 = scaled;
                    if scaled >= threshold {
                        self.state.buttons |= L2;
                    } else {
                        self.state.buttons &= !L2;
                    }
                } else {
                    self.state.r2 = scaled;
                    if scaled >= threshold {
                        self.state.buttons |= R2;
                    } else {
                        self.state.buttons &= !R2;
                    }
                }
            }
            _ => {}
        }
    }

    fn update_left_stick(&mut self) {
        let (mut x, mut y) = self.left_raw;
        apply_deadzone(&mut x, &mut y, reflet_core::input_mapping::STICK_DEADZONE);
        self.state.left_x = axis_to_int16(x);
        self.state.left_y = axis_to_int16(y);
    }

    fn update_right_stick(&mut self) {
        let (mut x, mut y) = self.right_raw;
        apply_deadzone(&mut x, &mut y, reflet_core::input_mapping::STICK_DEADZONE);
        self.state.right_x = axis_to_int16(x);
        self.state.right_y = axis_to_int16(y);
    }
}

/// Gamepad backend used on non-macOS platforms (gilrs).
#[cfg(not(target_os = "macos"))]
pub type GamepadInput = GilrsGamepadInput;

/// Maps a touchpad-like button the platform exposes separately.
pub fn touchpad_bit() -> Option<u32> {
    Some(TOUCHPAD)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn face_buttons_map_to_playstation_buttons() {
        assert_eq!(button_bit(Button::South), Some(CROSS));
        assert_eq!(button_bit(Button::East), Some(MOON));
        assert_eq!(button_bit(Button::West), Some(feedback::BOX));
        assert_eq!(button_bit(Button::North), Some(PYRAMID));
        assert_eq!(button_bit(Button::Start), Some(OPTIONS));
        assert_eq!(button_bit(Button::Select), Some(SHARE));
        assert_eq!(button_bit(Button::LeftTrigger), Some(L1));
        assert_eq!(button_bit(Button::RightTrigger), Some(R1));
        assert_eq!(button_bit(Button::LeftTrigger2), Some(L2));
        assert_eq!(button_bit(Button::RightTrigger2), Some(R2));
    }

    #[test]
    fn touchpad_is_exposed_separately() {
        assert_eq!(touchpad_bit(), Some(TOUCHPAD));
    }
}
