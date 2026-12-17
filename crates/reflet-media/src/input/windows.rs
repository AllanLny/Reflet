//! Windows HID gamepad service.
//!
//! Windows.Gaming.Input (used by gilrs) does not expose the DualSense on
//! desktop, so this backend reads the Sony HID gamepad interface directly
//! through hidapi, the same raw reports the macOS IOHID backend consumes.
//! gilrs stays available as a fallback for controllers exposed through WGI.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use hidapi::{BusType, DeviceInfo, HidApi, HidDevice};
use reflet_core::feedback::{ControllerOutput, ControllerState};
use reflet_core::stream_controls::{InputControl, InputDeviceInfo};

use super::hid::{parse_hid_report, ControllerStateTracker};
use super::GilrsGamepadInput;

const REFRESH_INTERVAL: Duration = Duration::from_millis(500);
const READ_TIMEOUT_MS: i32 = 4;
const SERVICE_CYCLE: Duration = Duration::from_millis(4);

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
enum HidCommand {
    Output(ControllerOutput),
}

struct Status {
    name: Mutex<String>,
    transport: Mutex<String>,
    tracker: Mutex<ControllerStateTracker>,
    reports: AtomicU64,
}

impl Status {
    fn new() -> Self {
        Self {
            name: Mutex::new(String::new()),
            transport: Mutex::new(String::new()),
            tracker: Mutex::new(ControllerStateTracker::new()),
            reports: AtomicU64::new(0),
        }
    }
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
    /// Starts the HID reader thread.
    pub fn start() -> Result<Self, String> {
        Self::start_with(None)
    }

