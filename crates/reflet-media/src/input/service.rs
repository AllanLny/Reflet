//! Dedicated IOHID controller service.
//!
//! The manager lives on its own CFRunLoop thread. Input reports are parsed once
//! and queued as state transitions, so the stream loop never samples a shared
//! mutex and cannot merge a press/release pair between two video frames.

#![allow(unsafe_code)]

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use core_foundation::array::CFArray;
use core_foundation::base::{CFGetTypeID, TCFType};
use core_foundation::dictionary::CFDictionary;
use core_foundation::number::CFNumber;
use core_foundation::runloop::CFRunLoop;
use core_foundation::string::{CFString, CFStringGetTypeID};
use core_foundation_sys::base::{kCFAllocatorDefault, CFIndex, CFRelease, CFRetain, CFTypeRef};
use core_foundation_sys::runloop::kCFRunLoopDefaultMode;
use core_foundation_sys::string::CFStringRef;
use io_kit_sys::hid::base::IOHIDDeviceRef;
use io_kit_sys::hid::device::{IOHIDDeviceGetProperty, IOHIDDeviceSetReport};
use io_kit_sys::hid::keys::{kIOHIDReportTypeOutput, IOHIDReportType};
use io_kit_sys::hid::manager::{
    kIOHIDManagerOptionNone, IOHIDManagerClose, IOHIDManagerCreate, IOHIDManagerOpen,
    IOHIDManagerRegisterDeviceMatchingCallback, IOHIDManagerRegisterDeviceRemovalCallback,
    IOHIDManagerRegisterInputReportCallback, IOHIDManagerScheduleWithRunLoop,
    IOHIDManagerSetDeviceMatchingMultiple, IOHIDManagerUnscheduleFromRunLoop,
};
use io_kit_sys::hid::usage_tables::{
    kHIDPage_GenericDesktop, kHIDUsage_GD_GamePad, kHIDUsage_GD_Joystick,
    kHIDUsage_GD_MultiAxisController,
};
use io_kit_sys::ret::{kIOReturnSuccess, IOReturn};
use reflet_core::feedback::{self, ControllerOutput, ControllerState};
use reflet_core::stream_controls::{InputControl, InputDeviceInfo};

use super::macos::{device_product, parse_hid_report};

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IOHIDCheckAccess(request_type: u32) -> u32;
    fn IOHIDRequestAccess(request_type: u32) -> bool;
}

const HID_REQUEST_LISTEN_EVENT: u32 = 1;
const HID_ACCESS_GRANTED: u32 = 0;
const HID_ACCESS_DENIED: u32 = 1;
const HID_ACCESS_UNKNOWN: u32 = 2;

/// Human-readable state of the macOS Input Monitoring permission.
pub fn access_status() -> &'static str {
    match unsafe { IOHIDCheckAccess(HID_REQUEST_LISTEN_EVENT) } {
        HID_ACCESS_GRANTED => "granted",
        HID_ACCESS_DENIED => "denied",
        HID_ACCESS_UNKNOWN => "unknown",
        _ => "unknown",
    }
}

fn ensure_access() -> Result<(), String> {
    match unsafe { IOHIDCheckAccess(HID_REQUEST_LISTEN_EVENT) } {
        HID_ACCESS_GRANTED => Ok(()),
        HID_ACCESS_DENIED => Err(
            "Input Monitoring denied; enable Reflet in System Settings > Privacy & Security > Input Monitoring"
                .to_string(),
        ),
        HID_ACCESS_UNKNOWN => {
            if unsafe { IOHIDRequestAccess(HID_REQUEST_LISTEN_EVENT) } {
                Ok(())
            } else {
                Err("Input Monitoring was not granted; enable Reflet in System Settings > Privacy & Security > Input Monitoring".to_string())
            }
        }
        _ => Err("unknown IOHID access state".to_string()),
    }
}

/// Requests Input Monitoring from the frontmost application process.
///
/// Call this at UI startup, before spawning the stream child, so macOS can
/// present the authorization prompt with the correct responsible process.
pub fn request_access() -> Result<(), String> {
    ensure_access()
}

/// One input transition, stamped when the HID report arrived.
#[derive(Clone, Copy, Debug)]
pub struct InputEvent {
    /// Arrival time.
    pub at: Instant,
    /// Complete controller state for this transition.
    pub state: ControllerState,
}

/// One output command for the active DualSense.
#[derive(Clone, Debug)]
pub enum HidCommand {
    /// Apply rumble, trigger effects or pad info.
    Output(ControllerOutput),
}

struct Status {
    name: Mutex<String>,
    transport: Mutex<String>,
    last: Mutex<ControllerState>,
    reports: AtomicU64,
    ignored_reports: AtomicU64,
}

