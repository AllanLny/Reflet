//! Dedicated feedback sender thread.
//!
//! Chiaki sends feedback from its own thread (`feedback_sender_thread_func`).
//! Coupling the sends to the AV loop made an inbound video burst or a blocked
//! UDP send delay input by seconds and starve the control heartbeats: the
//! console saw late heartbeats and closed the session, and sticks applied
//! seconds late. This thread owns the history state machine, the state
//! cadence and every feedback UDP send, so the AV loop never blocks on the
//! console's receive path.
//!
//! Wire format and semantics are byte-identical to chiaki-ng:
//! - one history packet queued per event, payload = newest-first window,
//!   packet seq = newest event seq, count = events in the payload;
//! - the same packet is tailed at 20/50/100/200 ms (idempotent: the console
//!   applies only events whose seq moved);
//! - state on stick change (min 33 ms) and every 200 ms otherwise;
//! - `key_pos` is reserved from the shared atomic before encrypting.

use std::net::UdpSocket;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use reflet_core::feedback::{self, ControllerState, HistoryEvent};
use reflet_core::feedback_sender::{FeedbackSender, HistoryPacket};
use reflet_core::gkcrypt::GkCrypt;
use reflet_core::takion::PacketType;

/// Minimum spacing between state sends; stick noise must not flood the console.
const STATE_MIN_INTERVAL: Duration = Duration::from_millis(33);
/// State keepalive when nothing changed (chiaki sends every 200 ms).
const STATE_KEEPALIVE: Duration = Duration::from_millis(200);
/// Maximum transitions waiting to be recorded before the oldest are dropped.
const PENDING_EVENTS_MAX: usize = 256;
/// Loop granularity for keepalives and tails.
const LOOP_TICK: Duration = Duration::from_millis(1);

/// Always-on counters for the session stats line.
#[derive(Debug, Default, Clone, Copy)]
pub struct FeedbackCounters {
    /// Feedback states sent since the session started.
    pub state_sent: u64,
    /// Fresh history packets sent (excluding tails).
    pub history_packets: u64,
    /// Idempotent tail resends of the last history packet.
    pub tails: u64,
    /// History packets dropped because the send queue overflowed.
    pub queue_drops: u64,
    /// Transitions dropped because the pending queue overflowed.
    pub pending_drops: u64,
    /// UDP send failures.
    pub send_errors: u64,
    /// Slowest feedback send observed, in microseconds.
    pub send_max_us: u64,
}

#[derive(Default)]
struct Shared {
    stop: bool,
    pending_state: Option<ControllerState>,
    pending_events: Vec<Vec<HistoryEvent>>,
    sender: FeedbackSender,
}

/// Handle handed to the session loop. Dropping it stops the thread.
pub struct FeedbackUpstream {
    shared: Arc<Mutex<Shared>>,
    cond: Arc<Condvar>,
    stats: Arc<FeedbackStats>,
    handle: Mutex<Option<JoinHandle<()>>>,
}

#[derive(Default)]
struct FeedbackStats {
    state_sent: AtomicU64,
    history_packets: AtomicU64,
    tails: AtomicU64,
    send_errors: AtomicU64,
    send_max_us: AtomicU64,
    pending_drops: AtomicU64,
}

impl FeedbackUpstream {
    /// Spawns the sender thread. `crypt` is the local-direction session cipher
    /// (index 2), already derived from the handshake key and ECDH secret.
    pub fn start(
        crypt: Arc<GkCrypt>,
        udp: Arc<UdpSocket>,
        key_pos: Arc<AtomicU64>,
        trace: bool,
    ) -> Self {
        let shared = Arc::new(Mutex::new(Shared {
            stop: false,
            pending_state: None,
            pending_events: Vec::new(),
            sender: FeedbackSender::new(),
        }));
        let cond = Arc::new(Condvar::new());
        let stats = Arc::new(FeedbackStats::default());
        let thread_shared = Arc::clone(&shared);
        let thread_cond = Arc::clone(&cond);
        let thread_stats = Arc::clone(&stats);
        let handle = std::thread::Builder::new()
            .name("reflet-feedback".into())
            .spawn(move || {
                run(
                    crypt,
                    udp,
                    key_pos,
                    thread_shared,
                    thread_cond,
                    thread_stats,
                    trace,
                );
            })
            .expect("cannot spawn the feedback thread");
        Self {
            shared,
            cond,
            stats,
            handle: Mutex::new(Some(handle)),
        }
    }

