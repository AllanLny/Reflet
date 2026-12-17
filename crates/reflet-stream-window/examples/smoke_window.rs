//! Opens the native stream window with an animated test pattern, renders for a
//! short duration, then exits 0. Used by the local end-to-end smoke scripts.
//!
//! `REFLET_SMOKE_WINDOW_MS` controls how long the window stays open (default
//! 1500 ms).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use reflet_core::audio_levels::AudioLevels;
use reflet_core::video_frame::VideoFrame;
use reflet_stream_window::{open_window_with_label_and_stop_and_levels, FrameSink};

fn pattern(width: u32, height: u32, tick: u32) -> VideoFrame {
    let mut rgba = vec![0_u8; VideoFrame::byte_len(width, height)];
    for y in 0..height {
        for x in 0..width {
            let index = ((y * width + x) * 4) as usize;
            rgba[index] = ((x + tick * 3) % 256) as u8;
            rgba[index + 1] = ((y + tick * 2) % 256) as u8;
            rgba[index + 2] = ((x ^ y) % 256) as u8;
            rgba[index + 3] = 255;
        }
    }
    VideoFrame::new(width, height, rgba).expect("frame size matches")
}

fn main() {
    let millis = std::env::var("REFLET_SMOKE_WINDOW_MS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(1500)
        .max(100);
    let sink = FrameSink::new();
    let stop = Arc::new(AtomicBool::new(false));
    let producer_sink = sink.clone();
    let producer_stop = Arc::clone(&stop);
    let producer = std::thread::spawn(move || {
        let mut tick = 0_u32;
        while !producer_stop.load(Ordering::Relaxed) {
            producer_sink.publish(pattern(640, 360, tick));
            tick = tick.wrapping_add(1);
            std::thread::sleep(Duration::from_millis(16));
        }
    });
    let timer_stop = Arc::clone(&stop);
    let timer = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_millis(millis);
        while !timer_stop.load(Ordering::Relaxed) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        timer_stop.store(true, Ordering::Relaxed);
    });

    let result = open_window_with_label_and_stop_and_levels(
        sink.clone(),
        "smoke",
        Some(Arc::clone(&stop)),
        AudioLevels::default(),
        None,
    );
    stop.store(true, Ordering::Relaxed);
    let _ = producer.join();
    let _ = timer.join();
    match result {
        Ok(()) => {
            let frames = sink.generation();
            if frames == 0 {
                eprintln!("smoke_window: no frames were published");
                std::process::exit(1);
            }
            println!("smoke_window: ok frames={frames} ms={millis}");
        }
        Err(error) => {
            eprintln!("smoke_window: {error}");
            std::process::exit(1);
        }
    }
}
