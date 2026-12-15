//! Minimal HTTP head parsing and TCP client for the console control port.
//!
//! The console speaks a raw HTTP/1.1 exchange without a body on the session
//! endpoints; the CTRL socket switches to binary frames right after the head.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

/// Parsed HTTP response head.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HttpResponseHead {
    /// Status code.
    pub status: u16,
    /// Reason phrase.
    pub reason: String,
    /// Headers in wire order.
    pub headers: Vec<(String, String)>,
}

impl HttpResponseHead {
    /// Case-insensitive header lookup.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

/// Offset just past the `\r\n\r\n` head terminator.
pub fn head_end(data: &[u8]) -> Option<usize> {
    data.windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|position| position + 4)
}

/// Parses a response head.
pub fn parse_response_head(data: &[u8]) -> Option<HttpResponseHead> {
    let end = head_end(data)?;
    let text = std::str::from_utf8(&data[..end]).ok()?;
    let mut lines = text.split("\r\n");
    let status_line = lines.next()?;
    let mut parts = status_line.splitn(3, ' ');
    let protocol = parts.next()?;
    if !protocol.starts_with("HTTP/") {
        return None;
    }
    let status = parts.next()?.parse().ok()?;
    let reason = parts.next().unwrap_or("").to_string();
    let mut head = HttpResponseHead {
        status,
        reason,
        headers: Vec::new(),
    };
    for line in lines {
        if line.is_empty() {
            break;
        }
        let (name, value) = line.split_once(':')?;
        head.headers
            .push((name.to_string(), value.trim().to_string()));
    }
    Some(head)
}

/// Blocking TCP client with a connect timeout and head-aware reads.
pub struct TcpClient {
    stream: TcpStream,
}

impl TcpClient {
    /// Resolves and connects to the first reachable address.
    pub fn connect(host: &str, port: u16, timeout: Duration) -> Result<Self, String> {
        let addresses: Vec<SocketAddr> = (host, port)
            .to_socket_addrs()
            .map_err(|error| format!("cannot resolve {host}:{port}: {error}"))?
            .collect();
        if addresses.is_empty() {
            return Err(format!("{host}:{port} resolved to no address"));
        }
        let mut last_error = None;
        for address in addresses {
            match TcpStream::connect_timeout(&address, timeout) {
                Ok(stream) => {
                    let _ = stream.set_nodelay(true);
                    let _ = stream.set_read_timeout(Some(timeout));
                    let _ = stream.set_write_timeout(Some(timeout));
                    return Ok(Self { stream });
                }
                Err(error) => last_error = Some(error),
            }
        }
        Err(format!(
            "cannot connect to {host}:{port}: {}",
            last_error
                .map(|error| error.to_string())
                .unwrap_or_else(|| "unknown error".to_string())
        ))
    }

    /// Sends all bytes.
    pub fn send_all(&mut self, data: &[u8]) -> Result<(), String> {
        self.stream
            .write_all(data)
            .map_err(|error| format!("socket write failed: {error}"))
    }

    /// Reads until the HTTP head terminator and returns the head bytes.
    pub fn recv_head(&mut self, timeout: Duration) -> Result<(Vec<u8>, Vec<u8>), String> {
        let deadline = Instant::now() + timeout;
        let mut data = Vec::new();
        loop {
            if let Some(end) = head_end(&data) {
                let rest = data.split_off(end);
                return Ok((data, rest));
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err("HTTP head read timed out".to_string());
            }
            let _ = self.stream.set_read_timeout(Some(remaining));
            let mut buffer = [0_u8; 4096];
            let read = match self.stream.read(&mut buffer) {
                Ok(read) => read,
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    continue;
                }
                Err(error) => return Err(format!("socket read failed: {error}")),
            };
            if read == 0 {
                return Err("console closed the connection".to_string());
            }
            data.extend_from_slice(&buffer[..read]);
        }
    }

    /// Reads exactly `count` bytes within the timeout. A zero timeout is
    /// treated as a short poll so callers can drain a socket without blocking
    /// for a full message.
    pub fn recv_exact(&mut self, count: usize, timeout: Duration) -> Result<Vec<u8>, String> {
        let timeout = timeout.max(Duration::from_millis(1));
        let deadline = Instant::now() + timeout;
        let mut data = Vec::with_capacity(count);
        while data.len() < count {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err("socket read timed out".to_string());
            }
            let _ = self.stream.set_read_timeout(Some(remaining));
            let mut buffer = [0_u8; 1024];
            let wanted = (count - data.len()).min(buffer.len());
            let read = match self.stream.read(&mut buffer[..wanted]) {
                Ok(read) => read,
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    continue;
                }
                Err(error) => return Err(format!("socket read failed: {error}")),
            };
            if read == 0 {
                return Err("console closed the connection".to_string());
            }
            data.extend_from_slice(&buffer[..read]);
        }
        Ok(data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_response_head() {
        let raw = b"HTTP/1.1 200 OK\r\nRP-Nonce: AAAA\r\nRP-Version: 1.0\r\n\r\n";
        let head = parse_response_head(raw).expect("head");
        assert_eq!(head.status, 200);
        assert_eq!(head.reason, "OK");
        assert_eq!(head.header("rp-nonce"), Some("AAAA"));
        assert_eq!(head.header("RP-VERSION"), Some("1.0"));
        assert_eq!(head_end(raw), Some(raw.len()));
    }

    #[test]
    fn rejects_malformed_heads() {
        assert!(parse_response_head(b"not http\r\n\r\n").is_none());
        assert!(parse_response_head(b"HTTP/1.1 abc\r\n\r\n").is_none());
        assert!(parse_response_head(b"HTTP/1.1 200 OK\r\n").is_none());
    }
}
