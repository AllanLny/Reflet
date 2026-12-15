//! Pure controller mapping helpers.
//!
//! Kept in the core so the same deadzone, axis conversion and merge rules are
//! shared by every platform backend and can be tested without a device.

use crate::feedback::{ControllerState, L2, R2};

/// Radial deadzone applied to both sticks.
pub const STICK_DEADZONE: f64 = 0.08;

/// Analog trigger value at which the digital L2/R2 bit is asserted.
pub const TRIGGER_THRESHOLD: u8 = 5;

/// Maps a -1..1 axis to the protocol int16 range, rounding and clamping.
pub fn axis_to_int16(value: f64) -> i16 {
    let clamped = value.clamp(-1.0, 1.0);
    let scaled = clamped * 32767.0;
    (if scaled >= 0.0 {
        scaled + 0.5
    } else {
        scaled - 0.5
    }) as i16
}

/// Applies a radial deadzone, preserving direction and rescaling travel.
pub fn apply_deadzone(x: &mut f64, y: &mut f64, deadzone: f64) {
    let magnitude = (*x * *x + *y * *y).sqrt();
    if magnitude <= deadzone {
        *x = 0.0;
        *y = 0.0;
        return;
    }
    let rescaled = ((magnitude - deadzone) / (1.0 - deadzone)).min(1.0);
    let factor = rescaled / magnitude;
    *x *= factor;
    *y *= factor;
}

/// Merges `source` into `target`: buttons are OR-ed, triggers keep the stronger
/// value, and sticks keep the first contributor so two pads do not cancel out.
pub fn merge_state(target: &mut ControllerState, source: &ControllerState) {
    target.buttons |= source.buttons;
    if target.left_x == 0 && target.left_y == 0 {
        target.left_x = source.left_x;
        target.left_y = source.left_y;
    }
    if target.right_x == 0 && target.right_y == 0 {
        target.right_x = source.right_x;
        target.right_y = source.right_y;
    }
    target.l2 = target.l2.max(source.l2);
    target.r2 = target.r2.max(source.r2);
    if target.l2 >= TRIGGER_THRESHOLD {
        target.buttons |= L2;
    }
    if target.r2 >= TRIGGER_THRESHOLD {
        target.buttons |= R2;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn axis_conversion_is_symmetric_and_clamped() {
        assert_eq!(axis_to_int16(0.0), 0);
        assert_eq!(axis_to_int16(1.0), 32767);
        assert_eq!(axis_to_int16(-1.0), -32767);
        assert_eq!(axis_to_int16(2.0), 32767);
        assert_eq!(axis_to_int16(-2.0), -32767);
        assert_eq!(axis_to_int16(0.5), 16384);
    }

    #[test]
    fn deadzone_zeroes_small_input_and_rescales_large_input() {
        let (mut x, mut y) = (0.01, 0.01);
        apply_deadzone(&mut x, &mut y, STICK_DEADZONE);
        assert_eq!((x, y), (0.0, 0.0));

        let (mut x, mut y) = (1.0, 0.0);
        apply_deadzone(&mut x, &mut y, STICK_DEADZONE);
        assert!((x - 1.0).abs() < 1e-9);
        assert!(y.abs() < 1e-9);
    }

    #[test]
    fn merge_keeps_buttons_and_stronger_triggers() {
        let mut target = ControllerState {
            l2: 100,
            ..Default::default()
        };
        let source = ControllerState {
            buttons: crate::feedback::CROSS,
            l2: 200,
            r2: 50,
            left_x: 1000,
            ..Default::default()
        };
        merge_state(&mut target, &source);
        assert_eq!(target.l2, 200);
        assert_eq!(target.r2, 50);
        assert_eq!(
            target.buttons & crate::feedback::CROSS,
            crate::feedback::CROSS
        );
        assert_eq!(target.buttons & L2, L2);
        assert_eq!(target.buttons & R2, R2);
        assert_eq!(target.left_x, 1000);
    }
}
