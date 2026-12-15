//! PSN registration over RUDP.
//!
//! Ported from the C++ `prepare_registration` / `parse_registration_exchange`
//! and `registration_over_rudp` paths. The PSN variant derives its cipher from
//! the console customData1 and the session data1/data2.

use std::collections::BTreeMap;

use reflet_core::crypto::{base64_decode, base64_encode, hex_decode};
use reflet_core::rpcrypt::RpCrypt;

use crate::rudp::{Rudp, RudpError, RudpPacketType, RudpTransport};
use crate::udp::UdpSocket;

const CLIENT_TYPE: &str = "dabfa2ec873de5839bee8d3f4c0239c4282c07c25c6077a2931afcf0adc0d34f";
const ASOBI_CLIENT_TYPE: &str = "926dd83c34d023a6f3847f530400bdb4f474a4313";
const E4_CLIENT_TYPE: &str = "e4d559592e6d99de76cd21588894e9b80352d534ec11e8e098b46836d8098e16";
const FILLER_SIZE: usize = 0x1e0;

/// Registration mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegistrationMode {
    /// Account id.
    AccountId,
    /// Account id with the E4 client type.
    AccountIdE4,
    /// Account id with the Asobi client type.
    AccountId40,
    /// Random local id.
    LocalId,
    /// Random local id with the E4 client type.
    LocalIdE4,
    /// Random local id with the Asobi client type.
    LocalId40,
    /// Online id.
    OnlineId,
}

impl RegistrationMode {
    /// Human-readable name.
    pub fn name(self) -> &'static str {
        match self {
            Self::AccountId => "account-id",
            Self::AccountIdE4 => "account-id-e4",
            Self::AccountId40 => "account-id-40",
            Self::LocalId => "local-id",
            Self::LocalIdE4 => "local-id-e4",
            Self::LocalId40 => "local-id-40",
            Self::OnlineId => "online-id",
        }
    }
}

/// Registration inputs.
#[derive(Clone, Debug)]
pub struct RegistrationInput {
    /// Console host for TCP; client local IP for PSN.
    pub host: String,
    /// RP version.
    pub rp_version: String,
    /// Base64 account id.
    pub account_id_base64: String,
    /// Online id.
    pub online_id: String,
    /// Whether the PSN cipher is used.
    pub psn: bool,
    /// Console customData1.
    pub psn_custom_data1: [u8; 16],
    /// Session data1.
    pub psn_data1: [u8; 16],
    /// Session data2.
    pub psn_data2: [u8; 16],
}

impl Default for RegistrationInput {
    fn default() -> Self {
        Self {
            host: String::new(),
            rp_version: "1.0".into(),
            account_id_base64: String::new(),
            online_id: String::new(),
            psn: false,
            psn_custom_data1: [0; 16],
            psn_data1: [0; 16],
            psn_data2: [0; 16],
        }
    }
}

/// Console credentials returned by registration.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RegisteredHost {
    /// Console nickname.
    pub server_nickname: String,
    /// Console MAC address.
    pub server_mac: [u8; 6],
    /// 16-byte registration key.
    pub rp_regist_key: Vec<u8>,
    /// 16-byte RP key.
    pub rp_key: Vec<u8>,
    /// RP key type.
    pub rp_key_type: u32,
    /// Access point SSID.
    pub ap_ssid: String,
    /// Access point BSSID.
    pub ap_bssid: String,
    /// Access point key.
    pub ap_key: String,
    /// Access point name.
    pub ap_name: String,
}

/// Prepared registration exchange.
pub struct RegistrationExchange {
    /// HTTP request (head + encrypted body).
    pub request: Vec<u8>,
    /// Encrypted body.
    pub body: Vec<u8>,
    /// Cipher used for the body.
    pub crypt: RpCrypt,
}

fn random_bytes<const N: usize>() -> [u8; N] {
    let mut bytes = [0_u8; N];
    let _ = getrandom::fill(&mut bytes);
    bytes
}