/// Owns the input thread and exposes a lock-free event queue to the session.
pub struct ControllerService {
    events: Receiver<InputEvent>,
    commands: Sender<HidCommand>,
    status: Arc<Status>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl ControllerService {
    /// Opens IOHID on a dedicated run-loop thread.
    pub fn start() -> Result<Self, String> {
        Self::start_with(None)
    }

    /// Opens IOHID and shares the controller picker with the window.
    pub fn start_with(input: Option<InputControl>) -> Result<Self, String> {
        ensure_access()?;
        let (event_tx, event_rx) = mpsc::channel();
        let (command_tx, command_rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::channel();
        let status = Arc::new(Status {
            name: Mutex::new(String::new()),
            transport: Mutex::new(String::new()),
            last: Mutex::new(ControllerState::default()),
            reports: AtomicU64::new(0),
            ignored_reports: AtomicU64::new(0),
        });
        let stop = Arc::new(AtomicBool::new(false));
        let thread_status = Arc::clone(&status);
        let thread_stop = Arc::clone(&stop);
        let handle = std::thread::Builder::new()
            .name("reflet-input".into())
            .spawn(move || {
                run_service(
                    event_tx,
                    command_rx,
                    thread_status,
                    thread_stop,
                    ready_tx,
                    input,
                )
            })
            .map_err(|error| format!("cannot start IOHID thread: {error}"))?;

        match ready_rx.recv_timeout(Duration::from_secs(2)) {
            Ok(Ok(())) => Ok(Self {
                events: event_rx,
                commands: command_tx,
                status,
                stop,
                handle: Some(handle),
            }),
            Ok(Err(error)) => {
                stop.store(true, Ordering::Relaxed);
                let _ = handle.join();
                Err(error)
            }
            Err(error) => {
                stop.store(true, Ordering::Relaxed);
                let _ = handle.join();
                Err(format!("IOHID thread did not start: {error}"))
            }
        }
    }

    /// Drains all transitions received since the last call.
    pub fn take_events(&self) -> Vec<InputEvent> {
        let mut events = Vec::new();
        while let Ok(event) = self.events.try_recv() {
            events.push(event);
        }
        events
    }

    /// Name of the selected controller, if one has been seen.
    pub fn active_name(&self) -> Option<String> {
        self.status
            .name
            .lock()
            .ok()
            .filter(|name| !name.is_empty())
            .map(|name| name.clone())
    }

    /// Transport of the selected controller ("USB", "Bluetooth", ...).
    pub fn active_transport(&self) -> Option<String> {
        self.status
            .transport
            .lock()
            .ok()
            .filter(|transport| !transport.is_empty())
            .map(|transport| transport.clone())
    }

    /// Number of valid input reports received.
    pub fn report_count(&self) -> u64 {
        self.status.reports.load(Ordering::Relaxed)
    }

    /// Number of input reports ignored because they came from a non-active
    /// interface of the controller.
    pub fn ignored_report_count(&self) -> u64 {
        self.status.ignored_reports.load(Ordering::Relaxed)
    }

    /// Sends an output command to the input thread.
    pub fn apply_output(&self, event: ControllerOutput) {
        let _ = self.commands.send(HidCommand::Output(event));
    }
}

impl Drop for ControllerService {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

struct Context {
    tx: Sender<InputEvent>,
    status: Arc<Status>,
    devices: Mutex<Vec<HidDevice>>,
    active: Mutex<Option<HidDevice>>,
    controls: Option<InputControl>,
    /// Requested device already applied; polled to detect picker changes.
    requested_mirror: Mutex<Option<String>>,
    trace: bool,
}

/// One enumerated HID device with its transport, for deterministic selection.
#[derive(Clone)]
struct HidDevice {
    device: IOHIDDeviceRef,
    name: String,
    transport: String,
}

/// Reads the IOKit transport property ("USB", "Bluetooth", "BluetoothLE").
fn device_transport(device: IOHIDDeviceRef) -> Option<String> {
    if device.is_null() {
        return None;
    }
    let key = CFString::new("Transport");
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

/// The DualSense is preferred on USB: Bluetooth adds a report interval of
/// latency. Falls back to the first device when no USB gamepad is present.
fn preferred_device(devices: &[HidDevice]) -> Option<HidDevice> {
    devices
        .iter()
        .find(|entry| entry.transport == "USB")
        .or_else(|| devices.first())
        .cloned()
}

/// Applies the window's controller pick: the requested device when set, the
/// USB pad otherwise. Switching the active device also refreshes the shared
/// picker list so the dropdown reflects reality.
fn update_active(context: &Context) {
    let requested = context
        .controls
        .as_ref()
        .and_then(|controls| controls.requested());
    let selection = {
        let Ok(devices) = context.devices.lock() else {
            return;
        };
        match requested
            .as_ref()
            .and_then(|name| devices.iter().find(|entry| &entry.name == name).cloned())
        {
            Some(entry) => Some(entry),
            None => preferred_device(&devices),
        }
    };
    let switched = {
        let Ok(mut active) = context.active.lock() else {
            return;
        };
        let changed = match (&*active, &selection) {
            (Some(current), Some(next)) => current.device != next.device,
            (None, None) => false,
            _ => true,
        };
        if changed {
            *active = selection.clone();
        }
        changed
    };
    if switched {
        if let Some(entry) = &selection {
            if let Ok(mut name) = context.status.name.lock() {
                *name = entry.name.clone();
            }
            if let Ok(mut transport) = context.status.transport.lock() {
                *transport = entry.transport.clone();
            }
        }
        publish_devices(context);
    }
}

/// Detects a picker change from the window and re-selects the device.
fn poll_requested_device(context: &Context) {
    let Some(controls) = &context.controls else {
        return;
    };
    let requested = controls.requested();
    let applied = context
        .requested_mirror
        .lock()
        .ok()
        .and_then(|slot| slot.clone());
    if requested == applied {
        return;
    }
    if let Ok(mut mirror) = context.requested_mirror.lock() {
        *mirror = requested.clone();
    }
    update_active(context);
}

/// Publishes the device snapshot (name, transport, active) for the window.
fn publish_devices(context: &Context) {
    let Some(controls) = &context.controls else {
        return;
    };
    let Ok(devices) = context.devices.lock() else {
        return;
    };
    let active = context
        .active
        .lock()
        .ok()
        .and_then(|entry| entry.as_ref().map(|entry| entry.device));
    let list = devices
        .iter()
        .map(|entry| InputDeviceInfo {
            name: entry.name.clone(),
            transport: entry.transport.clone(),
            active: active == Some(entry.device),
        })
        .collect();
    drop(devices);
    controls.set_devices(list);
}

/// Whether any gamepad is currently enumerated.
fn device_list_is_empty(context: &Context) -> bool {
    context
        .devices
        .lock()
        .map(|devices| devices.is_empty())
        .unwrap_or(true)
}

fn run_service(
    event_tx: Sender<InputEvent>,
    command_rx: Receiver<HidCommand>,
    status: Arc<Status>,
    stop: Arc<AtomicBool>,
    ready: Sender<Result<(), String>>,
    controls: Option<InputControl>,
) {
    let context = Box::new(Context {
        tx: event_tx,
        status,
        devices: Mutex::new(Vec::new()),
        active: Mutex::new(None),
        requested_mirror: Mutex::new(None),
        controls,
        trace: std::env::var_os("REFLET_STREAM_TRACE").is_some(),
    });
    let context_ptr = (&*context as *const Context as *mut Context).cast::<c_void>();
    let run_loop = CFRunLoop::get_current();

    // Safety: all IOKit objects are created and released on this thread. The
    // callback context points at a Box that outlives the scheduled manager.
    let manager = unsafe {
        let manager = IOHIDManagerCreate(kCFAllocatorDefault, kIOHIDManagerOptionNone);
        if manager.is_null() {
            let _ = ready.send(Err("IOHIDManagerCreate failed".to_string()));
            return;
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
                    CFString::new("PrimaryUsagePage"),
                    CFNumber::from(kHIDPage_GenericDesktop as i32),
                ),
                (CFString::new("PrimaryUsage"), CFNumber::from(usage as i32)),
            ])
        })
        .collect();
        let matching = CFArray::from_CFTypes(&dictionaries);
        IOHIDManagerSetDeviceMatchingMultiple(manager, matching.as_concrete_TypeRef());
        IOHIDManagerRegisterInputReportCallback(manager, Some(input_report), context_ptr);
        IOHIDManagerRegisterDeviceMatchingCallback(manager, Some(device_added), context_ptr);
        IOHIDManagerRegisterDeviceRemovalCallback(manager, Some(device_removed), context_ptr);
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
            let _ = ready.send(Err(
                "IOHIDManagerOpen failed (permission or device access)".to_string()
            ));
            return;
        }
        manager
    };

    let _ = ready.send(Ok(()));
    while !stop.load(Ordering::Relaxed) {
        unsafe {
            CFRunLoop::run_in_mode(kCFRunLoopDefaultMode, Duration::from_millis(10), true);
        }
        while let Ok(command) = command_rx.try_recv() {
            apply_command(&context, command);
        }
        poll_requested_device(&context);
    }

    unsafe {
        IOHIDManagerUnscheduleFromRunLoop(
            manager,
            run_loop.as_concrete_TypeRef(),
            kCFRunLoopDefaultMode,
        );
        IOHIDManagerClose(manager, kIOHIDManagerOptionNone);
        CFRelease(manager as CFTypeRef);
    }
}

