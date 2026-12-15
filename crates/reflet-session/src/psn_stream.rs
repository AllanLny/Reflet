//! PSN console streaming entry points.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use reflet_core::audio_levels::AudioLevels;
use reflet_psn::psn_session::PsnSession;
use reflet_stream_window::FrameSink;

use crate::console::{load_console_config, ConsoleConfig, ConsoleSession};
use crate::psn;

fn prepare(console_duid: Option<&str>) -> Result<(ConsoleConfig, PsnSession, String), String> {
    let credentials = psn::refresh_credentials()?;
    let console = match console_duid {
        Some(duid) => credentials
            .session
            .consoles
            .iter()
            .find(|console| console.duid.eq_ignore_ascii_case(duid))
            .cloned()
            .ok_or_else(|| format!("PSN console {duid} not found on this account"))?,
        None => credentials
            .session
            .consoles
            .iter()
            .find(|console| console.remote_play_enabled)
            .or_else(|| credentials.session.consoles.first())
            .cloned()
            .ok_or_else(|| "no console on this PSN account".to_string())?,
    };
    let start = reflet_psn::remote_play::PsnStreamStart {
        access_token: credentials.session.access_token.clone(),
        account_id_decimal: credentials.session.account_id_decimal.clone(),
        account_id_base64: credentials.session.account_id_base64.clone(),
        console_duid: console.duid.clone(),
        client_duid: credentials.client_duid.clone(),
    };
    let mut last_error = String::new();
    for attempt in 1..=3 {
        match reflet_psn::remote_play::remote_play_data(&start) {
            Ok(data) => {
                let psn_session = PsnSession::new(start, data);
                let config = load_console_config().unwrap_or_default();
                return Ok((config, psn_session, console.name));
            }
            Err(error) => {
                last_error = error;
                if attempt < 3 {
                    eprintln!("psn: join attempt {attempt}/3 failed: {last_error}; retrying");
                    std::thread::sleep(std::time::Duration::from_secs(5));
                }
            }
        }
    }
    Err(last_error)
}

/// Connects the PSN session without opening a window.
pub fn probe_psn() -> Result<(), String> {
    let (config, psn_session, name) = prepare(None)?;
    let mut session = ConsoleSession::connect_psn(config, FrameSink::new(), psn_session)?;
    println!(
        "connected console={} host={} session={}",
        name,
        session.host(),
        session.session_id()
    );
    session.shutdown();
    Ok(())
}

/// Connects the PSN session and opens the stream window.
pub fn run_psn_stream() -> Result<(), String> {
    run_psn_stream_for_one(None)
}

/// Runs a PSN stream for one selected console DUID.
pub fn run_psn_stream_for(console_duid: &str) -> Result<(), String> {
    run_psn_stream_for_one(Some(console_duid))
}

fn run_psn_stream_for_one(console_duid: Option<&str>) -> Result<(), String> {
    let (config, psn_session, _name) = prepare(console_duid)?;
    let sink = FrameSink::new();
    let (controls, audio_commands) = reflet_core::stream_controls::StreamControls::channel();
    let mut session = ConsoleSession::connect_psn(config.clone(), sink.clone(), psn_session)?;
    session.set_controls(std::sync::Arc::clone(&controls), audio_commands);
    eprintln!(
        "psn: session {} ready on {}",
        session.session_id(),
        session.host()
    );
    let levels = AudioLevels::default();
    levels.set_volume(f32::from(config.volume) / 100.0);
    levels.set_muted(config.muted);
    let stop = Arc::new(AtomicBool::new(false));
    let worker = {
        let stop = Arc::clone(&stop);
        let levels = levels.clone();
        std::thread::spawn(move || {
            let result = session.run_with_levels(&stop, levels);
            stop.store(true, Ordering::Relaxed);
            result
        })
    };
    let result = reflet_stream_window::open_window_with_label_and_stop_and_levels(
        sink,
        "",
        Some(Arc::clone(&stop)),
        levels,
        Some(controls),
    );
    stop.store(true, Ordering::Relaxed);
    match worker.join() {
        Ok(Ok(())) => result,
        Ok(Err(error)) => {
            eprintln!("psn: {error}");
            Err(error)
        }
        Err(_) => Err("PSN stream thread panicked".to_string()),
    }
}

/// Progress of one pairing operation, displayed by the UI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PairingStage {
    /// Refreshing the PSN session and cleaning the previous one.
    Preparing,
    /// The PSN remote-play session was created.
    SessionCreated,
    /// The push WebSocket is connected.
    WebSocketConnected,
    /// The remote-play command was accepted.
    CommandSent,
    /// Waiting for the console to join.
    WaitingForConsole,
    /// The console joined.
    ConsoleJoined,
    /// The console published customData1.
    CustomData1,
    /// The CTRL hole is ready.
    ControlReady,
    /// Registering the console over RUDP.
    Registering,
    /// Saving the registration keys.
    Saving,
}