/// Converts a decimal account id into its PSN wire form.
pub fn account_id_base64_from_uint64(value: u64) -> String {
    let big_endian = std::env::var_os("REFLET_ACCOUNT_BE").is_some();
    let mut raw = [0_u8; 8];
    for (index, byte) in raw.iter_mut().enumerate() {
        *byte = if big_endian {
            (value >> (8 * (7 - index))) as u8
        } else {
            (value >> (8 * index)) as u8
        };
    }
    base64_encode(&raw)
}

/// Normalizes `local_<decimal>` account ids.
pub fn normalize_account_id(account: &str) -> String {
    if let Some(digits) = account.strip_prefix("local_") {
        if !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit()) {
            if let Ok(value) = digits.parse::<u64>() {
                return account_id_base64_from_uint64(value);
            }
        }
    }
    account.to_string()
}

fn inner_header(input: &RegistrationInput, mode: RegistrationMode) -> String {
    let client_type = match mode {
        RegistrationMode::AccountIdE4 | RegistrationMode::LocalIdE4 => E4_CLIENT_TYPE,
        RegistrationMode::AccountId40 | RegistrationMode::LocalId40 => ASOBI_CLIENT_TYPE,
        RegistrationMode::OnlineId => {
            return format!(
                "Client-Type: Windows\r\nNp-Online-Id: {}\r\n",
                input.online_id
            )
        }
        _ => CLIENT_TYPE,
    };
    let random_id = matches!(
        mode,
        RegistrationMode::LocalId | RegistrationMode::LocalIdE4 | RegistrationMode::LocalId40
    );
    let account = if random_id {
        base64_encode(&random_bytes::<8>())
    } else {
        normalize_account_id(&input.account_id_base64)
    };
    format!("Client-Type: {client_type}\r\nNp-AccountId: {account}\r\n")
}

/// Builds the registration request and its PSN cipher.
pub fn prepare_registration(
    input: &RegistrationInput,
    mode: RegistrationMode,
) -> Result<RegistrationExchange, String> {
    if !input.psn {
        return Err("PSN registration requires customData1/data1/data2".into());
    }
    let filler = random_bytes::<FILLER_SIZE>();
    let key_0_off = usize::from(filler[0x18d] & 0x1f);
    let key_1_off = usize::from((filler[0] >> 3) & 0x1f);
    let ambassador = random_bytes::<16>();
    let crypt = RpCrypt::registration_psn(
        &ambassador,
        key_0_off,
        &input.psn_custom_data1,
        &input.psn_data1,
        &input.psn_data2,
    )
    .ok_or_else(|| "PSN registration key derivation failed".to_string())?;
    let aeropause = crypt
        .aeropause_psn(key_1_off)
        .ok_or_else(|| "PSN registration aeropause failed".to_string())?;
    let mut body = filler.to_vec();
    body[0xc7..0xcf].copy_from_slice(&aeropause[8..16]);
    body[0x191..0x199].copy_from_slice(&aeropause[0..8]);
    let inner = inner_header(input, mode);
    body.extend_from_slice(&crypt.encrypt(0, inner.as_bytes()));

    let mut request = format!(
        "POST /sie/ps5/rp/sess/rgst HTTP/1.1\r\nHOST: {}\r\nUser-Agent: remoteplay Windows\r\nConnection: close\r\nContent-Length: {}\r\nRP-Version: {}\r\n\r\n",
        input.host,
        body.len(),
        input.rp_version
    )
    .into_bytes();
    request.extend_from_slice(&body);
    Ok(RegistrationExchange {
        request,
        body,
        crypt,
    })
}

fn parse_head(response: &[u8]) -> Result<(u16, BTreeMap<String, String>, usize), String> {
    let end = response
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .ok_or_else(|| "incomplete registration response".to_string())?;
    let head = std::str::from_utf8(&response[..end])
        .map_err(|_| "registration response is not UTF-8".to_string())?;
    let mut lines = head.split("\r\n");
    let status_line = lines.next().unwrap_or_default();
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|value| value.parse::<u16>().ok())
        .ok_or_else(|| "malformed registration status line".to_string())?;
    let mut headers = BTreeMap::new();
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
        }
    }
    Ok((status, headers, end + 4))
}

