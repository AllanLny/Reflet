//! Feedback-history encoding: chiaki's window and tail state machine.
//!
//! One packet is queued per event. The payload carries the whole recent
//! buffer newest-first, the packet seq is the newest event's seq, and the
//! count is the number of events in the payload. The console keeps the last
//! applied seq and applies only the events whose seq moved, so a retransmission
//! of the same packet changes nothing and a lost packet is recovered by the
//! window of the next one.
//!
//! Reference: chiaki-ng `lib/src/feedbacksender.c` and `lib/src/feedback.c`.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use crate::feedback::HistoryEvent;

/// Ring buffer of recent events (newest at the front).
const BUFFER_SIZE: usize = 0x10;
/// Events kept in the buffer between packets; chiaki truncates after each
/// flush so analog L2/R2 value changes cannot push a button release out of
/// the recovery window.
const RESEND_EVENT_COUNT: usize = 0x8;
/// Queued packets waiting to be sent (chiaki `0x40`).
const PACKET_QUEUE_SIZE: usize = 0x40;
/// Tail resend offsets after the newest packet (ms). The same packet is sent
/// again with the same seq, count and payload: idempotent on the console.
const TAIL_MS: [u64; 4] = [20, 50, 100, 200];

/// One encoded feedback-history packet, ready for the wire.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryPacket {
    /// Sequence number of the newest event in the payload.
    pub seq: u16,
    /// Number of events in the payload.
    pub count: u8,
    /// Encoded events, newest first.
    pub payload: Vec<u8>,
}

/// Owns history sequence numbers, the recovery window and the tail schedule.
#[derive(Default)]
pub struct FeedbackSender {
    next_event_seq: u16,
    buffer: VecDeque<HistoryEvent>,
    queue: VecDeque<HistoryPacket>,
    last_packet: Option<HistoryPacket>,
    tail_index: usize,
    last_sent_at: Option<Instant>,
    queue_drops: u64,
}

impl FeedbackSender {
    /// Creates an empty sender.
    pub fn new() -> Self {
        Self::default()
    }

    /// Records transitions and queues one packet per event, mirroring chiaki's
    /// flush-on-push: each packet carries the whole buffer at that moment.
    pub fn record(&mut self, events: &[HistoryEvent]) -> usize {
        for event in events {
            self.next_event_seq = self.next_event_seq.wrapping_add(1);
            self.buffer.push_front(*event);
            if self.buffer.len() > BUFFER_SIZE {
                self.buffer.pop_back();
            }
            let packet = HistoryPacket {
                seq: self.next_event_seq.wrapping_sub(1),
                count: self.buffer.len() as u8,
                payload: self.format_buffer(),
            };
            if self.queue.len() >= PACKET_QUEUE_SIZE {
                self.queue.pop_front();
                self.queue_drops = self.queue_drops.saturating_add(1);
            }
            self.queue.push_back(packet);
            if self.buffer.len() > RESEND_EVENT_COUNT {
                self.buffer.truncate(RESEND_EVENT_COUNT);
            }
        }
        events.len()
    }

    fn format_buffer(&self) -> Vec<u8> {
        let mut payload = Vec::with_capacity(self.buffer.len() * 5);
        for event in &self.buffer {
            payload.extend_from_slice(&event.buf[..event.len]);
        }
        payload
    }

    /// Returns the next packet to send: the oldest queued packet, or the tail
    /// resend of the last sent packet when nothing new is queued.
    pub fn poll(&mut self, now: Instant) -> Option<HistoryPacket> {
        if let Some(packet) = self.queue.pop_front() {
            self.last_packet = Some(packet.clone());
            self.tail_index = 0;
            self.last_sent_at = Some(now);
            return Some(packet);
        }
        let packet = self.last_packet.clone()?;
        let sent_at = self.last_sent_at?;
        if self.tail_index >= TAIL_MS.len() {
            return None;
        }
        if now < sent_at + Duration::from_millis(TAIL_MS[self.tail_index]) {
            return None;
        }
        self.tail_index += 1;
        Some(packet)
    }