/// Pairing progress sent to the UI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PairingProgress {
    /// Current attempt out of three.
    Attempt {
        /// Current attempt, 1-based after the first report.
        current: u8,
        /// Total attempts.
        total: u8,
    },
    /// Current setup stage.
    Stage(PairingStage),
    /// Final failure.
    Failed(String),
    /// Final success.
    Succeeded,
}

fn stage_from_remote(progress: &reflet_psn::remote_play::RemotePlayProgress) -> PairingStage {
    use reflet_psn::remote_play::RemotePlayProgress;
    match progress {
        RemotePlayProgress::SessionCreated(_) => PairingStage::SessionCreated,
        RemotePlayProgress::WebSocketConnected => PairingStage::WebSocketConnected,
        RemotePlayProgress::CommandSent => PairingStage::CommandSent,
        RemotePlayProgress::WaitingForConsole => PairingStage::WaitingForConsole,
        RemotePlayProgress::ConsoleJoined => PairingStage::ConsoleJoined,
        RemotePlayProgress::CustomData1 => PairingStage::CustomData1,
        RemotePlayProgress::ControlReady => PairingStage::ControlReady,
    }
}

/// Pairs a console through PSN: remote-play session, in-session RUDP
/// registration, then persists the returned keys for the local fallback.
pub fn pair_console(console_duid: &str) -> Result<(), String> {
    let (sender, _receiver) = std::sync::mpsc::channel();
    pair_console_with_progress(console_duid, sender, Arc::new(AtomicBool::new(false)))
}

/// Same as [`pair_console`], reporting progress and supporting cancellation.
pub fn pair_console_with_progress(
    console_duid: &str,
    sender: std::sync::mpsc::Sender<PairingProgress>,
    cancel: Arc<AtomicBool>,
) -> Result<(), String> {
    let report = |progress: PairingProgress| {
        let _ = sender.send(progress);
    };
    report(PairingProgress::Stage(PairingStage::Preparing));
    let credentials = psn::refresh_credentials()?;
    let console = credentials
        .session
        .consoles
        .iter()
        .find(|console| console.duid.eq_ignore_ascii_case(console_duid))
        .cloned()
        .ok_or_else(|| format!("PSN console {console_duid} not found on this account"))?;
    if let Some(previous) = crate::psn::take_session_id().unwrap_or(None) {
        reflet_psn::remote_play::delete_remote_play_session(
            &credentials.session.access_token,
            &previous,
        );
    }
    let start = reflet_psn::remote_play::PsnStreamStart {
        access_token: credentials.session.access_token.clone(),
        account_id_decimal: credentials.session.account_id_decimal.clone(),
        account_id_base64: credentials.session.account_id_base64.clone(),
        console_duid: console.duid.clone(),
        client_duid: credentials.client_duid.clone(),
    };
    let mut last_error = String::new();
    for attempt in 1..=3 {
        if cancel.load(Ordering::Relaxed) {
            report(PairingProgress::Failed("Pairing cancelled".to_string()));
            return Err("Pairing cancelled".to_string());
        }
        report(PairingProgress::Attempt {
            current: attempt,
            total: 3,
        });
        let mut progress_callback = |progress: reflet_psn::remote_play::RemotePlayProgress| {
            if let reflet_psn::remote_play::RemotePlayProgress::SessionCreated(id) = &progress {
                let _ = crate::psn::remember_session_id(id);
            }
            report(PairingProgress::Stage(stage_from_remote(&progress)));
        };
        match reflet_psn::remote_play::remote_play_data_with_progress(
            &start,
            &mut progress_callback,
            Some(cancel.as_ref()),
        ) {
            Ok(data) => {
                let mut psn_session = PsnSession::new(start.clone(), data);
                report(PairingProgress::Stage(PairingStage::Registering));
                match psn_session.register_default() {
                    Ok(host) => {
                        let console_ip = psn_session.console_ip().to_string();
                        report(PairingProgress::Stage(PairingStage::Saving));
                        crate::psn::save_registration(&host, &console_ip)?;
                        let _ = crate::psn::clear_session_id();
                        report(PairingProgress::Succeeded);
                        return Ok(());
                    }
                    Err(error) => {
                        last_error = error;
                        let _ = crate::psn::clear_session_id();
                    }
                }
            }
            Err(error) => {
                last_error = error;
                let _ = crate::psn::clear_session_id();
            }
        }
        if attempt < 3 {
            eprintln!("psn: pairing attempt {attempt}/3 failed: {last_error}; retrying");
            for _ in 0..10 {
                if cancel.load(Ordering::Relaxed) {
                    report(PairingProgress::Failed("Pairing cancelled".to_string()));
                    return Err("Pairing cancelled".to_string());
                }
                std::thread::sleep(std::time::Duration::from_millis(500));
            }
        }
    }
    report(PairingProgress::Failed(last_error.clone()));
    Err(last_error)
}