fn value<'a>(headers: &'a BTreeMap<String, String>, names: &[&str]) -> Option<&'a str> {
    names
        .iter()
        .find_map(|name| headers.get(&name.to_ascii_lowercase()))
        .map(String::as_str)
}

fn decode_value(text: &str) -> Vec<u8> {
    let is_hex = text.len().is_multiple_of(2) && text.bytes().all(|byte| byte.is_ascii_hexdigit());
    if is_hex {
        let decoded = hex_decode(text);
        if !decoded.is_empty() {
            return decoded;
        }
    }
    base64_decode(text)
}

fn parse_registration_headers(text: &str, host: &mut RegisteredHost) -> Result<(), String> {
    let mut headers = BTreeMap::new();
    for line in text.lines() {
        if let Some((name, value)) = line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
        }
    }
    if let Some(key) = value(
        &headers,
        &[
            "RP-Regist-Key",
            "PS5-RegistKey",
            "PS4-RegistKey",
            "RegistKey",
        ],
    ) {
        host.rp_regist_key = decode_value(key);
        if !host.rp_regist_key.is_empty() && host.rp_regist_key.len() < 16 {
            host.rp_regist_key.resize(16, 0);
        }
    }
    if let Some(key) = value(&headers, &["RP-Key", "PS5-Key", "PS4-Key"]) {
        host.rp_key = decode_value(key);
    }
    if let Some(key_type) = value(&headers, &["RP-Key-Type", "RP-KeyType"]) {
        if let Ok(parsed) = key_type.parse() {
            host.rp_key_type = parsed;
        }
    }
    if let Some(mac) = value(&headers, &["Server-Mac", "PS5-Mac", "PS4-Mac"]) {
        let decoded = hex_decode(mac);
        if decoded.len() == 6 {
            host.server_mac.copy_from_slice(&decoded);
        }
    }
    if let Some(nickname) = value(
        &headers,
        &["Server-Nickname", "PS5-Nickname", "PS4-Nickname"],
    ) {
        host.server_nickname = nickname.to_string();
    }
    if let Some(ssid) = value(&headers, &["AP-Ssid"]) {
        host.ap_ssid = ssid.to_string();
    }
    if let Some(bssid) = value(&headers, &["AP-Bssid"]) {
        host.ap_bssid = bssid.to_string();
    }
    if let Some(key) = value(&headers, &["AP-Key"]) {
        host.ap_key = key.to_string();
    }
    if let Some(name) = value(&headers, &["AP-Name"]) {
        host.ap_name = name.to_string();
    }
    if host.rp_regist_key.len() != 16 {
        return Err("registration response lacks a valid RP-Regist-Key".into());
    }
    if host.rp_key.len() != 16 {
        return Err("registration response lacks a valid RP-Key".into());
    }
    Ok(())
}

/// Parses a registration HTTP response and decrypts its body.
pub fn parse_registration_exchange(
    response: &[u8],
    crypt: &RpCrypt,
) -> Result<RegisteredHost, String> {
    let (status, headers, offset) = parse_head(response)?;
    if status != 200 {
        let reason = value(&headers, &["RP-Application-Reason"]).unwrap_or_default();
        return Err(format!("registration HTTP {status} ({reason})"));
    }
    let body = crypt.decrypt(0, &response[offset..]);
    let text = String::from_utf8_lossy(&body);
    let mut host = RegisteredHost::default();
    parse_registration_headers(&text, &mut host)?;
    Ok(host)
}

