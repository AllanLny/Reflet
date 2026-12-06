//! Protobuf messages exchanged on the Takion control channel.
//!
//! Ports the C++ builders and decoders for BIG, BANG, STREAMINFO, FPS change,
//! disconnect, protocol negotiation and controller connection.

use crate::protobuf::{ProtoReader, ProtoWriter};

/// BIG message type.
pub const PAYLOAD_BIG: u32 = 0;
/// BANG message type.
pub const PAYLOAD_BANG: u32 = 1;
/// Heartbeat message type.
pub const PAYLOAD_HEARTBEAT: u32 = 3;
/// Disconnect message type.
pub const PAYLOAD_DISCONNECT: u32 = 8;
/// STREAMINFO message type.
pub const PAYLOAD_STREAM_INFO: u32 = 13;
/// STREAMINFO ack message type.
pub const PAYLOAD_STREAM_INFO_ACK: u32 = 14;
/// FPS change message type.
pub const PAYLOAD_FPS_CHANGE: u32 = 20;
/// Takion protocol request type.
pub const PAYLOAD_TAKION_PROTOCOL_REQUEST: u32 = 31;
/// Takion protocol request ack type.
pub const PAYLOAD_TAKION_PROTOCOL_REQUEST_ACK: u32 = 32;

/// Client hello sent after the control channel is up.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BigMessage {
    /// Client version.
    pub client_version: u32,
    /// Session key.
    pub session_key: String,
    /// Base64 launch spec.
    pub launch_spec_base64: String,
    /// Encrypted key, when present.
    pub encrypted_key: Vec<u8>,
    /// ECDH public key, when present.
    pub ecdh_pub_key: Vec<u8>,
    /// ECDH signature, when present.
    pub ecdh_sig: Vec<u8>,
}

/// Server hello decoded from a BANG message.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BangMessage {
    /// Server version.
    pub server_version: u32,
    /// Session token.
    pub token: u32,
    /// Whether the server accepted the encrypted key.
    pub encrypted_key_accepted: bool,
    /// Whether the server accepted our protocol version.
    pub version_accepted: bool,
    /// Session key.
    pub session_key: String,
    /// ECDH public key, when present.
    pub ecdh_pub_key: Vec<u8>,
    /// ECDH signature, when present.
    pub ecdh_sig: Vec<u8>,
}

/// One negotiated resolution.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Resolution {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Video header for this resolution.
    pub video_header: Vec<u8>,
}

/// STREAMINFO payload.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StreamInfo {
    /// Advertised resolutions.
    pub resolutions: Vec<Resolution>,
    /// Audio header.
    pub audio_header: Vec<u8>,
    /// Congestion control interval.
    pub congestion_control_interval: u32,
}

fn payload_of(datagram: &[u8], wanted_type: u32, wanted_field: u32) -> Option<&[u8]> {
    let mut reader = ProtoReader::new(datagram);
    let mut kind = None;
    let mut payload = None;
    while let Some(field) = reader.next_field() {
        if field.number == 1 && field.wire == 0 {
            kind = Some(field.varint as u32);
        } else if field.number == wanted_field && field.wire == 2 {
            payload = Some(field.bytes);
        }
    }
    if kind != Some(wanted_type) {
        return None;
    }
    payload.filter(|bytes| !bytes.is_empty())
}

/// Encodes a BIG message.
pub fn encode_big(message: &BigMessage) -> Vec<u8> {
    let mut inner = ProtoWriter::new();
    inner.uint32(1, message.client_version);
    inner.string(2, &message.session_key);
    inner.string(3, &message.launch_spec_base64);
    if !message.encrypted_key.is_empty() {
        inner.bytes(4, &message.encrypted_key);
    }
    if !message.ecdh_pub_key.is_empty() {
        inner.bytes(5, &message.ecdh_pub_key);
    }
    if !message.ecdh_sig.is_empty() {
        inner.bytes(6, &message.ecdh_sig);
    }

    let mut outer = ProtoWriter::new();
    outer.uint32(1, PAYLOAD_BIG);
    outer.message(2, &inner);
    outer.into_vec()
}