fn apply_command(context: &Context, command: HidCommand) {
    let HidCommand::Output(event) = command;
    if std::env::var_os("REFLET_HID_OUTPUT").is_none() {
        return;
    }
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
    let Ok(active) = context.active.lock() else {
        return;
    };
    let Some(entry) = active.as_ref() else {
        return;
    };
    let device = entry.device;
    let mut packet = [0_u8; 48];
    packet[0] = 0x02;
    packet[1..].copy_from_slice(&state);
    let result = unsafe {
        IOHIDDeviceSetReport(
            device,
            kIOHIDReportTypeOutput,
            0x02,
            packet.as_ptr(),
            packet.len() as CFIndex,
        )
    };
    if result != kIOReturnSuccess && context.trace {
        eprintln!("hid: DualSense output report failed: {result}");
    }
}

unsafe extern "C" fn device_added(
    context: *mut c_void,
    _result: IOReturn,
    _sender: *mut c_void,
    device: IOHIDDeviceRef,
) {
    if context.is_null() || device.is_null() {
        return;
    }
    let context = &*(context as *const Context);
    let transport = device_transport(device).unwrap_or_else(|| "unknown".to_string());
    let name = device_product(device).unwrap_or_else(|| "Gamepad".to_string());
    let entry = HidDevice {
        device,
        name: name.clone(),
        transport,
    };
    unsafe { CFRetain(device as CFTypeRef) };
    if let Ok(mut devices) = context.devices.lock() {
        if devices.len() >= 8 {
            unsafe { CFRelease(device as CFTypeRef) };
            return;
        }
        devices.push(entry);
        drop(devices);
    } else {
        unsafe { CFRelease(device as CFTypeRef) };
        return;
    }
    eprintln!("hid: controller connected: {name}");
    update_active(context);
}

