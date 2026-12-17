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
    use reflet_media::video::DecodeError;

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

    const FIXTURE: &[u8] = include_bytes!("../assets/loopback.h265");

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

    fn split_fixture(data: &[u8]) -> (Vec<u8>, Vec<(bool, Vec<u8>)>) {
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
                let key = (16..=21).contains(&nal_type);
                units.push((key, std::mem::take(&mut current)));
            } else if !current.is_empty() {
                current.extend_from_slice(&[0, 0, 0, 1]);
                current.extend_from_slice(nal);
            }
        }
        (extradata, units)
    }

    fn collecting_sink() -> (
        FrameSink,
        Arc<std::sync::Mutex<Vec<reflet_core::video_frame::VideoFrame>>>,
    ) {
        let sink = FrameSink::new();
        let collected = Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink_for_waker = sink.clone();
        let collected_for_waker = Arc::clone(&collected);
        sink.set_waker(Box::new(move || {
            if let Some(frame) = sink_for_waker.take_latest() {
                if let Ok(mut frames) = collected_for_waker.lock() {
                    frames.push(frame);
                }
            }
        }));
        (sink, collected)
    }

    #[test]
    fn worker_decodes_fixture_frames_into_the_sink() {
        use reflet_media::hevc::HevcDecoder;
        use reflet_media::video::VideoConfig;

        let (extradata, units) = split_fixture(FIXTURE);
        let mut decoder = HevcDecoder::new();
        decoder
            .configure(&VideoConfig {
                width: 64,
                height: 64,
                extradata,
            })
            .expect("configure decoder");
        let (sink, collected) = collecting_sink();
        let mut worker = VideoWorker::start(Box::new(decoder), sink, false);
        for (index, (key, unit)) in units.iter().enumerate() {
            worker.push(index as u16, unit.clone(), *key, index as u64 * 16_666);
        }
        worker.close_and_join();
        let frames = collected.lock().expect("collected").clone();
        assert_eq!(frames.len(), 12, "expected 12 decoded frames");
        for frame in &frames {
            assert_eq!((frame.width, frame.height), (64, 64));
            assert_eq!(frame.pixels.len(), 64 * 64 * 4);
            assert!(frame.pixels.iter().any(|byte| *byte != 0));
        }
    }

    #[test]
    fn worker_decodes_fixture_with_the_platform_decoder() {
        use reflet_media::video::{new_decoder, VideoConfig};

        let (extradata, units) = split_fixture(FIXTURE);
        let mut decoder = new_decoder();
        decoder
            .configure(&VideoConfig {
                width: 64,
                height: 64,
                extradata,
            })
            .expect("configure decoder");
        let (sink, collected) = collecting_sink();
        let mut worker = VideoWorker::start(decoder, sink, false);
        for (index, (key, unit)) in units.iter().enumerate() {
            worker.push(index as u16, unit.clone(), *key, index as u64 * 16_666);
        }
        worker.close_and_join();
        let frames = collected.lock().expect("collected").clone();
        let snapshot = worker.take_delta();
        assert_eq!(frames.len(), 12, "snapshot: {snapshot:?}");
    }

    struct ScriptedDecoder {
        signals: std::sync::mpsc::Sender<u8>,
    }

    impl VideoDecoder for ScriptedDecoder {
        fn name(&self) -> &'static str {
            "scripted"
        }

        fn configure(
            &mut self,
            _config: &reflet_media::video::VideoConfig,
        ) -> Result<(), DecodeError> {
            Ok(())
        }

        fn decode(
            &mut self,
            unit: &[u8],
        ) -> Result<Vec<reflet_core::video_frame::VideoFrame>, DecodeError> {
            self.decode_timed(unit, 0)
        }

        fn decode_timed(
            &mut self,
            unit: &[u8],
            pts_us: u64,
        ) -> Result<Vec<reflet_core::video_frame::VideoFrame>, DecodeError> {
            match unit.first() {
                Some(b'E') => {
                    let _ = self.signals.send(1);
                    Err(DecodeError::Backend("scripted failure".into()))
                }
                Some(b'K') => {
                    let _ = self.signals.send(2);
                    let frame = reflet_core::video_frame::VideoFrame::new(2, 2, vec![255; 16])
                        .expect("frame")
                        .with_pts(pts_us);
                    Ok(vec![frame])
                }
                _ => Ok(Vec::new()),
            }
        }
    }

    #[test]
    fn worker_requests_idr_and_skips_deltas_after_a_decode_error() {
        use std::time::Duration;

        let (signal_tx, signal_rx) = std::sync::mpsc::channel();
        let (sink, collected) = collecting_sink();
        let mut worker = VideoWorker::start(
            Box::new(ScriptedDecoder { signals: signal_tx }),
            sink,
            false,
        );
        worker.push(1, b"E".to_vec(), false, 1_000);
        assert_eq!(
            signal_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("error signal"),
            1
        );
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while !worker.take_idr_request() {
            assert!(
                std::time::Instant::now() < deadline,
                "decode error must request an IDR"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        std::thread::sleep(Duration::from_millis(20));
        worker.push(2, b"E".to_vec(), false, 2_000);
        worker.push(3, b"K".to_vec(), true, 3_000);
        assert_eq!(
            signal_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("key signal"),
            2
        );
        worker.close_and_join();
        let snapshot = worker.take_delta();
        assert_eq!(snapshot.decodes, 2);
        assert_eq!(snapshot.errors, 1);
        assert_eq!(snapshot.skipped_waiting_idr, 1);
        assert_eq!(snapshot.decoded, 1);
        let frames = collected.lock().expect("collected");
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].frame_index, 3);
        assert!(frames[0].is_keyframe);
    }
}
