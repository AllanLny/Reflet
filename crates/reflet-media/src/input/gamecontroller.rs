//! macOS GameController backend.
//!
//! This is the high-level path used by the official PS Remote Play app: Apple
//! has already decoded the USB/Bluetooth report and
//! exposes the physical face buttons, D-pad, sticks and triggers. It avoids
//! relying on a raw-HID report layout that changes between controllers and
//! transports.

#![allow(unsafe_code)]

use objc2::rc::Retained;
use objc2_game_controller::{GCController, GCDevice, GCExtendedGamepad};
use reflet_core::feedback::BOX;
use reflet_core::feedback::{
    ControllerState, CROSS, DPAD_DOWN, DPAD_LEFT, DPAD_RIGHT, DPAD_UP, L1, L2, L3, MOON, OPTIONS,
    PS, PYRAMID, R1, R2, R3, SHARE,
};
use reflet_core::input_mapping::{
    apply_deadzone, axis_to_int16, STICK_DEADZONE, TRIGGER_THRESHOLD,
};

/// GameController-backed reader for the first extended controller.
pub struct GameControllerInput {
    controller: Option<Retained<GCController>>,
}

impl GameControllerInput {
    /// Starts discovery and selects the first controller with an extended
    /// gamepad profile. A wired DualSense may appear after the first run-loop
    /// ticks, so the reader keeps retrying on every poll.
    pub fn new() -> Self {
        unsafe {
            GCController::startWirelessControllerDiscoveryWithCompletionHandler(None);
        }
        Self {
            controller: find_controller(),
        }
    }

    /// Vendor name of the selected controller, for logs.
    pub fn active_name(&self) -> Option<String> {
        unsafe {
            self.controller
                .as_ref()
                .and_then(|controller| controller.vendorName())
                .map(|name| name.to_string())
        }
    }

    /// Reads the current physical state. Returns `None` when no extended
    /// controller is connected.
    pub fn poll(&mut self) -> Option<ControllerState> {
        if self.controller.is_none() {
            self.controller = find_controller();
        }
        let controller = self.controller.as_ref()?;
        unsafe {
            let pad = controller.extendedGamepad()?;
            Some(read_extended(&pad))
        }
    }
}

impl Default for GameControllerInput {
    fn default() -> Self {
        Self::new()
    }
}

fn find_controller() -> Option<Retained<GCController>> {
    unsafe {
        let controllers = GCController::controllers();
        for controller in controllers.iter() {
            if controller.extendedGamepad().is_some() {
                return Some(controller);
            }
        }
    }
    None
}

#[allow(unused_unsafe)]
fn read_extended(pad: &GCExtendedGamepad) -> ControllerState {
    unsafe {
        let mut state = ControllerState::default();

        // Apple maps the bottom face button to A. On a DualSense that is Cross.
        if unsafe { pad.buttonA() }.isPressed() {
            state.buttons |= CROSS;
        }
        if unsafe { pad.buttonB() }.isPressed() {
            state.buttons |= MOON;
        }
        if unsafe { pad.buttonX() }.isPressed() {
            state.buttons |= BOX;
        }
        if unsafe { pad.buttonY() }.isPressed() {
            state.buttons |= PYRAMID;
        }

        let dpad = unsafe { pad.dpad() };
        if unsafe { dpad.up() }.isPressed() {
            state.buttons |= DPAD_UP;
        }
        if unsafe { dpad.down() }.isPressed() {
            state.buttons |= DPAD_DOWN;
        }
        if unsafe { dpad.left() }.isPressed() {
            state.buttons |= DPAD_LEFT;
        }
        if unsafe { dpad.right() }.isPressed() {
            state.buttons |= DPAD_RIGHT;
        }

        if unsafe { pad.leftShoulder() }.isPressed() {
            state.buttons |= L1;
        }
        if unsafe { pad.rightShoulder() }.isPressed() {
            state.buttons |= R1;
        }
        if let Some(button) = unsafe { pad.leftThumbstickButton() } {
            if button.isPressed() {
                state.buttons |= L3;
            }
        }
        if let Some(button) = unsafe { pad.rightThumbstickButton() } {
            if button.isPressed() {
                state.buttons |= R3;
            }
        }
        if unsafe { pad.buttonMenu() }.isPressed() {
            state.buttons |= OPTIONS;
        }
        if let Some(button) = unsafe { pad.buttonOptions() } {
            if button.isPressed() {
                state.buttons |= SHARE;
            }
        }
        if let Some(button) = unsafe { pad.buttonHome() } {
            if button.isPressed() {
                state.buttons |= PS;
            }
        }

        let left = unsafe { pad.leftThumbstick() };
        let mut left_x = f64::from(unsafe { left.xAxis() }.value());
        let mut left_y = f64::from(unsafe { left.yAxis() }.value());
        apply_deadzone(&mut left_x, &mut left_y, STICK_DEADZONE);
        state.left_x = axis_to_int16(left_x);
        state.left_y = axis_to_int16(left_y);

        let right = unsafe { pad.rightThumbstick() };
        let mut right_x = f64::from(unsafe { right.xAxis() }.value());
        let mut right_y = f64::from(unsafe { right.yAxis() }.value());
        apply_deadzone(&mut right_x, &mut right_y, STICK_DEADZONE);
        state.right_x = axis_to_int16(right_x);
        state.right_y = axis_to_int16(right_y);

        state.l2 = trigger(unsafe { pad.leftTrigger() }.value());
        state.r2 = trigger(unsafe { pad.rightTrigger() }.value());
        if state.l2 >= TRIGGER_THRESHOLD {
            state.buttons |= L2;
        }
        if state.r2 >= TRIGGER_THRESHOLD {
            state.buttons |= R2;
        }

        state
    }
}

fn trigger(value: f32) -> u8 {
    (value.clamp(0.0, 1.0) * 255.0).round() as u8
}
