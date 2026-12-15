//! macOS gamepad backend: direct IOHID input reports.
//!
//! The official Remote Play app reads the DualSense through IOHID rather than
//! the higher-level GameController framework. USB reports use ID `0x01`,
//! Bluetooth reports use `0x31` with one extra prefix byte.
//!
//! The manager is scheduled on the main run loop, so report callbacks fire on
//! the main thread while the session thread polls the shared state. The input
//! reports are the same bytes the console expects; sticks are already in the
//! raw DualSense convention (Y negative is up), so no axis inversion is applied.

// IOKit has no safe Rust bindings; every unsafe call is contained in this
// platform backend, and the callback context is owned for the manager's life.
#![allow(unsafe_code)]

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Instant;

use core_foundation::array::CFArray;
use core_foundation::base::TCFType;
use core_foundation::dictionary::CFDictionary;
use core_foundation::number::CFNumber;
use core_foundation::runloop::CFRunLoop;
use core_foundation::string::CFString;
use core_foundation_sys::base::{
    kCFAllocatorDefault, CFGetTypeID, CFIndex, CFRelease, CFRetain, CFTypeRef,
};
use core_foundation_sys::runloop::kCFRunLoopDefaultMode;
use core_foundation_sys::string::{CFStringGetTypeID, CFStringRef};
use io_kit_sys::hid::base::IOHIDDeviceRef;
use io_kit_sys::hid::device::{IOHIDDeviceGetProperty, IOHIDDeviceSetReport};
use io_kit_sys::hid::keys::{kIOHIDReportTypeOutput, IOHIDReportType};
use io_kit_sys::hid::manager::{
    kIOHIDManagerOptionNone, IOHIDManagerClose, IOHIDManagerCreate, IOHIDManagerOpen,
    IOHIDManagerRef, IOHIDManagerRegisterDeviceMatchingCallback,
    IOHIDManagerRegisterInputReportCallback, IOHIDManagerScheduleWithRunLoop,
    IOHIDManagerSetDeviceMatchingMultiple, IOHIDManagerUnscheduleFromRunLoop,
};
use io_kit_sys::hid::usage_tables::{
    kHIDPage_GenericDesktop, kHIDUsage_GD_GamePad, kHIDUsage_GD_Joystick,
    kHIDUsage_GD_MultiAxisController,
};
use io_kit_sys::ret::{kIOReturnSuccess, IOReturn};

use reflet_core::feedback::{
    ControllerOutput, ControllerState, TouchPoint, CROSS, DPAD_DOWN, DPAD_LEFT, DPAD_RIGHT,
    DPAD_UP, L1, L2, L3, MOON, OPTIONS, PS, PYRAMID, R1, R2, R3, SHARE, TOUCHPAD,
};
use reflet_core::input_mapping::{
    apply_deadzone, axis_to_int16, merge_state, STICK_DEADZONE, TRIGGER_THRESHOLD,
};

use reflet_core::feedback::GameControllerState;

struct HidContext {
    state: Mutex<ControllerState>,
    name: Mutex<String>,
    devices: Mutex<Vec<IOHIDDeviceRef>>,
    reports: AtomicBool,
    trace: bool,
    last_logged: Mutex<ControllerState>,
}

impl HidContext {
    fn new() -> Self {
        Self {
            state: Mutex::new(ControllerState::default()),
            name: Mutex::new(String::new()),
            devices: Mutex::new(Vec::new()),
            reports: AtomicBool::new(false),
            trace: std::env::var_os("REFLET_STREAM_TRACE").is_some(),
            last_logged: Mutex::new(ControllerState::default()),
        }
    }

    fn set_name(&self, name: String) {
        if let Ok(mut current) = self.name.lock() {
            if current.is_empty() {
                *current = name;
            }
        }
    }
}

impl Drop for HidContext {
    fn drop(&mut self) {
        if let Ok(devices) = self.devices.lock() {
            for device in devices.iter() {
                unsafe { CFRelease(*device as CFTypeRef) };
            }
        }
    }
}

/// IOHID-backed gamepad reader.
struct HidGamepad {
    manager: IOHIDManagerRef,
    context: Box<HidContext>,
}

