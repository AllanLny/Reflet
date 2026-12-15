//! RUDP framing and handshake used by the PSN control and registration paths.
//!
//! Ported from chiaki-ng's `rudp.c` through the C++ reference: 8-byte frames
//! with a 12-bit length, big-endian counters, nested messages and the
//! INIT/COOKIE/SESSION/ACK exchange.

use std::collections::VecDeque;
use std::fmt;
use std::time::{Duration, Instant};

/// Resend timeout for buffered ctrl messages (chiaki rudpsendbuffer.c).
const RUDP_RESEND_TIMEOUT_MS: u64 = 400;
/// Give-up threshold for buffered ctrl messages (chiaki RUDP_DATA_RESEND_TRIES_MAX).
const RUDP_RESEND_TRIES_MAX: u64 = 25;
/// Buffered ctrl message slots (chiaki RUDP_SEND_BUFFER_SIZE).
const RUDP_SEND_BUFFER_SIZE: usize = 16;

/// RUDP packet type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u16)]
pub enum RudpPacketType {
    /// INIT request.
    InitRequest = 0x8030,
    /// INIT response.
    InitResponse = 0xD000,
    /// COOKIE request.
    CookieRequest = 0x9030,
    /// COOKIE response.
    CookieResponse = 0xA030,
    /// Session message.
    SessionMessage = 0x2030,
    /// Stream switch acknowledgement.
    StreamConnectionSwitchAck = 0x242E,
    /// Acknowledgement.
    Ack = 0x2430,
    /// CTRL message.
    CtrlMessage = 0x0230,
    /// Unknown.
    Unknown = 0x022F,
    /// Finish.
    Finish = 0xC000,
}

impl TryFrom<u16> for RudpPacketType {
    type Error = RudpError;

    fn try_from(value: u16) -> Result<Self, Self::Error> {
        Ok(match value {
            0x8030 => Self::InitRequest,
            0xD000 => Self::InitResponse,
            0x9030 => Self::CookieRequest,
            0xA030 => Self::CookieResponse,
            0x2030 => Self::SessionMessage,
            0x242E => Self::StreamConnectionSwitchAck,
            0x2430 => Self::Ack,
            0x0230 => Self::CtrlMessage,
            0x022F => Self::Unknown,
            0xC000 => Self::Finish,
            other => {
                return Err(RudpError::Protocol(format!(
                    "unknown RUDP type {other:#06x}"
                )))
            }
        })
    }
}

/// RUDP frame size.
pub const RUDP_HEADER_SIZE: usize = 8;
/// RUDP constant.
pub const RUDP_CONSTANT: u32 = 0x244F_244F;
/// Datagram size used by the PSN transport.
pub const RUDP_DATAGRAM_SIZE: usize = 1500;
/// Default receive timeout.
pub const RUDP_TIMEOUT: Duration = Duration::from_millis(1000);

/// RUDP failures.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RudpError {
    /// Transport failure or timeout.
    Io(String),
    /// Malformed or unexpected message.
    Protocol(String),
    /// Unsupported request.
    InvalidArgument(String),
}

impl fmt::Display for RudpError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(message) => write!(formatter, "RUDP transport error: {message}"),
            Self::Protocol(message) => write!(formatter, "RUDP protocol error: {message}"),
            Self::InvalidArgument(message) => write!(formatter, "RUDP argument error: {message}"),
        }
    }
}

impl std::error::Error for RudpError {}

/// One RUDP message, optionally nested.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RudpMessage {
    /// Packet type.
    pub packet_type: RudpPacketType,
    /// High byte of the packet type.
    pub subtype: u8,
    /// Remote counter decoded from the first data bytes.
    pub remote_counter: u16,
    /// Frame data.
    pub data: Vec<u8>,
    /// Nested message.
    pub sub: Option<Box<RudpMessage>>,
}

impl RudpMessage {
    /// Creates a message.
    pub fn new(packet_type: RudpPacketType) -> Self {
        Self {
            packet_type,
            subtype: (packet_type as u16 >> 8) as u8,
            remote_counter: 0,
            data: Vec::new(),
            sub: None,
        }
    }
}

fn be16(data: &[u8]) -> u16 {
    u16::from_be_bytes([data[0], data[1]])
}