/// Runs INIT/COOKIE + registration over one RUDP link.
pub fn registration_over_rudp<T: RudpTransport>(
    rudp: &mut Rudp<T>,
    exchange: &RegistrationExchange,
    finish: bool,
) -> Result<(RegisteredHost, u16), String> {
    rudp.reset_counter_header();
    if std::env::var_os("REFLET_PSN_DEBUG").is_some() {
        eprintln!("regist: INIT (counter={})", rudp.local_counter());
    }
    let init = rudp
        .send_recv(
            &[],
            0,
            RudpPacketType::InitRequest,
            RudpPacketType::InitResponse,
            8,
            3,
        )
        .map_err(|error| error.to_string())?;
    if std::env::var_os("REFLET_PSN_DEBUG").is_some() {
        eprintln!("regist: INIT response {} bytes", init.data.len());
    }
    let cookie = init
        .data
        .get(8..)
        .ok_or_else(|| "RUDP INIT response is too short".to_string())?;
    if std::env::var_os("REFLET_PSN_DEBUG").is_some() {
        eprintln!("regist: COOKIE ({} bytes)", cookie.len());
    }
    let cookie_response = rudp
        .send_recv(
            cookie,
            0,
            RudpPacketType::CookieRequest,
            RudpPacketType::CookieResponse,
            2,
            3,
        )
        .map_err(|error| error.to_string())?;
    if std::env::var_os("REFLET_PSN_DEBUG").is_some() {
        eprintln!(
            "regist: COOKIE response {} bytes",
            cookie_response.data.len()
        );
    }
    let ctrl = rudp
        .send_recv(
            &exchange.request,
            cookie_response.remote_counter,
            RudpPacketType::SessionMessage,
            RudpPacketType::CtrlMessage,
            2,
            3,
        )
        .map_err(|error| error.to_string())?;
    if std::env::var_os("REFLET_PSN_DEBUG").is_some() {
        eprintln!("regist: SESSION response {} bytes", ctrl.data.len());
    }
    let remote_counter = ctrl.remote_counter;
    if finish {
        let _ = rudp.send_recv(
            &[],
            remote_counter,
            RudpPacketType::Ack,
            RudpPacketType::Finish,
            0,
            3,
        );
    } else {
        rudp.send_ack(remote_counter)
            .map_err(|error| error.to_string())?;
    }
    let response = ctrl
        .data
        .get(2..)
        .ok_or_else(|| "empty RUDP registration response".to_string())?;
    if !response.windows(4).any(|window| window == b"\r\n\r\n") {
        return Err("incomplete HTTP response over RUDP".into());
    }
    let host = parse_registration_exchange(response, &exchange.crypt)?;
    Ok((host, remote_counter))
}

/// Registers a console through the PSN CTRL socket.
pub fn register_console_psn<T: RudpTransport>(
    rudp: &mut Rudp<T>,
    input: &RegistrationInput,
    mode: RegistrationMode,
    finish: bool,
) -> Result<(RegisteredHost, u16), String> {
    if !input.psn {
        return Err("PSN registration requires the custom data from remote play".into());
    }
    let exchange = prepare_registration(input, mode)?;
    registration_over_rudp(rudp, &exchange, finish)
}

impl RudpTransport for UdpSocket {
    fn send(&mut self, data: &[u8]) -> Result<(), RudpError> {
        if std::env::var_os("REFLET_PSN_DEBUG").is_some() {
            let hex: String = data.iter().map(|byte| format!("{byte:02x}")).collect();
            eprintln!(
                "rudp: tx {} bytes from :{} to {:?} hex={}",
                data.len(),
                self.local_port(),
                self.peer_addr(),
                hex
            );
        }
        UdpSocket::send(self, data).map_err(|error| RudpError::Io(error.to_string()))
    }

    fn recv(&mut self, timeout: std::time::Duration) -> Result<Vec<u8>, RudpError> {
        let data = UdpSocket::recv(self, timeout, crate::rudp::RUDP_DATAGRAM_SIZE)
            .map_err(|error| RudpError::Io(error.to_string()))?
            .ok_or_else(|| RudpError::Io("RUDP receive timed out".into()))?;
        if std::env::var_os("REFLET_PSN_DEBUG").is_some() {
            eprintln!(
                "rudp: rx {} bytes on :{} from {:?} type={:02x}{:02x}{:02x}{:02x}",
                data.len(),
                self.local_port(),
                self.peer_addr(),
                data.first().copied().unwrap_or(0),
                data.get(1).copied().unwrap_or(0),
                data.get(2).copied().unwrap_or(0),
                data.get(3).copied().unwrap_or(0)
            );
        }
        Ok(data)
    }
}