/// Decodes a BANG message. Returns `None` when the payload is missing or the
/// server rejected our version.
pub fn decode_bang(datagram: &[u8]) -> Option<BangMessage> {
    let payload = payload_of(datagram, PAYLOAD_BANG, 3)?;
    let mut message = BangMessage::default();
    let mut reader = ProtoReader::new(payload);
    while let Some(field) = reader.next_field() {
        match field.number {
            1 => message.server_version = field.varint as u32,
            2 => message.token = field.varint as u32,
            3 => message.encrypted_key_accepted = field.varint != 0,
            4 => message.version_accepted = field.varint != 0,
            5 => message.session_key = String::from_utf8_lossy(field.bytes).into_owned(),
            8 => message.ecdh_pub_key = field.bytes.to_vec(),
            9 => message.ecdh_sig = field.bytes.to_vec(),
            _ => {}
        }
    }
    message.version_accepted.then_some(message)
}

/// Encodes a Takion protocol request carrying supported versions.
pub fn encode_takion_protocol_request(versions: &[u32]) -> Vec<u8> {
    let mut inner = ProtoWriter::new();
    for version in versions {
        inner.uint32(1, *version);
    }
    let mut outer = ProtoWriter::new();
    outer.uint32(1, PAYLOAD_TAKION_PROTOCOL_REQUEST);
    outer.message(31, &inner);
    outer.into_vec()
}

/// Decodes the protocol version chosen by the server.
pub fn decode_takion_protocol_ack(datagram: &[u8]) -> Option<u32> {
    let payload = payload_of(datagram, PAYLOAD_TAKION_PROTOCOL_REQUEST_ACK, 32)?;
    let mut reader = ProtoReader::new(payload);
    while let Some(field) = reader.next_field() {
        if field.number == 1 && field.wire == 0 {
            return Some(field.varint as u32);
        }
    }
    None
}

/// Encodes a disconnect message.
pub fn encode_disconnect(reason: &str) -> Vec<u8> {
    let mut inner = ProtoWriter::new();
    inner.string(1, reason);
    let mut outer = ProtoWriter::new();
    outer.uint32(1, PAYLOAD_DISCONNECT);
    outer.message(10, &inner);
    outer.into_vec()
}

/// Encodes a STREAMINFO message.
pub fn encode_stream_info(info: &StreamInfo) -> Vec<u8> {
    let mut inner = ProtoWriter::new();
    for resolution in &info.resolutions {
        let mut entry = ProtoWriter::new();
        entry.uint32(1, resolution.width);
        entry.uint32(2, resolution.height);
        if !resolution.video_header.is_empty() {
            entry.bytes(3, &resolution.video_header);
        }
        inner.message(1, &entry);
    }
    if !info.audio_header.is_empty() {
        inner.bytes(2, &info.audio_header);
    }
    if info.congestion_control_interval != 0 {
        inner.uint32(6, info.congestion_control_interval);
    }
    let mut outer = ProtoWriter::new();
    outer.uint32(1, PAYLOAD_STREAM_INFO);
    outer.message(15, &inner);
    outer.into_vec()
}

/// Decodes a STREAMINFO message. Returns `None` when no resolution is present.
pub fn decode_stream_info(datagram: &[u8]) -> Option<StreamInfo> {
    let payload = payload_of(datagram, PAYLOAD_STREAM_INFO, 15)?;
    let mut info = StreamInfo::default();
    let mut reader = ProtoReader::new(payload);
    while let Some(field) = reader.next_field() {
        match (field.number, field.wire) {
            (1, 2) => {
                let mut resolution = Resolution::default();
                let mut entry = ProtoReader::new(field.bytes);
                while let Some(inner) = entry.next_field() {
                    match inner.number {
                        1 => resolution.width = inner.varint as u32,
                        2 => resolution.height = inner.varint as u32,
                        3 => resolution.video_header = inner.bytes.to_vec(),
                        _ => {}
                    }
                }
                info.resolutions.push(resolution);
            }
            (2, 2) => info.audio_header = field.bytes.to_vec(),
            (6, 0) => info.congestion_control_interval = field.varint as u32,
            _ => {}
        }
    }
    (!info.resolutions.is_empty()).then_some(info)
}

/// Encodes an FPS change message.
pub fn encode_fps_change(fps: u32) -> Vec<u8> {
    let mut inner = ProtoWriter::new();
    inner.uint32(1, fps);
    let mut outer = ProtoWriter::new();
    outer.uint32(1, PAYLOAD_FPS_CHANGE);
    outer.message(21, &inner);
    outer.into_vec()
}

