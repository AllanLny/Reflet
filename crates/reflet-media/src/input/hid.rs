//! Shared DualSense/DS4 raw HID report parsing.
//!
//! Both the macOS IOHID backend and the Windows HID backend receive the same
//! DualSense input reports (report ID `0x01` over USB, `0x31` over Bluetooth),
//! so the byte layout is decoded once here.

use reflet_core::feedback::{
    self, ControllerState, TouchPoint, CROSS, DPAD_DOWN, DPAD_LEFT, DPAD_RIGHT, DPAD_UP, L1, L2,
    L3, MOON, OPTIONS, PS, PYRAMID, R1, R2, R3, SHARE, TOUCHPAD,
};
use reflet_core::input_mapping::{
    apply_deadzone, axis_to_int16, STICK_DEADZONE, TRIGGER_THRESHOLD,
};

/// Tracks controller transitions and de-duplicates identical reports.
#[derive(Default)]
pub(crate) struct ControllerStateTracker {
    last: ControllerState,
}

impl ControllerStateTracker {
    /// Creates a tracker starting from the neutral state.
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Last state accepted by [`Self::update`].
    pub(crate) fn last(&self) -> ControllerState {
        self.last
    }

    /// Accepts `state` when it differs from the previous one.
    pub(crate) fn update(&mut self, state: ControllerState) -> bool {
        let changed = feedback::input_changed(&self.last, &state) || self.last.touch != state.touch;
        if changed {
            self.last = state;
        }
        changed
    }

    /// Returns a neutral state once after a non-neutral state was active.
    pub(crate) fn neutral_if_needed(&mut self) -> Option<ControllerState> {
        if self.last == ControllerState::default() {
            None
        } else {
            self.last = ControllerState::default();
            Some(self.last)
        }
    }
}