unsafe extern "C" fn device_removed(
    context: *mut c_void,
    _result: IOReturn,
    _sender: *mut c_void,
    device: IOHIDDeviceRef,
) {
    if context.is_null() || device.is_null() {
        return;
    }
    let context = &*(context as *const Context);
    let mut removed_active = false;
    if let Ok(mut devices) = context.devices.lock() {
        if let Some(index) = devices.iter().position(|entry| entry.device == device) {
            devices.remove(index);
            unsafe { CFRelease(device as CFTypeRef) };
        }
        if let Ok(active) = context.active.lock() {
            removed_active = active.as_ref().is_some_and(|entry| entry.device == device);
        }
        drop(devices);
    }
    update_active(context);
    if !removed_active {
        return;
    }
    if !device_list_is_empty(context) {
        if let Ok(mut last) = context.status.last.lock() {
            if *last != ControllerState::default() {
                *last = ControllerState::default();
                let _ = context.tx.send(InputEvent {
                    at: Instant::now(),
                    state: ControllerState::default(),
                });
            }
        }
        return;
    }
    if let Ok(mut name) = context.status.name.lock() {
        name.clear();
    }
    if let Ok(mut last) = context.status.last.lock() {
        if *last != ControllerState::default() {
            *last = ControllerState::default();
            let _ = context.tx.send(InputEvent {
                at: Instant::now(),
                state: ControllerState::default(),
            });
            if context.trace {
                eprintln!("hid: controller removed, sent neutral state");
            }
        }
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
    let context = &*(context as *const Context);
    let active = context
        .active
        .lock()
        .ok()
        .and_then(|active| active.as_ref().map(|entry| entry.device));
    if active != Some(sender as IOHIDDeviceRef) {
        let ignored = context
            .status
            .ignored_reports
            .fetch_add(1, Ordering::Relaxed)
            + 1;
        if context.trace && ignored % 1024 == 1 {
            eprintln!("hid: report ignored from a non-active interface (total {ignored})");
        }
        return;
    }
    let bytes = std::slice::from_raw_parts(report, report_length as usize);
    let Some(state) = parse_hid_report(bytes, report_id) else {
        return;
    };
    context.status.reports.fetch_add(1, Ordering::Relaxed);
    if let Ok(mut last) = context.status.last.lock() {
        if !feedback::input_changed(&last, &state) && last.touch == state.touch {
            return;
        }
        if context.trace {
            let end = bytes.len().min(16);
            eprintln!(
                "hid: report id={report_id:#x} len={report_length} raw={:02x?} state={state:?}",
                &bytes[..end]
            );
        } else if last.buttons != state.buttons || last.l2 != state.l2 || last.r2 != state.r2 {
            eprintln!(
                "input: buttons={:#x} l2={} r2={}",
                state.buttons, state.l2, state.r2
            );
        }
        *last = state;
    }
    let _ = context.tx.send(InputEvent {
        at: Instant::now(),
        state,
    });
    if context.trace {
        if let Ok(mut name) = context.status.name.lock() {
            if name.is_empty() {
                if let Some(product) = device_product(sender as IOHIDDeviceRef) {
                    *name = product;
                }
            }
        }
    }
}
