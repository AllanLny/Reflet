//! Reordering and reassembly for Takion control data.
//!
//! Control data is carried on the reliable Takion channel. One logical message
//! can span several datagrams, and the first fragment carries the message data
//! type byte. The console expects cumulative acknowledgements for complete
//! messages; without them its send window eventually closes and the session is
//! dropped with a heartbeat failure.

use std::collections::BTreeMap;

const MAX_PENDING: usize = 64;

/// One fragment received from the control data channel.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Fragment {
    channel: u16,
    data: Vec<u8>,
    last: bool,
}

/// A complete control message after fragment reassembly.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ControlMessage {
    /// Sequence number of the first fragment.
    pub first_seq: u32,
    /// Sequence number of the last fragment.
    pub last_seq: u32,
    /// Takion channel.
    pub channel: u16,
    /// Message data type (first byte of the first fragment).
    pub data_type: u8,
    /// Message payload, excluding the data type byte.
    pub payload: Vec<u8>,
}

/// Reorders control fragments and emits complete messages in sequence order.
#[derive(Default)]
pub struct ControlReassembler {
    pending: BTreeMap<u32, Fragment>,
    next: Option<u32>,
    ack_high: Option<u32>,
    dropped: u64,
}

impl ControlReassembler {
    /// Adds one fragment and returns every message that became complete in
    /// sequence order.
    pub fn push(
        &mut self,
        seq: u32,
        channel: u16,
        data: Vec<u8>,
        last: bool,
    ) -> Vec<ControlMessage> {
        if self.pending.contains_key(&seq) {
            return Vec::new();
        }
        if let Some(next) = self.next {
            // A delayed duplicate of an already-emitted message must not stay
            // in the reorder window forever.
            if !seq_at_or_after(seq, next) {
                self.dropped = self.dropped.saturating_add(1);
                return Vec::new();
            }
        }
        self.pending.insert(
            seq,
            Fragment {
                channel,
                data,
                last,
            },
        );
        if self.next.is_none() {
            self.next = Some(seq);
        }
        if self.pending.len() > MAX_PENDING {
            self.dropped = self.dropped.saturating_add(1);
            self.pending.clear();
            self.next = None;
            self.ack_high = None;
            return Vec::new();
        }
        self.drain()
    }

    /// Highest sequence number of a complete message that has been emitted.
    pub fn ack_high(&self) -> Option<u32> {
        self.ack_high
    }

    /// Number of fragments waiting for an earlier sequence or the last
    /// fragment of their message.
    pub fn pending_len(&self) -> usize {
        self.pending.len()
    }

    /// Fragments discarded because the bounded reorder window overflowed.
    pub fn dropped(&self) -> u64 {
        self.dropped
    }

    /// Drops all state, for example after a new Takion session.
    pub fn reset(&mut self) {
        self.pending.clear();
        self.next = None;
        self.ack_high = None;
        self.dropped = 0;
    }

    fn drain(&mut self) -> Vec<ControlMessage> {
        let mut messages = Vec::new();
        while let Some(next) = self.next {
            let Some(first) = self.pending.get(&next) else {
                break;
            };
            let mut last_seq = if first.last { Some(next) } else { None };
            if last_seq.is_none() {
                let mut cursor = next;
                for _ in 0..MAX_PENDING {
                    let Some(fragment) = self.pending.get(&cursor) else {
                        break;
                    };
                    if fragment.last {
                        last_seq = Some(cursor);
                        break;
                    }
                    cursor = cursor.wrapping_add(1);
                }
            }
            let Some(last_seq) = last_seq else {
                break;
            };

            let channel = first.channel;
            let Some(first_data) = self
                .pending
                .get(&next)
                .map(|fragment| fragment.data.clone())
            else {
                break;
            };
            let Some(&data_type) = first_data.first() else {
                // A valid first fragment always carries the data type byte.
                self.pending.remove(&next);
                self.next = Some(next.wrapping_add(1));
                continue;
            };
            let mut payload = Vec::new();
            payload.extend_from_slice(&first_data[1..]);
            let mut cursor = next.wrapping_add(1);
            while cursor != last_seq.wrapping_add(1) {
                let Some(fragment) = self.pending.get(&cursor) else {
                    break;
                };
                payload.extend_from_slice(&fragment.data);
                cursor = cursor.wrapping_add(1);
            }
            if cursor != last_seq.wrapping_add(1) {
                break;
            }

            let mut remove = next;
            while remove != last_seq.wrapping_add(1) {
                self.pending.remove(&remove);
                remove = remove.wrapping_add(1);
            }
            self.next = Some(last_seq.wrapping_add(1));
            self.ack_high = Some(last_seq);
            messages.push(ControlMessage {
                first_seq: next,
                last_seq,
                channel,
                data_type,
                payload,
            });
        }
        messages
    }
}

fn seq_at_or_after(seq: u32, next: u32) -> bool {
    seq == next || (seq.wrapping_sub(next) as i32) > 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emits_a_single_fragment_message() {
        let mut channel = ControlReassembler::default();
        let messages = channel.push(7, 1, vec![0, 0x08, 0x03], true);
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].first_seq, 7);
        assert_eq!(messages[0].last_seq, 7);
        assert_eq!(messages[0].data_type, 0);
        assert_eq!(messages[0].payload, vec![0x08, 0x03]);
        assert_eq!(channel.ack_high(), Some(7));
    }

    #[test]
    fn reassembles_fragments_and_strips_the_first_prefix_once() {
        let mut channel = ControlReassembler::default();
        assert!(channel.push(1, 1, vec![0, 0xaa], false).is_empty());
        let messages = channel.push(2, 1, vec![0xbb, 0xcc], true);
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].payload, vec![0xaa, 0xbb, 0xcc]);
        assert_eq!(messages[0].last_seq, 2);
    }

    #[test]
    fn waits_for_a_missing_fragment() {
        let mut channel = ControlReassembler::default();
        assert!(channel.push(1, 1, vec![0, 0xaa], false).is_empty());
        assert!(channel.push(3, 1, vec![0xcc], true).is_empty());
        let messages = channel.push(2, 1, vec![0xbb], false);
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].payload, vec![0xaa, 0xbb, 0xcc]);
        assert_eq!(messages[0].first_seq, 1);
        assert_eq!(channel.ack_high(), Some(3));
    }

    #[test]
    fn ignores_duplicate_fragments() {
        let mut channel = ControlReassembler::default();
        assert!(channel.push(1, 1, vec![0, 0xaa], false).is_empty());
        assert!(channel.push(1, 1, vec![0, 0xaa], false).is_empty());
        let messages = channel.push(2, 1, vec![0xbb], true);
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].payload, vec![0xaa, 0xbb]);
    }

    #[test]
    fn ignores_a_duplicate_after_the_message_was_emitted() {
        let mut channel = ControlReassembler::default();
        let messages = channel.push(1, 1, vec![0, 0xaa], true);
        assert_eq!(messages.len(), 1);
        assert!(channel.push(1, 1, vec![0, 0xaa], true).is_empty());
        assert_eq!(channel.pending_len(), 0);
        let messages = channel.push(2, 1, vec![0, 0xbb], true);
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].payload, vec![0xbb]);
    }

    #[test]
    fn sequence_wrap_is_contiguous() {
        let mut channel = ControlReassembler::default();
        assert!(channel.push(u32::MAX, 1, vec![0, 0xaa], false).is_empty());
        let messages = channel.push(0, 1, vec![0xbb], true);
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].first_seq, u32::MAX);
        assert_eq!(messages[0].last_seq, 0);
        assert_eq!(channel.ack_high(), Some(0));
    }
}