    /// Coalesces a controller snapshot: only the latest one is kept.
    pub fn push_state(&self, state: ControllerState) {
        let mut shared = self.lock();
        shared.pending_state = Some(state);
        self.cond.notify_one();
    }

    /// Queues history events for the next packet(s). Empty input is ignored.
    pub fn push_events(&self, events: Vec<HistoryEvent>) {
        if events.is_empty() {
            return;
        }
        let mut shared = self.lock();
        if shared.pending_events.len() >= PENDING_EVENTS_MAX {
            shared.pending_events.remove(0);
            self.stats.pending_drops.fetch_add(1, Ordering::Relaxed);
        }
        shared.pending_events.push(events);
        self.cond.notify_one();
    }

    /// Snapshot of the always-on counters.
    pub fn counters(&self) -> FeedbackCounters {
        FeedbackCounters {
            state_sent: self.stats.state_sent.load(Ordering::Relaxed),
            history_packets: self.stats.history_packets.load(Ordering::Relaxed),
            tails: self.stats.tails.load(Ordering::Relaxed),
            queue_drops: self
                .shared
                .lock()
                .map(|s| s.sender.queue_drops())
                .unwrap_or(0),
            pending_drops: self.stats.pending_drops.load(Ordering::Relaxed),
            send_errors: self.stats.send_errors.load(Ordering::Relaxed),
            send_max_us: self.stats.send_max_us.load(Ordering::Relaxed),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Shared> {
        self.shared.lock().expect("feedback shared state poisoned")
    }

    fn stop(&self) {
        {
            let mut shared = self.lock();
            shared.stop = true;
        }
        self.cond.notify_one();
        if let Some(handle) = self.handle.lock().expect("feedback handle poisoned").take() {
            let _ = handle.join();
        }
    }
}

impl Drop for FeedbackUpstream {
    fn drop(&mut self) {
        self.stop();
    }
}

fn run(
    crypt: Arc<GkCrypt>,
    udp: Arc<UdpSocket>,
    key_pos: Arc<AtomicU64>,
    shared: Arc<Mutex<Shared>>,
    cond: Arc<Condvar>,
    stats: Arc<FeedbackStats>,
    trace: bool,
) {
    let mut last_sent_state = ControllerState::default();
    let mut current_state = ControllerState::default();
    let mut last_state_send = Instant::now();
    let mut state_seq: u16 = 0;
    let mut last_sent_packet: Option<HistoryPacket> = None;
    let mut log = WireLog {
        trace,
        first_packets: 0,
    };

    // chiaki sends an idle state shortly after startup; do it deterministically.
    send_state(
        &crypt,
        &udp,
        &key_pos,
        &stats,
        state_seq,
        &last_sent_state,
        &mut log,
    );
    state_seq = state_seq.wrapping_add(1);

    loop {
        let mut guard = shared.lock().expect("feedback shared state poisoned");
        if guard.stop {
            return;
        }
        let pending = std::mem::take(&mut guard.pending_events);
        for events in pending {
            guard.sender.record(&events);
        }
        if let Some(state) = guard.pending_state.take() {
            current_state = state;
        }
        let now = Instant::now();
        let idle = now.duration_since(last_state_send);
        let relevant = feedback::feedback_state_changed(&last_sent_state, &current_state);
        let send_state_now = (relevant && idle >= STATE_MIN_INTERVAL) || idle >= STATE_KEEPALIVE;
        let state_to_send = if send_state_now {
            Some(current_state)
        } else {
            None
        };
        let packet = guard.sender.poll(now);
        let sent_history = packet.is_some();
        drop(guard);

        if let Some(state) = state_to_send {
            send_state(&crypt, &udp, &key_pos, &stats, state_seq, &state, &mut log);
            state_seq = state_seq.wrapping_add(1);
            last_sent_state = state;
            last_state_send = now;
        }
        if let Some(packet) = packet {
            let is_tail = last_sent_packet.as_ref() == Some(&packet);
            send_history(&crypt, &udp, &key_pos, &stats, &packet, &mut log);
            if is_tail {
                stats.tails.fetch_add(1, Ordering::Relaxed);
            } else {
                stats.history_packets.fetch_add(1, Ordering::Relaxed);
            }
            last_sent_packet = Some(packet);
        }
        if state_to_send.is_none() && !sent_history {
            let guard = shared.lock().expect("feedback shared state poisoned");
            let (guard, result) = cond
                .wait_timeout(guard, LOOP_TICK)
                .expect("feedback condvar poisoned");
            drop(guard);
            if result.timed_out() {
                continue;
            }
        }
    }
}

/// Wire logging state: trace mode plus the first packets of each kind.
struct WireLog {
    trace: bool,
    first_packets: usize,
}

fn send_state(
    crypt: &GkCrypt,
    udp: &Arc<UdpSocket>,
    key_pos: &Arc<AtomicU64>,
    stats: &Arc<FeedbackStats>,
    seq: u16,
    state: &ControllerState,
    log: &mut WireLog,
) {
    // Motion is sent neutral until the motion path is calibrated; the payload
    // content matches chiaki's idle state (accel_y = 1 g, like chiaki's
    // chiaki_controller_state_set_idle).
    let mut neutral = *state;
    neutral.gyro = [0.0; 3];
    neutral.accel = [0.0, 1.0, 0.0];
    neutral.orientation = [0.0, 0.0, 0.0, 1.0];
    let payload = feedback::encode_feedback_state(&neutral);
    log_first_packet(log, "state", seq, 1, &payload);
    let bytes = build_packet(
        crypt,
        key_pos,
        PacketType::FeedbackState as u8,
        seq,
        0,
        &payload,
    );
    match udp_send(udp, &bytes) {
        Some(micros) => {
            stats.state_sent.fetch_add(1, Ordering::Relaxed);
            update_send_max(stats, micros);
        }
        None => {
            stats.send_errors.fetch_add(1, Ordering::Relaxed);
        }
    }
}

fn send_history(
    crypt: &GkCrypt,
    udp: &Arc<UdpSocket>,
    key_pos: &Arc<AtomicU64>,
    stats: &Arc<FeedbackStats>,
    packet: &HistoryPacket,
    log: &mut WireLog,
) {
    log_first_packet(log, "history", packet.seq, packet.count, &packet.payload);
    let bytes = build_packet(
        crypt,
        key_pos,
        PacketType::FeedbackHistory as u8,
        packet.seq,
        packet.count.saturating_sub(1),
        &packet.payload,
    );
    if log.trace {
        eprintln!(
            "feedback: history send seq={} count={} len={}",
            packet.seq,
            packet.count,
            packet.payload.len()
        );
    }
    match udp_send(udp, &bytes) {
        Some(micros) => {
            update_send_max(stats, micros);
        }
        None => {
            stats.send_errors.fetch_add(1, Ordering::Relaxed);
        }
    }
}

fn update_send_max(stats: &Arc<FeedbackStats>, micros: u64) {
    let max = stats.send_max_us.load(Ordering::Relaxed);
    if micros > max {
        stats.send_max_us.store(micros, Ordering::Relaxed);
    }
}

/// Builds the wire packet: 12-byte header (type, seq, count-1, key_pos, GMAC)
/// plus the encrypted payload, exactly like chiaki `takion.c`.
fn build_packet(
    crypt: &GkCrypt,
    key_pos: &Arc<AtomicU64>,
    kind: u8,
    seq: u16,
    count_minus_one: u8,
    payload: &[u8],
) -> Vec<u8> {
    let advance = payload.len() + 16;
    let advance = advance + advance % 16;
    let reserved = key_pos.fetch_add(advance as u64, Ordering::Relaxed);
    let mut encrypted = payload.to_vec();
    crypt.crypt(reserved + 16, &mut encrypted);
    let mut packet = vec![kind];
    packet.extend(seq.to_be_bytes());
    packet.push(count_minus_one);
    packet.extend((reserved as u32).to_be_bytes());
    packet.extend(0_u32.to_be_bytes());
    packet.extend(&encrypted);
    let mac = crypt.gmac(reserved, &packet);
    packet[8..12].copy_from_slice(&mac);
    packet
}

/// Sends one datagram, returning the send duration in microseconds.
fn udp_send(udp: &Arc<UdpSocket>, packet: &[u8]) -> Option<u64> {
    let start = Instant::now();
    let result = udp.send(packet);
    let elapsed = start.elapsed().as_micros() as u64;
    if elapsed > 1000 {
        eprintln!(
            "feedback: slow udp send took {elapsed} us len={}",
            packet.len()
        );
    }
    result.ok().map(|_| elapsed)
}

fn log_first_packet(log: &mut WireLog, kind: &str, seq: u16, count: u8, payload: &[u8]) {
    if !log.trace && log.first_packets >= 5 {
        return;
    }
    let mut hex = String::new();
    for byte in payload {
        use std::fmt::Write;
        let _ = write!(hex, "{byte:02x}");
    }
    eprintln!("feedback: {kind} seq={seq} count={count} bytes={hex}");
    log.first_packets += 1;
}

#[cfg(test)]
mod tests {
    use super::*;
    use reflet_core::feedback::{diff_buttons, ControllerState, CROSS};

    fn decrypt_payload(crypt: &GkCrypt, packet: &[u8]) -> Vec<u8> {
        let key_pos = u32::from_be_bytes([packet[4], packet[5], packet[6], packet[7]]) as u64;
        let mut payload = packet[12..].to_vec();
        crypt.crypt(key_pos + 16, &mut payload);
        payload
    }

    fn header_key_pos(packet: &[u8]) -> u64 {
        u32::from_be_bytes([packet[4], packet[5], packet[6], packet[7]]) as u64
    }

    #[test]
    fn feedback_thread_emits_wire_packets_with_tails() {
        let receiver = UdpSocket::bind("127.0.0.1:0").expect("receiver bind");
        let receiver_addr = receiver.local_addr().expect("receiver addr");
        let sender = Arc::new(UdpSocket::bind("127.0.0.1:0").expect("sender bind"));
        sender.connect(receiver_addr).expect("connect");
        let _ = receiver.set_read_timeout(Some(Duration::from_millis(50)));

        let crypt = Arc::new(GkCrypt::new(2, &[0x42; 16], &[0x24; 32]).expect("crypt"));
        let key_pos = Arc::new(AtomicU64::new(0));
        let upstream = FeedbackUpstream::start(Arc::clone(&crypt), sender, key_pos, false);

        // one cross press produces exactly one history event
        let mut pressed = ControllerState::default();
        pressed.buttons |= CROSS;
        let events = diff_buttons(&ControllerState::default(), &pressed);
        assert_eq!(events.len(), 1);
        upstream.push_state(pressed);
        upstream.push_events(events);

        // collect: initial state, keepalive states, the history packet and tails
        let mut datagrams: Vec<Vec<u8>> = Vec::new();
        let deadline = Instant::now() + Duration::from_millis(300);
        while Instant::now() < deadline {
            let mut buf = vec![0_u8; 2048];
            if let Ok((size, _)) = receiver.recv_from(&mut buf) {
                buf.truncate(size);
                datagrams.push(buf);
            }
        }
        drop(upstream);

        let history_type = PacketType::FeedbackHistory as u8;
        let state_type = PacketType::FeedbackState as u8;
        let histories: Vec<Vec<u8>> = datagrams
            .iter()
            .filter(|d| !d.is_empty() && d[0] & 0x0f == history_type)
            .cloned()
            .collect();
        let states: Vec<Vec<u8>> = datagrams
            .iter()
            .filter(|d| !d.is_empty() && d[0] & 0x0f == state_type)
            .cloned()
            .collect();
        assert!(!states.is_empty(), "at least one feedback state");
        assert!(!histories.is_empty(), "at least one history packet");

        // the fresh history packet: count-1 byte, decrypted cross press,
        // and a GMAC that verifies against the recomputed tag
        let packet = histories.first().expect("history packet");
        assert_eq!(packet[3], 0, "count-1 for a single event");
        assert_eq!(decrypt_payload(&crypt, packet), vec![0x80, 0x88, 0xff]);
        let mut verify = packet.clone();
        verify[8..12].fill(0);
        let mac = crypt.gmac(header_key_pos(packet), &verify);
        assert_eq!(&packet[8..12], &mac[..4], "GMAC must verify");

        // a tail resend follows with the same seq and the same decrypted
        // payload: idempotent on the console (the encrypted bytes differ
        // because the key position advances)
        let seq = u16::from_be_bytes([packet[1], packet[2]]);
        let fresh_payload = decrypt_payload(&crypt, packet);
        let tail = histories.iter().skip(1).any(|tail| {
            u16::from_be_bytes([tail[1], tail[2]]) == seq
                && tail[3] == packet[3]
                && decrypt_payload(&crypt, tail) == fresh_payload
        });
        assert!(tail, "a tail resend of seq {seq} must be emitted");

        // every state packet decrypts to a 28-byte v12 payload with the
        // neutral marker, whatever the button state (buttons live in history)
        for state in &states {
            let payload = decrypt_payload(&crypt, state);
            assert_eq!(payload.len(), 0x1c);
            assert_eq!(payload[0], 0xa0);
        }
    }
}
