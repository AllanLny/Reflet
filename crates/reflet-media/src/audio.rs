//! Stereo audio output through `cpal`.
//!
//! Decoded Opus units are pushed as interleaved stereo `f32` samples. The
//! output callback drains the queue and applies the live gain, so volume and
//! mute can change without rebuilding the stream.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample, Stream, StreamConfig};
use reflet_core::audio_levels::AudioLevels;

/// Audio output failures.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AudioError {
    /// No output device is available.
    NoDevice,
    /// The device reported an error while building the stream.
    Device(String),
}

struct OutputState {
    queue: Mutex<VecDeque<f32>>,
    sample_rate: u32,
    underruns: AtomicU64,
    trimmed: AtomicU64,
    started: AtomicBool,
}

/// Streaming linear resampler from 48 kHz Opus output to the device rate.
struct Resampler {
    ratio: f64,
    phase: f64,
    last: (f32, f32),
}

impl Resampler {
    fn new(output_rate: u32) -> Self {
        Self {
            ratio: 48_000.0 / f64::from(output_rate.max(1)),
            phase: 0.0,
            last: (0.0, 0.0),
        }
    }

    fn push(&mut self, input: &[f32], out: &mut Vec<f32>) {
        let frames = input.len() / 2;
        if frames == 0 {
            return;
        }
        let frame = |index: isize| -> (f32, f32) {
            if index < 0 {
                self.last
            } else {
                let index = index as usize;
                if index >= frames {
                    self.last
                } else {
                    (input[index * 2], input[index * 2 + 1])
                }
            }
        };
        let mut position = self.phase;
        while position < (frames - 1) as f64 {
            let base = position.floor() as isize;
            let fraction = position - base as f64;
            let a = frame(base);
            let b = frame(base + 1);
            out.push(a.0 * (1.0 - fraction as f32) + b.0 * fraction as f32);
            out.push(a.1 * (1.0 - fraction as f32) + b.1 * fraction as f32);
            position += self.ratio;
        }
        self.phase = position - frames as f64;
        self.last = (input[(frames - 1) * 2], input[(frames - 1) * 2 + 1]);
    }
}

/// Live stereo output.
pub struct AudioOutput {
    _stream: Stream,
    state: Arc<OutputState>,
    levels: AudioLevels,
    channels: usize,
    resampler: Mutex<Resampler>,
}

impl AudioOutput {
    /// Opens the default output device with its own live volume state.
    pub fn new() -> Result<Self, AudioError> {
        Self::new_with_levels(AudioLevels::default())
    }

    /// Opens the default output device and shares `levels` with other owners.
    pub fn new_with_levels(levels: AudioLevels) -> Result<Self, AudioError> {
        let host = cpal::default_host();
        let device = host.default_output_device().ok_or(AudioError::NoDevice)?;
        Self::open_on_device(device, levels)
    }

    /// Opens the output device called `name`; `None` is the system default.
    pub fn open_named(name: Option<&str>, levels: AudioLevels) -> Result<Self, AudioError> {
        let host = cpal::default_host();
        let device = match name {
            Some(name) => {
                let mut found = None;
                if let Ok(devices) = host.output_devices() {
                    for candidate in devices {
                        if candidate.to_string() == name {
                            found = Some(candidate);
                            break;
                        }
                    }
                }
                found.ok_or(AudioError::NoDevice)?
            }
            None => host.default_output_device().ok_or(AudioError::NoDevice)?,
        };
        Self::open_on_device(device, levels)
    }

    /// Opens one specific output device.
    fn open_on_device(device: cpal::Device, levels: AudioLevels) -> Result<Self, AudioError> {
        let mut supported = device
            .default_output_config()
            .map_err(|error| AudioError::Device(error.to_string()))?;
        if supported.sample_rate() != 48_000 {
            if let Ok(configs) = device.supported_output_configs() {
                if let Some(range) = configs.into_iter().find(|range| {
                    range.channels() >= 2
                        && range.min_sample_rate() <= 48_000
                        && range.max_sample_rate() >= 48_000
                }) {
                    supported = range.with_sample_rate(48_000);
                }
            }
        }
        let sample_format = supported.sample_format();
        let config: StreamConfig = supported.into();
        let config_sample_rate = config.sample_rate;
        let state = Arc::new(OutputState {
            queue: Mutex::new(VecDeque::new()),
            sample_rate: config.sample_rate,
            underruns: AtomicU64::new(0),
            trimmed: AtomicU64::new(0),
            started: AtomicBool::new(false),
        });

        let mut fixed = config;
        fixed.buffer_size = cpal::BufferSize::Fixed(512);
        let channels = usize::from(config.channels);
        let mut used_fixed = true;
        let (stream, channels) = match build_stream(
            &device,
            fixed,
            sample_format,
            state.clone(),
            levels.clone(),
            channels,
        ) {
            Ok(stream) => (stream, channels),
            Err(_) => {
                used_fixed = false;
                let channels = usize::from(config.channels);
                let stream = build_stream(
                    &device,
                    config,
                    sample_format,
                    state.clone(),
                    levels.clone(),
                    channels,
                )?;
                (stream, channels)
            }
        };
        if std::env::var_os("REFLET_STREAM_TRACE").is_some() {
            eprintln!(
                "audio: device rate={} channels={} format={sample_format:?} fixed_512={used_fixed}",
                config_sample_rate, channels
            );
        }
        stream
            .play()
            .map_err(|error| AudioError::Device(error.to_string()))?;
        Ok(Self {
            _stream: stream,
            state,
            levels,
            channels,
            resampler: Mutex::new(Resampler::new(config_sample_rate)),
        })
    }

