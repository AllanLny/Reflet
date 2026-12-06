//! Controller state and feedback encoding.
//!
//! Ports the C++ reference byte for byte: the v12 state layout (0x1c bytes),
//! 3-byte button events with releases emitted before presses, 2-byte
//! state-bearing buttons, and analog triggers.

/// Cross button bit.
pub const CROSS: u32 = 1 << 0;
/// Circle button bit.
pub const MOON: u32 = 1 << 1;
/// Square button bit.
pub const BOX: u32 = 1 << 2;
/// Triangle button bit.
pub const PYRAMID: u32 = 1 << 3;
/// D-pad left bit.
pub const DPAD_LEFT: u32 = 1 << 4;
/// D-pad right bit.
pub const DPAD_RIGHT: u32 = 1 << 5;
/// D-pad up bit.
pub const DPAD_UP: u32 = 1 << 6;
/// D-pad down bit.
pub const DPAD_DOWN: u32 = 1 << 7;
/// L1 bit.
pub const L1: u32 = 1 << 8;
/// R1 bit.
pub const R1: u32 = 1 << 9;
/// L3 bit.
pub const L3: u32 = 1 << 10;
/// R3 bit.
pub const R3: u32 = 1 << 11;
/// Options bit.
pub const OPTIONS: u32 = 1 << 12;
/// Share bit.
pub const SHARE: u32 = 1 << 13;
/// Touchpad bit.
pub const TOUCHPAD: u32 = 1 << 14;
/// PS button bit.
pub const PS: u32 = 1 << 15;
/// L2 bit.
pub const L2: u32 = 1 << 16;
/// R2 bit.
pub const R2: u32 = 1 << 17;

const GYRO_MIN: f32 = -30.0;
const GYRO_MAX: f32 = 30.0;
const ACCEL_MIN: f32 = -5.0;
const ACCEL_MAX: f32 = 5.0;

/// Parsed controller state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ControllerState {
    /// Button bit field.
    pub buttons: u32,
    /// Left stick X.
    pub left_x: i16,
    /// Left stick Y.
    pub left_y: i16,
    /// Right stick X.
    pub right_x: i16,
    /// Right stick Y.
    pub right_y: i16,
    /// Left trigger.
    pub l2: u8,
    /// Right trigger.
    pub r2: u8,
}

/// One history event: 2 or 3 bytes depending on the button kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HistoryEvent {
    /// Encoded bytes; only `len` bytes are meaningful.
    pub buf: [u8; 5],
    /// Number of valid bytes in `buf`.
    pub len: usize,
}

fn gyro_u16(value: f32) -> u16 {
    let clamped = value.clamp(GYRO_MIN, GYRO_MAX);
    (0xffff_u32 as f32 * (clamped - GYRO_MIN) / (GYRO_MAX - GYRO_MIN)) as u16
}

fn accel_u16(value: f32) -> u16 {
    let clamped = value.clamp(ACCEL_MIN, ACCEL_MAX);
    (0xffff_u32 as f32 * (clamped - ACCEL_MIN) / (ACCEL_MAX - ACCEL_MIN)) as u16
}

// The literal is kept verbatim: it is part of the wire format.
#[allow(clippy::approx_constant)]
fn compress_quat(q: [f32; 4]) -> u32 {
    let mut largest = 0;
    for index in 1..4 {
        if q[index].abs() > q[largest].abs() {
            largest = index;
        }
    }
    let mut result = u32::from(q[largest] < 0.0) | ((largest as u32) << 1);
    let k = 0.707_106_78_f32;
    for index in 0..3 {
        let source = if index < largest { index } else { index + 1 };
        let mut value = q[source].clamp(-k, k);
        value += k;
        value *= 511.0 / (2.0 * k);
        result |= (value as u32) << (3 + index * 9);
    }
    result
}

fn digital_button_code(button: u32) -> u8 {
    match button {
        CROSS => 0x88,
        MOON => 0x89,
        BOX => 0x8a,
        PYRAMID => 0x8b,
        DPAD_LEFT => 0x82,
        DPAD_RIGHT => 0x83,
        DPAD_UP => 0x80,
        DPAD_DOWN => 0x81,
        L1 => 0x84,
        R1 => 0x85,
        _ => 0,
    }
}

fn stateful_code(button: u32, pressed: bool) -> u8 {
    match button {
        L3 => {
            if pressed {
                0xaf
            } else {
                0x8f
            }
        }
        R3 => {
            if pressed {
                0xb0
            } else {
                0x90
            }
        }
        OPTIONS => {
            if pressed {
                0xac
            } else {
                0x8c
            }
        }
        SHARE => {
            if pressed {
                0xad
            } else {
                0x8d
            }
        }
        TOUCHPAD => {
            if pressed {
                0xb1
            } else {
                0x91
            }
        }
        PS => {
            if pressed {
                0xae
            } else {
                0x8e
            }
        }
        _ => 0,
    }
}

fn make_event(code: u8, state: u8, with_state: bool) -> HistoryEvent {
    let mut event = HistoryEvent {
        buf: [0; 5],
        len: 2,
    };
    event.buf[0] = 0x80;
    event.buf[1] = code;
    if with_state {
        event.buf[2] = state;
        event.len = 3;
    }
    event
}

