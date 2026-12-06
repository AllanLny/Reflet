//! Stereo audio output through `cpal`.
//!
//! Decoded Opus units are pushed as interleaved stereo `f32` samples. The
//! output callback drains the queue and applies the live gain, so volume and
//! mute can change without rebuilding the stream.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample, Stream, StreamConfig};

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
    volume: AtomicU32,
    muted: AtomicBool,
}

/// Live stereo output.
pub struct AudioOutput {
    _stream: Stream,
    state: Arc<OutputState>,
    channels: usize,
}

impl AudioOutput {
    /// Opens the default output device and starts the stream.
    pub fn new() -> Result<Self, AudioError> {
        let host = cpal::default_host();
        let device = host.default_output_device().ok_or(AudioError::NoDevice)?;
        let supported = device
            .default_output_config()
            .map_err(|error| AudioError::Device(error.to_string()))?;
        let sample_format = supported.sample_format();
        let config: StreamConfig = supported.into();
        let channels = usize::from(config.channels);
        let state = Arc::new(OutputState {
            queue: Mutex::new(VecDeque::new()),
            volume: AtomicU32::new(1.0_f32.to_bits()),
            muted: AtomicBool::new(false),
        });

        let stream = build_stream(&device, config, sample_format, state.clone(), channels)?;
        stream
            .play()
            .map_err(|error| AudioError::Device(error.to_string()))?;
        Ok(Self {
            _stream: stream,
            state,
            channels,
        })
    }

    /// Number of queued interleaved samples (stereo pairs).
    pub fn queued_samples(&self) -> usize {
        self.state
            .queue
            .lock()
            .map(|queue| queue.len())
            .unwrap_or(0)
    }

    /// Pushes interleaved stereo samples, trimming the oldest audio when the
    /// queue grows beyond roughly one second at 48 kHz.
    pub fn push_interleaved_stereo(&self, samples: &[f32]) {
        const MAX_QUEUED: usize = 48_000 * 2;
        let Ok(mut queue) = self.state.queue.lock() else {
            return;
        };
        queue.extend(samples.iter().copied());
        while queue.len() > MAX_QUEUED {
            queue.pop_front();
        }
    }

    /// Sets the output gain (`1.0` is unity).
    pub fn set_volume(&self, volume: f32) {
        self.state
            .volume
            .store(volume.clamp(0.0, 2.0).to_bits(), Ordering::Relaxed);
    }

    /// Mutes or unmutes without losing the volume value.
    pub fn set_muted(&self, muted: bool) {
        self.state.muted.store(muted, Ordering::Relaxed);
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
    channels: usize,
) -> Result<Stream, AudioError> {
    match sample_format {
        SampleFormat::F32 => build_typed::<f32>(device, config, state, channels),
        SampleFormat::I16 => build_typed::<i16>(device, config, state, channels),
        SampleFormat::U16 => build_typed::<u16>(device, config, state, channels),
        other => Err(AudioError::Device(format!(
            "unsupported sample format {other}"
        ))),
    }
}

fn build_typed<T>(
    device: &cpal::Device,
    config: StreamConfig,
    state: Arc<OutputState>,
    channels: usize,
) -> Result<Stream, AudioError>
where
    T: SizedSample + FromSample<f32>,
{
    device
        .build_output_stream(
            config,
            move |data: &mut [T], _| {
                let gain = if state.muted.load(Ordering::Relaxed) {
                    0.0
                } else {
                    f32::from_bits(state.volume.load(Ordering::Relaxed))
                };
                let Ok(mut queue) = state.queue.lock() else {
                    for sample in data.iter_mut() {
                        *sample = T::from_sample(0.0);
                    }
                    return;
                };
                for frame in data.chunks_mut(channels) {
                    let left = queue.pop_front().unwrap_or(0.0) * gain;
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
}
