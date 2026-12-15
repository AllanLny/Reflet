//! Controller state and feedback encoding.
//!
//! Ports the C++ reference byte for byte: the v12 state layout (0x1c bytes),
//! 3-byte button events with releases emitted before presses, 2-byte
//! state-bearing buttons, and analog triggers.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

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

/// One touchpad contact.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TouchPoint {
    /// Whether the contact is active.
    pub active: bool,
    /// Contact X in touchpad coordinates.
    pub x: u16,
    /// Contact Y in touchpad coordinates.
    pub y: u16,
    /// Contact identifier.
    pub id: u8,
}

/// Parsed controller state.
#[derive(Clone, Copy, Debug, PartialEq)]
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
    /// Gyroscope in radians per second (X, Y, Z).
    pub gyro: [f32; 3],
    /// Accelerometer in g (X, Y, Z).
    pub accel: [f32; 3],
    /// Orientation quaternion (X, Y, Z, W).
    pub orientation: [f32; 4],
    /// Touchpad contacts.
    pub touch: [TouchPoint; 2],
}

impl Default for ControllerState {
    fn default() -> Self {
        Self {
            buttons: 0,
            left_x: 0,
            left_y: 0,
            right_x: 0,
            right_y: 0,
            l2: 0,
            r2: 0,
            gyro: [0.0; 3],
            accel: [0.0; 3],
            orientation: [0.0, 0.0, 0.0, 1.0],
            touch: [TouchPoint::default(); 2],
        }
    }
}

/// Shared controller state written by the stream-window main loop and read by
/// the session worker. GameController must be driven on macOS's main run loop;
/// the worker only reads this snapshot.
#[derive(Clone, Default)]
pub struct GameControllerState {
    state: Arc<Mutex<ControllerState>>,
    name: Arc<Mutex<String>>,
    connected: Arc<AtomicBool>,
    home_until: Arc<Mutex<Option<Instant>>>,
}

impl GameControllerState {
    /// Creates an empty shared state.
    pub fn new() -> Self {
        Self::default()
    }

    /// Publishes the latest controller state and vendor name.
    pub fn set(&self, state: ControllerState, name: Option<String>) {
        if let Ok(mut slot) = self.state.lock() {
            *slot = state;
        }
        if let Some(name) = name {
            if let Ok(mut slot) = self.name.lock() {
                *slot = name;
            }
        }
        self.connected.store(true, Ordering::Relaxed);
    }

    /// Latest controller state.
    pub fn state(&self) -> ControllerState {
        self.state.lock().map(|state| *state).unwrap_or_default()
    }

    /// Last vendor name, if known.
    pub fn name(&self) -> Option<String> {
        self.name
            .lock()
            .ok()
            .filter(|name| !name.is_empty())
            .map(|name| name.clone())
    }

    /// Whether the main loop has published at least one report.
    pub fn connected(&self) -> bool {
        self.connected.load(Ordering::Relaxed)
    }

    /// Requests a synthetic PS/Home press from the stream overlay.
    ///
    /// The pulse stays active long enough for the session loop to emit a real
    /// press and release history pair; macOS may otherwise consume the physical
    /// Home button before GameController delivers it.
    pub fn request_home(&self) {
        if let Ok(mut until) = self.home_until.lock() {
            *until = Some(Instant::now() + Duration::from_millis(180));
        }
    }

    /// Returns true while a synthetic PS/Home press is active.
    pub fn home_active(&self) -> bool {
        let Ok(mut until) = self.home_until.lock() else {
            return false;
        };
        if let Some(deadline) = *until {
            if Instant::now() < deadline {
                return true;
            }
            *until = None;
        }
        false
    }
}

