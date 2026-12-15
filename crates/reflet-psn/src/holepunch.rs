//! PSN holepunch packets, STUN discovery and candidate punching.
//!
//! Ported from chiaki-ng's holepunch.c through the C++ reference.

use std::net::{SocketAddr, ToSocketAddrs};
use std::time::{Duration, Instant};

use crate::udp::UdpSocket;

/// Punch packet size.
pub const PUNCH_PACKET_SIZE: usize = 88;
/// Punch request type.
pub const PUNCH_REQUEST_TYPE: u32 = 0x0600_0000;
/// Punch response type.
pub const PUNCH_RESPONSE_TYPE: u32 = 0x0700_0000;
const STUN_MAGIC_COOKIE: u32 = 0x2112_A442;
const STUN_XOR_MAPPED_ADDRESS: u16 = 0x0020;

/// Holepunch identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PunchPacket {
    /// Local hashed id.
    pub hashed_local: [u8; 20],
    /// Console hashed id.
    pub hashed_console: [u8; 20],
    /// Local session id.
    pub sid_local: u16,
    /// Console session id.
    pub sid_console: u16,
    /// Request id.
    pub request_id: [u8; 5],
}

/// One candidate advertised by either side.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PunchCandidate {
    /// `LOCAL`, `STATIC`, `STUN` or `DERIVED`.
    pub candidate_type: String,
    /// Address used to send.
    pub address: String,
    /// Mapped address advertised back.
    pub mapped_address: String,
    /// Port used to send.
    pub port: u16,
    /// Mapped port advertised back.
    pub mapped_port: u16,
}

/// Successful punch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PunchOutcome {
    /// Candidate that answered.
    pub candidate: PunchCandidate,
    /// Peer endpoint.
    pub peer: SocketAddr,
    /// Whether the path is local/private.
    pub local: bool,
}

fn write_u32(out: &mut [u8], value: u32) {
    out[..4].copy_from_slice(&value.to_be_bytes());
}

fn read_u32(data: &[u8]) -> u32 {
    u32::from_be_bytes([data[0], data[1], data[2], data[3]])
}

fn write_u16(out: &mut [u8], value: u16) {
    out[..2].copy_from_slice(&value.to_be_bytes());
}

fn parse_ipv4(text: &str) -> Option<[u8; 4]> {
    let address: std::net::Ipv4Addr = text.parse().ok()?;
    Some(address.octets())
}

fn format_ipv4(address: [u8; 4]) -> String {
    format!(
        "{}.{}.{}.{}",
        address[0], address[1], address[2], address[3]
    )
}

/// Builds a punch request.
pub fn build_punch_request(packet: &PunchPacket) -> Vec<u8> {
    let mut buffer = vec![0_u8; PUNCH_PACKET_SIZE];
    write_u32(&mut buffer[0..4], PUNCH_REQUEST_TYPE);
    buffer[0x04..0x18].copy_from_slice(&packet.hashed_local);
    buffer[0x24..0x38].copy_from_slice(&packet.hashed_console);
    write_u16(&mut buffer[0x44..0x46], packet.sid_local);
    write_u16(&mut buffer[0x46..0x48], packet.sid_console);
    buffer[0x4b..0x50].copy_from_slice(&packet.request_id);
    buffer
}

/// Builds a punch confirmation for a console request.
pub fn build_punch_confirmation(
    packet: &PunchPacket,
    request: &[u8],
    console_address: [u8; 4],
    console_port: u16,
) -> Vec<u8> {
    let mut buffer = vec![0_u8; PUNCH_PACKET_SIZE];
    write_u32(&mut buffer[0..4], PUNCH_RESPONSE_TYPE);
    buffer[0x04..0x18].copy_from_slice(&packet.hashed_local);
    buffer[0x24..0x38].copy_from_slice(&packet.hashed_console);
    write_u16(&mut buffer[0x44..0x46], packet.sid_local);
    write_u16(&mut buffer[0x46..0x48], packet.sid_console);
    if request.len() >= 0x50 {
        buffer[0x4b..0x50].copy_from_slice(&request[0x4b..0x50]);
    } else {
        buffer[0x4b..0x50].copy_from_slice(&packet.request_id);
    }
    write_u16(&mut buffer[0x50..0x52], packet.sid_local);
    write_u16(&mut buffer[0x52..0x54], packet.sid_console);
    write_u16(&mut buffer[0x54..0x56], packet.sid_local);
    for index in 0..4 {
        buffer[0x50 + index] ^= console_address[index];
    }
    buffer[0x54] ^= (console_port >> 8) as u8;
    buffer[0x55] ^= console_port as u8;
    buffer
}

