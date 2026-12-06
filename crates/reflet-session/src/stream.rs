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
use reflet_core::video_frame::VideoFrame;
use reflet_media::audio::AudioOutput;
use reflet_media::hevc::HevcDecoder;
use reflet_media::opus::OpusDecoder;
use reflet_media::video::{VideoConfig, VideoDecoder};
use reflet_stream_window::{open_window_with_label, FrameSink};

const VIDEO: &[u8] = include_bytes!("../assets/loopback.h265");
const AUDIO: &[u8] = include_bytes!("../assets/loopback_audio.opus");
const FRAME_PERIOD: Duration = Duration::from_micros(33_333);
const AUDIO_PERIOD: Duration = Duration::from_millis(20);
const AUDIO_STEREO_SAMPLES_PER_PACKET: usize = 960 * 2;

/// Runs the console session when credentials are available, otherwise the
/// loopback media demo. Set `REFLET_FORCE_LOOPBACK=1` to force the demo.
pub fn run_stream() -> Result<(), String> {
    if std::env::var("REFLET_FORCE_LOOPBACK").is_err()
        && crate::console::load_console_config().is_ok()
    {
        return crate::console::run_console_stream();
    }
    run_loopback_stream()
}

/// Decodes the loopback assets, opens the native window and plays until it is
/// closed.
pub fn run_loopback_stream() -> Result<(), String> {
    let frames = decode_video()?;
    let audio = decode_audio()?;

    let sink = FrameSink::new();
    let stop = Arc::new(AtomicBool::new(false));
    let worker = {
        let sink = sink.clone();
        let stop = Arc::clone(&stop);
        std::thread::spawn(move || playback(frames, audio, sink, stop))
    };

    let result = open_window_with_label(sink, "HEVC · loopback");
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

fn playback(frames: Vec<VideoFrame>, audio: Vec<f32>, sink: FrameSink, stop: Arc<AtomicBool>) {
    let output = AudioOutput::new().ok();
    if let Some(output) = &output {
        let volume = std::env::var("REFLET_VOLUME")
            .ok()
            .and_then(|value| value.parse::<u8>().ok())
            .unwrap_or(20);
        output.set_volume(f32::from(volume) / 100.0);
        output.set_muted(std::env::var("REFLET_MUTED").is_ok());
    }

    let mut frame_index = 0;
    let mut audio_offset = 0;
    let mut next_frame = Instant::now();
    let mut next_audio = Instant::now();
    while !stop.load(Ordering::Relaxed) {
        let now = Instant::now();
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