impl HidGamepad {
    /// Creates the IOHID manager and starts receiving input reports.
    ///
    /// Returns `None` when IOKit cannot create or open the manager. A missing
    /// controller is not an error: the manager keeps waiting for one.
    pub fn new() -> Option<Self> {
        let mut context = Box::new(HidContext::new());
        let context_ptr = (&mut *context as *mut HidContext).cast::<c_void>();

        // Safety: all IOKit calls use valid objects created here. The callback
        // context points at the stable heap allocation owned by `context`.
        unsafe {
            let manager = IOHIDManagerCreate(kCFAllocatorDefault, kIOHIDManagerOptionNone);
            if manager.is_null() {
                return None;
            }

            let dictionaries: Vec<CFDictionary<CFString, CFNumber>> = [
                kHIDUsage_GD_GamePad,
                kHIDUsage_GD_Joystick,
                kHIDUsage_GD_MultiAxisController,
            ]
            .into_iter()
            .map(|usage| {
                CFDictionary::from_CFType_pairs(&[
                    (
                        CFString::new("DeviceUsagePage"),
                        CFNumber::from(kHIDPage_GenericDesktop as i32),
                    ),
                    (CFString::new("DeviceUsage"), CFNumber::from(usage as i32)),
                ])
            })
            .collect();
            let matching = CFArray::from_CFTypes(&dictionaries);
            IOHIDManagerSetDeviceMatchingMultiple(manager, matching.as_concrete_TypeRef());
            IOHIDManagerRegisterInputReportCallback(manager, Some(input_report), context_ptr);
            IOHIDManagerRegisterDeviceMatchingCallback(manager, Some(device_added), context_ptr);

            let run_loop = CFRunLoop::get_main();
            IOHIDManagerScheduleWithRunLoop(
                manager,
                run_loop.as_concrete_TypeRef(),
                kCFRunLoopDefaultMode,
            );

            if IOHIDManagerOpen(manager, kIOHIDManagerOptionNone) != kIOReturnSuccess {
                IOHIDManagerUnscheduleFromRunLoop(
                    manager,
                    run_loop.as_concrete_TypeRef(),
                    kCFRunLoopDefaultMode,
                );
                IOHIDManagerClose(manager, kIOHIDManagerOptionNone);
                CFRelease(manager as CFTypeRef);
                return None;
            }

            Some(Self { manager, context })
        }
    }

    /// Name of the active pad, for logs.
    fn active_name(&self) -> Option<String> {
        self.context
            .name
            .lock()
            .ok()
            .filter(|name| !name.is_empty())
            .map(|name| name.clone())
    }

    /// Returns the latest state pushed by the input report callback.
    pub fn poll(&mut self) -> ControllerState {
        self.context
            .state
            .lock()
            .map(|state| *state)
            .unwrap_or_default()
    }

    /// Whether IOHID has delivered at least one valid report.
    pub fn has_report(&self) -> bool {
        self.context.reports.load(Ordering::Relaxed)
    }

    /// Applies a console output event to the connected DualSense.
    pub fn apply_output(&mut self, event: ControllerOutput) {
        let mut state = [0_u8; 47];
        match event {
            ControllerOutput::Rumble { left, right } => {
                state[0] |= 0x03;
                state[1] |= 0x40;
                state[2] = right;
                state[3] = left;
            }
            ControllerOutput::TriggerEffects {
                type_left,
                left,
                type_right,
                right,
            } => {
                state[0] |= 0x0c;
                state[1] |= 0x40;
                state[10] = type_right;
                state[11..21].copy_from_slice(&right);
                state[21] = type_left;
                state[22..32].copy_from_slice(&left);
            }
            ControllerOutput::PadInfo {
                led,
                haptic_intensity,
                trigger_intensity,
                ..
            } => {
                state[1] |= 0x04;
                state[36] = haptic_intensity.max(trigger_intensity);
                state[44..47].copy_from_slice(&led);
            }
        }
        self.send_dualsense_state(&state);
    }

