//! Local diagnostics that do not need a console session.

/// Requests macOS Input Monitoring from the UI process before a stream child is
/// launched. A denial is reported but does not prevent the stream from starting.
#[cfg(target_os = "macos")]
pub fn request_input_monitoring() -> Result<(), String> {
    reflet_media::input::request_access()
}

/// Input Monitoring is only implemented on macOS.
#[cfg(not(target_os = "macos"))]
pub fn request_input_monitoring() -> Result<(), String> {
    Ok(())
}

/// Opens the macOS IOHID controller service, waits briefly, and reports what it
/// can see. This is the support command for "controller none" investigations.
#[cfg(target_os = "macos")]
pub fn controllers() -> Result<(), String> {
    use reflet_media::input::{access_status, ControllerService};
    use std::time::Duration;

    println!("Input Monitoring: {}", access_status());
    let service = ControllerService::start()?;
    println!("IOHIDManagerOpen: ok");
    std::thread::sleep(Duration::from_secs(2));
    let name = service.active_name();
    let transport = service.active_transport();
    let reports = service.report_count();
    let ignored = service.ignored_report_count();
    let events = service.take_events().len();
    match &name {
        Some(name) => println!("controller: {name}"),
        None => println!("controller: none"),
    }
    match &transport {
        Some(transport) => println!("transport: {transport}"),
        None => println!("transport: unknown"),
    }
    println!("reports: {reports}");
    println!("ignored reports from other interfaces: {ignored}");
    println!("transitions: {events}");
    if name.is_none() && reports == 0 {
        println!(
            "action: connect a DualSense/DS4 by USB or Bluetooth, then check System Settings > Privacy & Security > Input Monitoring"
        );
    }
    Ok(())
}

/// Controller diagnostics are currently macOS-only.
#[cfg(not(target_os = "macos"))]
pub fn controllers() -> Result<(), String> {
    Err("controller diagnostics are implemented for macOS IOHID".to_string())
}