impl RudpTransport for &UdpSocket {
    fn send(&mut self, data: &[u8]) -> Result<(), RudpError> {
        UdpSocket::send(self, data).map_err(|error| RudpError::Io(error.to_string()))
    }

    fn recv(&mut self, timeout: std::time::Duration) -> Result<Vec<u8>, RudpError> {
        UdpSocket::recv(self, timeout, crate::rudp::RUDP_DATAGRAM_SIZE)
            .map_err(|error| RudpError::Io(error.to_string()))?
            .ok_or_else(|| RudpError::Io("RUDP receive timed out".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input() -> RegistrationInput {
        RegistrationInput {
            host: "192.168.1.2".into(),
            account_id_base64: base64_encode(&1234_u64.to_le_bytes()),
            psn: true,
            psn_custom_data1: [0x20; 16],
            psn_data1: [0x30; 16],
            psn_data2: [0x40; 16],
            ..RegistrationInput::default()
        }
    }

    #[test]
    fn mode_headers_match_the_reference() {
        let input = input();
        assert!(inner_header(&input, RegistrationMode::AccountId).contains(CLIENT_TYPE));
        assert!(inner_header(&input, RegistrationMode::AccountIdE4).contains(E4_CLIENT_TYPE));
        assert!(inner_header(&input, RegistrationMode::AccountId40).contains(ASOBI_CLIENT_TYPE));
        assert!(inner_header(&input, RegistrationMode::OnlineId).contains("Np-Online-Id"));
    }

    #[test]
    fn request_has_the_reference_shape() {
        let exchange =
            prepare_registration(&input(), RegistrationMode::AccountId).expect("prepare");
        let head_end = exchange
            .request
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
            .expect("head");
        let head = String::from_utf8_lossy(&exchange.request[..head_end]);
        assert!(head.starts_with("POST /sie/ps5/rp/sess/rgst HTTP/1.1\r\n"));
        assert!(head.contains("HOST: 192.168.1.2\r\n"));
        assert!(head.contains("User-Agent: remoteplay Windows\r\n"));
        assert_eq!(
            exchange.body.len(),
            0x1e0 + inner_header(&input(), RegistrationMode::AccountId).len()
        );
        assert_eq!(exchange.request.len(), head_end + 4 + exchange.body.len());
    }

    #[test]
    fn rejects_a_missing_psn_material() {
        let mut input = input();
        input.psn = false;
        assert!(prepare_registration(&input, RegistrationMode::AccountId).is_err());
    }

    #[test]
    fn parses_decrypted_registration_headers() {
        let mut host = RegisteredHost::default();
        let text = format!(
            "RP-Regist-Key: {}\r\nRP-Key: {}\r\nRP-Key-Type: 2\r\nServer-Mac: 001122334455\r\nServer-Nickname: PS5-379\r\n",
            base64_encode(&[1_u8; 16]),
            base64_encode(&[2_u8; 16])
        );
        parse_registration_headers(&text, &mut host).expect("parse");
        assert_eq!(host.rp_regist_key, vec![1_u8; 16]);
        assert_eq!(host.rp_key, vec![2_u8; 16]);
        assert_eq!(host.rp_key_type, 2);
        assert_eq!(host.server_mac, [0, 0x11, 0x22, 0x33, 0x44, 0x55]);
        assert_eq!(host.server_nickname, "PS5-379");
    }

    #[test]
    fn normalizes_local_account_ids() {
        let encoded = normalize_account_id("local_1234");
        assert_eq!(base64_decode(&encoded), 1234_u64.to_le_bytes());
    }
}