/// Whether a datagram is a punch request.
pub fn is_punch_request(data: &[u8]) -> bool {
    data.len() == PUNCH_PACKET_SIZE && read_u32(data) == PUNCH_REQUEST_TYPE
}

/// Whether a datagram is the response to our request id.
pub fn parse_punch_response(data: &[u8], request_id: &[u8; 5]) -> bool {
    data.len() == PUNCH_PACKET_SIZE
        && read_u32(data) == PUNCH_RESPONSE_TYPE
        && data[0x4b..0x50] == request_id[..]
}

/// Whether an IPv4 address is private/loopback.
pub fn is_private_ipv4(address: &str) -> bool {
    let Some(ip) = parse_ipv4(address) else {
        return false;
    };
    if ip[0] == 10 || ip[0] == 127 {
        return true;
    }
    if ip[0] == 192 && ip[1] == 168 {
        return true;
    }
    if ip[0] == 172 && (ip[1] & 0xF0) == 16 {
        return true;
    }
    if ip[0] == 169 && ip[1] == 254 {
        return true;
    }
    false
}

/// Repairs the PSN `"localPeerAddr":` empty value.
pub fn repair_psn_session_body(body: &str) -> String {
    let key = "\"localPeerAddr\":";
    let mut output = String::with_capacity(body.len() + 8);
    let mut rest = body;
    while let Some(position) = rest.find(key) {
        output.push_str(&rest[..position + key.len()]);
        rest = &rest[position + key.len()..];
        let trimmed = rest.trim_start();
        let whitespace = rest.len() - trimmed.len();
        output.push_str(&rest[..whitespace]);
        if trimmed.starts_with(',') || trimmed.starts_with('}') {
            output.push_str("{}");
        }
        rest = trimmed;
    }
    output.push_str(rest);
    output
}

/// Sends a STUN binding request and returns the public IPv4 endpoint.
pub fn stun_public_endpoint(socket: &UdpSocket) -> Option<(String, u16)> {
    let server = ("stun.l.google.com", 19302)
        .to_socket_addrs()
        .ok()?
        .find(SocketAddr::is_ipv4)?;
    let mut request = [0_u8; 20];
    request[0] = 0x00;
    request[1] = 0x01;
    request[2] = 0x00;
    request[3] = 0x00;
    write_u32(&mut request[4..8], STUN_MAGIC_COOKIE);
    let mut random = [0_u8; 12];
    let _ = getrandom::fill(&mut random);
    request[8..20].copy_from_slice(&random);

    for _ in 0..2 {
        if socket.send_to(&request, server).is_err() {
            continue;
        }
        let Some((data, _)) = socket
            .recv_from(Duration::from_millis(1000), 512)
            .ok()
            .flatten()
        else {
            continue;
        };
        if data.len() < 20 || data[0] != 0x01 || data[1] != 0x01 {
            continue;
        }
        if data[8..20] != request[8..20] {
            continue;
        }
        let length = (usize::from(data[2]) << 8) | usize::from(data[3]);
        let end = (20 + length).min(data.len());
        let mut offset = 20;
        while offset + 4 <= end {
            let attribute_type = (u16::from(data[offset]) << 8) | u16::from(data[offset + 1]);
            let attribute_length = (u16::from(data[offset + 2]) << 8) | u16::from(data[offset + 3]);
            offset += 4;
            if attribute_type == STUN_XOR_MAPPED_ADDRESS
                && attribute_length >= 8
                && offset + 8 <= end
            {
                let port =
                    ((u16::from(data[offset + 2]) << 8) | u16::from(data[offset + 3])) ^ 0x2112;
                let ip = [
                    data[offset + 4] ^ 0x21,
                    data[offset + 5] ^ 0x12,
                    data[offset + 6] ^ 0xA4,
                    data[offset + 7] ^ 0x42,
                ];
                return Some((format_ipv4(ip), port));
            }
            offset += (usize::from(attribute_length) + 3) & !3;
        }
    }
    None
}

