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

fn split_annex_b(data: &[u8]) -> Vec<&[u8]> {
    let mut nals = Vec::new();
    let mut index = 0;
    let mut start = None;
    while index + 3 <= data.len() {
        let prefix = if index + 4 <= data.len() && data[index..index + 4] == [0, 0, 0, 1] {
            4
        } else if data[index..index + 3] == [0, 0, 1] {
            3
        } else {
            0
        };
        if prefix != 0 {
            if let Some(begin) = start {
                let mut end = index;
                while end > begin && data[end - 1] == 0 {
                    end -= 1;
                }
                if end > begin {
                    nals.push(&data[begin..end]);
                }
            }
            index += prefix;
            start = Some(index);
        } else {
            index += 1;
        }
    }
    if let Some(begin) = start {
        let mut end = data.len();
        while end > begin && data[end - 1] == 0 {
            end -= 1;
        }
        if end > begin {
            nals.push(&data[begin..end]);
        }
    }
    nals
}

fn split_access_units(data: &[u8]) -> (Vec<u8>, Vec<Vec<u8>>) {
    let mut extradata = Vec::new();
    let mut units = Vec::new();
    let mut current = Vec::new();
    for nal in split_annex_b(data) {
        let nal_type = (nal[0] >> 1) & 0x3f;
        if matches!(nal_type, 32..=34) {
            extradata.extend_from_slice(&[0, 0, 0, 1]);
            extradata.extend_from_slice(nal);
        } else if nal_type < 32 {
            current.extend_from_slice(&[0, 0, 0, 1]);
            current.extend_from_slice(nal);
            units.push(std::mem::take(&mut current));
        } else if !current.is_empty() {
            current.extend_from_slice(&[0, 0, 0, 1]);
            current.extend_from_slice(nal);
        }
    }
    (extradata, units)
}

/// Decodes the bundled HEVC fixture with the platform video decoder.
pub fn decoder() -> Result<(), String> {
    use reflet_media::video::{new_decoder, VideoConfig};

    const VIDEO: &[u8] = include_bytes!("../assets/loopback.h265");
    let (extradata, units) = split_access_units(VIDEO);
    let mut decoder = new_decoder();
    decoder
        .configure(&VideoConfig {
            width: 64,
            height: 64,
            extradata,
        })
        .map_err(|error| format!("configure failed: {error:?}"))?;
    let mut frames = Vec::new();
    for (index, unit) in units.iter().enumerate() {
        frames.extend(
            decoder
                .decode_timed(unit, index as u64 * 16_666)
                .map_err(|error| format!("decode failed: {error:?}"))?,
        );
    }
    frames.extend(
        decoder
            .flush()
            .map_err(|error| format!("flush failed: {error:?}"))?,
    );
    let Some(frame) = frames.first() else {
        return Err("decoder produced no frames".to_string());
    };
    println!("decoder: {}", decoder.name());
    println!("frames: {}", frames.len());
    println!("resolution: {}x{}", frame.width, frame.height);
    Ok(())
}

/// Opens the default audio output, pushes a short silence buffer and reports
/// the negotiated device parameters.
pub fn audio() -> Result<(), String> {
    use reflet_media::audio::AudioOutput;

    let output = AudioOutput::new().map_err(|error| format!("no audio output: {error:?}"))?;
    println!(
        "audio: device rate={} channels={}",
        output.sample_rate(),
        output.channels()
    );
    let silence = vec![0.0_f32; 960 * 2 * 3];
    output.push_interleaved_stereo(&silence);
    std::thread::sleep(std::time::Duration::from_millis(30));
    println!(
        "audio: underruns={} queued_ms={:.1}",
        output.underruns(),
        output.queued_ms()
    );
    Ok(())
}

/// Opens the platform HID controller service, waits briefly, and reports what
/// it can see. Returns whether a controller was detected.
#[cfg(any(target_os = "macos", target_os = "windows"))]
pub fn controllers() -> Result<bool, String> {
    use reflet_media::input::ControllerService;
    use std::time::Duration;

    #[cfg(target_os = "macos")]
    println!("Input Monitoring: {}", reflet_media::input::access_status());
    let service = ControllerService::start()?;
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
    let found = name.is_some() || reports > 0;
    if !found {
        if cfg!(target_os = "macos") {
            println!(
                "action: connect a DualSense/DS4 by USB or Bluetooth, then check System Settings > Privacy & Security > Input Monitoring"
            );
        } else {
            println!("action: connect a DualSense/DS4 by USB or Bluetooth");
        }
    }
    Ok(found)
}

/// Controller diagnostics are unavailable on this platform.
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub fn controllers() -> Result<bool, String> {
    Err("controller diagnostics are implemented for macOS and Windows HID".to_string())
}