/// Encodes a controller connection message.
///
/// `controller_id` is zero for the first pad: chiaki omits the field entirely,
/// because an explicit zero can make the console ignore the controller.
pub fn encode_controller_connection(
    controller_id: u32,
    connected: bool,
    controller_type: u32,
) -> Vec<u8> {
    let mut inner = ProtoWriter::new();
    if controller_id != 0 {
        inner.uint32(1, controller_id);
    }
    inner.boolean(2, connected);
    inner.uint32(3, controller_type);
    let mut outer = ProtoWriter::new();
    outer.uint32(1, 21);
    outer.message(22, &inner);
    outer.into_vec()
}

/// Encodes a message carrying only its type.
pub fn encode_type_only(message_type: u32) -> Vec<u8> {
    let mut outer = ProtoWriter::new();
    outer.uint32(1, message_type);
    outer.into_vec()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stream_info_round_trips() {
        let info = StreamInfo {
            resolutions: vec![Resolution {
                width: 1920,
                height: 1080,
                video_header: vec![],
            }],
            audio_header: vec![],
            congestion_control_interval: 100,
        };
        let encoded = encode_stream_info(&info);
        let decoded = decode_stream_info(&encoded).expect("stream info");
        assert_eq!(decoded.resolutions.len(), 1);
        assert_eq!(decoded.resolutions[0].width, 1920);
        assert_eq!(decoded.resolutions[0].height, 1080);
        assert_eq!(decoded.congestion_control_interval, 100);
    }

    #[test]
    fn big_message_starts_with_type_field() {
        let big = BigMessage {
            client_version: 12,
            session_key: "session".to_string(),
            launch_spec_base64: "bGF1bmNo".to_string(),
            ..Default::default()
        };
        let encoded = encode_big(&big);
        assert!(!encoded.is_empty());
        assert_eq!(encoded[0], 0x08);
    }

    #[test]
    fn bang_is_decoded_and_version_must_be_accepted() {
        let build = |accepted: bool| {
            let mut inner = ProtoWriter::new();
            inner.uint32(1, 12);
            inner.uint32(2, 7);
            inner.boolean(3, true);
            inner.boolean(4, accepted);
            inner.string(5, "server-session");
            inner.bytes(8, &[1, 2, 3]);
            inner.bytes(9, &[4, 5]);
            let mut outer = ProtoWriter::new();
            outer.uint32(1, PAYLOAD_BANG);
            outer.message(3, &inner);
            outer.into_vec()
        };

        let decoded = decode_bang(&build(true)).expect("accepted bang");
        assert_eq!(decoded.server_version, 12);
        assert_eq!(decoded.token, 7);
        assert!(decoded.encrypted_key_accepted);
        assert_eq!(decoded.session_key, "server-session");
        assert_eq!(decoded.ecdh_pub_key, vec![1, 2, 3]);
        assert_eq!(decoded.ecdh_sig, vec![4, 5]);
        assert!(decode_bang(&build(false)).is_none());
    }

    #[test]
    fn controller_id_zero_is_omitted() {
        let parse_inner = |encoding: Vec<u8>| {
            let mut reader = ProtoReader::new(&encoding);
            let type_field = reader.next_field().expect("type");
            assert_eq!(type_field.varint, 21);
            let payload = reader.next_field().expect("payload");
            let mut inner = ProtoReader::new(payload.bytes);
            let mut ids = Vec::new();
            while let Some(field) = inner.next_field() {
                ids.push(field.number);
            }
            ids
        };
        assert_eq!(
            parse_inner(encode_controller_connection(0, true, 2)),
            vec![2, 3]
        );
        assert_eq!(
            parse_inner(encode_controller_connection(1, true, 2)),
            vec![1, 2, 3]
        );
    }

    #[test]
    fn protocol_negotiation_round_trips() {
        let request = encode_takion_protocol_request(&[9, 12]);
        assert_eq!(request[0], 0x08);
        let mut inner = ProtoWriter::new();
        inner.uint32(1, 12);
        let mut outer = ProtoWriter::new();
        outer.uint32(1, PAYLOAD_TAKION_PROTOCOL_REQUEST_ACK);
        outer.message(32, &inner);
        assert_eq!(decode_takion_protocol_ack(outer.data()), Some(12));
    }
}