    /// Packets dropped from the queue because it overflowed.
    pub fn queue_drops(&self) -> u64 {
        self.queue_drops
    }

    /// Packets waiting to be sent.
    pub fn queued_packets(&self) -> usize {
        self.queue.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::feedback::{HistoryEvent, CROSS, DPAD_DOWN, OPTIONS};

    fn press(code: u8) -> HistoryEvent {
        let mut buf = [0_u8; 5];
        buf[0] = 0x80;
        buf[1] = code;
        buf[2] = 0xff;
        HistoryEvent { buf, len: 3 }
    }

    fn release(code: u8) -> HistoryEvent {
        let mut buf = [0_u8; 5];
        buf[0] = 0x80;
        buf[1] = code;
        HistoryEvent { buf, len: 3 }
    }

    fn events_of(packet: &HistoryPacket) -> Vec<(u8, u8)> {
        // decode events for assertions: digital/analog are 3 bytes, stateful
        // 2 bytes, touchpad 5 bytes
        let mut out = Vec::new();
        let mut i = 0;
        while i + 1 < packet.payload.len() {
            let code = packet.payload[i + 1];
            let len = if matches!(code, 0x80..=0x8b) {
                3
            } else if code == 0xc0 || code == 0xd0 {
                5
            } else {
                2
            };
            if i + len > packet.payload.len() {
                break;
            }
            out.push((code, packet.payload[i + 2]));
            i += len;
        }
        out
    }

    #[test]
    fn one_event_is_one_packet() {
        let now = Instant::now();
        let mut sender = FeedbackSender::new();
        sender.record(&[press(0x88)]);
        let packet = sender.poll(now).expect("one packet");
        assert_eq!(packet.seq, 0);
        assert_eq!(packet.count, 1);
        assert_eq!(packet.payload, vec![0x80, 0x88, 0xff]);
        assert_eq!(sender.queued_packets(), 0);
    }

    #[test]
    fn each_event_queues_a_packet_with_the_growing_window() {
        let now = Instant::now();
        let mut sender = FeedbackSender::new();
        sender.record(&[release(0x88), press(0x89)]);
        let first = sender.poll(now).expect("first packet");
        assert_eq!((first.seq, first.count), (0, 1));
        assert_eq!(events_of(&first), vec![(0x88, 0x00)]);
        let second = sender.poll(now).expect("second packet");
        assert_eq!((second.seq, second.count), (1, 2));
        // newest first: the press leads, the release rides along for recovery
        assert_eq!(events_of(&second), vec![(0x89, 0xff), (0x88, 0x00)]);
    }

    #[test]
    fn buffer_truncates_to_eight_after_flush() {
        let now = Instant::now();
        let mut sender = FeedbackSender::new();
        for i in 0..12_u8 {
            sender.record(&[press(0x80 + i)]);
        }
        // the queue is FIFO: drain it, the newest packet carries the window
        let mut last = None;
        while let Some(packet) = sender.poll(now) {
            last = Some(packet);
        }
        let packet = last.expect("newest packet");
        assert_eq!(packet.seq, 11);
        assert_eq!(packet.count, 9);
        let decoded = events_of(&packet);
        assert_eq!(decoded.len(), 9);
        assert_eq!(decoded[0], (0x8b, 0xff)); // newest event leads
        assert_eq!(decoded[8], (0x83, 0xff)); // 8 events of recovery window
    }

    #[test]
    fn tail_resends_the_same_packet_and_stops() {
        let now = Instant::now();
        let mut sender = FeedbackSender::new();
        sender.record(&[release(0x83)]);
        let first = sender.poll(now).expect("packet");
        for (offset, due) in TAIL_MS.iter().enumerate() {
            let tail = sender
                .poll(now + Duration::from_millis(*due))
                .unwrap_or_else(|| panic!("tail {offset}"));
            assert_eq!(tail, first, "tail must resend the identical packet");
        }
        assert!(sender.poll(now + Duration::from_millis(400)).is_none());
    }

    #[test]
    fn a_new_packet_restarts_the_tail_schedule() {
        let now = Instant::now();
        let mut sender = FeedbackSender::new();
        sender.record(&[release(0x83)]);
        let _ = sender.poll(now);
        let tail = sender
            .poll(now + Duration::from_millis(20))
            .expect("tail 1");
        sender.record(&[press(0x84)]);
        let fresh = sender
            .poll(now + Duration::from_millis(21))
            .expect("new packet");
        assert_eq!(fresh.seq, 1);
        // the fresh packet restarted the schedule: no tail is due at its own
        // send time, the first tail arrives 20 ms later
        assert!(sender.poll(now + Duration::from_millis(21)).is_none());
        assert_eq!(
            sender.poll(now + Duration::from_millis(41)),
            Some(fresh.clone()),
            "tail of the fresh packet"
        );
        assert_ne!(tail.seq, fresh.seq);
    }

    #[test]
    fn queue_overflow_drops_the_oldest_packet() {
        let mut sender = FeedbackSender::new();
        for i in 0..(PACKET_QUEUE_SIZE + 4) as u8 {
            sender.record(&[press(0x80 + (i % 0x10))]);
        }
        assert!(sender.queue_drops() >= 4);
        let now = Instant::now();
        let packet = sender.poll(now).expect("newest packet survives");
        // the oldest queued packet is the one that followed the dropped ones
        assert_eq!(packet.seq, 4);
    }

    /// The console rule, from chiaki `feedbacksender.c:17-27`: the console
    /// keeps the last applied seq and applies only the events whose seq
    /// moved, reading the newest-first payload from its start.
    struct ConsoleRule {
        last_applied: Option<u16>,
        applied: Vec<u16>,
    }

    impl ConsoleRule {
        fn apply(&mut self, packet: &HistoryPacket) {
            let seq = packet.seq;
            let moved = match self.last_applied {
                // first packet: the console applies the whole window it carries
                None => packet.count as u16,
                Some(last) => seq.wrapping_sub(last),
            };
            // circular comparison: a late tail resend has a huge wrapping delta
            // and is ignored, which makes resends idempotent
            if moved == 0 || (self.last_applied.is_some() && moved > 0x8000) {
                return;
            }
            let take = moved.min(u16::from(packet.count));
            for offset in 0..take {
                self.applied.push(seq.wrapping_sub(offset));
            }
            self.last_applied = Some(seq);
        }
    }

    fn run_network(event_count: u16, loss_rate: f64, seed: u64) -> (Vec<u16>, Vec<u16>) {
        let mut sender = FeedbackSender::new();
        let mut generated = Vec::new();
        for seq in 0..event_count {
            sender.record(&[press(0x80 + (seq % 8) as u8)]);
            generated.push(seq);
        }
        // deterministic pseudo-random delivery
        let mut state = seed.max(1);
        let mut rng = move || {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (state >> 32) as f64 / u32::MAX as f64
        };
        let now = Instant::now();
        let mut delivered: Vec<HistoryPacket> = Vec::new();
        // interleave queue drains with tail resends, like the real thread
        for _ in 0..(event_count * 3) {
            if let Some(packet) = sender.poll(now) {
                if rng() >= loss_rate {
                    delivered.push(packet);
                }
            } else {
                break;
            }
        }
        // tails fire after their offsets; model them by polling again with
        // advanced clocks so tails are delivered too
        for millis in [20_u64, 50, 100, 200, 220, 250, 300, 400] {
            let now = Instant::now() + Duration::from_millis(millis);
            while let Some(packet) = sender.poll(now) {
                if rng() >= loss_rate {
                    delivered.push(packet);
                }
            }
        }
        let mut console = ConsoleRule {
            last_applied: None,
            applied: Vec::new(),
        };
        for packet in &delivered {
            console.apply(packet);
        }
        (generated, console.applied)
    }

    #[test]
    fn console_applies_every_event_exactly_once_without_loss() {
        let (generated, applied) = run_network(50, 0.0, 42);
        assert_eq!(
            applied, generated,
            "no loss: every event applied once, in order"
        );
    }

    #[test]
    fn console_recovers_lost_packets_from_the_window() {
        // up to 20% loss: the 8-event recovery window catches up, so every
        // generated event is applied exactly once. Catch-up applies the
        // payload newest-first, so the applied order may locally invert; the
        // set of applied seqs must still be the full stream.
        for seed in 1..8_u64 {
            let (generated, applied) = run_network(40, 0.2, seed);
            let mut seen = std::collections::HashSet::new();
            for seq in &applied {
                assert!(seen.insert(*seq), "duplicate application of seq {seq}");
            }
            let mut sorted = applied.clone();
            sorted.sort_unstable();
            assert_eq!(
                sorted, generated,
                "seed {seed}: loss recovered by the window"
            );
        }
    }

    #[test]
    fn console_never_applies_an_event_twice_under_loss_and_duplication() {
        // heavy loss plus tail duplication: no seq is applied twice, and the
        // applied stream stays within the generated stream
        for seed in 1..8_u64 {
            let (generated, applied) = run_network(30, 0.35, seed);
            let mut seen = std::collections::HashSet::new();
            for seq in &applied {
                assert!(seen.insert(*seq), "duplicate application of seq {seq}");
                assert!(
                    generated.contains(seq),
                    "applied seq {seq} was never generated"
                );
            }
            // a late tail of an old packet is ignored by the console's circular
            // seq comparison, so it can never re-apply an old event
            // (uniqueness is already asserted above via `seen`)
        }
    }

    #[test]
    fn sequence_wraps_and_the_console_rule_survives_it() {
        let mut sender = FeedbackSender {
            next_event_seq: u16::MAX - 2,
            ..Default::default()
        };
        for i in 0..6_u8 {
            sender.record(&[press(0x80 + i)]);
        }
        let now = Instant::now();
        let mut console = ConsoleRule {
            last_applied: None,
            applied: Vec::new(),
        };
        while let Some(packet) = sender.poll(now) {
            console.apply(&packet);
        }
        // seqs MAX-2 .. MAX+3 (wrapping to 0..2): all applied once, in order
        assert_eq!(
            console.applied,
            vec![u16::MAX - 2, u16::MAX - 1, u16::MAX, 0, 1, 2]
        );
    }

    #[test]
    fn a_late_tail_after_newer_packets_is_ignored_by_the_console() {
        let mut console = ConsoleRule {
            last_applied: None,
            applied: Vec::new(),
        };
        let fresh = HistoryPacket {
            seq: 10,
            count: 1,
            payload: vec![0x80, 0x88, 0xff],
        };
        console.apply(&fresh);
        // a late tail of an old packet (seq 5) must not re-apply anything
        let late_tail = HistoryPacket {
            seq: 5,
            count: 1,
            payload: vec![0x80, 0x83, 0x00],
        };
        console.apply(&late_tail);
        assert_eq!(console.applied, vec![10]);
    }

    #[test]
    fn diff_order_matches_chiaki_releases_then_presses() {
        use crate::feedback::{diff_buttons, ControllerState};
        let mut previous = ControllerState::default();
        previous.buttons |= CROSS | DPAD_DOWN;
        let mut current = ControllerState::default();
        current.buttons |= OPTIONS;
        let events = diff_buttons(&previous, &current);
        // release cross, release down, then press options
        assert_eq!(events.len(), 3);
        assert_eq!(events[0].buf[1], 0x88); // cross release
        assert_eq!(events[0].len, 3);
        assert_eq!(events[1].buf[1], 0x81); // down release
        assert_eq!(events[2].buf[1], 0xac); // options press (stateful)
        assert_eq!(events[2].len, 2);
    }
}
