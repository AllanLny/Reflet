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

use reflet_core::feedback::{ControllerOutput, ControllerState, GameControllerState, PS, TOUCHPAD};
use reflet_core::input_mapping::merge_state;

use super::hid::parse_hid_report;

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
