//! Loopback media session.
//!
//! The console transport is still being ported. This process plays a bundled
//! HEVC stream and Opus packets through the real decoders, the native wgpu
//! surface and the audio output, so the session layer and the UI wiring can be
//! validated end to end without a console.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use reflet_core::audio_header::AudioFormat;
use reflet_core::audio_levels::AudioLevels;
use reflet_core::stream_controls::AudioCommand;
use reflet_core::video_frame::VideoFrame;
use reflet_media::audio::AudioOutput;
use reflet_media::hevc::HevcDecoder;
use reflet_media::opus::OpusDecoder;
use reflet_media::video::{new_decoder, VideoConfig, VideoDecoder};
use reflet_stream_window::FrameSink;

const VIDEO: &[u8] = include_bytes!("../assets/loopback.h265");
const AUDIO: &[u8] = include_bytes!("../assets/loopback_audio.opus");
const FRAME_PERIOD: Duration = Duration::from_micros(33_333);
const AUDIO_PERIOD: Duration = Duration::from_millis(20);
const AUDIO_STEREO_SAMPLES_PER_PACKET: usize = 960 * 2;

/// Summary produced by a headless loopback stream run.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct HeadlessSummary {
    /// Name of the platform decoder that decoded the video.
    pub decoder: String,
    /// Number of video frames decoded from the bundled fixture.
    pub frames_decoded: u64,
    /// Number of frames published to the `FrameSink` during the run.
    pub frames_presented: u64,
    /// Number of stereo PCM samples decoded from the bundled Opus packets.
    pub audio_decoded_samples: u64,
    /// Number of stereo PCM samples pushed to the audio device.
    pub audio_pushed_samples: u64,
    /// Whether a real audio output device was opened.
    pub audio_device: bool,
    /// Actual wall-clock duration of the run in milliseconds.
    pub duration_ms: u64,
}

impl HeadlessSummary {
    /// Serializes the summary as compact JSON.
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| "{}".to_string())
    }
}