fn be32(data: &[u8]) -> u32 {
    u32::from_be_bytes([data[0], data[1], data[2], data[3]])
}

fn put_u16(out: &mut Vec<u8>, value: u16) {
    out.extend_from_slice(&value.to_be_bytes());
}

fn put_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_be_bytes());
}

fn random_bytes(count: usize) -> Vec<u8> {
    let mut bytes = vec![0_u8; count];
    let _ = getrandom::fill(&mut bytes);
    bytes
}

fn random_u16() -> u16 {
    let mut bytes = [0_u8; 2];
    let _ = getrandom::fill(&mut bytes);
    u16::from_le_bytes(bytes)
}

fn random_u32() -> u32 {
    let bytes = random_bytes(4);
    u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

/// Wrapping u16 compare (chiaki chiaki_seq_num_16_lt).
fn seq_num_16_lt(a: u16, b: u16) -> bool {
    (a.wrapping_sub(b) as i16) < 0
}

/// Encodes one RUDP message and its nested message.
pub fn encode_rudp_message(message: &RudpMessage) -> Result<Vec<u8>, RudpError> {
    if message.data.len() > 0x0FFF - RUDP_HEADER_SIZE {
        return Err(RudpError::InvalidArgument(
            "RUDP message exceeds its 12-bit length".into(),
        ));
    }
    let mut out = Vec::with_capacity(RUDP_HEADER_SIZE + message.data.len());
    put_u16(
        &mut out,
        0xC000 | (RUDP_HEADER_SIZE + message.data.len()) as u16,
    );
    put_u32(&mut out, RUDP_CONSTANT);
    put_u16(&mut out, message.packet_type as u16);
    out.extend_from_slice(&message.data);
    if let Some(sub) = &message.sub {
        out.extend(encode_rudp_message(sub)?);
    }
    Ok(out)
}

/// Decodes one RUDP message and its nested message.
pub fn decode_rudp_message(datagram: &[u8]) -> Result<RudpMessage, RudpError> {
    if datagram.len() < RUDP_HEADER_SIZE {
        return Err(RudpError::Protocol("RUDP datagram too short".into()));
    }
    let field = be16(datagram);
    let declared = (field & 0x0FFF) as usize;
    if declared < RUDP_HEADER_SIZE || declared > datagram.len() {
        return Err(RudpError::Protocol("invalid RUDP length".into()));
    }
    if be32(&datagram[2..]) != RUDP_CONSTANT {
        return Err(RudpError::Protocol("invalid RUDP constant".into()));
    }
    let raw_type = be16(&datagram[6..]);
    let packet_type = RudpPacketType::try_from(raw_type).unwrap_or(RudpPacketType::Unknown);
    let mut message = RudpMessage::new(packet_type);
    // Preserve the raw subtype: callers such as the stream switch inspect it
    // for CTRL messages carried by 0x12/0x26/0x36 packets.
    message.subtype = (raw_type >> 8) as u8;
    message.data = datagram[RUDP_HEADER_SIZE..declared].to_vec();
    if message.data.len() >= 2 {
        message.remote_counter = be16(&message.data).wrapping_add(1);
    }
    let remaining = datagram.len() - declared;
    if remaining == 0 {
        return Ok(message);
    }
    if remaining < RUDP_HEADER_SIZE {
        return Err(RudpError::Protocol("truncated nested RUDP message".into()));
    }
    message.sub = Some(Box::new(decode_rudp_message(&datagram[declared..])?));
    Ok(message)
}

/// Transport used by RUDP (a UDP socket or a test queue).
pub trait RudpTransport {
    /// Sends one datagram.
    fn send(&mut self, data: &[u8]) -> Result<(), RudpError>;
    /// Receives one datagram.
    fn recv(&mut self, timeout: Duration) -> Result<Vec<u8>, RudpError>;
}

/// RUDP state machine.
pub struct Rudp<T: RudpTransport> {
    transport: T,
    counter: u16,
    header: u32,
    /// Ctrl messages waiting for their ack (chiaki ChiakiRudpSendBuffer).
    pending: Vec<PendingCtrl>,
}

/// One buffered ctrl message (chiaki ChiakiRudpSendBufferPacket).
struct PendingCtrl {
    /// Push key: the message counter + 1, which the console's ack carries.
    seq: u16,
    /// Resend attempts so far.
    tries: u64,
    /// Last send time (resend after RUDP_RESEND_TIMEOUT_MS).
    last_send: Instant,
    /// The exact serialized bytes to retransmit.
    buf: Vec<u8>,
}

impl<T: RudpTransport> Rudp<T> {
    /// Creates a RUDP link and seeds its counters.
    pub fn new(transport: T) -> Self {
        let counter = random_u16() % 0x5E00 + 0x1FF;
        let header = random_u32().wrapping_add(0x8000);
        Self {
            transport,
            counter,
            header,
            pending: Vec::new(),
        }
    }

    /// Re-seeds the counters for a new session.
    pub fn reset_counter_header(&mut self) {
        self.counter = random_u16() % 0x5E00 + 0x1FF;
        self.header = random_u32().wrapping_add(0x8000);
    }

    /// Current local counter.
    pub fn local_counter(&self) -> u16 {
        self.counter
    }

    /// Header magic used by INIT/COOKIE.
    pub fn header(&self) -> u32 {
        self.header
    }

    fn next_counter(&mut self) -> u16 {
        let current = self.counter;
        self.counter = if current == u16::MAX { 0 } else { current + 1 };
        current
    }

    /// Sends INIT.
    pub fn send_init(&mut self) -> Result<(), RudpError> {
        let counter = self.next_counter();
        let mut message = RudpMessage::new(RudpPacketType::InitRequest);
        put_u16(&mut message.data, counter);
        message
            .data
            .extend_from_slice(&[0x0B, 0x01, 0x01, 0x00, 0x01, 0x00]);
        put_u32(&mut message.data, self.header);
        message.data.extend_from_slice(&[0x05, 0x82]);
        let encoded = encode_rudp_message(&message)?;
        self.transport.send(&encoded)
    }

    /// Sends COOKIE with the console's cookie response appended.
    pub fn send_cookie(&mut self, response: &[u8]) -> Result<(), RudpError> {
        let counter = self.next_counter();
        let mut message = RudpMessage::new(RudpPacketType::CookieRequest);
        put_u16(&mut message.data, counter);
        message
            .data
            .extend_from_slice(&[0x0B, 0x01, 0x01, 0x00, 0x01, 0x00]);
        put_u32(&mut message.data, self.header);
        message.data.extend_from_slice(&[0x05, 0x82]);
        message.data.extend_from_slice(response);
        let encoded = encode_rudp_message(&message)?;
        self.transport.send(&encoded)
    }

    /// Sends a SESSION_MESSAGE carrying a nested CTRL message.
    pub fn send_session_message(
        &mut self,
        remote_counter: u16,
        payload: &[u8],
    ) -> Result<(), RudpError> {
        let counter = self.next_counter();
        let mut sub = RudpMessage::new(RudpPacketType::CtrlMessage);
        put_u16(&mut sub.data, counter);
        sub.data.extend_from_slice(payload);
        let mut message = RudpMessage::new(RudpPacketType::SessionMessage);
        put_u16(&mut message.data, counter);
        put_u16(&mut message.data, remote_counter);
        message.sub = Some(Box::new(sub));
        let encoded = encode_rudp_message(&message)?;
        self.transport.send(&encoded)
    }

    /// Sends a CTRL message and buffers it until the console acks it
    /// (chiaki chiaki_rudp_send_ctrl_message: resends the identical bytes
    /// until the ack arrives, because a reply lost over PSN starves the
    /// console's heartbeat watchdog).
    pub fn send_ctrl_message(&mut self, message: &[u8]) -> Result<(), RudpError> {
        let counter = self.next_counter();
        let mut frame = RudpMessage::new(RudpPacketType::CtrlMessage);
        put_u16(&mut frame.data, counter);
        frame.data.extend_from_slice(message);
        let encoded = encode_rudp_message(&frame)?;
        self.transport.send(&encoded)?;
        self.pending.push(PendingCtrl {
            seq: counter.wrapping_add(1),
            tries: 0,
            last_send: Instant::now(),
            buf: encoded,
        });
        if self.pending.len() > RUDP_SEND_BUFFER_SIZE {
            self.pending.remove(0);
        }
        Ok(())
    }

    /// Sends the stream-switch CTRL frame.
    pub fn send_switch_to_stream(&mut self) -> Result<(), RudpError> {
        let mut frame = Vec::new();
        put_u32(&mut frame, 16);
        put_u16(&mut frame, 0x0d);
        put_u16(&mut frame, 0);
        frame.extend_from_slice(&random_bytes(16));
        self.send_ctrl_message(&frame)
    }

    /// Sends an ACK.
    pub fn send_ack(&mut self, remote_counter: u16) -> Result<(), RudpError> {
        let mut message = RudpMessage::new(RudpPacketType::Ack);
        put_u16(&mut message.data, self.counter);
        put_u16(&mut message.data, remote_counter);
        message.data.extend_from_slice(&[0x00, 0x92]);
        let encoded = encode_rudp_message(&message)?;
        self.transport.send(&encoded)
    }

    /// Sends raw bytes.
    pub fn send_raw(&mut self, data: &[u8]) -> Result<(), RudpError> {
        self.transport.send(data)
    }

    /// Receives and decodes one message, resending buffered ctrl messages
    /// that have not been acked yet.
    pub fn recv(&mut self, timeout: Duration) -> Result<RudpMessage, RudpError> {
        self.service_pending();
        let datagram = self.transport.recv(timeout)?;
        let message = decode_rudp_message(&datagram)?;
        if message.packet_type == RudpPacketType::Ack && message.data.len() >= 4 {
            let acked = be16(&message.data[2..4]);
            self.ack_pending(acked);
        }
        Ok(message)
    }

    /// Retransmits buffered ctrl messages whose ack is late (chiaki
    /// rudp_send_buffer_resend): identical bytes, give-up after
    /// RUDP_RESEND_TRIES_MAX tries.
    fn service_pending(&mut self) {
        let now = Instant::now();
        let mut i = 0;
        while i < self.pending.len() {
            if now.duration_since(self.pending[i].last_send)
                < Duration::from_millis(RUDP_RESEND_TIMEOUT_MS)
            {
                i += 1;
                continue;
            }
            if self.pending[i].tries >= RUDP_RESEND_TRIES_MAX {
                eprintln!("rudp: ctrl ack gave up (seq {})", self.pending[i].seq);
                self.pending.remove(i);
                continue;
            }
            let buf = self.pending[i].buf.clone();
            if let Err(error) = self.transport.send(&buf) {
                eprintln!("rudp: ctrl resend failed: {error}");
            }
            self.pending[i].last_send = now;
            self.pending[i].tries += 1;
            i += 1;
        }
    }

    /// Drops buffered messages covered by one cumulative ack (chiaki
    /// chiaki_rudp_send_buffer_ack).
    fn ack_pending(&mut self, acked: u16) {
        self.pending.retain(|entry| {
            let covered = entry.seq == acked || seq_num_16_lt(entry.seq, acked);
            !covered
        });
    }

    /// Number of buffered ctrl messages (trace value).
    pub fn pending_count(&self) -> usize {
        self.pending.len()
    }

    /// Sends the stream-switch CTRL frame.
    pub fn send_recv(
        &mut self,
        data: &[u8],
        remote_counter: u16,
        send_type: RudpPacketType,
        recv_type: RudpPacketType,
        min_data_size: usize,
        tries: usize,
    ) -> Result<RudpMessage, RudpError> {
        if !is_supported_response(recv_type) {
            return Err(RudpError::InvalidArgument(
                "unsupported RUDP response type".into(),
            ));
        }
        let tries = tries.max(1);
        let mut last = RudpError::Io("no RUDP response".into());
        for _ in 0..tries {
            match send_type {
                RudpPacketType::InitRequest => self.send_init()?,
                RudpPacketType::CookieRequest => self.send_cookie(data)?,
                RudpPacketType::SessionMessage => {
                    self.send_session_message(remote_counter, data)?
                }
                RudpPacketType::Ack => self.send_ack(remote_counter)?,
                other => {
                    return Err(RudpError::InvalidArgument(format!(
                        "unsupported RUDP request type {other:?}"
                    )))
                }
            }
            let received = match self.recv(RUDP_TIMEOUT) {
                Ok(message) => message,
                Err(error @ RudpError::Io(_)) => {
                    last = error;
                    continue;
                }
                Err(error) => return Err(error),
            };
            let mut message = received;
            let mut matched = false;
            loop {
                if matches_response(&message, recv_type) {
                    matched = true;
                    break;
                }
                match message.sub {
                    Some(sub) => message = *sub,
                    None => break,
                }
            }
            if !matched {
                last = RudpError::Protocol("unexpected RUDP message type".into());
                continue;
            }
            if message.data.len() < min_data_size {
                last = RudpError::Protocol("RUDP message payload too short".into());
                continue;
            }
            return Ok(message);
        }
        Err(last)
    }
}

fn matches_response(message: &RudpMessage, expected: RudpPacketType) -> bool {
    match expected {
        RudpPacketType::InitResponse => message.subtype == 0xD0,
        RudpPacketType::CookieResponse => message.subtype == 0xA0,
        RudpPacketType::CtrlMessage => {
            (message.subtype & 0x0F) == 0x02 || (message.subtype & 0x0F) == 0x06
        }
        RudpPacketType::Finish => message.subtype == 0xC0,
        _ => false,
    }
}

fn is_supported_response(packet_type: RudpPacketType) -> bool {
    matches!(
        packet_type,
        RudpPacketType::InitResponse
            | RudpPacketType::CookieResponse
            | RudpPacketType::CtrlMessage
            | RudpPacketType::Finish
    )
}

/// In-memory transport used by tests.
#[derive(Default)]
pub struct QueueTransport {
    /// Datagrams to receive.
    pub inbox: VecDeque<Vec<u8>>,
    /// Datagrams sent.
    pub sent: Vec<Vec<u8>>,
}

impl RudpTransport for QueueTransport {
    fn send(&mut self, data: &[u8]) -> Result<(), RudpError> {
        self.sent.push(data.to_vec());
        Ok(())
    }

    fn recv(&mut self, _timeout: Duration) -> Result<Vec<u8>, RudpError> {
        self.inbox
            .pop_front()
            .ok_or_else(|| RudpError::Io("recv timed out".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn push(transport: &mut QueueTransport, message: &RudpMessage) {
        transport
            .inbox
            .push_back(encode_rudp_message(message).expect("encode"));
    }

    #[test]
    fn nested_messages_round_trip() {
        let mut sub = RudpMessage::new(RudpPacketType::CtrlMessage);
        sub.data = vec![0x02, 0x00, 0xaa];
        let mut message = RudpMessage::new(RudpPacketType::SessionMessage);
        message.data = vec![0x01, 0x00, 0x02, 0x00];
        message.sub = Some(Box::new(sub));
        let encoded = encode_rudp_message(&message).expect("encode");
        let decoded = decode_rudp_message(&encoded).expect("decode");
        assert_eq!(decoded.packet_type, RudpPacketType::SessionMessage);
        assert_eq!(decoded.subtype, 0x20);
        let sub = decoded.sub.expect("nested");
        assert_eq!(sub.packet_type, RudpPacketType::CtrlMessage);
        assert_eq!(sub.data, vec![0x02, 0x00, 0xaa]);
    }

    #[test]
    fn init_cookie_session_handshake() {
        let mut transport = QueueTransport::default();
        let mut init = RudpMessage::new(RudpPacketType::InitResponse);
        init.data = vec![0x01, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x00];
        init.data.extend_from_slice(b"cookie-8");
        push(&mut transport, &init);
        let mut cookie = RudpMessage::new(RudpPacketType::CookieResponse);
        cookie.data = vec![0x02, 0x00, 0x00, 0x92];
        push(&mut transport, &cookie);
        let mut ctrl = RudpMessage::new(RudpPacketType::CtrlMessage);
        ctrl.data = vec![0x03, 0x00, b'O', b'K'];
        let mut session = RudpMessage::new(RudpPacketType::SessionMessage);
        session.data = vec![0x00, 0x01, 0x00, 0x00];
        session.sub = Some(Box::new(ctrl));
        push(&mut transport, &session);

        let mut rudp = Rudp::new(transport);
        let ack = rudp
            .send_recv(
                &[],
                0,
                RudpPacketType::InitRequest,
                RudpPacketType::InitResponse,
                8,
                1,
            )
            .expect("init");
        assert!(ack.data.ends_with(b"cookie-8"));
        let cookie = rudp
            .send_recv(
                b"cookie-8",
                0,
                RudpPacketType::CookieRequest,
                RudpPacketType::CookieResponse,
                2,
                1,
            )
            .expect("cookie");
        assert_eq!(cookie.remote_counter, 0x0201);
        let ctrl = rudp
            .send_recv(
                b"request",
                0,
                RudpPacketType::SessionMessage,
                RudpPacketType::CtrlMessage,
                2,
                1,
            )
            .expect("session");
        assert_eq!(ctrl.data, vec![0x03, 0x00, b'O', b'K']);

        assert_eq!(rudp.transport.sent.len(), 3);
        let init_sent = decode_rudp_message(&rudp.transport.sent[0]).expect("sent init");
        assert_eq!(init_sent.packet_type, RudpPacketType::InitRequest);
        assert_eq!(init_sent.data.len(), 14);
        let session_sent = decode_rudp_message(&rudp.transport.sent[2]).expect("sent session");
        let sub = session_sent.sub.expect("sent sub");
        assert_eq!(sub.packet_type, RudpPacketType::CtrlMessage);
        assert_eq!(&sub.data[2..], b"request");
    }

    #[test]
    fn decodes_unknown_types_for_the_stream_switch() {
        let mut datagram = Vec::new();
        datagram.extend((0xC000u16 | (RUDP_HEADER_SIZE as u16 + 2)).to_be_bytes());
        datagram.extend(RUDP_CONSTANT.to_be_bytes());
        datagram.extend(0x242Cu16.to_be_bytes());
        datagram.extend([0_u8, 0]);
        let message = decode_rudp_message(&datagram).expect("decode");
        assert_eq!(message.packet_type, RudpPacketType::Unknown);
        assert_eq!(message.subtype, 0x24);
    }

    #[test]
    fn malformed_frames_are_rejected() {
        assert!(decode_rudp_message(&[]).is_err());
        let mut encoded = encode_rudp_message(&RudpMessage::new(RudpPacketType::Ack)).unwrap();
        encoded[2] ^= 0xff;
        assert!(decode_rudp_message(&encoded).is_err());
    }

    #[test]
    fn seq_num_16_lt_wraps() {
        assert!(seq_num_16_lt(0, 1));
        assert!(seq_num_16_lt(0xffff, 0));
        assert!(!seq_num_16_lt(1, 0));
        assert!(!seq_num_16_lt(5, 5));
    }

    #[test]
    fn ctrl_buffer_acks_cumulatively() {
        let mut rudp = Rudp::new(QueueTransport::default());
        for seq in [100_u16, 101, 102] {
            rudp.pending.push(PendingCtrl {
                seq,
                tries: 0,
                last_send: Instant::now(),
                buf: vec![],
            });
        }
        rudp.ack_pending(101);
        assert_eq!(rudp.pending.len(), 1);
        assert_eq!(rudp.pending[0].seq, 102);
    }

    #[test]
    fn ctrl_buffer_gives_up_after_max_tries() {
        let mut rudp = Rudp::new(QueueTransport::default());
        rudp.pending.push(PendingCtrl {
            seq: 7,
            tries: RUDP_RESEND_TRIES_MAX,
            last_send: Instant::now() - Duration::from_secs(10),
            buf: vec![],
        });
        rudp.service_pending();
        assert!(rudp.pending.is_empty());
    }

    #[test]
    fn ctrl_buffer_keeps_identical_bytes_on_resend() {
        let mut rudp = Rudp::new(QueueTransport::default());
        rudp.send_ctrl_message(b"heartbeat").expect("send");
        assert_eq!(rudp.pending_count(), 1);
        let original = rudp.pending[0].buf.clone();
        rudp.pending[0].last_send = Instant::now() - Duration::from_secs(10);
        rudp.service_pending();
        assert_eq!(rudp.pending[0].buf, original);
        assert_eq!(rudp.pending[0].tries, 1);
    }
}