    /// Starts the HID reader thread and shares the controller picker with the
    /// stream window.
    pub fn start_with(input: Option<InputControl>) -> Result<Self, String> {
        let (event_tx, event_rx) = mpsc::channel();
        let (command_tx, command_rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::channel();
        let status = Arc::new(Status::new());
        let stop = Arc::new(AtomicBool::new(false));
        let thread_status = Arc::clone(&status);
        let thread_stop = Arc::clone(&stop);
        let handle = std::thread::Builder::new()
            .name("reflet-input-win".into())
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
            .map_err(|error| format!("cannot start the HID input thread: {error}"))?;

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
                Err(format!("HID input thread did not start: {error}"))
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
        0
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

/// Pure description of one HID interface, decoupled from hidapi for tests.
#[derive(Clone, Debug, PartialEq, Eq)]
struct HidDescriptor {
    path: Vec<u8>,
    vendor_id: u16,
    usage_page: u16,
    usage: u16,
    name: String,
    transport: String,
    usb: bool,
}

impl HidDescriptor {
    fn from_info(info: &DeviceInfo) -> Self {
        let bus = info.bus_type();
        Self {
            path: info.path().to_bytes_with_nul().to_vec(),
            vendor_id: info.vendor_id(),
            usage_page: info.usage_page(),
            usage: info.usage(),
            name: info
                .product_string()
                .filter(|name| !name.is_empty())
                .unwrap_or("Gamepad")
                .to_string(),
            transport: transport_name(bus).to_string(),
            usb: matches!(bus, BusType::Usb),
        }
    }

    fn is_sony_gamepad(&self) -> bool {
        if self.usage_page != 0x01 || !matches!(self.usage, 0x04 | 0x05 | 0x08) {
            return false;
        }
        let name = self.name.to_ascii_lowercase();
        self.vendor_id == 0x054c
            || name.contains("dualsense")
            || name.contains("dualshock")
            || name.contains("playstation")
    }
}

fn transport_name(bus: BusType) -> &'static str {
    match bus {
        BusType::Usb => "USB",
        BusType::Bluetooth => "Bluetooth",
        _ => "HID",
    }
}

fn candidate_devices(devices: &[HidDescriptor], requested: Option<&str>) -> Vec<HidDescriptor> {
    let mut candidates: Vec<HidDescriptor> = devices
        .iter()
        .filter(|descriptor| descriptor.is_sony_gamepad())
        .filter(|descriptor| requested.is_none_or(|requested| descriptor.name == requested))
        .cloned()
        .collect();
    candidates.sort_by_key(|descriptor| !descriptor.usb);
    candidates
}

#[cfg(test)]
fn select_device(devices: &[HidDescriptor], requested: Option<&str>) -> Option<HidDescriptor> {
    candidate_devices(devices, requested).into_iter().next()
}

trait HidConnection {
    fn read_timeout(&mut self, buffer: &mut [u8], timeout_ms: i32) -> Result<usize, String>;
    fn write(&self, data: &[u8]) -> Result<usize, String>;
}

trait HidBackend {
    fn refresh(&mut self);
    fn devices(&self) -> Vec<HidDescriptor>;
    fn open(&self, descriptor: &HidDescriptor) -> Result<Box<dyn HidConnection>, String>;
}

struct HidApiConnection(HidDevice);

impl HidConnection for HidApiConnection {
    fn read_timeout(&mut self, buffer: &mut [u8], timeout_ms: i32) -> Result<usize, String> {
        self.0
            .read_timeout(buffer, timeout_ms)
            .map_err(|error| error.to_string())
    }

    fn write(&self, data: &[u8]) -> Result<usize, String> {
        self.0.write(data).map_err(|error| error.to_string())
    }
}

struct HidApiBackend {
    api: HidApi,
}

impl HidBackend for HidApiBackend {
    fn refresh(&mut self) {
        let _ = self.api.refresh_devices();
    }

    fn devices(&self) -> Vec<HidDescriptor> {
        self.api
            .device_list()
            .map(HidDescriptor::from_info)
            .collect()
    }

    fn open(&self, descriptor: &HidDescriptor) -> Result<Box<dyn HidConnection>, String> {
        let info = self
            .api
            .device_list()
            .find(|info| info.path().to_bytes_with_nul() == descriptor.path.as_slice())
            .ok_or_else(|| "device disappeared".to_string())?;
        let device = info
            .open_device(&self.api)
            .map_err(|error| error.to_string())?;
        Ok(Box::new(HidApiConnection(device)))
    }
}

fn open_from_backend(
    backend: &dyn HidBackend,
    requested: Option<&str>,
) -> Option<(Box<dyn HidConnection>, HidDescriptor)> {
    let devices = backend.devices();
    for descriptor in candidate_devices(&devices, requested) {
        match backend.open(&descriptor) {
            Ok(connection) => return Some((connection, descriptor)),
            Err(error) => eprintln!("hid: cannot open {}: {error}", descriptor.name),
        }
    }
    None
}

fn publish_devices(
    backend: Option<&dyn HidBackend>,
    controls: Option<&InputControl>,
    active_name: &str,
    fallback_name: Option<&str>,
) {
    let Some(controls) = controls else {
        return;
    };
    let mut devices: Vec<InputDeviceInfo> = backend
        .map(|backend| backend.devices())
        .unwrap_or_default()
        .iter()
        .filter(|descriptor| descriptor.is_sony_gamepad())
        .map(|descriptor| InputDeviceInfo {
            active: descriptor.name == active_name,
            transport: descriptor.transport.clone(),
            name: descriptor.name.clone(),
        })
        .collect();
    if devices.is_empty() {
        if let Some(name) = fallback_name {
            devices.push(InputDeviceInfo {
                name: name.to_string(),
                transport: "WGI".to_string(),
                active: true,
            });
        }
    }
    controls.set_devices(devices);
}

fn set_status(status: &Status, name: &str, transport: &str) {
    if let Ok(mut slot) = status.name.lock() {
        *slot = name.to_string();
    }
    if let Ok(mut slot) = status.transport.lock() {
        *slot = transport.to_string();
    }
}

struct ServiceContext {
    tx: Sender<InputEvent>,
    trace: bool,
}

fn send_if_changed(context: &ServiceContext, status: &Status, state: ControllerState) -> bool {
    let changed = {
        let Ok(mut tracker) = status.tracker.lock() else {
            return false;
        };
        let previous = tracker.last();
        if !tracker.update(state) {
            return false;
        }
        let buttons_changed =
            previous.buttons != state.buttons || previous.l2 != state.l2 || previous.r2 != state.r2;
        if context.trace || buttons_changed {
            if context.trace {
                eprintln!("input: {state:?}");
            } else {
                eprintln!(
                    "input: buttons={:#x} l2={} r2={}",
                    state.buttons, state.l2, state.r2
                );
            }
        }
        true
    };
    if changed {
        let _ = context.tx.send(InputEvent {
            at: Instant::now(),
            state,
        });
    }
    changed
}

fn send_neutral_if_needed(context: &ServiceContext, status: &Status) {
    let neutral = {
        let Ok(mut tracker) = status.tracker.lock() else {
            return;
        };
        tracker.neutral_if_needed()
    };
    if let Some(state) = neutral {
        let _ = context.tx.send(InputEvent {
            at: Instant::now(),
            state,
        });
    }
}

#[derive(Clone, Copy)]
struct ServiceTiming {
    refresh_interval: Duration,
    read_timeout_ms: i32,
    idle_cycle: Duration,
}

const DEFAULT_TIMING: ServiceTiming = ServiceTiming {
    refresh_interval: REFRESH_INTERVAL,
    read_timeout_ms: READ_TIMEOUT_MS,
    idle_cycle: SERVICE_CYCLE,
};

struct ServiceEnv<'a> {
    context: &'a ServiceContext,
    status: &'a Status,
    stop: &'a AtomicBool,
    controls: Option<InputControl>,
    ready: Option<Sender<Result<(), String>>>,
    timing: ServiceTiming,
}

fn run_service(
    event_tx: Sender<InputEvent>,
    command_rx: Receiver<HidCommand>,
    status: Arc<Status>,
    stop: Arc<AtomicBool>,
    ready: Sender<Result<(), String>>,
    controls: Option<InputControl>,
) {
    let context = ServiceContext {
        tx: event_tx,
        trace: std::env::var_os("REFLET_STREAM_TRACE").is_some(),
    };
    let mut backend: Option<Box<dyn HidBackend>> = match HidApi::new() {
        Ok(api) => Some(Box::new(HidApiBackend { api })),
        Err(error) => {
            eprintln!("hid: hidapi unavailable: {error}");
            None
        }
    };
    run_service_loop(
        &mut backend,
        command_rx,
        ServiceEnv {
            context: &context,
            status: &status,
            stop: &stop,
            controls,
            ready: Some(ready),
            timing: DEFAULT_TIMING,
        },
    );
}

fn run_service_loop(
    backend: &mut Option<Box<dyn HidBackend>>,
    command_rx: Receiver<HidCommand>,
    env: ServiceEnv<'_>,
) {
    let ServiceEnv {
        context,
        status,
        stop,
        controls,
        ready,
        timing,
    } = env;
    let mut fallback = GilrsGamepadInput::new();
    let mut connection: Option<Box<dyn HidConnection>> = None;
    let mut connection_transport = String::new();
    let mut requested_mirror: Option<String> = controls.as_ref().and_then(|c| c.requested());

    let opened = if let Some(backend_ref) = backend.as_mut() {
        backend_ref.refresh();
        open_from_backend(backend_ref.as_ref(), requested_mirror.as_deref())
    } else {
        None
    };
    if let Some((opened_connection, descriptor)) = opened {
        eprintln!("hid: controller connected: {}", descriptor.name);
        connection_transport = descriptor.transport.clone();
        set_status(status, &descriptor.name, &descriptor.transport);
        connection = Some(opened_connection);
        publish_devices(
            backend.as_deref(),
            controls.as_ref(),
            &descriptor.name,
            None,
        );
    }
    let mut last_scan = Instant::now();
    let mut last_open_attempt = Instant::now();
    if let Some(ready) = ready {
        let _ = ready.send(Ok(()));
    }

    while !stop.load(Ordering::Relaxed) {
        while let Ok(HidCommand::Output(event)) = command_rx.try_recv() {
            send_output_packet(
                connection.as_deref(),
                &connection_transport,
                &event,
                std::env::var_os("REFLET_HID_OUTPUT").is_some(),
                context.trace,
            );
        }

        let requested = controls.as_ref().and_then(|controls| controls.requested());
        if requested != requested_mirror {
            requested_mirror = requested;
            if let Some(name) = requested_mirror.as_deref() {
                let active_matches = status
                    .name
                    .lock()
                    .map(|active| active.as_str() == name)
                    .unwrap_or(false);
                if !active_matches {
                    connection = None;
                    connection_transport.clear();
                    set_status(status, "", "");
                    last_open_attempt = Instant::now() - timing.refresh_interval;
                }
            }
        }

        if last_scan.elapsed() >= timing.refresh_interval {
            last_scan = Instant::now();
            if let Some(backend_ref) = backend.as_mut() {
                backend_ref.refresh();
            }
            let fallback_active = fallback.as_ref().and_then(GilrsGamepadInput::active_name);
            let active = status
                .name
                .lock()
                .map(|name| name.clone())
                .unwrap_or_default();
            publish_devices(
                backend.as_deref(),
                controls.as_ref(),
                &active,
                fallback_active.as_deref(),
            );
        }

        let mut disconnect = false;
        if let Some(open) = connection.as_mut() {
            let mut buffer = [0_u8; 128];
            match open.read_timeout(&mut buffer, timing.read_timeout_ms) {
                Ok(0) => {}
                Ok(size) => {
                    if let Some(state) = parse_hid_report(&buffer[..size], 0) {
                        status.reports.fetch_add(1, Ordering::Relaxed);
                        send_if_changed(context, status, state);
                    }
                }
                Err(error) => {
                    eprintln!("hid: controller disconnected: {error}");
                    disconnect = true;
                }
            }
        }
        if disconnect {
            send_neutral_if_needed(context, status);
            connection = None;
            connection_transport.clear();
            set_status(status, "", "");
            last_scan = Instant::now() - timing.refresh_interval;
            last_open_attempt = Instant::now() - timing.refresh_interval;
        }

        if connection.is_none() && last_open_attempt.elapsed() >= timing.refresh_interval {
            last_open_attempt = Instant::now();
            let opened = if let Some(backend_ref) = backend.as_mut() {
                open_from_backend(backend_ref.as_ref(), requested_mirror.as_deref())
            } else {
                None
            };
            if let Some((opened_connection, descriptor)) = opened {
                eprintln!("hid: controller connected: {}", descriptor.name);
                connection_transport = descriptor.transport.clone();
                set_status(status, &descriptor.name, &descriptor.transport);
                connection = Some(opened_connection);
                publish_devices(
                    backend.as_deref(),
                    controls.as_ref(),
                    &descriptor.name,
                    None,
                );
            }
        }

        if connection.is_none() {
            let mut fallback_name_changed = false;
            if let Some(fallback_pad) = fallback.as_mut() {
                let state = fallback_pad.poll();
                send_if_changed(context, status, state);
                let fallback_active = fallback_pad.active_name();
                let active = status
                    .name
                    .lock()
                    .map(|name| name.clone())
                    .unwrap_or_default();
                match fallback_active {
                    Some(name) if active.is_empty() => {
                        set_status(status, &name, "WGI");
                        fallback_name_changed = true;
                    }
                    None if !active.is_empty() => {
                        set_status(status, "", "");
                        fallback_name_changed = true;
                    }
                    _ => {}
                }
            }
            if fallback_name_changed {
                let fallback_active = fallback.as_ref().and_then(GilrsGamepadInput::active_name);
                let active = status
                    .name
                    .lock()
                    .map(|name| name.clone())
                    .unwrap_or_default();
                publish_devices(
                    backend.as_deref(),
                    controls.as_ref(),
                    &active,
                    fallback_active.as_deref(),
                );
            }
            std::thread::sleep(timing.idle_cycle);
        }
    }
}

fn build_output_packet(event: &ControllerOutput) -> [u8; 48] {
    let mut state = [0_u8; 47];
    match event {
        ControllerOutput::Rumble { left, right } => {
            state[0] |= 0x03;
            state[1] |= 0x40;
            state[2] = *right;
            state[3] = *left;
        }
        ControllerOutput::TriggerEffects {
            type_left,
            left,
            type_right,
            right,
        } => {
            state[0] |= 0x0c;
            state[1] |= 0x40;
            state[10] = *type_right;
            state[11..21].copy_from_slice(right);
            state[21] = *type_left;
            state[22..32].copy_from_slice(left);
        }
        ControllerOutput::PadInfo {
            led,
            haptic_intensity,
            trigger_intensity,
            ..
        } => {
            state[1] |= 0x04;
            state[36] = (*haptic_intensity).max(*trigger_intensity);
            state[44..47].copy_from_slice(led);
        }
    }
    let mut packet = [0_u8; 48];
    packet[0] = 0x02;
    packet[1..].copy_from_slice(&state);
    packet
}

fn send_output_packet(
    connection: Option<&dyn HidConnection>,
    transport: &str,
    event: &ControllerOutput,
    enabled: bool,
    trace: bool,
) {
    // Output reports are opt-in until the DualSense report layout is validated
    // on real hardware; a malformed report can disturb input.
    if !enabled || transport != "USB" {
        return;
    }
    let Some(connection) = connection else {
        return;
    };
    let packet = build_output_packet(event);
    if let Err(error) = connection.write(&packet) {
        if trace {
            eprintln!("hid: DualSense output report failed: {error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, VecDeque};

    use reflet_core::feedback::{CROSS, MOON};

    use super::*;

    fn descriptor(name: &str, transport: &str, usb: bool) -> HidDescriptor {
        HidDescriptor {
            path: format!("{name}\0").into_bytes(),
            vendor_id: 0x054c,
            usage_page: 0x01,
            usage: 0x05,
            name: name.to_string(),
            transport: transport.to_string(),
            usb,
        }
    }

    fn usb_report(buttons: u8) -> Vec<u8> {
        let mut report = vec![0_u8; 64];
        report[0] = 0x01;
        report[1..5].copy_from_slice(&[128, 128, 128, 128]);
        report[8] = 0x08 | buttons;
        report
    }

    type ReportQueue = Arc<Mutex<VecDeque<Result<Vec<u8>, String>>>>;

    struct FakeConnection {
        queue: ReportQueue,
        written: Arc<Mutex<Vec<Vec<u8>>>>,
    }

    impl HidConnection for FakeConnection {
        fn read_timeout(&mut self, buffer: &mut [u8], timeout_ms: i32) -> Result<usize, String> {
            let next = self
                .queue
                .lock()
                .ok()
                .and_then(|mut queue| queue.pop_front());
            match next {
                Some(Ok(bytes)) => {
                    let size = bytes.len().min(buffer.len());
                    buffer[..size].copy_from_slice(&bytes[..size]);
                    Ok(size)
                }
                Some(Err(error)) => Err(error),
                None => {
                    std::thread::sleep(Duration::from_millis(timeout_ms.max(1) as u64));
                    Ok(0)
                }
            }
        }

        fn write(&self, data: &[u8]) -> Result<usize, String> {
            if let Ok(mut written) = self.written.lock() {
                written.push(data.to_vec());
            }
            Ok(data.len())
        }
    }

    #[derive(Clone)]
    struct FakeBackend {
        devices: Arc<Mutex<Vec<HidDescriptor>>>,
        queues: Arc<Mutex<HashMap<Vec<u8>, ReportQueue>>>,
        opened: Arc<Mutex<Vec<String>>>,
    }

    impl FakeBackend {
        fn new(devices: Vec<HidDescriptor>) -> Self {
            Self {
                devices: Arc::new(Mutex::new(devices)),
                queues: Arc::new(Mutex::new(HashMap::new())),
                opened: Arc::new(Mutex::new(Vec::new())),
            }
        }

        fn set_reports(&self, path: &[u8], reports: Vec<Result<Vec<u8>, String>>) -> ReportQueue {
            let queue: ReportQueue = Arc::new(Mutex::new(reports.into()));
            if let Ok(mut queues) = self.queues.lock() {
                queues.insert(path.to_vec(), Arc::clone(&queue));
            }
            queue
        }

        fn set_devices(&self, devices: Vec<HidDescriptor>) {
            if let Ok(mut slot) = self.devices.lock() {
                *slot = devices;
            }
        }

        fn opened_names(&self) -> Vec<String> {
            self.opened
                .lock()
                .map(|list| list.clone())
                .unwrap_or_default()
        }
    }

    impl HidBackend for FakeBackend {
        fn refresh(&mut self) {}

        fn devices(&self) -> Vec<HidDescriptor> {
            self.devices
                .lock()
                .map(|devices| devices.clone())
                .unwrap_or_default()
        }

        fn open(&self, descriptor: &HidDescriptor) -> Result<Box<dyn HidConnection>, String> {
            if let Ok(mut opened) = self.opened.lock() {
                opened.push(descriptor.name.clone());
            }
            let queue = self
                .queues
                .lock()
                .ok()
                .and_then(|queues| queues.get(&descriptor.path).cloned())
                .unwrap_or_else(|| Arc::new(Mutex::new(VecDeque::new())));
            Ok(Box::new(FakeConnection {
                queue,
                written: Arc::new(Mutex::new(Vec::new())),
            }))
        }
    }

    fn fast_timing() -> ServiceTiming {
        ServiceTiming {
            refresh_interval: Duration::from_millis(5),
            read_timeout_ms: 1,
            idle_cycle: Duration::from_millis(1),
        }
    }

    struct ServiceHarness {
        backend: FakeBackend,
        status: Arc<Status>,
        stop: Arc<AtomicBool>,
        events: Receiver<InputEvent>,
        _commands: Sender<HidCommand>,
        handle: Option<JoinHandle<()>>,
    }

    impl Drop for ServiceHarness {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
        }
    }

    fn start_fake_service(backend: FakeBackend, controls: InputControl) -> ServiceHarness {
        let (event_tx, event_rx) = mpsc::channel();
        let (command_tx, command_rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::channel();
        let status = Arc::new(Status::new());
        let stop = Arc::new(AtomicBool::new(false));
        let thread_status = Arc::clone(&status);
        let thread_stop = Arc::clone(&stop);
        let thread_backend = backend.clone();
        let thread_controls = controls.clone();
        let handle = std::thread::spawn(move || {
            let mut backend_box: Option<Box<dyn HidBackend>> = Some(Box::new(thread_backend));
            let context = ServiceContext {
                tx: event_tx,
                trace: false,
            };
            run_service_loop(
                &mut backend_box,
                command_rx,
                ServiceEnv {
                    context: &context,
                    status: &thread_status,
                    stop: &thread_stop,
                    controls: Some(thread_controls),
                    ready: Some(ready_tx),
                    timing: fast_timing(),
                },
            );
        });
        ready_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("service ready")
            .expect("service started");
        ServiceHarness {
            backend,
            status,
            stop,
            events: event_rx,
            _commands: command_tx,
            handle: Some(handle),
        }
    }

    fn wait_until(mut condition: impl FnMut() -> bool) {
        for _ in 0..200 {
            if condition() {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("condition not reached in time");
    }

    #[test]
    fn selects_sony_gamepads_with_usb_preference_and_request_override() {
        let usb = descriptor("DualSense Wireless Controller", "USB", true);
        let bluetooth = descriptor("DualSense Wireless Controller", "Bluetooth", false);
        let other = HidDescriptor {
            name: "USB Keyboard".to_string(),
            transport: "USB".to_string(),
            usb: true,
            vendor_id: 0x046d,
            ..descriptor("USB Keyboard", "USB", true)
        };
        let picked =
            select_device(&[other.clone(), bluetooth.clone(), usb.clone()], None).expect("device");
        assert_eq!(picked.transport, "USB");

        let named_bt = descriptor("DualSense BT", "Bluetooth", false);
        let picked = select_device(&[usb.clone(), named_bt.clone()], Some("DualSense BT"))
            .expect("requested device");
        assert_eq!(picked.name, "DualSense BT");
        assert!(select_device(&[usb], Some("missing")).is_none());
        assert!(select_device(&[other], None).is_none());
    }

    #[test]
    fn builds_dualsense_output_reports() {
        let packet = build_output_packet(&ControllerOutput::Rumble {
            left: 0x10,
            right: 0x20,
        });
        assert_eq!(packet[0], 0x02);
        assert_eq!(packet[1], 0x03);
        assert_eq!(packet[2], 0x40);
        assert_eq!(packet[3], 0x20);
        assert_eq!(packet[4], 0x10);

        let packet = build_output_packet(&ControllerOutput::TriggerEffects {
            type_left: 1,
            left: [1, 2, 3, 4, 5, 6, 7, 8, 9, 10],
            type_right: 2,
            right: [11, 12, 13, 14, 15, 16, 17, 18, 19, 20],
        });
        assert_eq!(packet[1], 0x0c);
        assert_eq!(packet[2], 0x40);
        assert_eq!(packet[11], 2);
        assert_eq!(&packet[12..22], &[11, 12, 13, 14, 15, 16, 17, 18, 19, 20]);
        assert_eq!(packet[22], 1);
        assert_eq!(&packet[23..33], &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10]);

        let packet = build_output_packet(&ControllerOutput::PadInfo {
            player_index: 0,
            led: [1, 2, 3],
            haptic_intensity: 4,
            trigger_intensity: 7,
            motion_reset: false,
        });
        assert_eq!(packet[2], 0x04);
        assert_eq!(packet[37], 7);
        assert_eq!(&packet[45..48], &[1, 2, 3]);
    }

    #[test]
    fn output_packets_are_sent_only_when_enabled_on_usb() {
        let queue: ReportQueue = Arc::new(Mutex::new(VecDeque::new()));
        let written = Arc::new(Mutex::new(Vec::new()));
        let connection = FakeConnection {
            queue,
            written: Arc::clone(&written),
        };
        let event = ControllerOutput::Rumble { left: 1, right: 2 };
        send_output_packet(Some(&connection), "USB", &event, false, false);
        send_output_packet(Some(&connection), "Bluetooth", &event, true, false);
        assert!(written.lock().expect("written").is_empty());
        send_output_packet(Some(&connection), "USB", &event, true, false);
        let written = written.lock().expect("written");
        assert_eq!(written.len(), 1);
        assert_eq!(written[0][0], 0x02);
        assert_eq!(written[0][3], 2);
        assert_eq!(written[0][4], 1);
    }

    #[test]
    fn service_connects_reads_reports_and_switches_requested_device() {
        let usb = descriptor("DualSense USB", "USB", true);
        let bluetooth = descriptor("DualSense BT", "Bluetooth", false);
        let backend = FakeBackend::new(vec![usb.clone(), bluetooth.clone()]);
        backend.set_reports(&usb.path, vec![Ok(usb_report(0x20))]);
        backend.set_reports(&bluetooth.path, vec![Ok(usb_report(0x40))]);
        let controls = InputControl::default();
        let harness = start_fake_service(backend.clone(), controls.clone());

        let event = harness
            .events
            .recv_timeout(Duration::from_secs(2))
            .expect("first event");
        assert_ne!(event.state.buttons & CROSS, 0);
        assert_eq!(
            harness.status.name.lock().expect("name").as_str(),
            "DualSense USB"
        );
        assert_eq!(
            harness.status.transport.lock().expect("transport").as_str(),
            "USB"
        );
        assert_eq!(harness.status.reports.load(Ordering::Relaxed), 1);
        let devices = controls.devices();
        assert_eq!(devices.len(), 2);
        assert!(devices
            .iter()
            .any(|device| device.name == "DualSense USB" && device.active));
        assert!(devices
            .iter()
            .any(|device| device.name == "DualSense BT" && !device.active));

        controls.set_requested(Some("DualSense BT".to_string()));
        let event = harness
            .events
            .recv_timeout(Duration::from_secs(2))
            .expect("switched event");
        assert_ne!(event.state.buttons & MOON, 0);
        assert_eq!(event.state.buttons & CROSS, 0);
        assert_eq!(
            harness.status.name.lock().expect("name").as_str(),
            "DualSense BT"
        );
        assert_eq!(
            harness.status.transport.lock().expect("transport").as_str(),
            "Bluetooth"
        );
        let devices = controls.devices();
        assert!(devices
            .iter()
            .any(|device| device.name == "DualSense BT" && device.active));
        assert_eq!(
            harness.backend.opened_names(),
            vec!["DualSense USB".to_string(), "DualSense BT".to_string()]
        );
    }

    #[test]
    fn service_handles_hotplug_and_emits_neutral_on_disconnect() {
        let backend = FakeBackend::new(Vec::new());
        let controls = InputControl::default();
        let harness = start_fake_service(backend.clone(), controls.clone());
        assert!(harness.status.name.lock().expect("name").is_empty());

        let usb = descriptor("DualSense USB", "USB", true);
        let queue = backend.set_reports(&usb.path, vec![Ok(usb_report(0x20))]);
        backend.set_devices(vec![usb]);

        let event = harness
            .events
            .recv_timeout(Duration::from_secs(2))
            .expect("connected event");
        assert_ne!(event.state.buttons & CROSS, 0);
        assert_eq!(
            harness.status.name.lock().expect("name").as_str(),
            "DualSense USB"
        );

        backend.set_devices(Vec::new());
        queue
            .lock()
            .expect("queue")
            .push_back(Err("unplugged".to_string()));
        let neutral = harness
            .events
            .recv_timeout(Duration::from_secs(2))
            .expect("neutral event");
        assert_eq!(neutral.state, ControllerState::default());
        wait_until(|| harness.status.name.lock().expect("name").is_empty());
        wait_until(|| controls.devices().is_empty());
    }
}
