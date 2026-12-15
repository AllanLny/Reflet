//! Takion packet and AV payload parsing.
//!
//! Ports the C++ reference for the message header, base packet types, and
//! v9/v12 AV payload layouts (including the DualSense haptics flag).

/// Takion base packet type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum PacketType {
    /// Control channel.
    Control = 0,
    /// Feedback history.
    FeedbackHistory = 1,
    /// Video stream.
    Video = 2,
    /// Audio stream.
    Audio = 3,
    /// Handshake.
    Handshake = 4,
    /// Congestion.
    Congestion = 5,
    /// Feedback state.
    FeedbackState = 6,
    /// Client info.
    ClientInfo = 8,
}

impl PacketType {
    /// Decodes the low nibble of the first datagram byte.
    pub fn from_base(first_byte: u8) -> Option<Self> {
        Some(match first_byte & 0x0f {
            0 => Self::Control,
            1 => Self::FeedbackHistory,
            2 => Self::Video,
            3 => Self::Audio,
            4 => Self::Handshake,
            5 => Self::Congestion,
            6 => Self::FeedbackState,
            8 => Self::ClientInfo,
            _ => return None,
        })
    }
}

/// RUDP chunk type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum ChunkType {
    /// Data.
    Data = 0,
    /// Init.
    Init = 1,
    /// Init ack.
    InitAck = 2,
    /// Data ack.
    DataAck = 3,
    /// SCTP path keepalive heartbeat.
    Heartbeat = 4,
    /// SCTP path keepalive heartbeat ack.
    HeartbeatAck = 5,
    /// Cookie.
    Cookie = 0xa,
    /// Cookie ack.
    CookieAck = 0xb,
}

/// Message payload data type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum MessageDataType {
    /// Protobuf payload.
    Protobuf = 0,
    /// Rumble.
    Rumble = 7,
    /// Pad info.
    PadInfo = 9,
    /// Trigger effects.
    TriggerEffects = 11,
}

/// Message header size in bytes.
pub const MESSAGE_HEADER_SIZE: usize = 0x10;
/// Advertised receive window.
pub const ARWND: u32 = 0x19000;
/// Stream count.
pub const STREAM_COUNT: u16 = 0x64;
/// Cookie size.
pub const COOKIE_SIZE: usize = 0x20;
/// Session TCP port.
pub const SESSION_PORT: u32 = 9295;
/// Stream UDP port.
pub const STREAM_PORT: u32 = 9296;

/// Decoded Takion message header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MessageHeader {
    /// Message tag.
    pub tag: u32,
    /// Low key position.
    pub key_pos_low: u32,
    /// Chunk type.
    pub chunk_type: ChunkType,
    /// Chunk flags.
    pub chunk_flags: u8,
    /// Payload size, excluding the 4-byte trailer.
    pub payload_size: u16,
}

fn be16(data: &[u8]) -> u16 {
    (u16::from(data[0]) << 8) | u16::from(data[1])
}

fn be32(data: &[u8]) -> u32 {
    (u32::from(data[0]) << 24)
        | (u32::from(data[1]) << 16)
        | (u32::from(data[2]) << 8)
        | u32::from(data[3])
}

fn put_u16(out: &mut Vec<u8>, value: u16) {
    out.push((value >> 8) as u8);
    out.push(value as u8);
}

fn put_u32(out: &mut Vec<u8>, value: u32) {
    out.push((value >> 24) as u8);
    out.push((value >> 16) as u8);
    out.push((value >> 8) as u8);
    out.push(value as u8);
}

/// Encodes a message header in wire format.
pub fn encode_message_header(header: &MessageHeader) -> Vec<u8> {
    let mut out = Vec::with_capacity(MESSAGE_HEADER_SIZE);
    put_u32(&mut out, header.tag);
    put_u32(&mut out, 0);
    put_u32(&mut out, header.key_pos_low);
    out.push(header.chunk_type as u8);
    out.push(header.chunk_flags);
    put_u16(&mut out, header.payload_size.wrapping_add(4));
    out
}

/// Decodes a message header, returning `None` on malformed input.
pub fn decode_message_header(datagram: &[u8]) -> Option<MessageHeader> {
    if datagram.len() < MESSAGE_HEADER_SIZE {
        return None;
    }
    let mut header = MessageHeader {
        tag: be32(&datagram[0..]),
        key_pos_low: be32(&datagram[8..]),
        chunk_type: match datagram[0x0c] {
            0 => ChunkType::Data,
            1 => ChunkType::Init,
            2 => ChunkType::InitAck,
            3 => ChunkType::DataAck,
            4 => ChunkType::Heartbeat,
            5 => ChunkType::HeartbeatAck,
            0xa => ChunkType::Cookie,
            0xb => ChunkType::CookieAck,
            _ => return None,
        },
        chunk_flags: datagram[0x0d],
        payload_size: be16(&datagram[0x0e..]),
    };
    if header.payload_size < 4 {
        return None;
    }
    if datagram.len() != usize::from(header.payload_size) + 0x0c {
        return None;
    }
    header.payload_size -= 4;
    Some(header)
}

