//! Local PS5/PS4 discovery.

use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket};
use std::time::{Duration, Instant};

/// One console found on the local network.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiscoveredHost {
    /// Source address.
    pub address: String,
    /// `host-name` header.
    pub name: String,
    /// `host-type` header.
    pub host_type: String,
    /// `host-id` header.
    pub id: String,
    /// `system-version` header.
    pub system_version: String,
    /// `HTTP/1.1 620` standby answer.
    pub standby: bool,
}

fn header_value(text: &str, key: &str) -> String {
    for line in text.lines() {
        let line = line.trim_end_matches('\r');
        if let Some((name, value)) = line.split_once(':') {
            if name == key {
                return value.trim_start().to_string();
            }
        }
    }
    String::new()
}

fn parse_response(text: &str, address: &str) -> Option<DiscoveredHost> {
    if !text.starts_with("HTTP/") {
        return None;
    }
    if !text.contains("HTTP/1.1 200") && !text.contains("HTTP/1.1 620") {
        return None;
    }
    if !text.contains("host-id") && !text.contains("host-name") && !text.contains("host-type") {
        return None;
    }
    Some(DiscoveredHost {
        address: address.to_string(),
        name: header_value(text, "host-name"),
        host_type: header_value(text, "host-type"),
        id: header_value(text, "host-id"),
        system_version: header_value(text, "system-version"),
        standby: text.starts_with("HTTP/1.1 620"),
    })
}

fn local_ipv4s() -> Vec<Ipv4Addr> {
    if_addrs::get_if_addrs()
        .map(|entries| {
            entries
                .into_iter()
                .filter_map(|entry| match entry.ip() {
                    std::net::IpAddr::V4(address) if !address.is_loopback() => Some(address),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default()
}

fn send_search(socket: &UdpSocket, version: &str, port: u16, target: Ipv4Addr) {
    let mut request =
        format!("SRCH * HTTP/1.1\ndevice-discovery-protocol-version:{version}\n").into_bytes();
    request.push(0);
    let _ = socket.send_to(&request, SocketAddrV4::new(target, port));
}

fn send_to_broadcasts(socket: &UdpSocket, version: &str, port: u16, locals: &[Ipv4Addr]) {
    send_search(socket, version, port, Ipv4Addr::BROADCAST);
    for local in locals {
        let octets = local.octets();
        let broadcast = Ipv4Addr::new(octets[0], octets[1], octets[2], 255);
        if broadcast != *local {
            send_search(socket, version, port, broadcast);
        }
    }
}

/// Discovers consoles on every local IPv4 subnet (SRCH on ports 9302 and 987).
pub fn discover_consoles(timeout: Duration) -> Vec<DiscoveredHost> {
    let socket = (9301_u16..=9310)
        .filter(|port| *port != 9302)
        .find_map(|port| UdpSocket::bind(("0.0.0.0", port)).ok())
        .or_else(|| UdpSocket::bind(("0.0.0.0", 0)).ok());
    let Some(socket) = socket else {
        return Vec::new();
    };
    let _ = socket.set_broadcast(true);
    let _ = socket.set_read_timeout(Some(Duration::from_millis(200)));
    let locals = local_ipv4s();

    for (version, port) in [("00030010", 9302_u16), ("00020020", 987_u16)] {
        send_to_broadcasts(&socket, version, port, &locals);
    }
    for local in &locals {
        let octets = local.octets();
        for host in 1..=254_u8 {
            let target = Ipv4Addr::new(octets[0], octets[1], octets[2], host);
            send_search(&socket, "00030010", 9302, target);
            send_search(&socket, "00020020", 987, target);
        }
    }

    let deadline = Instant::now() + timeout;
    let mut hosts = Vec::new();
    let mut buffer = [0_u8; 2048];
    while Instant::now() < deadline {
        let Ok((size, from)) = socket.recv_from(&mut buffer) else {
            continue;
        };
        let text = String::from_utf8_lossy(&buffer[..size]);
        let source = match from.ip() {
            std::net::IpAddr::V4(address) => address,
            std::net::IpAddr::V6(_) => continue,
        };
        if locals.contains(&source) {
            continue;
        }
        let Some(host) = parse_response(&text, &source.to_string()) else {
            continue;
        };
        if hosts.iter().any(|existing: &DiscoveredHost| {
            existing.id == host.id && existing.address == host.address
        }) {
            continue;
        }
        hosts.push(host);
    }
    hosts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_console_answer() {
        let host = parse_response(
            "HTTP/1.1 200 OK\r\nhost-id: ABC123\r\nhost-name: PS5-379\r\nhost-type: PS5\r\nsystem-version: 1.0\r\n\r\n",
            "192.168.1.171",
        )
        .expect("host");
        assert_eq!(host.address, "192.168.1.171");
        assert_eq!(host.id, "ABC123");
        assert_eq!(host.name, "PS5-379");
        assert_eq!(host.host_type, "PS5");
        assert!(!host.standby);
    }

    #[test]
    fn marks_standby_answers_and_rejects_others() {
        let host = parse_response(
            "HTTP/1.1 620 Server Standby\r\nhost-id: ABC\r\nhost-name: PS5\r\n\r\n",
            "192.168.1.171",
        )
        .expect("standby");
        assert!(host.standby);
        assert!(parse_response("not http", "192.168.1.171").is_none());
        assert!(parse_response("HTTP/1.1 404 Not Found", "192.168.1.171").is_none());
    }
}