    /// Number of queued interleaved samples (stereo pairs are two entries).
    pub fn queued_samples(&self) -> usize {
        self.state
            .queue
            .lock()
            .map(|queue| queue.len())
            .unwrap_or(0)
    }

    /// Pushes interleaved stereo samples, trimming the oldest audio when the
    /// queue grows beyond 60 ms.
    pub fn push_interleaved_stereo(&self, samples: &[f32]) {
        let max_queued = self.state.sample_rate as usize * 2 * 60 / 1000;
        let mut resampled = Vec::new();
        let samples = if self.state.sample_rate == 48_000 {
            samples
        } else {
            let Ok(mut resampler) = self.resampler.lock() else {
                return;
            };
            resampler.push(samples, &mut resampled);
            resampled.as_slice()
        };
        let Ok(mut queue) = self.state.queue.lock() else {
            return;
        };
        queue.extend(samples.iter().copied());
        let mut trimmed = 0_u64;
        while queue.len() > max_queued {
            queue.pop_front();
            trimmed += 1;
        }
        if trimmed != 0 {
            self.state.trimmed.fetch_add(trimmed, Ordering::Relaxed);
        }
        self.state.started.store(true, Ordering::Relaxed);
    }

    /// Number of milliseconds currently buffered.
    pub fn queued_ms(&self) -> f32 {
        let sample_rate = self.state.sample_rate.max(1) as f32;
        self.state
            .queue
            .lock()
            .map(|queue| queue.len() as f32 / (sample_rate * 2.0) * 1000.0)
            .unwrap_or(0.0)
    }

    /// Total output underruns observed by the device callback.
    pub fn underruns(&self) -> u64 {
        self.state.underruns.load(Ordering::Relaxed)
    }

    /// Total samples dropped because the queue exceeded its 60 ms limit.
    pub fn trimmed_samples(&self) -> u64 {
        self.state.trimmed.load(Ordering::Relaxed)
    }

    /// Sets the output gain (`1.0` is unity).
    pub fn set_volume(&self, volume: f32) {
        self.levels.set_volume(volume);
    }

    /// Mutes or unmutes without losing the volume value.
    pub fn set_muted(&self, muted: bool) {
        self.levels.set_muted(muted);
    }

    /// Shared live levels, used by in-stream controls.
    pub fn levels(&self) -> AudioLevels {
        self.levels.clone()
    }

    /// Output channel count reported by the device.
    pub fn channels(&self) -> usize {
        self.channels
    }
}

fn build_stream(
    device: &cpal::Device,
    config: StreamConfig,
    sample_format: SampleFormat,
    state: Arc<OutputState>,
    levels: AudioLevels,
    channels: usize,
) -> Result<Stream, AudioError> {
    match sample_format {
        SampleFormat::F32 => build_typed::<f32>(device, config, state, levels, channels),
        SampleFormat::I16 => build_typed::<i16>(device, config, state, levels, channels),
        SampleFormat::U16 => build_typed::<u16>(device, config, state, levels, channels),
        other => Err(AudioError::Device(format!(
            "unsupported sample format {other}"
        ))),
    }
}

fn build_typed<T>(
    device: &cpal::Device,
    config: StreamConfig,
    state: Arc<OutputState>,
    levels: AudioLevels,
    channels: usize,
) -> Result<Stream, AudioError>
where
    T: SizedSample + FromSample<f32>,
{
    device
        .build_output_stream(
            config,
            move |data: &mut [T], _| {
                let gain = if levels.muted() { 0.0 } else { levels.volume() };
                let Ok(mut queue) = state.queue.lock() else {
                    for sample in data.iter_mut() {
                        *sample = T::from_sample(0.0);
                    }
                    return;
                };
                let mut underruns = 0_u64;
                let counting = state.started.load(Ordering::Relaxed);
                for frame in data.chunks_mut(channels) {
                    let left = queue.pop_front().unwrap_or_else(|| {
                        if counting {
                            underruns += 1;
                        }
                        0.0
                    }) * gain;
                    let right = queue.pop_front().unwrap_or(0.0) * gain;
                    if frame.len() == 1 {
                        frame[0] = T::from_sample(0.5 * (left + right));
                    } else {
                        frame[0] = T::from_sample(left);
                        frame[1] = T::from_sample(right);
                        for slot in &mut frame[2..] {
                            *slot = T::from_sample(0.0);
                        }
                    }
                }
                if underruns != 0 {
                    state.underruns.fetch_add(underruns, Ordering::Relaxed);
                }
            },
            |error| eprintln!("audio: {error}"),
            None,
        )
        .map_err(|error| AudioError::Device(error.to_string()))
}

/// Pops one stereo frame, returning silence when the queue is empty.
pub fn next_frame(queue: &mut VecDeque<f32>) -> (f32, f32) {
    (
        queue.pop_front().unwrap_or(0.0),
        queue.pop_front().unwrap_or(0.0),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_drain_in_order_and_then_go_silent() {
        let mut queue = VecDeque::from(vec![0.1, 0.2, 0.3, 0.4]);
        assert_eq!(next_frame(&mut queue), (0.1, 0.2));
        assert_eq!(next_frame(&mut queue), (0.3, 0.4));
        assert_eq!(next_frame(&mut queue), (0.0, 0.0));
    }

    #[test]
    fn resampler_converts_48k_to_44k1_without_losing_frames() {
        let mut resampler = Resampler::new(44_100);
        let input = vec![0.25_f32; 960 * 2];
        let mut out = Vec::new();
        resampler.push(&input, &mut out);
        let frames = out.len() / 2;
        assert!((880..=884).contains(&frames), "frames={frames}");
        assert!(out.iter().all(|sample| sample.is_finite()));
    }
}
