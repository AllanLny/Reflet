//! Bounded video decode worker.
//!
//! The network loop only reassembles access units and pushes them here. A
//! dedicated thread decodes and publishes to the latest-wins [`FrameSink`],
//! so a slow decoder cannot backpressure the UDP receive path.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Instant;

use reflet_media::video::VideoDecoder;
use reflet_stream_window::FrameSink;

/// Maximum number of access units waiting for the decoder. Sixteen absorbs
/// bursts and short stalls without adding unbounded latency.
const QUEUE_CAPACITY: usize = 16;

struct DecodeJob {
    frame_index: u16,
    is_keyframe: bool,
    pts_us: u64,
    data: Vec<u8>,
}

struct DecodeQueue {
    inner: Mutex<VecDeque<DecodeJob>>,
    ready: Condvar,
    closed: AtomicBool,
    dropped: AtomicU64,
    depth: AtomicU64,
}

impl DecodeQueue {
    fn new() -> Self {
        Self {
            inner: Mutex::new(VecDeque::new()),
            ready: Condvar::new(),
            closed: AtomicBool::new(false),
            dropped: AtomicU64::new(0),
            depth: AtomicU64::new(0),
        }
    }

    /// Queues a frame without blocking. When the queue is full, an older
    /// non-keyframe is dropped first; a keyframe is never discarded for a
    /// delta frame.
    fn push(&self, job: DecodeJob) {
        let Ok(mut queue) = self.inner.lock() else {
            return;
        };
        if self.closed.load(Ordering::Relaxed) {
            return;
        }
        if queue.len() >= QUEUE_CAPACITY {
            let victim = queue.iter().position(|pending| !pending.is_keyframe);
            match victim {
                Some(index) => {
                    queue.remove(index);
                    self.dropped.fetch_add(1, Ordering::Relaxed);
                }
                None if job.is_keyframe => {
                    queue.pop_front();
                    self.dropped.fetch_add(1, Ordering::Relaxed);
                }
                None => {
                    // Every queued unit is a keyframe; keep them and drop the
                    // incoming delta frame.
                    self.dropped.fetch_add(1, Ordering::Relaxed);
                    return;
                }
            }
        }
        queue.push_back(job);
        self.depth.store(queue.len() as u64, Ordering::Relaxed);
        drop(queue);
        self.ready.notify_one();
    }

    fn pop(&self) -> Option<DecodeJob> {
        let mut queue = self.inner.lock().ok()?;
        loop {
            if let Some(job) = queue.pop_front() {
                self.depth.store(queue.len() as u64, Ordering::Relaxed);
                return Some(job);
            }
            if self.closed.load(Ordering::Relaxed) {
                return None;
            }
            queue = self.ready.wait(queue).ok()?;
        }
    }

    fn close(&self) {
        self.closed.store(true, Ordering::Relaxed);
        self.ready.notify_all();
    }
}

/// Counters shared with the session thread.
#[derive(Default)]
pub struct VideoStats {
    decodes: AtomicU64,
    empty: AtomicU64,
    decoded: AtomicU64,
    decode_micros: AtomicU64,
    dropped: AtomicU64,
    errors: AtomicU64,
    skipped_waiting_idr: AtomicU64,
    queue_depth: AtomicU64,
}

/// One interval of video statistics.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VideoSnapshot {
    /// Access units submitted to the decoder in this interval.
    pub decodes: u64,
    /// Decoder calls that produced no frame (buffering or failure).
    pub empty: u64,
    /// Frames emitted by the decoder in this interval.
    pub decoded: u64,
    /// Decoder time in microseconds in this interval.
    pub decode_micros: u64,
    /// Frames dropped because the queue was full in this interval.
    pub dropped: u64,
    /// Decoder errors in this interval.
    pub errors: u64,
    /// Delta frames skipped while waiting for a keyframe.
    pub skipped_waiting_idr: u64,
    /// Current number of access units waiting for decode.
    pub queue_depth: u64,
}