/// Duration requested for a headless run via `REFLET_HEADLESS_MS`.
pub fn headless_duration_env() -> Duration {
    let millis = std::env::var("REFLET_HEADLESS_MS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(300);
    Duration::from_millis(millis.max(50))
}

/// Runs the console session when credentials are available. The loopback demo
/// is only used when explicitly requested with `REFLET_FORCE_LOOPBACK=1`.
pub fn run_stream() -> Result<(), String> {
    if std::env::var_os("REFLET_HEADLESS").is_some() {
        let summary = run_loopback_headless(headless_duration_env())?;
        println!("reflet-headless: {}", summary.to_json());
        return Ok(());
    }
    if let Ok(duid) = std::env::var("REFLET_PSN_CONSOLE_DUID") {
        if !duid.trim().is_empty() {
            return crate::psn_stream::run_psn_stream_for(&duid);
        }
    }
    if std::env::var("REFLET_FORCE_LOOPBACK").is_ok() {
        return run_loopback_stream();
    }
    if crate::console::load_console_config().is_ok() {
        return crate::console::run_console_stream();
    }
    Err("no console configured; pair a PS5 or set REFLET_FORCE_LOOPBACK=1".to_string())
}

/// Runs the loopback media path without opening a window or requiring an audio
/// device when `REFLET_NULL_AUDIO=1` is set.
pub fn run_loopback_headless(duration: Duration) -> Result<HeadlessSummary, String> {
    let null_audio = std::env::var_os("REFLET_NULL_AUDIO").is_some();
    run_loopback_headless_inner(duration, null_audio)
}

fn run_loopback_headless_inner(
    duration: Duration,
    null_audio: bool,
) -> Result<HeadlessSummary, String> {
    let (decoder, frames) = decode_video_platform()?;
    let audio = decode_audio()?;
    let volume = std::env::var("REFLET_VOLUME")
        .ok()
        .and_then(|value| value.parse::<u8>().ok())
        .unwrap_or(20);
    let muted = std::env::var("REFLET_MUTED").is_ok();
    let levels = AudioLevels::default();
    levels.set_volume(f32::from(volume) / 100.0);
    levels.set_muted(muted);
    let mut output = if null_audio {
        None
    } else {
        match AudioOutput::new_with_levels(levels) {
            Ok(output) => {
                output.set_volume(f32::from(volume) / 100.0);
                output.set_muted(muted);
                Some(output)
            }
            Err(error) => {
                if std::env::var_os("REFLET_E2E_AUDIO").is_some() {
                    return Err(format!("audio output unavailable: {error:?}"));
                }
                eprintln!("audio: output unavailable during headless run: {error:?}");
                None
            }
        }
    };
    let audio_device = output.is_some();
    let sink = FrameSink::new();
    let start = Instant::now();
    let duration = duration.max(Duration::from_millis(50));
    let mut next_frame = start;
    let mut next_audio = start;
    let mut frame_index = 0_usize;
    let mut audio_offset = 0_usize;
    let mut frames_presented = 0_u64;
    let mut audio_pushed_samples = 0_u64;
    while start.elapsed() < duration {
        let now = Instant::now();
        if now >= next_frame {
            sink.publish(frames[frame_index].clone());
            if sink.take_latest().is_some() {
                frames_presented += 1;
            }
            frame_index = (frame_index + 1) % frames.len();
            next_frame += Duration::from_millis(16);
            if next_frame < now {
                next_frame = now + Duration::from_millis(16);
            }
        }
        if now >= next_audio {
            if let Some(output) = &output {
                if audio.len() >= AUDIO_STEREO_SAMPLES_PER_PACKET {
                    push_audio(output, &audio, &mut audio_offset);
                    audio_pushed_samples += AUDIO_STEREO_SAMPLES_PER_PACKET as u64;
                }
            }
            next_audio += AUDIO_PERIOD;
            if next_audio < now {
                next_audio = now + AUDIO_PERIOD;
            }
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    let _ = &mut output;
    Ok(HeadlessSummary {
        decoder,
        frames_decoded: frames.len() as u64,
        frames_presented,
        audio_decoded_samples: audio.len() as u64,
        audio_pushed_samples,
        audio_device,
        duration_ms: start.elapsed().as_millis() as u64,
    })
}

fn decode_video_platform() -> Result<(String, Vec<VideoFrame>), String> {
    let (extradata, units) = split_access_units(VIDEO);
    let mut decoder = new_decoder();
    decoder
        .configure(&VideoConfig {
            width: 64,
            height: 64,
            extradata,
        })
        .map_err(|error| format!("video setup failed: {error:?}"))?;
    let mut frames = Vec::new();
    for (index, unit) in units.iter().enumerate() {
        frames.extend(
            decoder
                .decode_timed(unit, index as u64 * 16_666)
                .map_err(|error| format!("video decode failed: {error:?}"))?,
        );
    }
    frames.extend(
        decoder
            .flush()
            .map_err(|error| format!("video flush failed: {error:?}"))?,
    );
    if frames.is_empty() {
        return Err("the loopback video produced no frames".into());
    }
    Ok((decoder.name().to_string(), frames))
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

/// Decodes the loopback assets, opens the native window and plays until it is
/// closed.
pub fn run_loopback_stream() -> Result<(), String> {
    let frames = decode_video()?;
    let audio = decode_audio()?;

    let sink = FrameSink::new();
    let levels = AudioLevels::default();
    let volume = std::env::var("REFLET_VOLUME")
        .ok()
        .and_then(|value| value.parse::<u8>().ok())
        .unwrap_or(20);
    levels.set_volume(f32::from(volume) / 100.0);
    levels.set_muted(std::env::var("REFLET_MUTED").is_ok());
    let stop = Arc::new(AtomicBool::new(false));
    let (controls, audio_commands) = reflet_core::stream_controls::StreamControls::channel();
    let worker = {
        let sink = sink.clone();
        let stop = Arc::clone(&stop);
        let levels = levels.clone();
        std::thread::spawn(move || playback(frames, audio, sink, stop, levels, audio_commands))
    };

    let result = reflet_stream_window::open_window_with_label_and_stop_and_levels(
        sink,
        "",
        None,
        levels,
        Some(controls),
    );
    stop.store(true, Ordering::Relaxed);
    worker
        .join()
        .map_err(|_| "the media thread stopped unexpectedly".to_string())?;
    result
}

fn decode_video() -> Result<Vec<VideoFrame>, String> {
    let mut decoder = HevcDecoder::new();
    decoder
        .configure(&VideoConfig::default())
        .map_err(|error| format!("video setup failed: {error:?}"))?;
    let mut frames = decoder
        .decode(VIDEO)
        .map_err(|error| format!("video decode failed: {error:?}"))?;
    frames.extend(
        decoder
            .flush()
            .map_err(|error| format!("video flush failed: {error:?}"))?,
    );
    if frames.is_empty() {
        return Err("the loopback video produced no frames".into());
    }
    Ok(frames)
}

fn decode_audio() -> Result<Vec<f32>, String> {
    let mut decoder = OpusDecoder::new(&AudioFormat::default())
        .map_err(|error| format!("audio setup failed: {error:?}"))?;
    let mut output = Vec::new();
    let mut scratch = Vec::new();
    let mut offset = 0;
    while offset + 4 <= AUDIO.len() {
        let length = u32::from_be_bytes([
            AUDIO[offset],
            AUDIO[offset + 1],
            AUDIO[offset + 2],
            AUDIO[offset + 3],
        ]) as usize;
        offset += 4;
        if length == 0 || offset + length > AUDIO.len() {
            break;
        }
        decoder
            .decode_into(&AUDIO[offset..offset + length], &mut scratch)
            .map_err(|error| format!("audio decode failed: {error:?}"))?;
        output.extend_from_slice(&scratch);
        offset += length;
    }
    if output.is_empty() {
        return Err("the loopback audio produced no samples".into());
    }
    Ok(output)
}

fn playback(
    frames: Vec<VideoFrame>,
    audio: Vec<f32>,
    sink: FrameSink,
    stop: Arc<AtomicBool>,
    levels: AudioLevels,
    audio_commands: std::sync::mpsc::Receiver<AudioCommand>,
) {
    let commands = audio_commands;
    let levels_for_switch = levels.clone();
    let mut output = AudioOutput::new_with_levels(levels).ok();
    let mut frame_index = 0;
    let mut audio_offset = 0;
    let mut next_frame = Instant::now();
    let mut next_audio = Instant::now();
    while !stop.load(Ordering::Relaxed) {
        let now = Instant::now();
        while let Ok(command) = commands.try_recv() {
            let AudioCommand::SetDevice(name) = command;
            let name = if name.is_empty() { None } else { Some(name) };
            match AudioOutput::open_named(name.as_deref(), levels_for_switch.clone()) {
                Ok(next) => output = Some(next),
                Err(error) => {
                    eprintln!("audio: cannot switch output to {:?}: {error:?}", name)
                }
            }
        }
        if now >= next_frame {
            sink.publish(frames[frame_index].clone());
            frame_index = (frame_index + 1) % frames.len();
            next_frame += FRAME_PERIOD;
            if next_frame < now {
                next_frame = now + FRAME_PERIOD;
            }
        }
        if now >= next_audio {
            if let Some(output) = &output {
                push_audio(output, &audio, &mut audio_offset);
            }
            next_audio += AUDIO_PERIOD;
            if next_audio < now {
                next_audio = now + AUDIO_PERIOD;
            }
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn push_audio(output: &AudioOutput, audio: &[f32], offset: &mut usize) {
    if audio.len() < AUDIO_STEREO_SAMPLES_PER_PACKET {
        return;
    }
    let end = *offset + AUDIO_STEREO_SAMPLES_PER_PACKET;
    if end <= audio.len() {
        output.push_interleaved_stereo(&audio[*offset..end]);
    } else {
        let first = &audio[*offset..];
        output.push_interleaved_stereo(first);
        let remaining = AUDIO_STEREO_SAMPLES_PER_PACKET - first.len();
        output.push_interleaved_stereo(&audio[..remaining]);
    }
    *offset = end % audio.len();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headless_loopback_decodes_video_and_audio_without_a_window() {
        let summary = run_loopback_headless_inner(Duration::from_millis(120), true)
            .expect("headless loopback");
        assert!(!summary.decoder.is_empty());
        assert_eq!(summary.frames_decoded, 12);
        assert!(
            summary.frames_presented >= 1,
            "frames presented: {}",
            summary.frames_presented
        );
        assert!(summary.audio_decoded_samples > 0);
        assert_eq!(summary.audio_pushed_samples, 0);
        assert!(!summary.audio_device);
        assert!(summary.duration_ms >= 100);
        let json = summary.to_json();
        assert!(json.contains("\"frames_decoded\":12"), "{json}");
    }
}