/// One controller output event received from the console.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ControllerOutput {
    /// Left/right rumble motors.
    Rumble {
        /// Left motor intensity.
        left: u8,
        /// Right motor intensity.
        right: u8,
    },
    /// Adaptive trigger effects for both triggers.
    TriggerEffects {
        /// Left trigger effect type.
        type_left: u8,
        /// Left trigger effect parameters.
        left: [u8; 10],
        /// Right trigger effect type.
        type_right: u8,
        /// Right trigger effect parameters.
        right: [u8; 10],
    },
    /// Pad information: player LED, lightbar, intensities, motion reset.
    PadInfo {
        /// Player index (0-based).
        player_index: u8,
        /// Lightbar RGB.
        led: [u8; 3],
        /// Haptic intensity.
        haptic_intensity: u8,
        /// Adaptive trigger intensity.
        trigger_intensity: u8,
        /// Whether the console asked to reset the motion origin.
        motion_reset: bool,
    },
}

/// One history event: 2 or 3 bytes depending on the button kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HistoryEvent {
    /// Encoded bytes; only `len` bytes are meaningful.
    pub buf: [u8; 5],
    /// Number of valid bytes in `buf`.
    pub len: usize,
}

impl HistoryEvent {
    /// True when this event releases a button, trigger or touch contact.
    ///
    /// Releases are the only events that are safe to repeat on the unreliable
    /// feedback channel: repeating a release is idempotent, while repeating a
    /// press makes the console navigate several times.
    pub fn is_release(&self) -> bool {
        match self.len {
            2 => matches!(self.buf[1], 0x8c..=0x91),
            3 => self.buf[0] == 0x80 && self.buf[2] == 0,
            5 => self.buf[0] == 0xc0,
            _ => false,
        }
    }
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
        DPAD_UP => 0x80,
        DPAD_DOWN => 0x81,
        DPAD_LEFT => 0x82,
        DPAD_RIGHT => 0x83,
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

fn make_touch_event(down: bool, point: TouchPoint) -> HistoryEvent {
    let mut event = HistoryEvent {
        buf: [0; 5],
        len: 5,
    };
    event.buf[0] = if down { 0xd0 } else { 0xc0 };
    event.buf[1] = point.id & 0x7f;
    event.buf[2] = (point.x >> 4) as u8;
    event.buf[3] = ((point.x & 0x0f) as u8) << 4 | (point.y >> 8) as u8;
    event.buf[4] = point.y as u8;
    event
}

/// True when a state change concerns buttons, sticks or triggers. Motion and
/// touchpad noise must not trigger a feedback-state flood at the console.
pub fn input_changed(previous: &ControllerState, current: &ControllerState) -> bool {
    previous.buttons != current.buttons
        || previous.left_x != current.left_x
        || previous.left_y != current.left_y
        || previous.right_x != current.right_x
        || previous.right_y != current.right_y
        || previous.l2 != current.l2
        || previous.r2 != current.r2
}

/// Whether the FeedbackState payload content changed: sticks only.
///
/// Buttons and triggers travel in history events; motion is sent neutral until
/// the motion path is calibrated, so it never changes the payload. Chiaki
/// gates the state send on exactly this comparison.
pub fn feedback_state_changed(previous: &ControllerState, current: &ControllerState) -> bool {
    previous.left_x != current.left_x
        || previous.left_y != current.left_y
        || previous.right_x != current.right_x
        || previous.right_y != current.right_y
}

/// Encodes the v12 feedback state (0x1c bytes).
pub fn encode_feedback_state(state: &ControllerState) -> Vec<u8> {
    let mut out = vec![0_u8; 0x1c];
    out[0] = 0xa0;

    let mut put_gyro = |offset: usize, value: f32| {
        let encoded = gyro_u16(value);
        out[offset] = encoded as u8;
        out[offset + 1] = (encoded >> 8) as u8;
    };
    put_gyro(0x1, state.gyro[0]);
    put_gyro(0x3, state.gyro[1]);
    put_gyro(0x5, state.gyro[2]);
    drop(put_gyro);
    let mut put_accel = |offset: usize, value: f32| {
        let encoded = accel_u16(value);
        out[offset] = encoded as u8;
        out[offset + 1] = (encoded >> 8) as u8;
    };
    put_accel(0x7, state.accel[0]);
    put_accel(0x9, state.accel[1]);
    put_accel(0xb, state.accel[2]);
    drop(put_accel);

    let quat = compress_quat(state.orientation);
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

/// Builds the history events for a state change.
///
/// Generation order matches chiaki: button releases, touch changes, button
/// presses, then analog triggers. The feedback window reverses this so the
/// on-wire payload is newest-first.
pub fn diff_buttons(previous: &ControllerState, current: &ControllerState) -> Vec<HistoryEvent> {
    let mut events = Vec::new();
    push_button_changes(previous, current, false, &mut events);
    for index in 0..2 {
        let before = previous.touch[index];
        let after = current.touch[index];
        if before.active && !after.active {
            events.push(make_touch_event(false, before));
        } else if after.active
            && (!before.active
                || before.id != after.id
                || before.x != after.x
                || before.y != after.y)
        {
            events.push(make_touch_event(true, after));
        }
    }
    push_button_changes(previous, current, true, &mut events);
    if previous.l2 != current.l2 {
        events.push(make_event(0x86, current.l2, true));
    }
    if previous.r2 != current.r2 {
        events.push(make_event(0x87, current.r2, true));
    }
    events
}

fn push_button_changes(
    previous: &ControllerState,
    current: &ControllerState,
    pressed_pass: bool,
    events: &mut Vec<HistoryEvent>,
) {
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
    fn dpad_history_codes_match_the_ps5_order() {
        assert_eq!(digital_button_code(DPAD_UP), 0x80);
        assert_eq!(digital_button_code(DPAD_DOWN), 0x81);
        assert_eq!(digital_button_code(DPAD_LEFT), 0x82);
        assert_eq!(digital_button_code(DPAD_RIGHT), 0x83);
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
    fn overlay_home_pulse_is_consumed_after_its_deadline() {
        let state = GameControllerState::new();
        assert!(!state.home_active());
        state.request_home();
        assert!(state.home_active());
        std::thread::sleep(Duration::from_millis(200));
        assert!(!state.home_active());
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

    #[test]
    fn idle_state_golden_bytes_match_chiaki_v12() {
        // marker 0xa0, gyro/accel at rest LE 0x7fff, identity quaternion
        // compressed (largest=w, three fields of 255), sticks BE zero, trailer
        let encoded = encode_feedback_state(&ControllerState::default());
        assert_eq!(
            encoded,
            vec![
                0xa0, 0xff, 0x7f, 0xff, 0x7f, 0xff, 0x7f, 0xff, 0x7f, 0xff, 0x7f, 0xff, 0x7f, 0xfe,
                0xf7, 0xef, 0x1f, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01,
            ]
        );
    }

    #[test]
    fn feedback_state_changed_tracks_sticks_only() {
        let stick = ControllerState {
            left_x: 1200,
            ..Default::default()
        };
        assert!(feedback_state_changed(&ControllerState::default(), &stick));

        let buttons = ControllerState {
            buttons: CROSS | OPTIONS,
            l2: 255,
            ..Default::default()
        };
        assert!(!feedback_state_changed(
            &ControllerState::default(),
            &buttons
        ));

        let mut both = stick;
        both.buttons = CROSS;
        assert!(feedback_state_changed(&ControllerState::default(), &both));
        assert!(
            !feedback_state_changed(&stick, &both),
            "buttons alone do not change the state payload"
        );
    }

    #[test]
    fn motion_alone_does_not_trigger_feedback_state() {
        let previous = ControllerState::default();
        let current = ControllerState {
            gyro: [1.0, 2.0, 3.0],
            accel: [0.1, 0.2, 0.3],
            ..Default::default()
        };
        assert!(!input_changed(&previous, &current));
    }

    #[test]
    fn touch_events_use_the_chiaki_encoding() {
        let previous = ControllerState::default();
        let current = ControllerState {
            touch: [
                TouchPoint {
                    active: true,
                    x: 0x123,
                    y: 0x45,
                    id: 3,
                },
                TouchPoint::default(),
            ],
            ..Default::default()
        };
        let events = diff_buttons(&previous, &current);
        assert_eq!(events.len(), 1);
        assert_eq!(&events[0].buf[..5], &[0xd0, 3, 0x12, 0x30, 0x45]);
    }
}
