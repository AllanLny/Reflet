//! Persistent PSN WebSocket client over TLS.

use std::net::TcpStream;
use std::time::Duration;

use tungstenite::client::IntoClientRequest;
use tungstenite::http::header::{HeaderName, HeaderValue};
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Message, WebSocket};

/// One received data frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WsFrame {
    /// Opcode (`0x1` text, `0x2` binary).
    pub opcode: u8,
    /// Payload.
    pub payload: Vec<u8>,
}

/// PSN push WebSocket.
pub struct PsnWebSocket {
    socket: WebSocket<MaybeTlsStream<TcpStream>>,
}

impl PsnWebSocket {
    /// Connects to `wss://{host}{path}` with the supplied headers.
    pub fn connect(host: &str, path: &str, headers: &[(&str, &str)]) -> Result<Self, String> {
        let url = format!("wss://{host}{path}");
        let mut request = url
            .into_client_request()
            .map_err(|error| format!("invalid WebSocket URL: {error}"))?;
        for (name, value) in headers {
            let name = HeaderName::from_bytes(name.as_bytes())
                .map_err(|error| format!("invalid WebSocket header: {error}"))?;
            let value = HeaderValue::from_str(value)
                .map_err(|error| format!("invalid WebSocket value: {error}"))?;
            request.headers_mut().insert(name, value);
        }
        let (mut socket, response) = tungstenite::connect(request)
            .map_err(|error| format!("WebSocket connect failed: {error}"))?;
        if response.status().as_u16() != 101 {
            return Err(format!(
                "WebSocket handshake returned HTTP {}",
                response.status()
            ));
        }
        let protocol = response
            .headers()
            .get("sec-websocket-protocol")
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default();
        if !protocol.contains("np-pushpacket") {
            return Err(format!(
                "WebSocket subprotocol not accepted (got {protocol:?})"
            ));
        }
        match socket.get_mut() {
            MaybeTlsStream::Plain(stream) => {
                let _ = stream.set_read_timeout(Some(Duration::from_millis(1000)));
            }
            MaybeTlsStream::NativeTls(stream) => {
                let _ = stream
                    .get_ref()
                    .set_read_timeout(Some(Duration::from_millis(1000)));
            }
            _ => {}
        }
        Ok(Self { socket })
    }

    /// Reads one data frame, or `None` after the timeout.
    pub fn read(&mut self) -> Result<Option<WsFrame>, String> {
        loop {
            match self.socket.read() {
                Ok(Message::Text(text)) => {
                    if std::env::var_os("REFLET_PSN_DEBUG").is_some() {
                        let preview: String = text.chars().take(200).collect();
                        eprintln!("psn: ws text frame {} bytes: {preview}", text.len());
                    }
                    return Ok(Some(WsFrame {
                        opcode: 0x1,
                        payload: text.as_bytes().to_vec(),
                    }));
                }
                Ok(Message::Binary(data)) => {
                    if std::env::var_os("REFLET_PSN_DEBUG").is_some() {
                        let preview: String = data
                            .iter()
                            .take(32)
                            .map(|byte| format!("{byte:02x}"))
                            .collect();
                        eprintln!("psn: ws binary frame {} bytes: {preview}", data.len());
                    }
                    return Ok(Some(WsFrame {
                        opcode: 0x2,
                        payload: data,
                    }));
                }
                Ok(Message::Ping(payload)) => {
                    if std::env::var_os("REFLET_PSN_DEBUG").is_some() {
                        eprintln!("psn: ws ping from server ({} bytes)", payload.len());
                    }
                    continue;
                }
                Ok(Message::Pong(payload)) => {
                    if std::env::var_os("REFLET_PSN_DEBUG").is_some() {
                        eprintln!("psn: ws pong from server ({} bytes)", payload.len());
                    }
                    continue;
                }
                Ok(Message::Close(_)) => return Err("WebSocket closed by PSN".into()),
                Ok(Message::Frame(_)) => continue,
                Err(tungstenite::Error::Io(error))
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    return Ok(None)
                }
                Err(tungstenite::Error::ConnectionClosed) => {
                    return Err("WebSocket closed by PSN".into())
                }
                Err(error) => return Err(format!("WebSocket read failed: {error}")),
            }
        }
    }

    /// Sends a ping.
    pub fn send_ping(&mut self) -> Result<(), String> {
        self.socket
            .send(Message::Ping(Vec::new()))
            .map_err(|error| format!("WebSocket ping failed: {error}"))
    }

    /// Sends a text frame.
    pub fn send_text(&mut self, text: &str) -> Result<(), String> {
        self.socket
            .send(Message::Text(text.to_string()))
            .map_err(|error| format!("WebSocket send failed: {error}"))
    }

    /// Closes the WebSocket.
    pub fn close(&mut self) {
        let _ = self.socket.close(None);
    }
}