    fn send_dualsense_state(&self, state: &[u8; 47]) {
        // Output reports are opt-in until the DualSense report layout is
        // validated on real hardware; a malformed report can disturb input.
        if std::env::var_os("REFLET_HID_OUTPUT").is_none() {
            return;
        }
        let Ok(devices) = self.context.devices.lock() else {
            return;
        };
        let mut packet = [0_u8; 48];
        packet[0] = 0x02;
        packet[1..].copy_from_slice(state);
        for &device in devices.iter() {
            let name = device_product(device).unwrap_or_default();
            if !name.to_ascii_lowercase().contains("dualsense") {
                continue;
            }
            let result = unsafe {
                IOHIDDeviceSetReport(
                    device,
                    kIOHIDReportTypeOutput,
                    0x02,
                    packet.as_ptr(),
                    packet.len() as CFIndex,
                )
            };
            if result != kIOReturnSuccess && self.context.trace {
                eprintln!("hid: DualSense output report failed: {result}");
            }
        }
    }
}

impl Drop for HidGamepad {
    fn drop(&mut self) {
        // Safety: `manager` is an open manager created by `new`, and the
        // context outlives the manager until after it is closed.
        unsafe {
            let run_loop = CFRunLoop::get_main();
            IOHIDManagerUnscheduleFromRunLoop(
                self.manager,
                run_loop.as_concrete_TypeRef(),
                kCFRunLoopDefaultMode,
            );
            IOHIDManagerClose(self.manager, kIOHIDManagerOptionNone);
            CFRelease(self.manager as CFTypeRef);
        }
    }
}

/// Live gamepad reader.
///
/// IOHID provides the DualSense-specific bits (touchpad, PS); gilrs is merged
/// in so a report-layout mismatch or an idle IOHID manager cannot leave the
/// console without input.
pub struct GamepadInput {
    gamecontroller: Option<GameControllerState>,
    hid: Option<HidGamepad>,
    fallback: Option<super::GilrsGamepadInput>,
    trace: bool,
    last_logged: ControllerState,
    last_probe: Instant,
}

impl GamepadInput {
    /// Opens the HID/gilrs path and consumes GameController state when the
    /// stream window main loop provides it.
    pub fn new(gamecontroller: Option<GameControllerState>) -> Option<Self> {
        let hid = HidGamepad::new();
        let fallback = super::GilrsGamepadInput::new();
        if gamecontroller.is_none() && hid.is_none() && fallback.is_none() {
            return None;
        }
        Some(Self {
            gamecontroller,
            hid,
            fallback,
            trace: std::env::var_os("REFLET_STREAM_TRACE").is_some(),
            last_logged: ControllerState::default(),
            last_probe: Instant::now(),
        })
    }

    /// Name of the active pad, for logs.
    pub fn active_name(&self) -> Option<String> {
        self.gamecontroller
            .as_ref()
            .and_then(GameControllerState::name)
            .or_else(|| self.hid.as_ref().and_then(HidGamepad::active_name))
            .or_else(|| self.fallback.as_ref().and_then(|pad| pad.active_name()))
    }

    /// Applies a console output event (rumble, triggers, pad info).
    pub fn apply_output(&mut self, event: ControllerOutput) {
        if let Some(hid) = &mut self.hid {
            hid.apply_output(event);
        }
    }