/// Punches the console candidates and connects the socket to the winner.
pub fn punch_candidates(
    socket: &UdpSocket,
    identity: &PunchPacket,
    candidates: &[PunchCandidate],
    timeout: Duration,
) -> Result<PunchOutcome, String> {
    let mut usable = Vec::new();
    for candidate in candidates {
        if candidate.port != 0 && parse_ipv4(&candidate.address).is_some() {
            usable.push(candidate);
        }
    }
    if usable.is_empty() {
        return Err("no IPv4 PSN holepunch candidate".into());
    }
    let request = build_punch_request(identity);
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        for candidate in &usable {
            let _ = socket.send_to_host(&request, &candidate.address, candidate.port);
        }
        while Instant::now() < deadline {
            let Some((data, peer)) = socket
                .recv_from(Duration::from_millis(250), 1500)
                .map_err(|error| error.to_string())?
            else {
                break;
            };
            let Some(peer_ip) = peer.ip().to_string().parse::<std::net::Ipv4Addr>().ok() else {
                continue;
            };
            if is_punch_request(&data) {
                let confirmation =
                    build_punch_confirmation(identity, &data, peer_ip.octets(), peer.port());
                let _ = socket.send_to(&confirmation, peer);
                continue;
            }
            if !parse_punch_response(&data, &identity.request_id) {
                continue;
            }
            let mut outcome = PunchOutcome {
                candidate: PunchCandidate {
                    candidate_type: "DERIVED".into(),
                    address: peer.ip().to_string(),
                    mapped_address: String::new(),
                    port: peer.port(),
                    mapped_port: 0,
                },
                peer,
                local: is_private_ipv4(&peer.ip().to_string()),
            };
            for candidate in &usable {
                if candidate.address == peer.ip().to_string() && candidate.port == peer.port() {
                    outcome.candidate = (*candidate).clone();
                    if candidate.candidate_type == "LOCAL" {
                        outcome.local = true;
                    }
                    break;
                }
            }
            socket.connect(peer).map_err(|error| error.to_string())?;
            return Ok(outcome);
        }
    }
    Err("PSN holepunch: no candidate responded".into())
}

/// Answers late punch requests from the connected console peer.
pub fn respond_to_punch_requests(
    socket: &UdpSocket,
    identity: &PunchPacket,
    peer: SocketAddr,
    timeout: Duration,
) -> Result<(), String> {
    let peer_ip = match peer.ip() {
        std::net::IpAddr::V4(address) => address.octets(),
        std::net::IpAddr::V6(_) => return Err("invalid PSN holepunch peer address".into()),
    };
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        let Some(data) = socket
            .recv(Duration::from_millis(250), 1500)
            .map_err(|error| error.to_string())?
        else {
            continue;
        };
        if !is_punch_request(&data) {
            continue;
        }
        let confirmation = build_punch_confirmation(identity, &data, peer_ip, peer.port());
        socket
            .send(&confirmation)
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identity() -> PunchPacket {
        PunchPacket {
            hashed_local: [1; 20],
            hashed_console: [2; 20],
            sid_local: 0x1234,
            sid_console: 0x5678,
            request_id: [9, 8, 7, 6, 5],
        }
    }

    #[test]
    fn punch_packets_match_the_reference_offsets() {
        let packet = identity();
        let request = build_punch_request(&packet);
        assert_eq!(request.len(), PUNCH_PACKET_SIZE);
        assert_eq!(read_u32(&request), PUNCH_REQUEST_TYPE);
        assert_eq!(&request[0x04..0x18], &[1; 20]);
        assert_eq!(&request[0x24..0x38], &[2; 20]);
        assert_eq!(&request[0x44..0x46], &[0x12, 0x34]);
        assert_eq!(&request[0x46..0x48], &[0x56, 0x78]);
        assert_eq!(&request[0x4b..0x50], &[9, 8, 7, 6, 5]);
        assert!(is_punch_request(&request));
        assert!(parse_punch_response(
            &build_punch_confirmation(&packet, &request, [1, 2, 3, 4], 9000),
            &packet.request_id
        ));
    }

    #[test]
    fn repairs_the_known_session_json_quirk() {
        let repaired = repair_psn_session_body(
            "{\"localPeerAddr\":,\"localPeerAddr\": {\"accountId\":\"1\"}}",
        );
        assert!(repaired.contains("\"localPeerAddr\":{},\"localPeerAddr\": {\"accountId\":\"1\"}"));
    }

    #[test]
    fn classifies_private_addresses() {
        assert!(is_private_ipv4("192.168.1.4"));
        assert!(is_private_ipv4("172.16.0.1"));
        assert!(is_private_ipv4("10.0.0.1"));
        assert!(!is_private_ipv4("88.177.143.124"));
    }
}