/// Encodes the v12 feedback state (0x1c bytes) with neutral motion sensors.
pub fn encode_feedback_state(state: &ControllerState) -> Vec<u8> {
    let mut out = vec![0_u8; 0x1c];
    out[0] = 0xa0;

    let mut put_gyro = |offset: usize, value: f32| {
        let encoded = gyro_u16(value);
        out[offset] = encoded as u8;
        out[offset + 1] = (encoded >> 8) as u8;
    };
    put_gyro(0x1, 0.0);
    put_gyro(0x3, 0.0);
    put_gyro(0x5, 0.0);
    drop(put_gyro);
    let mut put_accel = |offset: usize, value: f32| {
        let encoded = accel_u16(value);
        out[offset] = encoded as u8;
        out[offset + 1] = (encoded >> 8) as u8;
    };
    put_accel(0x7, 0.0);
    put_accel(0x9, 0.0);
    put_accel(0xb, 0.0);
    drop(put_accel);

    let quat = compress_quat([0.0, 0.0, 0.0, 1.0]);
    out[0x0d] = quat as u8;
    out[0x0e] = (quat >> 8) as u8;
    out[0x0f] = (quat >> 16) as u8;
    out[0x10] = (quat >> 24) as u8;

    let mut put_stick = |offset: usize, value: i16| {
        out[offset] = (value as u16 >> 8) as u8;
        out[offset + 1] = value as u8;
    };
    put_stick(0x11, state.left_x);
    put_stick(0x13, state.left_y);
    put_stick(0x15, state.right_x);
    put_stick(0x17, state.right_y);

    out[0x19] = 0;
    out[0x1a] = 0;
    out[0x1b] = 1;
    out
}

/// Builds the history events for a state change, releases first.
pub fn diff_buttons(previous: &ControllerState, current: &ControllerState) -> Vec<HistoryEvent> {
    let tracked = CROSS
        | MOON
        | BOX
        | PYRAMID
        | DPAD_LEFT
        | DPAD_RIGHT
        | DPAD_UP
        | DPAD_DOWN
        | L1
        | R1
        | L3
        | R3
        | OPTIONS
        | SHARE
        | TOUCHPAD
        | PS;
    let mut events = Vec::new();
    for pass in 0..2 {
        let pressed_pass = pass == 1;
        for shift in 0..32 {
            let bit = 1_u32 << shift;
            if tracked & bit == 0 {
                continue;
            }
            let was = previous.buttons & bit != 0;
            let now = current.buttons & bit != 0;
            if was == now || now != pressed_pass {
                continue;
            }
            let digital = digital_button_code(bit);
            if digital != 0 {
                events.push(make_event(digital, if now { 0xff } else { 0x00 }, true));
                continue;
            }
            let stateful = stateful_code(bit, now);
            if stateful != 0 {
                events.push(make_event(stateful, 0, false));
            }
        }
    }
    if previous.l2 != current.l2 {
        events.push(make_event(0x86, current.l2, true));
    }
    if previous.r2 != current.r2 {
        events.push(make_event(0x87, current.r2, true));
    }
    events
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_layout_matches_v12() {
        let state = ControllerState {
            left_x: 1000,
            left_y: -1000,
            right_x: 1234,
            right_y: -1234,
            ..Default::default()
        };
        let encoded = encode_feedback_state(&state);
        assert_eq!(encoded.len(), 0x1c);
        assert_eq!(encoded[0], 0xa0);
        assert_eq!(&encoded[0x19..], &[0, 0, 1]);
        assert_eq!(encoded[0x11], 0x03);
        assert_eq!(encoded[0x12], 0xe8);
        assert_eq!(encoded[0x13], 0xfc);
        assert_eq!(encoded[0x14], 0x18);
    }

    #[test]
    fn cross_press_and_release_are_three_bytes() {
        let previous = ControllerState::default();
        let current = ControllerState {
            buttons: CROSS,
            ..Default::default()
        };
        let events = diff_buttons(&previous, &current);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].len, 3);
        assert_eq!(&events[0].buf[..3], &[0x80, 0x88, 0xff]);

        let release = diff_buttons(&current, &ControllerState::default());
        assert_eq!(release.len(), 1);
        assert_eq!(release[0].len, 3);
        assert_eq!(&release[0].buf[..3], &[0x80, 0x88, 0x00]);
    }

    #[test]
    fn releases_come_before_presses() {
        let cross = ControllerState {
            buttons: CROSS,
            ..Default::default()
        };
        let moon = ControllerState {
            buttons: MOON,
            ..Default::default()
        };
        let events = diff_buttons(&cross, &moon);
        assert_eq!(events.len(), 2);
        assert_eq!(&events[0].buf[..3], &[0x80, 0x88, 0x00]);
        assert_eq!(&events[1].buf[..3], &[0x80, 0x89, 0xff]);
    }

    #[test]
    fn stateful_buttons_stay_two_bytes() {
        let options = ControllerState {
            buttons: OPTIONS,
            ..Default::default()
        };
        let events = diff_buttons(&ControllerState::default(), &options);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].len, 2);
        assert_eq!(events[0].buf[1], 0xac);
    }

    #[test]
    fn triggers_emit_analog_events() {
        let previous = ControllerState::default();
        let current = ControllerState {
            l2: 200,
            r2: 100,
            ..Default::default()
        };
        let events = diff_buttons(&previous, &current);
        assert_eq!(events.len(), 2);
        assert_eq!(&events[0].buf[..3], &[0x80, 0x86, 200]);
        assert_eq!(&events[1].buf[..3], &[0x80, 0x87, 100]);
    }
}
