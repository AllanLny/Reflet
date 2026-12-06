//! Gamepad input through `gilrs`, mapped to the protocol controller state.
//!
//! gilrs exposes standard pad buttons and axes on all desktop platforms; the
//! console expects the raw DualSense convention where the Y axis is negative
//! when the stick is pushed up. Deadzone and int16 conversion live in
//! `reflet-core::input_mapping` so they stay identical everywhere.

use gilrs::{Axis, Button, EventType, Gilrs};
use reflet_core::feedback::{
    self, ControllerState, CROSS, DPAD_DOWN, DPAD_LEFT, DPAD_RIGHT, DPAD_UP, L1, L2, L3, MOON,
    OPTIONS, PS, PYRAMID, R1, R2, R3, SHARE, TOUCHPAD,
};
use reflet_core::input_mapping::{apply_deadzone, axis_to_int16};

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
        Button::LeftThumb => L3,
        Button::RightThumb => R3,
        Button::Start => OPTIONS,
        Button::Select => SHARE,
        Button::Mode => PS,
        _ => return None,
    })
}

fn is_trigger(axis: Axis) -> bool {
    matches!(axis, Axis::LeftZ | Axis::RightZ)
}

/// Live gamepad reader.
pub struct GamepadInput {
    gilrs: Gilrs,
    state: ControllerState,
    left_raw: (f64, f64),
    right_raw: (f64, f64),
}

impl GamepadInput {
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

    /// Drains pending events and returns the current state.
    pub fn poll(&mut self) -> ControllerState {
        while let Some(event) = self.gilrs.next_event() {
            match event.event {
                EventType::ButtonPressed(button, _) => {
                    if let Some(bit) = button_bit(button) {
                        self.state.buttons |= bit;
                    }
                }
                EventType::ButtonReleased(button, _) => {
                    if let Some(bit) = button_bit(button) {
                        self.state.buttons &= !bit;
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
            _ if is_trigger(axis) => {
                let scaled = (value.clamp(0.0, 1.0) * 255.0) as u8;
                match axis {
                    Axis::LeftZ => {
                        self.state.l2 = self.state.l2.max(scaled);
                        self.state.buttons |= if scaled > 0 { L2 } else { 0 };
                    }
                    Axis::RightZ => {
                        self.state.r2 = self.state.r2.max(scaled);
                        self.state.buttons |= if scaled > 0 { R2 } else { 0 };
                    }
                    _ => {}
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
    }

    #[test]
    fn touchpad_and_trigger_axes_are_not_digital_buttons() {
        assert_eq!(button_bit(Button::LeftTrigger2), None);
        assert_eq!(button_bit(Button::RightTrigger2), None);
        assert_eq!(touchpad_bit(), Some(TOUCHPAD));
    }
}