/// Parses one DualSense/DS4 input report into the console controller state.
///
/// Verified against the real console: sticks at 0..3, analog triggers at 4..5,
/// buttons at 7..9.
pub(crate) fn parse_hid_report(report: &[u8], report_id: u32) -> Option<ControllerState> {
    if report.len() < 12 {
        return None;
    }
    let id = if report[0] != 0 {
        u32::from(report[0])
    } else {
        report_id
    };
    let base = if id == 0x31 { 2 } else { 1 };
    if report.len() < base + 10 {
        return None;
    }
    let p = &report[base..];

    let mut left_x = (f64::from(p[0]) - 128.0) / 128.0;
    let mut left_y = (f64::from(p[1]) - 128.0) / 128.0;
    let mut right_x = (f64::from(p[2]) - 128.0) / 128.0;
    let mut right_y = (f64::from(p[3]) - 128.0) / 128.0;
    apply_deadzone(&mut left_x, &mut left_y, STICK_DEADZONE);
    apply_deadzone(&mut right_x, &mut right_y, STICK_DEADZONE);

    let mut state = ControllerState {
        left_x: axis_to_int16(left_x),
        left_y: axis_to_int16(left_y),
        right_x: axis_to_int16(right_x),
        right_y: axis_to_int16(right_y),
        l2: p[4],
        r2: p[5],
        ..Default::default()
    };

    if state.l2 >= TRIGGER_THRESHOLD {
        state.buttons |= L2;
    }
    if state.r2 >= TRIGGER_THRESHOLD {
        state.buttons |= R2;
    }

    state.buttons |= match p[7] & 0x0f {
        0 => DPAD_UP,
        1 => DPAD_UP | DPAD_RIGHT,
        2 => DPAD_RIGHT,
        3 => DPAD_RIGHT | DPAD_DOWN,
        4 => DPAD_DOWN,
        5 => DPAD_DOWN | DPAD_LEFT,
        6 => DPAD_LEFT,
        7 => DPAD_LEFT | DPAD_UP,
        _ => 0,
    };

    let face = p[7];
    if face & 0x10 != 0 {
        state.buttons |= reflet_core::feedback::BOX;
    }
    if face & 0x20 != 0 {
        state.buttons |= CROSS;
    }
    if face & 0x40 != 0 {
        state.buttons |= MOON;
    }
    if face & 0x80 != 0 {
        state.buttons |= PYRAMID;
    }

    let shoulder = p[8];
    if shoulder & 0x01 != 0 {
        state.buttons |= L1;
    }
    if shoulder & 0x02 != 0 {
        state.buttons |= R1;
    }
    if shoulder & 0x04 != 0 {
        state.buttons |= L2;
    }
    if shoulder & 0x08 != 0 {
        state.buttons |= R2;
    }
    if shoulder & 0x10 != 0 {
        state.buttons |= SHARE;
    }
    if shoulder & 0x20 != 0 {
        state.buttons |= OPTIONS;
    }
    if shoulder & 0x40 != 0 {
        state.buttons |= L3;
    }
    if shoulder & 0x80 != 0 {
        state.buttons |= R3;
    }

    let system = p[9];
    if system & 0x01 != 0 {
        state.buttons |= PS;
    }
    if system & 0x02 != 0 {
        state.buttons |= TOUCHPAD;
    }

    // DualSense motion and touchpad data live after the digital button bytes.
    if p.len() >= 27 {
        let gyro_scale = 2000.0_f32 / 32768.0 * std::f32::consts::PI / 180.0;
        let accel_scale = 4.0_f32 / 32768.0;
        let axis = |offset: usize| f32::from(i16::from_le_bytes([p[offset], p[offset + 1]]));
        state.gyro = [
            axis(15) * gyro_scale,
            axis(17) * gyro_scale,
            axis(19) * gyro_scale,
        ];
        state.accel = [
            axis(21) * accel_scale,
            axis(23) * accel_scale,
            axis(25) * accel_scale,
        ];
    }
    // Touch report offsets vary between DualSense/DS4 transports and firmware
    // revisions. Until they are validated per model, never forward a false
    // "active" contact at the default coordinates.
    state.touch = [TouchPoint::default(); 2];

    Some(state)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usb_report(
        left: (u8, u8),
        right: (u8, u8),
        triggers: (u8, u8),
        buttons: (u8, u8, u8),
    ) -> Vec<u8> {
        vec![
            0x01, left.0, left.1, right.0, right.1, triggers.0, triggers.1, 0x00, buttons.0,
            buttons.1, buttons.2, 0x00,
        ]
    }

    fn bluetooth_report(
        left: (u8, u8),
        right: (u8, u8),
        triggers: (u8, u8),
        buttons: (u8, u8, u8),
    ) -> Vec<u8> {
        vec![
            0x31, 0x02, left.0, left.1, right.0, right.1, triggers.0, triggers.1, 0x00, buttons.0,
            buttons.1, buttons.2, 0x00,
        ]
    }

    #[test]
    fn dualsense_motion_is_parsed_and_touch_stays_inactive() {
        let mut report = usb_report((128, 128), (128, 128), (0, 0), (0x08, 0, 0));
        report.resize(64, 0);
        report[16..18].copy_from_slice(&1000_i16.to_le_bytes());
        report[18..20].copy_from_slice(&(-500_i16).to_le_bytes());
        report[22..24].copy_from_slice(&16_384_i16.to_le_bytes());
        report[33] = 0x85;
        report[34] = 0x10;
        report[35] = 0x02;
        report[36] = 0x03;
        let state = parse_hid_report(&report, 0x01).expect("valid report");
        assert!(state.gyro[0] > 1.0);
        assert!(state.gyro[1] < 0.0);
        assert!((state.accel[0] - 2.0).abs() < 0.01);
        assert!(!state.touch[0].active);
        assert!(!state.touch[1].active);
    }

    #[test]
    fn usb_report_maps_sticks_triggers_and_buttons() {
        let report = usb_report((255, 128), (0, 128), (200, 100), (0x18, 0x15, 0x03));
        let state = parse_hid_report(&report, 0x01).expect("valid report");

        assert!(state.left_x > 30_000);
        assert_eq!(state.left_y, 0);
        assert!(state.right_x < -30_000);
        assert_eq!(state.right_y, 0);
        assert_eq!(state.l2, 200);
        assert_eq!(state.r2, 100);
        assert_ne!(state.buttons & reflet_core::feedback::BOX, 0);
        assert_ne!(state.buttons & L1, 0);
        assert_ne!(state.buttons & L2, 0);
        assert_ne!(state.buttons & SHARE, 0);
        assert_ne!(state.buttons & PS, 0);
        assert_ne!(state.buttons & TOUCHPAD, 0);
        assert_eq!(state.buttons & CROSS, 0);
        assert_eq!(state.buttons & MOON, 0);
        assert_eq!(state.buttons & DPAD_UP, 0);
    }

    #[test]
    fn face_buttons_follow_the_hid_bit_order() {
        for (bit, expected, unexpected) in [
            (0x10, reflet_core::feedback::BOX, CROSS),
            (0x20, CROSS, reflet_core::feedback::BOX),
            (0x40, MOON, PYRAMID),
            (0x80, PYRAMID, MOON),
        ] {
            let report = usb_report((128, 128), (128, 128), (0, 0), (bit | 0x08, 0, 0));
            let state = parse_hid_report(&report, 0x01).expect("valid report");
            assert_ne!(state.buttons & expected, 0, "bit {bit:#x}");
            assert_eq!(state.buttons & unexpected, 0, "bit {bit:#x}");
        }
    }

    #[test]
    fn bluetooth_report_skips_the_extra_prefix_byte() {
        let report = bluetooth_report((128, 255), (128, 0), (0, 255), (0xC8, 0x21, 0x00));
        let state = parse_hid_report(&report, 0x31).expect("valid report");

        assert_eq!(state.left_x, 0);
        assert!(state.left_y > 30_000);
        assert!(state.right_y < -30_000);
        assert_eq!(state.r2, 255);
        assert_ne!(state.buttons & MOON, 0);
        assert_ne!(state.buttons & PYRAMID, 0);
        assert_ne!(state.buttons & OPTIONS, 0);
        assert_ne!(state.buttons & R2, 0);
        assert_eq!(state.buttons & reflet_core::feedback::BOX, 0);
    }

    #[test]
    fn dpad_byte_maps_diagonals() {
        let report = usb_report((128, 128), (128, 128), (0, 0), (0x01, 0x00, 0x00));
        let state = parse_hid_report(&report, 0x01).expect("valid report");
        assert_ne!(state.buttons & DPAD_UP, 0);
        assert_ne!(state.buttons & DPAD_RIGHT, 0);
        assert_eq!(state.buttons & DPAD_DOWN, 0);
        assert_eq!(state.buttons & DPAD_LEFT, 0);
    }

    #[test]
    fn centered_sticks_fall_inside_the_deadzone() {
        let report = usb_report((128, 128), (128, 128), (0, 0), (0x08, 0x00, 0x00));
        let state = parse_hid_report(&report, 0x01).expect("valid report");
        assert_eq!((state.left_x, state.left_y), (0, 0));
        assert_eq!((state.right_x, state.right_y), (0, 0));
    }

    #[test]
    fn short_or_malformed_reports_are_rejected() {
        assert!(parse_hid_report(&[0x01, 0x80], 0x01).is_none());
        assert!(parse_hid_report(&[0x01; 11], 0x01).is_none());
    }

    #[test]
    fn captured_dualsense_idle_report_is_neutral() {
        // First 16 bytes of a real USB DualSense idle report.
        let mut report = vec![0_u8; 64];
        report[..16].copy_from_slice(&[
            0x01, 0x82, 0x82, 0x7f, 0x7e, 0x00, 0x00, 0x2a, 0x08, 0x00, 0x00, 0x00, 0x32, 0x70,
            0x52, 0x85,
        ]);
        let state = parse_hid_report(&report, 0).expect("valid report");
        assert_eq!((state.left_x, state.left_y), (0, 0));
        assert_eq!((state.right_x, state.right_y), (0, 0));
        assert_eq!((state.l2, state.r2), (0, 0));
        assert_eq!(state.buttons, 0);
    }

    #[test]
    fn trigger_bits_follow_the_analog_threshold() {
        let below = usb_report(
            (128, 128),
            (128, 128),
            (TRIGGER_THRESHOLD - 1, TRIGGER_THRESHOLD - 1),
            (0x08, 0, 0),
        );
        let state = parse_hid_report(&below, 0x01).expect("valid report");
        assert_eq!(state.buttons & L2, 0);
        assert_eq!(state.buttons & R2, 0);

        let at = usb_report(
            (128, 128),
            (128, 128),
            (TRIGGER_THRESHOLD, TRIGGER_THRESHOLD),
            (0x08, 0, 0),
        );
        let state = parse_hid_report(&at, 0x01).expect("valid report");
        assert_ne!(state.buttons & L2, 0);
        assert_ne!(state.buttons & R2, 0);
    }

    #[test]
    fn dpad_values_map_every_direction() {
        let expected = [
            DPAD_UP,
            DPAD_UP | DPAD_RIGHT,
            DPAD_RIGHT,
            DPAD_RIGHT | DPAD_DOWN,
            DPAD_DOWN,
            DPAD_DOWN | DPAD_LEFT,
            DPAD_LEFT,
            DPAD_LEFT | DPAD_UP,
        ];
        let all = DPAD_UP | DPAD_RIGHT | DPAD_DOWN | DPAD_LEFT;
        for (value, bits) in expected.into_iter().enumerate() {
            let report = usb_report((128, 128), (128, 128), (0, 0), (value as u8, 0, 0));
            let state = parse_hid_report(&report, 0x01).expect("valid report");
            assert_eq!(state.buttons & all, bits, "dpad nibble {value}");
        }
    }

    #[test]
    fn shoulder_and_system_bytes_map_every_button() {
        for (byte, expected) in [
            (0x01, L1),
            (0x02, R1),
            (0x04, L2),
            (0x08, R2),
            (0x10, SHARE),
            (0x20, OPTIONS),
            (0x40, L3),
            (0x80, R3),
        ] {
            let report = usb_report((128, 128), (128, 128), (0, 0), (0x08, byte, 0));
            let state = parse_hid_report(&report, 0x01).expect("valid report");
            assert_ne!(state.buttons & expected, 0, "shoulder byte {byte:#x}");
        }
        for (byte, expected) in [(0x01, PS), (0x02, TOUCHPAD)] {
            let report = usb_report((128, 128), (128, 128), (0, 0), (0x08, 0, byte));
            let state = parse_hid_report(&report, 0x01).expect("valid report");
            assert_ne!(state.buttons & expected, 0, "system byte {byte:#x}");
        }
    }

    #[test]
    fn report_id_parameter_handles_unprefixed_bluetooth_reports() {
        let mut report = bluetooth_report((128, 255), (128, 0), (0, 255), (0xC8, 0x21, 0));
        report[0] = 0;
        let state = parse_hid_report(&report, 0x31).expect("valid report");
        assert!(state.left_y > 30_000);
        assert_ne!(state.buttons & OPTIONS, 0);
        assert_ne!(state.buttons & R2, 0);
    }

    #[test]
    fn state_tracker_deduplicates_and_emits_neutral_after_disconnect() {
        let mut tracker = ControllerStateTracker::new();
        assert!(!tracker.update(ControllerState::default()));
        assert!(tracker.neutral_if_needed().is_none());

        let pressed = ControllerState {
            buttons: CROSS,
            ..Default::default()
        };
        assert!(tracker.update(pressed));
        assert!(!tracker.update(pressed));
        assert_eq!(tracker.last(), pressed);

        let neutral = tracker.neutral_if_needed().expect("neutral state");
        assert_eq!(neutral, ControllerState::default());
        assert!(tracker.neutral_if_needed().is_none());

        let released = ControllerState::default();
        assert!(!tracker.update(released));
    }
}