    /// Polls the GameController/IOHID/gilrs backends.
    pub fn poll(&mut self) -> ControllerState {
        let hid_state = self.hid.as_mut().map(HidGamepad::poll).unwrap_or_default();
        let gilrs_state = self
            .fallback
            .as_mut()
            .map(|pad| pad.poll())
            .unwrap_or_default();
        let gamecontroller_state = self
            .gamecontroller
            .as_ref()
            .filter(|state| state.connected())
            .map(GameControllerState::state);

        let hid_has_report = self.hid.as_ref().is_some_and(HidGamepad::has_report);
        let used_gamecontroller = !hid_has_report && gamecontroller_state.is_some();
        let mut state = if hid_has_report {
            // The raw DualSense report is the only source that carries buttons
            // and sticks on macOS; GameController can report a connected
            // controller with an all-zero state.
            let mut state = hid_state;
            if let Some(controller) = gamecontroller_state {
                state.buttons |= controller.buttons & PS;
            }
            state
        } else if let Some(mut state) = gamecontroller_state {
            state.gyro = hid_state.gyro;
            state.accel = hid_state.accel;
            state.orientation = hid_state.orientation;
            state.touch = hid_state.touch;
            state.buttons |= hid_state.buttons & TOUCHPAD;
            state
        } else {
            let mut state = hid_state;
            merge_state(&mut state, &gilrs_state);
            state
        };

        // Do not gate the first report: a button or trigger already held when
        // the stream starts must reach the console immediately.
        if self
            .gamecontroller
            .as_ref()
            .is_some_and(GameControllerState::home_active)
        {
            state.buttons |= PS;
        }

        if self.trace && self.last_probe.elapsed().as_secs() >= 1 {
            eprintln!(
                "input: probe hid={hid_state:?} gc={gamecontroller_state:?} gilrs={gilrs_state:?} source={} name={:?}",
                if used_gamecontroller {
                    "gamecontroller"
                } else if hid_has_report {
                    "iohid"
                } else {
                    "fallback"
                },
                self.active_name()
            );
            self.last_probe = Instant::now();
        }

        if self.trace
            && (state.buttons != self.last_logged.buttons
                || state.l2 != self.last_logged.l2
                || state.r2 != self.last_logged.r2)
        {
            eprintln!(
                "input: change source={} hid={hid_state:?} gilrs={gilrs_state:?} merged={state:?}",
                if used_gamecontroller {
                    "gamecontroller"
                } else if hid_has_report {
                    "iohid"
                } else {
                    "fallback"
                }
            );
            self.last_logged = state;
        }
        state
    }
}

unsafe extern "C" fn device_added(
    context: *mut c_void,
    _result: IOReturn,
    _sender: *mut c_void,
    device: IOHIDDeviceRef,
) {
    if context.is_null() {
        return;
    }
    let context = &*(context as *const HidContext);
    if !device.is_null() {
        unsafe { CFRetain(device as CFTypeRef) };
        if let Ok(mut devices) = context.devices.lock() {
            if devices.len() < 8 {
                devices.push(device);
            } else {
                unsafe { CFRelease(device as CFTypeRef) };
            }
        }
    }
    if let Some(name) = device_product(device) {
        context.set_name(name);
    }
}

unsafe extern "C" fn input_report(
    context: *mut c_void,
    result: IOReturn,
    sender: *mut c_void,
    _report_type: IOHIDReportType,
    report_id: u32,
    report: *mut u8,
    report_length: CFIndex,
) {
    if context.is_null() || result != kIOReturnSuccess || report.is_null() || report_length < 12 {
        return;
    }
    let context = &*(context as *const HidContext);
    let bytes = std::slice::from_raw_parts(report, report_length as usize);
    if let Some(state) = parse_hid_report(bytes, report_id) {
        if context.trace {
            let changed = context
                .last_logged
                .lock()
                .map(|last| {
                    last.buttons != state.buttons || last.l2 != state.l2 || last.r2 != state.r2
                })
                .unwrap_or(false);
            if changed {
                let end = bytes.len().min(16);
                eprintln!(
                    "hid: id={report_id:#x} len={report_length} raw={:02x?} state={state:?}",
                    &bytes[..end]
                );
                if let Ok(mut last) = context.last_logged.lock() {
                    *last = state;
                }
            }
        }
        if let Ok(mut current) = context.state.lock() {
            *current = state;
        }
        context.reports.store(true, Ordering::Relaxed);
    }
    if context
        .name
        .lock()
        .map(|name| name.is_empty())
        .unwrap_or(false)
    {
        if let Some(name) = device_product(sender as IOHIDDeviceRef) {
            context.set_name(name);
        }
    }
}

pub(crate) fn device_product(device: IOHIDDeviceRef) -> Option<String> {
    if device.is_null() {
        return None;
    }
    let key = CFString::new("Product");
    // Safety: `device` comes from IOKit and stays valid for the callback; the
    // returned property is a borrowed Core Foundation object.
    unsafe {
        let value = IOHIDDeviceGetProperty(device, key.as_concrete_TypeRef());
        if value.is_null() || CFGetTypeID(value) != CFStringGetTypeID() {
            return None;
        }
        Some(CFString::wrap_under_get_rule(value as CFStringRef).to_string())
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
}