impl VideoStats {
    /// Returns and resets the interval counters, keeping the live queue depth.
    pub fn take_delta(&self) -> VideoSnapshot {
        VideoSnapshot {
            decodes: self.decodes.swap(0, Ordering::Relaxed),
            empty: self.empty.swap(0, Ordering::Relaxed),
            decoded: self.decoded.swap(0, Ordering::Relaxed),
            decode_micros: self.decode_micros.swap(0, Ordering::Relaxed),
            dropped: self.dropped.swap(0, Ordering::Relaxed),
            errors: self.errors.swap(0, Ordering::Relaxed),
            skipped_waiting_idr: self.skipped_waiting_idr.swap(0, Ordering::Relaxed),
            queue_depth: self.queue_depth.load(Ordering::Relaxed),
        }
    }
}

/// Owns the decoder thread and its bounded queue.
pub struct VideoWorker {
    queue: Arc<DecodeQueue>,
    stats: Arc<VideoStats>,
    idr_requested: Arc<AtomicBool>,
    waiting_for_idr: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl VideoWorker {
    /// Starts the decoder thread for an already configured decoder.
    pub fn start(mut decoder: Box<dyn VideoDecoder>, sink: FrameSink, trace: bool) -> Self {
        eprintln!("console: video decoder {}", decoder.name());
        let queue = Arc::new(DecodeQueue::new());
        let stats = Arc::new(VideoStats::default());
        let idr_requested = Arc::new(AtomicBool::new(false));
        let waiting_for_idr = Arc::new(AtomicBool::new(false));
        let worker_queue = Arc::clone(&queue);
        let worker_stats = Arc::clone(&stats);
        let worker_idr = Arc::clone(&idr_requested);
        let worker_waiting = Arc::clone(&waiting_for_idr);
        let handle = std::thread::Builder::new()
            .name("reflet-video-decode".into())
            .spawn(move || {
                let mut waiting_for_idr = false;
                while let Some(job) = worker_queue.pop() {
                    if waiting_for_idr && !job.is_keyframe {
                        worker_stats
                            .skipped_waiting_idr
                            .fetch_add(1, Ordering::Relaxed);
                        continue;
                    }
                    if job.is_keyframe {
                        waiting_for_idr = false;
                        worker_waiting.store(false, Ordering::Relaxed);
                    }
                    if !decode_job(&mut decoder, &sink, &worker_stats, &worker_idr, trace, job) {
                        waiting_for_idr = true;
                        worker_waiting.store(true, Ordering::Relaxed);
                    }
                }
                if let Ok(frames) = decoder.flush() {
                    publish_frames(&sink, &worker_stats, trace, 0, false, frames);
                }
            });
        let handle = handle.ok();
        Self {
            queue,
            stats,
            idr_requested,
            waiting_for_idr,
            handle,
        }
    }

    /// Queues one access unit; never blocks the network loop.
    pub fn push(&self, frame_index: u16, data: Vec<u8>, is_keyframe: bool, pts_us: u64) {
        if self.waiting_for_idr.load(Ordering::Relaxed) && !is_keyframe {
            self.stats
                .skipped_waiting_idr
                .fetch_add(1, Ordering::Relaxed);
            return;
        }
        self.queue.push(DecodeJob {
            frame_index,
            is_keyframe,
            pts_us,
            data,
        });
        self.stats
            .queue_depth
            .store(self.queue.depth.load(Ordering::Relaxed), Ordering::Relaxed);
        let dropped = self.queue.dropped.swap(0, Ordering::Relaxed);
        if dropped != 0 {
            self.stats.dropped.fetch_add(dropped, Ordering::Relaxed);
            // A dropped access unit can break the reference chain. Ask for a
            // fresh IDR, but keep decoding: freezing until the next keyframe is
            // worse than a brief artifact.
            self.idr_requested.store(true, Ordering::Relaxed);
        }
    }

    /// Returns and resets the interval statistics.
    pub fn take_delta(&self) -> VideoSnapshot {
        self.stats.take_delta()
    }

    /// Returns true once when the decoder needs a fresh keyframe.
    pub fn take_idr_request(&self) -> bool {
        self.idr_requested.swap(false, Ordering::Relaxed)
    }

    /// Stops the queue and joins the decoder thread.
    pub fn close_and_join(&mut self) {
        self.queue.close();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for VideoWorker {
    fn drop(&mut self) {
        self.close_and_join();
    }
}

/// Returns false when the decoder reported an error and needs a keyframe.
fn decode_job(
    decoder: &mut Box<dyn VideoDecoder>,
    sink: &FrameSink,
    stats: &Arc<VideoStats>,
    idr_requested: &Arc<AtomicBool>,
    trace: bool,
    job: DecodeJob,
) -> bool {
    stats.decodes.fetch_add(1, Ordering::Relaxed);
    let started = Instant::now();
    match decoder.decode_timed(&job.data, job.pts_us) {
        Ok(frames) => {
            if frames.is_empty() {
                stats.empty.fetch_add(1, Ordering::Relaxed);
            }
            stats
                .decode_micros
                .fetch_add(started.elapsed().as_micros() as u64, Ordering::Relaxed);
            publish_frames(sink, stats, trace, job.frame_index, job.is_keyframe, frames);
            true
        }
        Err(error) => {
            stats.errors.fetch_add(1, Ordering::Relaxed);
            idr_requested.store(true, Ordering::Relaxed);
            eprintln!("console: video decode failed: {error:?}");
            false
        }
    }
}

fn publish_frames(
    sink: &FrameSink,
    stats: &Arc<VideoStats>,
    trace: bool,
    frame_index: u16,
    is_keyframe: bool,
    frames: Vec<reflet_core::video_frame::VideoFrame>,
) {
    stats
        .decoded
        .fetch_add(frames.len() as u64, Ordering::Relaxed);
    for frame in frames {
        let frame = frame.with_frame_info(frame_index, is_keyframe);
        if trace {
            let mean = frame
                .pixels
                .chunks(4)
                .step_by(4096)
                .map(|pixel| u32::from(pixel[0]) + u32::from(pixel[1]) + u32::from(pixel[2]))
                .sum::<u32>()
                / (frame.pixels.len() / 4 / 4096).max(1) as u32;
            eprintln!(
                "stream: decoded {}x{} frame={frame_index} key={is_keyframe} mean={mean}",
                frame.width, frame.height
            );
        }
        sink.publish(frame);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(index: u16) -> DecodeJob {
        DecodeJob {
            frame_index: index,
            is_keyframe: false,
            pts_us: u64::from(index) * 16_666,
            data: vec![index as u8],
        }
    }

    fn key_job(index: u16) -> DecodeJob {
        DecodeJob {
            frame_index: index,
            is_keyframe: true,
            pts_us: u64::from(index) * 16_666,
            data: vec![index as u8],
        }
    }

    #[test]
    fn queue_drops_the_oldest_frame() {
        let queue = DecodeQueue::new();
        for index in 0..(QUEUE_CAPACITY as u16 + 4) {
            queue.push(job(index));
        }
        assert_eq!(queue.dropped.load(Ordering::Relaxed), 4);
        assert_eq!(queue.depth.load(Ordering::Relaxed), QUEUE_CAPACITY as u64);
        let first = queue.pop().expect("first");
        assert_eq!(first.frame_index, 4);
        queue.close();
    }

    #[test]
    fn queue_keeps_a_keyframe_over_delta_frames() {
        let queue = DecodeQueue::new();
        for index in 0..QUEUE_CAPACITY as u16 {
            queue.push(job(index));
        }
        queue.push(key_job(100));
        let mut found = false;
        while let Some(job) = queue.pop() {
            if job.frame_index == 100 {
                found = job.is_keyframe;
                break;
            }
        }
        assert!(found);
        queue.close();
    }

    #[test]
    fn closed_queue_stops_popping() {
        let queue = DecodeQueue::new();
        queue.close();
        assert!(queue.pop().is_none());
        queue.push(job(1));
        assert!(queue.pop().is_none());
    }
}
