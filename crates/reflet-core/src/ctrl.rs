//! Console CTRL channel over the control TCP port.
//!
//! The channel carries 8-byte framed messages whose payloads are RpCrypt
//! encrypted with per-direction counters. The session pins the PIN and
//! SESSION_ID exchange on top of this framing.

use std::time::Duration;

use crate::http::TcpClient;
use crate::rpcrypt::RpCrypt;

/// Session id message.
pub const CTRL_SESSION_ID: u16 = 0x33;
/// Heartbeat request.
pub const CTRL_HEARTBEAT_REQUEST: u16 = 0xfe;
/// Heartbeat reply.
pub const CTRL_HEARTBEAT_REPLY: u16 = 0x1fe;
/// PIN request.
pub const CTRL_LOGIN_PIN_REQUEST: u16 = 0x4;
/// PIN reply carrying the ASCII digits.
pub const CTRL_LOGIN_PIN_REPLY: u16 = 0x8004;
/// Login state notification.
pub const CTRL_LOGIN: u16 = 0x5;

/// CTRL frame header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CtrlHeader {
    /// Encrypted payload length.
    pub payload_size: u32,
    /// Message type.
    pub message_type: u16,
    /// Reserved.
    pub reserved: u16,
}

/// Encodes a CTRL frame header.
pub fn encode_ctrl_header(header: &CtrlHeader) -> Vec<u8> {
    let mut out = Vec::with_capacity(8);
    out.extend_from_slice(&header.payload_size.to_be_bytes());
    out.extend_from_slice(&header.message_type.to_be_bytes());
    out.extend_from_slice(&header.reserved.to_be_bytes());
    out
}

/// Decodes a CTRL frame header.
pub fn decode_ctrl_header(data: &[u8]) -> Option<CtrlHeader> {
    if data.len() < 8 {
        return None;
    }
    Some(CtrlHeader {
        payload_size: u32::from_be_bytes([data[0], data[1], data[2], data[3]]),
        message_type: u16::from_be_bytes([data[4], data[5]]),
        reserved: u16::from_be_bytes([data[6], data[7]]),
    })
}

/// One CTRL message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CtrlMessage {
    /// Message type.
    pub message_type: u16,
    /// Decrypted payload.
    pub payload: Vec<u8>,
}

/// Encryption counters and framing state for the TCP control channel.
pub struct CtrlChannel {
    client: TcpClient,
    crypt: RpCrypt,
    pending: Vec<u8>,
    send_counter: u64,
    recv_counter: u64,
}

impl CtrlChannel {
    /// Connects to the console control port.
    pub fn connect(
        host: &str,
        port: u16,
        crypt: RpCrypt,
        timeout: Duration,
    ) -> Result<Self, String> {
        Ok(Self {
            client: TcpClient::connect(host, port, timeout)?,
            crypt,
            pending: Vec::new(),
            send_counter: 0,
            recv_counter: 0,
        })
    }

    /// Sends raw bytes (used for the HTTP upgrade request).
    pub fn send_raw(&mut self, data: &[u8]) -> Result<(), String> {
        self.client.send_all(data)
    }

    /// Reads the HTTP upgrade response head. Any extra bytes are kept for the
    /// binary message stream.
    pub fn recv_http_head(&mut self, timeout: Duration) -> Result<Vec<u8>, String> {
        let (head, rest) = self.client.recv_head(timeout)?;
        self.pending = rest;
        Ok(head)
    }

    /// Sets the next outgoing encryption counter.
    pub fn set_send_counter(&mut self, counter: u64) {
        self.send_counter = counter;
    }

    /// Sets the next incoming encryption counter.
    pub fn set_recv_counter(&mut self, counter: u64) {
        self.recv_counter = counter;
    }

    /// Sends one CTRL message.
    pub fn send(&mut self, message_type: u16, payload: &[u8]) -> Result<(), String> {
        let encrypted = if payload.is_empty() {
            Vec::new()
        } else {
            let value = self.crypt.encrypt(self.send_counter, payload);
            self.send_counter += 1;
            value
        };
        let header = CtrlHeader {
            payload_size: encrypted.len() as u32,
            message_type,
            reserved: 0,
        };
        let mut frame = encode_ctrl_header(&header);
        frame.extend_from_slice(&encrypted);
        self.client.send_all(&frame)
    }

    /// Receives one CTRL message.
    pub fn recv(&mut self, timeout: Duration) -> Result<CtrlMessage, String> {
        let header = self.read_exact(8, timeout)?;
        let header =
            decode_ctrl_header(&header).ok_or_else(|| "malformed ctrl header".to_string())?;
        if header.payload_size > 64 * 1024 {
            return Err("ctrl payload too large".to_string());
        }
        let payload = if header.payload_size == 0 {
            Vec::new()
        } else {
            let encrypted = self.read_exact(header.payload_size as usize, timeout)?;
            let value = self.crypt.decrypt(self.recv_counter, &encrypted);
            self.recv_counter += 1;
            value
        };
        Ok(CtrlMessage {
            message_type: header.message_type,
            payload,
        })
    }

    fn read_exact(&mut self, count: usize, timeout: Duration) -> Result<Vec<u8>, String> {
        let mut out = Vec::with_capacity(count);
        if !self.pending.is_empty() {
            let take = count.min(self.pending.len());
            out.extend(self.pending.drain(..take));
        }
        if out.len() < count {
            out.extend(self.client.recv_exact(count - out.len(), timeout)?);
        }
        Ok(out)
    }
}

/// Parses a SESSION_ID payload: `0x4a` followed by at least 24 alphanumerics.
pub fn parse_session_id(payload: &[u8]) -> Option<String> {
    if payload.len() < 25 || payload[0] != 0x4a {
        return None;
    }
    let id = &payload[1..];
    if !id.iter().all(u8::is_ascii_alphanumeric) {
        return None;
    }
    Some(String::from_utf8_lossy(id).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_round_trips() {
        let header = CtrlHeader {
            payload_size: 0x11223344,
            message_type: 0x33,
            reserved: 0,
        };
        assert_eq!(
            decode_ctrl_header(&encode_ctrl_header(&header)),
            Some(header)
        );
    }

    #[test]
    fn session_id_payload_is_validated() {
        let mut payload = vec![0x4a];
        payload.extend_from_slice(b"abcdefghijklmnopqrstuvwxyz");
        assert_eq!(
            parse_session_id(&payload).as_deref(),
            Some("abcdefghijklmnopqrstuvwxyz")
        );
        payload[0] = 0x4b;
        assert!(parse_session_id(&payload).is_none());
        let mut short = vec![0x4a];
        short.extend_from_slice(b"abc");
        assert!(parse_session_id(&short).is_none());
    }
}
