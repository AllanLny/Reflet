//! Plays a short stereo tone to verify the audio device path.
use std::f32::consts::TAU;
use std::time::Duration;

use reflet_media::audio::AudioOutput;

fn main() {
    let output = match AudioOutput::new() {
        Ok(output) => output,
        Err(error) => {
            eprintln!("audio output unavailable: {error:?}");
            std::process::exit(1);
        }
    };
    output.set_volume(0.2);
    let sample_rate = 48_000.0_f32;
    let mut phase = 0.0_f32;
    for _ in 0..100 {
        let mut block = Vec::with_capacity(960);
        for _ in 0..480 {
            let sample = (phase * TAU).sin();
            phase = (phase + 440.0 / sample_rate) % 1.0;
            block.push(sample);
            block.push(sample);
        }
        output.push_interleaved_stereo(&block);
        std::thread::sleep(Duration::from_millis(10));
    }
    std::thread::sleep(Duration::from_millis(150));
}
