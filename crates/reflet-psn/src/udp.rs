//! IPv4 UDP socket used by the PSN holepunch and control channel.

use std::io;
use std::net::{IpAddr, SocketAddr, ToSocketAddrs, UdpSocket as StdUdpSocket};
use std::time::{Duration, Instant};

/// UDP socket failures.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UdpError {
    /// Socket operation failed.
    Io(String),
    /// No IPv4 interface was available.
    Unavailable(String),
}

impl std::fmt::Display for UdpError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(message) => write!(formatter, "UDP: {message}"),
            Self::Unavailable(message) => write!(formatter, "UDP unavailable: {message}"),
        }
    }
}

impl std::error::Error for UdpError {}

/// Non-connected or connected IPv4 UDP socket with explicit timeouts.
pub struct UdpSocket {
    socket: StdUdpSocket,
}

impl UdpSocket {
    /// Binds an ephemeral IPv4 port on all interfaces.
    pub fn bind_local() -> Result<Self, UdpError> {
        let socket =
            StdUdpSocket::bind("0.0.0.0:0").map_err(|error| UdpError::Io(error.to_string()))?;
        let _ = socket.set_read_timeout(Some(Duration::from_millis(250)));
        Ok(Self { socket })
    }

    /// Connected peer, if any.
    pub fn peer_addr(&self) -> Option<SocketAddr> {
        self.socket.peer_addr().ok()
    }

    /// Local UDP port.
    pub fn local_port(&self) -> u16 {
        self.socket
            .local_addr()
            .map(|address| address.port())
            .unwrap_or(0)
    }

    /// Sends one datagram to an explicit peer.
    pub fn send_to(&self, data: &[u8], address: SocketAddr) -> Result<(), UdpError> {
        self.socket
            .send_to(data, address)
            .map(|_| ())
            .map_err(|error| UdpError::Io(error.to_string()))
    }

    /// Sends one datagram to a host name and port.
    pub fn send_to_host(&self, data: &[u8], host: &str, port: u16) -> Result<(), UdpError> {
        let address = resolve_ipv4(host, port)?;
        self.send_to(data, address)
    }

    /// Receives one datagram and its peer, or `None` on timeout.
    pub fn recv_from(
        &self,
        timeout: Duration,
        max_size: usize,
    ) -> Result<Option<(Vec<u8>, SocketAddr)>, UdpError> {
        let deadline = Instant::now() + timeout;
        let mut buffer = vec![0_u8; max_size];
        loop {
            match self.socket.recv_from(&mut buffer) {
                Ok((size, address)) => {
                    buffer.truncate(size);
                    return Ok(Some((buffer, address)));
                }
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
                {
                    if Instant::now() >= deadline {
                        return Ok(None);
                    }
                }
                Err(error) => return Err(UdpError::Io(error.to_string())),
            }
        }
    }

    /// Receives from the connected peer, or `None` on timeout.
    pub fn recv(&self, timeout: Duration, max_size: usize) -> Result<Option<Vec<u8>>, UdpError> {
        if timeout.is_zero() {
            self.socket
                .set_nonblocking(true)
                .map_err(|error| UdpError::Io(error.to_string()))?;
            let mut buffer = vec![0_u8; max_size];
            let result = match self.socket.recv(&mut buffer) {
                Ok(size) => {
                    buffer.truncate(size);
                    Ok(Some(buffer))
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => Ok(None),
                Err(error) => Err(UdpError::Io(error.to_string())),
            };
            let _ = self.socket.set_nonblocking(false);
            return result;
        }
        let deadline = Instant::now() + timeout;
        let mut buffer = vec![0_u8; max_size];
        loop {
            match self.socket.recv(&mut buffer) {
                Ok(size) => {
                    buffer.truncate(size);
                    return Ok(Some(buffer));
                }
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
                {
                    if Instant::now() >= deadline {
                        return Ok(None);
                    }
                }
                Err(error) => return Err(UdpError::Io(error.to_string())),
            }
        }
    }

    /// Sends to the connected peer.
    pub fn send(&self, data: &[u8]) -> Result<(), UdpError> {
        self.socket
            .send(data)
            .map(|_| ())
            .map_err(|error| UdpError::Io(error.to_string()))
    }

    /// Returns the underlying standard socket (for the media pipeline).
    pub fn into_std(self) -> std::net::UdpSocket {
        self.socket
    }

    /// Connects the socket to one peer.
    pub fn connect(&self, address: SocketAddr) -> Result<(), UdpError> {
        self.socket
            .connect(address)
            .map_err(|error| UdpError::Io(error.to_string()))
    }
}

/// Resolves a host name to an IPv4 socket address.
pub fn resolve_ipv4(host: &str, port: u16) -> Result<SocketAddr, UdpError> {
    (host, port)
        .to_socket_addrs()
        .map_err(|error| UdpError::Io(error.to_string()))?
        .find(SocketAddr::is_ipv4)
        .ok_or_else(|| UdpError::Unavailable(format!("no IPv4 address for {host}")))
}

/// First non-loopback IPv4 interface address.
pub fn local_ipv4_address() -> Option<String> {
    if_addrs::get_if_addrs()
        .ok()?
        .into_iter()
        .find_map(|entry| match entry.ip() {
            IpAddr::V4(address) if !address.is_loopback() => Some(address.to_string()),
            _ => None,
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binds_an_ephemeral_port() {
        let socket = UdpSocket::bind_local().expect("bind");
        assert!(socket.local_port() != 0);
    }

    #[test]
    fn loopback_datagram_round_trips() {
        let server = UdpSocket::bind_local().expect("server");
        let port = server.local_port();
        let client = UdpSocket::bind_local().expect("client");
        let address: SocketAddr = format!("127.0.0.1:{port}").parse().expect("address");
        client.send_to(b"hello", address).expect("send");
        let (data, peer) = server
            .recv_from(Duration::from_secs(1), 64)
            .expect("recv")
            .expect("datagram");
        assert_eq!(data, b"hello");
        assert!(peer.ip().is_loopback());
    }
}