/// Offset of the MAC for a packet type, if any.
pub fn mac_offset(packet_type: PacketType) -> Option<usize> {
    match packet_type {
        PacketType::Control => Some(5),
        PacketType::Video | PacketType::Audio => Some(0x0a),
        PacketType::Congestion => Some(7),
        _ => None,
    }
}

/// Offset of the key position for a packet type, if any.
pub fn key_pos_offset(packet_type: PacketType) -> Option<usize> {
    match packet_type {
        PacketType::Control => Some(0x09),
        PacketType::Video | PacketType::Audio => Some(0x0e),
        PacketType::Congestion => Some(0x0b),
        _ => None,
    }
}

/// Parsed audio/video packet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AvPacket<'a> {
    /// Whether this is a video packet.
    pub is_video: bool,
    /// Whether NALU info is present.
    pub uses_nalu_info: bool,
    /// Whether this v12 audio packet carries DualSense haptics.
    pub is_haptics: bool,
    /// Packet index.
    pub packet_index: u16,
    /// Frame index.
    pub frame_index: u16,
    /// Unit index within the frame.
    pub unit_index: u16,
    /// Total units in the frame.
    pub units_in_frame_total: u16,
    /// FEC units in the frame.
    pub units_in_frame_fec: u16,
    /// Codec identifier.
    pub codec: u8,
    /// Low key position.
    pub key_pos_low: u32,
    /// Video word at offset 0x18.
    pub word_at_0x18: u16,
    /// Adaptive stream index.
    pub adaptive_stream_index: u8,
    /// Byte at offset 0x2c.
    pub byte_at_0x2c: u8,
    /// Codec payload.
    pub payload: &'a [u8],
}

/// Parses a v9 or v12 AV datagram.
pub fn parse_av_packet(datagram: &[u8], v12: bool) -> Option<AvPacket<'_>> {
    let first = *datagram.first()?;
    let packet_type = PacketType::from_base(first)?;
    if packet_type != PacketType::Video && packet_type != PacketType::Audio {
        return None;
    }
    let is_video = packet_type == PacketType::Video;
    let uses_nalu_info = (first >> 4) & 1 != 0;
    let mut av = &datagram[1..];
    let header_size = if v12 {
        if is_video {
            0x17
        } else {
            0x13
        }
    } else if is_video {
        0x17
    } else {
        0x12
    };
    if av.len() < header_size + 1 || av.len() < 0x12 {
        return None;
    }

    let packet_index = be16(&av[0..]);
    let frame_index = be16(&av[2..]);
    let packed = be32(&av[4..]);
    let (unit_index, units_in_frame_total, units_in_frame_fec) = if is_video {
        (
            ((packed >> 0x15) & 0x7ff) as u16,
            (((packed >> 0x0a) & 0x7ff) + 1) as u16,
            (packed & 0x3ff) as u16,
        )
    } else {
        (
            ((packed >> 0x18) & 0xff) as u16,
            (((packed >> 0x10) & 0xff) + 1) as u16,
            (packed & 0xffff) as u16,
        )
    };
    let codec = av[8];
    let key_pos_low = be32(&av[0x0d..]);
    if !is_video && codec != 5 {
        return None;
    }

    av = &av[0x11..];
    let mut word_at_0x18 = 0;
    let mut adaptive_stream_index = 0;
    let mut byte_at_0x2c = 0;
    let mut is_haptics = false;
    if is_video {
        word_at_0x18 = be16(&av[0..]);
        adaptive_stream_index = av[2] >> 5;
        av = &av[3..];
        byte_at_0x2c = av[0];
    } else {
        av = &av[1..];
        if v12 {
            if av.is_empty() {
                return None;
            }
            is_haptics = av[0] == 0x02;
            av = &av[1..];
        }
    }
    if uses_nalu_info {
        if av.len() < 3 {
            return None;
        }
        av = &av[3..];
    }

    Some(AvPacket {
        is_video,
        uses_nalu_info,
        is_haptics,
        packet_index,
        frame_index,
        unit_index,
        units_in_frame_total,
        units_in_frame_fec,
        codec,
        key_pos_low,
        word_at_0x18,
        adaptive_stream_index,
        byte_at_0x2c,
        payload: av,
    })
}

/// Header fields of a v7 AV packet, as matched by chiaki's senkusha pong
/// and MTU response callbacks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AvPingHeader {
    /// Whether this is a video packet.
    pub is_video: bool,
    /// Frame index.
    pub frame_index: u16,
    /// Unit index within the frame.
    pub unit_index: u16,
    /// Random tag carried at offset 0x16.
    pub tag: u32,
}

/// Formats a v7 AV ping packet (chiaki senkusha.c): codec 0xff, no NALU info,
/// the tag at header offset 0x16, zero padded to `total_size`.
pub fn format_v7_av_ping(
    frame_index: u16,
    unit_index: u16,
    tag: u32,
    total_size: usize,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(total_size);
    out.push(PacketType::Audio as u8);
    out.extend_from_slice(&0_u16.to_be_bytes());
    out.extend_from_slice(&frame_index.to_be_bytes());
    let units_total: u32 = 0x800;
    let word = ((unit_index as u32) << 0x15) | (((units_total - 1) & 0x7ff) << 0xa);
    out.extend_from_slice(&word.to_be_bytes());
    out.push(0xff);
    out.extend_from_slice(&0_u32.to_be_bytes());
    out.extend_from_slice(&0_u32.to_be_bytes());
    out.extend_from_slice(&0_u32.to_be_bytes());
    out.extend_from_slice(&tag.to_be_bytes());
    out.resize(total_size, 0);
    out
}

/// Parses the header of a v7 AV packet for senkusha pong matching.
pub fn parse_v7_av_ping_header(datagram: &[u8]) -> Option<AvPingHeader> {
    if datagram.len() < 0x1a {
        return None;
    }
    let packet_type = PacketType::from_base(datagram[0])?;
    if packet_type != PacketType::Video && packet_type != PacketType::Audio {
        return None;
    }
    let frame_index = be16(&datagram[3..]);
    let packed = be32(&datagram[5..]);
    let unit_index = ((packed >> 0x15) & 0xffff) as u16;
    let tag = be32(&datagram[0x16..]);
    Some(AvPingHeader {
        is_video: packet_type == PacketType::Video,
        frame_index,
        unit_index,
        tag,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn message_header_round_trips() {
        let header = MessageHeader {
            tag: 0x11223344,
            key_pos_low: 0x55667788,
            chunk_type: ChunkType::Data,
            chunk_flags: 0,
            payload_size: 12,
        };
        let mut datagram = encode_message_header(&header);
        assert_eq!(datagram.len(), MESSAGE_HEADER_SIZE);
        datagram.extend_from_slice(&[0_u8; 12]);
        assert_eq!(decode_message_header(&datagram), Some(header));
    }

    #[test]
    fn video_packet_matches_reference_fields() {
        let mut packet = vec![0_u8; 1 + 0x14 + 4];
        packet[0] = PacketType::Video as u8;
        packet[1] = 0x12;
        packet[2] = 0x34;
        packet[3] = 0x56;
        packet[4] = 0x78;
        let packed = (0x005_u32 << 0x15) | (0x002_u32 << 0x0a) | 0x001;
        packet[5] = (packed >> 24) as u8;
        packet[6] = (packed >> 16) as u8;
        packet[7] = (packed >> 8) as u8;
        packet[8] = packed as u8;
        packet[9] = 1;
        packet[0x0e] = 0x00;
        packet[0x0f] = 0x01;
        packet[0x10] = 0x00;
        packet[0x11] = 0x02;
        packet[0x12] = 0xaa;
        packet[0x13] = 0xbb;
        packet[0x14] = 0x20;
        packet[0x15] = 0x00;
        packet[0x16] = 0x00;
        packet[0x17] = 0x00;
        packet[0x18] = 0x7f;

        let parsed = parse_av_packet(&packet, true).expect("video packet");
        assert!(parsed.is_video);
        assert_eq!(parsed.packet_index, 0x1234);
        assert_eq!(parsed.frame_index, 0x5678);
        assert_eq!(parsed.unit_index, 5);
        assert_eq!(parsed.units_in_frame_total, 3);
        assert_eq!(parsed.codec, 1);
        assert_eq!(parsed.key_pos_low, 0x00010002);
        assert_eq!(parsed.word_at_0x18, 0xaabb);
        assert_eq!(parsed.adaptive_stream_index, 1);
    }

    #[test]
    fn v12_audio_skips_haptics_and_requires_opus() {
        let mut datagram = vec![0_u8; 1 + 0x13 + 4];
        datagram[0] = 0x03;
        let av = &mut datagram[1..];
        av[1] = 7;
        av[3] = 42;
        av[6] = 0x04;
        av[7] = 0x01;
        av[8] = 5;
        av[0x12] = 0x00;
        av[0x13] = 0xaa;
        av[0x14] = 0xbb;
        av[0x15] = 0xcc;
        av[0x16] = 0xdd;

        let parsed = parse_av_packet(&datagram, true).expect("audio packet");
        assert!(!parsed.is_video);
        assert!(!parsed.is_haptics);
        assert_eq!(parsed.payload, &[0xaa, 0xbb, 0xcc, 0xdd]);

        let mut haptics = datagram.clone();
        haptics[1 + 0x12] = 0x02;
        assert!(parse_av_packet(&haptics, true).expect("haptics").is_haptics);

        let mut wrong_codec = datagram;
        wrong_codec[1 + 8] = 4;
        assert!(parse_av_packet(&wrong_codec, true).is_none());
    }
}
