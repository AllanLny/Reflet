//! PSN remote-play session setup: sessionManager, push WebSocket, holepunch.
//!
//! This is the Rust counterpart of the working C++ `psn_remote_play_data`
//! flow. It never logs tokens and never falls back to an IP+PIN path.

use std::time::{Duration, Instant};

use reflet_core::crypto::{base64_decode, base64_encode};
use serde_json::{json, Value};

use crate::holepunch::{
    is_private_ipv4, punch_candidates, repair_psn_session_body, respond_to_punch_requests,
    stun_public_endpoint, PunchCandidate, PunchOutcome, PunchPacket,
};
use crate::udp::{local_ipv4_address, UdpSocket};
use crate::websocket::PsnWebSocket;

const SESSION_URL: &str = "https://web.np.playstation.com/api/sessionManager/v1/remotePlaySessions";
const COMMAND_URL: &str =
    "https://web.np.playstation.com/api/cloudAssistedNavigation/v2/users/me/commands";
const SERVERADDR_URL: &str = "https://mobile-pushcl.np.communication.playstation.net/np/serveraddr";

/// Inputs shared by the PSN session and its stream.
#[derive(Clone, Debug)]
pub struct PsnStreamStart {
    /// Bearer token (in memory only).
    pub access_token: String,
    /// Decimal account id.
    pub account_id_decimal: String,
    /// Base64 account id.
    pub account_id_base64: String,
    /// Console device unique id.
    pub console_duid: String,
    /// Client device unique id.
    pub client_duid: String,
}

/// Everything the stream needs after a successful PSN holepunch.
pub struct PsnRemotePlayData {
    /// 16-byte PSN customData1.
    pub custom_data1: [u8; 16],
    /// 16-byte data1.
    pub data1: [u8; 16],
    /// 16-byte data2.
    pub data2: [u8; 16],
    /// Local IPv4.
    pub local_ip: String,
    /// Console IPv4.
    pub console_ip: String,
    /// Console CTRL UDP port.
    pub ctrl_port: u16,
    /// PSN session id.
    pub session_id: String,
    /// Local holepunch session id.
    pub sid_local: u16,
    /// Local hashed id.
    pub hashed_local: [u8; 20],
    /// Next session message request id.
    pub next_req_id: u32,
    /// Connected CTRL UDP socket.
    pub ctrl_socket: UdpSocket,
    /// Push WebSocket kept for the DATA channel.
    pub websocket: Option<PsnWebSocket>,
}

/// One candidate in a session message.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct SessionCandidate {
    candidate_type: String,
    address: String,
    mapped_address: String,
    port: u16,
    mapped_port: u16,
}

/// Parsed PSN session message.
#[derive(Clone, Debug, Default)]
pub(crate) struct SessionMessage {
    pub(crate) action: String,
    pub(crate) req_id: u32,
    pub(crate) error: i32,
    pub(crate) has_conn_request: bool,
    pub(crate) sid: u32,
    pub(crate) peer_sid: u32,
    pub(crate) skey: String,
    pub(crate) local_hashed_id: String,
    pub(crate) candidates: Vec<SessionCandidate>,
}

/// Holepunch state for one channel.
pub(crate) struct HolepunchState {
    pub(crate) socket: UdpSocket,
    pub(crate) local_ip: String,
    pub(crate) local_port: u16,
    pub(crate) public_ip: String,
    pub(crate) public_port: u16,
    pub(crate) have_stun: bool,
    pub(crate) sid_local: u16,
    pub(crate) hashed_local: [u8; 20],
    pub(crate) next_req_id: u32,
    pub(crate) local_candidates: Vec<PunchCandidate>,
}

fn debug_psn() -> bool {
    std::env::var_os("REFLET_PSN_DEBUG").is_some()
}

fn random_bytes<const N: usize>() -> [u8; N] {
    let mut bytes = [0_u8; N];
    let _ = getrandom::fill(&mut bytes);
    bytes
}

fn uuid_v4() -> String {
    let mut bytes = random_bytes::<16>();
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15]
    )
}

fn http_json(
    method: &str,
    url: &str,
    bearer: &str,
    body: Option<&Value>,
    extra_header: Option<(&str, &str)>,
) -> Result<(u16, Value, String), String> {
    let mut request = ureq::request(method, url)
        .timeout(Duration::from_secs(20))
        .set("Authorization", &format!("Bearer {bearer}"))
        .set("User-Agent", "RpNetHttpUtilImpl")
        .set("Accept", "application/json");
    if let Some((name, value)) = extra_header {
        request = request.set(name, value);
    }
    let result = match body {
        Some(value) => request
            .set("Content-Type", "application/json; charset=utf-8")
            .send_string(&value.to_string()),
        None => request.call(),
    };
    let (status, text) = match result {
        Ok(response) => (
            response.status(),
            response.into_string().unwrap_or_default(),
        ),
        Err(ureq::Error::Status(status, response)) => {
            (status, response.into_string().unwrap_or_default())
        }
        Err(ureq::Error::Transport(error)) => return Err(error.to_string()),
    };
    let parsed = serde_json::from_str(&text).unwrap_or(Value::Null);
    Ok((status, parsed, text))
}

fn ok_status(status: u16) -> bool {
    (200..300).contains(&status)
}

/// Queries the PSN push server address (diagnostic and retry helper).
pub fn push_host(token: &str) -> Option<String> {
    push_fqdn(token)
}

fn push_fqdn(token: &str) -> Option<String> {
    for url in [
        format!("{SERVERADDR_URL}?version=2.1&fields=keepAliveStatus&keepAliveStatusType=3"),
        format!("{SERVERADDR_URL}?version=2.1"),
    ] {
        if let Ok((status, json, _)) = http_json("GET", &url, token, None, None) {
            if debug_psn() {
                eprintln!("psn: serveraddr HTTP {status} {json}");
            }
            if ok_status(status) {
                if let Some(fqdn) = json.get("fqdn").and_then(Value::as_str) {
                    if !fqdn.is_empty() {
                        return Some(fqdn.to_string());
                    }
                }
            }
        }
    }
    None
}

fn ws_headers(token: &str) -> Vec<(String, String)> {
    vec![
        ("Authorization".into(), format!("Bearer {token}")),
        ("Sec-WebSocket-Protocol".into(), "np-pushpacket".into()),
        ("User-Agent".into(), "WebSocket++/0.8.2".into()),
        ("X-PSN-APP-TYPE".into(), "REMOTE_PLAY".into()),
        ("X-PSN-APP-VER".into(), "RemotePlay/1.0".into()),
        ("X-PSN-KEEP-ALIVE-STATUS-TYPE".into(), "3".into()),
        ("X-PSN-OS-VER".into(), "Windows/10.0".into()),
        ("X-PSN-PROTOCOL-VERSION".into(), "2.1".into()),
        ("X-PSN-RECONNECTION".into(), "false".into()),
    ]
}

pub(crate) fn parse_session_message(payload: &str) -> Option<SessionMessage> {
    let position = payload.find("body=")?;
    let body = repair_psn_session_body(&payload[position + 5..]);
    let root: Value = serde_json::from_str(&body).ok()?;
    let action = root.get("action")?.as_str()?.to_string();
    let mut message = SessionMessage {
        action,
        req_id: root.get("reqId").and_then(Value::as_u64).unwrap_or(0) as u32,
        error: root.get("error").and_then(Value::as_i64).unwrap_or(0) as i32,
        ..SessionMessage::default()
    };
    let Some(connection) = root.get("connRequest").and_then(Value::as_object) else {
        return Some(message);
    };
    message.has_conn_request = true;
    message.sid = connection.get("sid").and_then(Value::as_u64).unwrap_or(0) as u32;
    message.peer_sid = connection
        .get("peerSid")
        .and_then(Value::as_u64)
        .unwrap_or(0) as u32;
    message.skey = connection
        .get("skey")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    message.local_hashed_id = connection
        .get("localHashedId")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    if let Some(candidates) = connection.get("candidate").and_then(Value::as_array) {
        for candidate in candidates {
            let port = candidate.get("port").and_then(Value::as_u64).unwrap_or(0);
            let mapped_port = candidate
                .get("mappedPort")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            if port == 0 || port > u16::MAX as u64 {
                continue;
            }
            message.candidates.push(SessionCandidate {
                candidate_type: candidate
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                address: candidate
                    .get("addr")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                mapped_address: candidate
                    .get("mappedAddr")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                port: port as u16,
                mapped_port: if mapped_port > 0 && mapped_port <= u16::MAX as u64 {
                    mapped_port as u16
                } else {
                    0
                },
            });
        }
    }
    Some(message)
}

pub(crate) fn candidate_to_punch(candidate: &SessionCandidate) -> PunchCandidate {
    PunchCandidate {
        candidate_type: candidate.candidate_type.clone(),
        address: candidate.address.clone(),
        mapped_address: candidate.mapped_address.clone(),
        port: candidate.port,
        mapped_port: candidate.mapped_port,
    }
}

fn candidate_json(candidate: &PunchCandidate) -> Value {
    json!({
        "type": candidate.candidate_type,
        "addr": candidate.address,
        "mappedAddr": candidate.mapped_address,
        "port": candidate.port,
        "mappedPort": candidate.mapped_port,
    })
}

fn candidates_json(candidates: &[PunchCandidate]) -> Value {
    Value::Array(candidates.iter().map(candidate_json).collect())
}

fn zero_skey() -> String {
    base64_encode(&[0_u8; 16])
}

pub(crate) fn offer_body(
    state: &HolepunchState,
    candidates: &[PunchCandidate],
    peer_sid: u32,
    req_id: u32,
    account_id_decimal: &str,
) -> Value {
    json!({
        "action": "OFFER",
        "reqId": req_id,
        "error": 0,
        "connRequest": {
            "sid": state.sid_local,
            "peerSid": peer_sid,
            "skey": zero_skey(),
            "natType": 2,
            "candidate": candidates_json(candidates),
            "defaultRouteMacAddr": "",
            "localPeerAddr": {
                "accountId": account_id_decimal,
                "platform": "REMOTE_PLAY",
            },
            "localHashedId": base64_encode(&state.hashed_local),
        },
    })
}

pub(crate) fn result_body(req_id: u32) -> Value {
    json!({"action": "RESULT", "reqId": req_id, "error": 0, "connRequest": {}})
}

pub(crate) fn accept_body(
    state: &HolepunchState,
    peer_sid: u32,
    req_id: u32,
    selected: &PunchCandidate,
    account_id_decimal: &str,
) -> Value {
    json!({
        "action": "ACCEPT",
        "reqId": req_id,
        "error": 0,
        "connRequest": {
            "sid": state.sid_local,
            "peerSid": peer_sid,
            "skey": zero_skey(),
            "natType": 0,
            "candidate": [candidate_json(selected)],
            "defaultRouteMacAddr": "",
            "localPeerAddr": {
                "accountId": account_id_decimal,
                "platform": "REMOTE_PLAY",
            },
            "localHashedId": "",
        },
    })
}

pub(crate) fn send_session_body(
    token: &str,
    account_id_decimal: &str,
    console_duid: &str,
    session_id: &str,
    body: &Value,
) -> Result<(), String> {
    let payload = format!("ver=1.0, type=text, body={}", body);
    if debug_psn() {
        eprintln!("psn: session body {body}");
    }
    let envelope = json!({
        "channel": "remote_play:1",
        "payload": payload,
        "to": [{
            "accountId": account_id_decimal,
            "deviceUniqueId": console_duid,
            "platform": "PS5",
        }],
    });
    let url = format!("{SESSION_URL}/{session_id}/sessionMessage");
    let (status, _, text) = http_json("POST", &url, token, Some(&envelope), None)?;
    if !ok_status(status) {
        return Err(format!(
            "sessionMessage HTTP {status}: {}",
            text.trim().chars().take(300).collect::<String>()
        ));
    }
    Ok(())
}

/// Credentials and ids needed to act on push notifications during a stream.
#[derive(Clone, Debug)]
pub struct PushContext {
    /// Bearer token.
    pub access_token: String,
    /// Decimal account id.
    pub account_id_decimal: String,
    /// Console device unique id.
    pub console_duid: String,
    /// sessionManager session id.
    pub session_id: String,
}

/// A sessionManager push notification, reduced to what the stream cares about.
#[derive(Debug, Default)]
pub struct PushNotification {
    /// Notification dataType, e.g. psn:sessionManager:sys:rps:sessionMessage:created.
    pub data_type: String,
    /// Session the notification belongs to.
    pub session_id: Option<String>,
    /// SessionMessage action (OFFER, RESULT...).
    pub action: Option<String>,
    /// SessionMessage request id.
    pub req_id: Option<u32>,
}

/// Parses a sessionManager push notification text frame.
pub fn parse_push_notification(text: &str) -> Option<PushNotification> {
    let root: Value = serde_json::from_str(text).ok()?;
    let data_type = root
        .get("dataType")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let body = root.get("body")?.get("data")?;
    let session_id = body
        .get("sessionId")
        .and_then(Value::as_str)
        .map(str::to_string);
    let payload = body
        .get("sessionMessage")
        .and_then(|message| message.get("payload"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let inner_text = payload
        .split_once("body=")
        .map(|(_, json)| json)
        .unwrap_or("");
    let inner: Value = serde_json::from_str(inner_text).unwrap_or(Value::Null);
    let action = inner
        .get("action")
        .and_then(Value::as_str)
        .map(str::to_string);
    let req_id = inner.get("reqId").and_then(Value::as_u64).map(|v| v as u32);
    Some(PushNotification {
        data_type,
        session_id,
        action,
        req_id,
    })
}

/// ACKs a console OFFER with a RESULT session message (chiaki auto-ACK parity).
pub fn ack_session_offer(context: &PushContext, req_id: u32) -> Result<(), String> {
    send_session_body(
        &context.access_token,
        &context.account_id_decimal,
        &context.console_duid,
        &context.session_id,
        &result_body(req_id),
    )
}

/// Fetches the session view; the summary keeps the pump log readable.
pub fn session_view_summary(context: &PushContext) -> Result<String, String> {
    let url = format!("{SESSION_URL}?view=v1.0");
    let (status, json, text) = http_json(
        "GET",
        &url,
        &context.access_token,
        None,
        Some(("X-PSN-SESSION-MANAGER-SESSION-IDS", &context.session_id)),
    )?;
    if !ok_status(status) {
        return Err(format!(
            "session view HTTP {status}: {}",
            text.trim().chars().take(200).collect::<String>()
        ));
    }
    let sessions = json.get("remotePlaySessions").and_then(Value::as_array);
    let state = sessions
        .and_then(|all| all.first())
        .and_then(|session| session.get("status"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let members = sessions
        .and_then(|all| all.first())
        .and_then(|session| session.get("members"))
        .and_then(Value::as_array)
        .map(|all| all.len())
        .unwrap_or(0);
    Ok(format!(
        "status={state} members={members} raw={}",
        text.trim().chars().take(400).collect::<String>()
    ))
}

fn send_command(
    token: &str,
    account_id_decimal: &str,
    console_duid: &str,
    session_id: &str,
    data1: &[u8; 16],
    data2: &[u8; 16],
) -> Result<(), String> {
    let account_value: u64 = account_id_decimal
        .parse()
        .map_err(|_| "invalid PSN account id".to_string())?;
    let initial = json!({
        "accountId": account_value,
        "roomId": 0,
        "sessionId": session_id,
        "clientType": "Windows",
        "data1": base64_encode(data1),
        "data2": base64_encode(data2),
    })
    .to_string();
    let envelope = json!({
        "commandDetail": {
            "commandType": "remotePlay",
            "duid": console_duid,
            "messageDestination": "SQS",
            "parameters": {"initialParams": initial},
            "platform": "PS5",
        },
    });
    let (status, _, text) = http_json("POST", COMMAND_URL, token, Some(&envelope), None)?;
    eprintln!("psn: remote play command HTTP {status}");
    if !ok_status(status) {
        return Err(format!(
            "remote play command HTTP {status}: {}",
            text.trim().chars().take(300).collect::<String>()
        ));
    }
    Ok(())
}

pub(crate) fn prepare_holepunch() -> Result<HolepunchState, String> {
    let socket = UdpSocket::bind_local().map_err(|error| error.to_string())?;
    let local_port = socket.local_port();
    if local_port == 0 {
        return Err("local UDP port unavailable".into());
    }
    let local_ip = local_ipv4_address().unwrap_or_else(|| "127.0.0.1".into());
    let stun = stun_public_endpoint(&socket);
    let (public_ip, public_port) = stun.clone().unwrap_or_default();
    let mut sid_local = 0_u16;
    while sid_local == 0 {
        sid_local = u16::from_be_bytes(random_bytes::<2>());
    }
    let hashed_local = random_bytes::<20>();
    let mut local_candidates = Vec::new();
    if let Some((address, port)) = stun {
        local_candidates.push(PunchCandidate {
            candidate_type: "STUN".into(),
            address: address.clone(),
            mapped_address: "0.0.0.0".into(),
            port,
            mapped_port: 0,
        });
        local_candidates.push(PunchCandidate {
            candidate_type: "STATIC".into(),
            address,
            mapped_address: "0.0.0.0".into(),
            port,
            mapped_port: 0,
        });
    }
    local_candidates.push(PunchCandidate {
        candidate_type: "LOCAL".into(),
        address: local_ip.clone(),
        mapped_address: "0.0.0.0".into(),
        port: local_port,
        mapped_port: 0,
    });
    let have_stun = !public_ip.is_empty();
    Ok(HolepunchState {
        socket,
        local_ip,
        local_port,
        public_ip,
        public_port,
        have_stun,
        sid_local,
        hashed_local,
        next_req_id: 0,
        local_candidates,
    })
}

pub(crate) fn selected_candidate(state: &HolepunchState, outcome: &PunchOutcome) -> PunchCandidate {
    let mut selected = outcome.candidate.clone();
    if outcome.local || !state.have_stun {
        selected.mapped_address = state.local_ip.clone();
        selected.mapped_port = state.local_port;
    } else {
        selected.mapped_address = state.public_ip.clone();
        selected.mapped_port = state.public_port;
    }
    selected
}

pub(crate) fn punch_identity(
    state: &HolepunchState,
    console_hashed: &[u8; 20],
    console_sid: u16,
) -> PunchPacket {
    PunchPacket {
        hashed_local: state.hashed_local,
        hashed_console: *console_hashed,
        sid_local: state.sid_local,
        sid_console: console_sid,
        request_id: random_bytes::<5>(),
    }
}

fn delete_session(token: &str, session_id: &str) {
    if session_id.is_empty() {
        return;
    }
    let url = format!("{SESSION_URL}/{session_id}/members/me");
    let _ = ureq::delete(&url)
        .timeout(Duration::from_secs(10))
        .set("Authorization", &format!("Bearer {token}"))
        .call();
}

struct SessionGuard {
    token: String,
    session_id: String,
    active: bool,
}

impl SessionGuard {
    fn new(token: &str, session_id: &str) -> Self {
        Self {
            token: token.to_string(),
            session_id: session_id.to_string(),
            active: true,
        }
    }

    fn release(&mut self) {
        self.active = false;
    }
}

impl Drop for SessionGuard {
    fn drop(&mut self) {
        if self.active {
            delete_session(&self.token, &self.session_id);
        }
    }
}

/// Progress reported while setting up a PSN remote-play session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemotePlayProgress {
    /// The PSN session exists.
    SessionCreated(String),
    /// The push WebSocket is connected.
    WebSocketConnected,
    /// The remote-play command was accepted by PSN.
    CommandSent,
    /// Waiting for the console to join the session.
    WaitingForConsole,
    /// The console joined.
    ConsoleJoined,
    /// The console published customData1.
    CustomData1,
    /// The CTRL hole is punched.
    ControlReady,
}

/// Runs the full PSN remote-play setup and returns the CTRL hole plus push socket.
pub fn remote_play_data(start: &PsnStreamStart) -> Result<PsnRemotePlayData, String> {
    remote_play_data_with_progress(start, &mut |_| {}, None)
}

/// Same as [`remote_play_data`], with progress and cancellation.
pub fn remote_play_data_with_progress(
    start: &PsnStreamStart,
    progress: &mut dyn FnMut(RemotePlayProgress),
    cancel: Option<&std::sync::atomic::AtomicBool>,
) -> Result<PsnRemotePlayData, String> {
    if cancel.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Relaxed)) {
        return Err("PSN pairing cancelled".into());
    }
    if start.access_token.is_empty() {
        return Err("missing PSN token: reconnect the account".into());
    }
    if start.console_duid.is_empty() {
        return Err("unknown console PSN id".into());
    }
    let client_duid = if start.client_duid.is_empty() {
        "me"
    } else {
        &start.client_duid
    };

    let fqdn = std::env::var("REFLET_PSN_PUSH_FQDN")
        .ok()
        .filter(|value| !value.is_empty())
        .or_else(|| push_fqdn(&start.access_token))
        .ok_or_else(|| {
            "PSN push unavailable (serveraddr returned no fqdn): the console OFFER cannot be received"
                .to_string()
        })?;
    if debug_psn() {
        eprintln!("psn: push host {fqdn}");
    }
    // The push WebSocket must exist before the session is created: the
    // sessionManager publishes the pushContext notifications to the live
    // connection, exactly like the working C++ client.
    let headers = ws_headers(&start.access_token);
    let header_refs: Vec<(&str, &str)> = headers
        .iter()
        .map(|(name, value)| (name.as_str(), value.as_str()))
        .collect();
    let mut websocket = PsnWebSocket::connect(&fqdn, "/np/pushNotification", &header_refs)
        .map_err(|error| format!("PSN push WebSocket at {fqdn}: {error}"))?;
    // np push auth frame (Asobi parity): registers this connection as the
    // account's active push endpoint. The server answers with returnCode;
    // a rejected auth (e.g. 2101249) correlates with an earlier console-side
    // teardown, so it stays opt-in while the returnCode semantics are unknown.
    if std::env::var_os("REFLET_PUSH_AUTH").is_some() {
        let auth_frame = format!(
            "{{\"version\":\"2.1\",\"method\":1003,\"tranId\":\"0\",\"accountId\":{},\"status\":\"active\",\"auth\":{{\"accessToken\":\"{}\"}}}}",
            start.account_id_decimal, start.access_token
        );
        if debug_psn() {
            eprintln!("psn: push auth frame sent");
        }
        websocket.send_text(&auth_frame)?;
        let auth_deadline = Instant::now() + Duration::from_millis(3000);
        while Instant::now() < auth_deadline {
            match websocket.read() {
                Ok(Some(frame)) if frame.opcode == 0x1 => {
                    if debug_psn() {
                        let preview: String = String::from_utf8_lossy(&frame.payload)
                            .chars()
                            .take(200)
                            .collect();
                        eprintln!("psn: push auth response: {preview}");
                    }
                    break;
                }
                Ok(_) => continue,
                Err(_) => break,
            }
        }
    }
    std::thread::sleep(Duration::from_millis(500));
    websocket.send_ping()?;
    progress(RemotePlayProgress::WebSocketConnected);

    let push_context = uuid_v4();
    let create_body = json!({
        "remotePlaySessions": [{
            "members": [{
                "accountId": "me",
                "deviceUniqueId": "me",
                "platform": "me",
                "pushContexts": [{"pushContextId": push_context}],
            }],
        }],
    });
    let (status, create_json, create_text) = http_json(
        "POST",
        SESSION_URL,
        &start.access_token,
        Some(&create_body),
        None,
    )?;
    if !ok_status(status) {
        return Err(format!(
            "PSN session refused (HTTP {status}): {}",
            create_text.trim().chars().take(300).collect::<String>()
        ));
    }
    let session_id = create_json
        .get("remotePlaySessions")
        .and_then(Value::as_array)
        .and_then(|sessions| sessions.first())
        .and_then(|session| session.get("sessionId"))
        .and_then(Value::as_str)
        .filter(|value| value.len() == 36)
        .ok_or_else(|| "PSN session: sessionId missing from the creation response".to_string())?
        .to_string();
    if debug_psn() {
        eprintln!(
            "psn: create response {}",
            create_text.chars().take(1200).collect::<String>()
        );
    }
    progress(RemotePlayProgress::SessionCreated(session_id.clone()));
    let mut guard = SessionGuard::new(&start.access_token, &session_id);
    let mut hole = prepare_holepunch()?;
    if debug_psn() {
        eprintln!("psn: holepunch local {}:{}", hole.local_ip, hole.local_port);
    }

    // The create call already added us; consume the push join notification when
    // it arrives, but do not delay the command forever if PSN omits our duid.
    let join_deadline = Instant::now() + Duration::from_secs(15);
    let mut self_joined = false;
    while !self_joined && Instant::now() < join_deadline {
        if cancel.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Relaxed)) {
            return Err("PSN pairing cancelled".into());
        }
        let Some(frame) = websocket.read()? else {
            continue;
        };
        if frame.opcode != 0x1 {
            continue;
        }
        let Ok(root) = serde_json::from_slice::<Value>(&frame.payload) else {
            continue;
        };
        let Some(join_type) = root.get("dataType").and_then(Value::as_str) else {
            continue;
        };
        if debug_psn() {
            eprintln!("psn: self frame {join_type}");
        }
        if join_type != "psn:sessionManager:sys:rps:members:created" {
            continue;
        }
        let member = root
            .pointer("/body/data/members")
            .and_then(Value::as_array)
            .and_then(|members| members.first())
            .and_then(|member| member.get("deviceUniqueId"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        if debug_psn() {
            eprintln!("psn: self member {member}");
        }
        eprintln!("psn: self join candidate duid={member}");
        if member.eq_ignore_ascii_case(client_duid) {
            self_joined = true;
            eprintln!("psn: client present in the PSN session");
        }
    }
    if !self_joined && debug_psn() {
        eprintln!("psn: self join not observed in 15 s; continuing with the created session");
    }

    let data1 = random_bytes::<16>();
    let data2 = random_bytes::<16>();
    send_command(
        &start.access_token,
        &start.account_id_decimal,
        &start.console_duid,
        &session_id,
        &data1,
        &data2,
    )?;
    progress(RemotePlayProgress::CommandSent);
    progress(RemotePlayProgress::WaitingForConsole);

    let mut member_joined = false;
    let mut console_joined_reported = false;
    let mut got_custom = false;
    let mut custom_hex = String::new();
    let mut console_offer_seen = false;
    let mut punch_done = false;
    let mut ctrl_ready = false;
    let mut punch_drained = false;
    let mut offer_req = 0_u32;
    let mut accept_req = 0_u32;
    let mut offer_attempts = 0_u32;
    let mut accept_attempts = 0_u32;
    let mut console_sid = 0_u16;
    let mut console_hashed = [0_u8; 20];
    let mut console_candidates: Vec<PunchCandidate> = Vec::new();
    let mut identity_hash: Option<[u8; 5]> = None;
    let mut punch_peer: Option<std::net::SocketAddr> = None;
    let mut last_offer = Instant::now();
    let mut last_accept = Instant::now();
    let mut last_probe = Instant::now();
    let mut last_command = Instant::now();
    let mut last_ping = Instant::now();
    let mut probe_sent = false;
    let command_started = Instant::now();
    let deadline = Instant::now() + Duration::from_secs(120);
    let mut last_status = Instant::now();

    while (!got_custom || !ctrl_ready) && Instant::now() < deadline {
        if cancel.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Relaxed)) {
            return Err("PSN pairing cancelled".into());
        }
        let now = Instant::now();
        if now.duration_since(last_ping) >= Duration::from_secs(5) {
            last_ping = now;
            websocket.send_ping()?;
        }
        if !member_joined && now.duration_since(command_started) > Duration::from_secs(30) {
            return Err(
                "the PS5 did not join the PSN session: console on, PSN connected, same local user"
                    .into(),
            );
        }
        if !member_joined && now.duration_since(last_command) > Duration::from_secs(10) {
            last_command = now;
            if let Err(error) = send_command(
                &start.access_token,
                &start.account_id_decimal,
                &start.console_duid,
                &session_id,
                &data1,
                &data2,
            ) {
                eprintln!("psn: command resend failed: {error}");
            }
        }
        if member_joined
            && !got_custom
            && now.duration_since(command_started) > Duration::from_secs(60)
        {
            return Err(
                "PS5 Remote Play service stuck (customData1 missing): power cycle the PS5".into(),
            );
        }
        if member_joined
            && got_custom
            && !console_offer_seen
            && now.duration_since(last_probe) > Duration::from_secs(30)
        {
            return Err("the PS5 did not send a PSN OFFER: restart the PS5 and try again".into());
        }
        if console_offer_seen
            && !punch_done
            && now.duration_since(last_offer) > Duration::from_secs(5)
        {
            if offer_attempts >= 3 {
                return Err("PSN holepunch: ACK for the console OFFER missing".into());
            }
            send_session_body(
                &start.access_token,
                &start.account_id_decimal,
                &start.console_duid,
                &session_id,
                &offer_body(
                    &hole,
                    &hole.local_candidates,
                    0,
                    offer_req,
                    &start.account_id_decimal,
                ),
            )?;
            offer_attempts += 1;
            last_offer = now;
        }
        if punch_done && !ctrl_ready && now.duration_since(last_accept) > Duration::from_secs(5) {
            if accept_attempts >= 3 {
                return Err("PSN holepunch: ACCEPT not confirmed by the console".into());
            }
            let Some(outcome_peer) = punch_peer else {
                return Err("PSN holepunch: missing punched peer".into());
            };
            let outcome = PunchOutcome {
                candidate: PunchCandidate {
                    candidate_type: "DERIVED".into(),
                    address: outcome_peer.ip().to_string(),
                    mapped_address: String::new(),
                    port: outcome_peer.port(),
                    mapped_port: 0,
                },
                peer: outcome_peer,
                local: is_private_ipv4(&outcome_peer.ip().to_string()),
            };
            send_session_body(
                &start.access_token,
                &start.account_id_decimal,
                &start.console_duid,
                &session_id,
                &accept_body(
                    &hole,
                    u32::from(console_sid),
                    accept_req,
                    &selected_candidate(&hole, &outcome),
                    &start.account_id_decimal,
                ),
            )?;
            accept_attempts += 1;
            last_accept = now;
        }
        if now.duration_since(last_status) > Duration::from_secs(15) {
            last_status = now;
            eprintln!(
                "psn: waiting customData1={} ctrl={} member={} push=1",
                got_custom, ctrl_ready, member_joined
            );
        }

        let Some(frame) = websocket.read()? else {
            continue;
        };
        if frame.opcode != 0x1 {
            continue;
        }
        let Ok(root) = serde_json::from_slice::<Value>(&frame.payload) else {
            continue;
        };
        let Some(data_type) = root.get("dataType").and_then(Value::as_str) else {
            continue;
        };
        if debug_psn() && data_type != "psn:sessionManager:sys:rps:sessionMessage:created" {
            eprintln!("psn: notify {data_type}");
        }
        match data_type {
            "psn:sessionManager:sys:rps:members:created" => {
                let Some(members) = root.pointer("/body/data/members").and_then(Value::as_array)
                else {
                    continue;
                };
                for member in members {
                    let duid = member
                        .get("deviceUniqueId")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    if duid.eq_ignore_ascii_case(&start.console_duid) {
                        member_joined = true;
                        if !console_joined_reported {
                            console_joined_reported = true;
                            progress(RemotePlayProgress::ConsoleJoined);
                        }
                    }
                }
            }
            "psn:sessionManager:sys:rps:customData1:updated" => {
                let Some(value) = root
                    .pointer("/body/data/customData1")
                    .and_then(Value::as_str)
                else {
                    continue;
                };
                if value.len() != 32 {
                    continue;
                }
                custom_hex = value.to_string();
                if !got_custom {
                    got_custom = true;
                    progress(RemotePlayProgress::CustomData1);
                    last_probe = Instant::now();
                    if !probe_sent {
                        probe_sent = true;
                        let probe: Vec<PunchCandidate> = hole
                            .local_candidates
                            .iter()
                            .filter(|candidate| candidate.candidate_type != "STUN")
                            .cloned()
                            .collect();
                        if !probe.is_empty() {
                            let req = hole.next_req_id;
                            hole.next_req_id = hole.next_req_id.wrapping_add(1);
                            send_session_body(
                                &start.access_token,
                                &start.account_id_decimal,
                                &start.console_duid,
                                &session_id,
                                &offer_body(&hole, &probe, 0, req, &start.account_id_decimal),
                            )?;
                        }
                    }
                }
            }
            "psn:sessionManager:sys:rps:sessionMessage:created" => {
                let Some(payload) = root
                    .pointer("/body/data/sessionMessage/payload")
                    .and_then(Value::as_str)
                else {
                    continue;
                };
                let Some(message) = parse_session_message(payload) else {
                    continue;
                };
                if debug_psn() {
                    eprintln!(
                        "psn: message action={} reqId={} error={} candidates={}",
                        message.action,
                        message.req_id,
                        message.error,
                        message.candidates.len()
                    );
                }
                if message.action == "OFFER" && message.has_conn_request {
                    if !console_offer_seen {
                        let hashed = base64_decode(&message.local_hashed_id);
                        if message.sid == 0 || hashed.len() != 20 || message.candidates.is_empty() {
                            continue;
                        }
                        console_sid = (message.sid & 0xffff) as u16;
                        console_hashed.copy_from_slice(&hashed);
                        console_candidates =
                            message.candidates.iter().map(candidate_to_punch).collect();
                        if console_candidates.is_empty() {
                            continue;
                        }
                        console_offer_seen = true;
                        send_session_body(
                            &start.access_token,
                            &start.account_id_decimal,
                            &start.console_duid,
                            &session_id,
                            &result_body(message.req_id),
                        )?;
                        offer_req = hole.next_req_id;
                        hole.next_req_id = hole.next_req_id.wrapping_add(1);
                        offer_attempts = 1;
                        send_session_body(
                            &start.access_token,
                            &start.account_id_decimal,
                            &start.console_duid,
                            &session_id,
                            &offer_body(
                                &hole,
                                &hole.local_candidates,
                                0,
                                offer_req,
                                &start.account_id_decimal,
                            ),
                        )?;
                        last_offer = Instant::now();
                    } else {
                        send_session_body(
                            &start.access_token,
                            &start.account_id_decimal,
                            &start.console_duid,
                            &session_id,
                            &result_body(message.req_id),
                        )?;
                    }
                    continue;
                }
                if message.action == "RESULT"
                    && console_offer_seen
                    && !punch_done
                    && message.req_id == offer_req
                {
                    if message.error != 0 {
                        return Err(format!(
                            "PSN holepunch: OFFER refused (error {})",
                            message.error
                        ));
                    }
                    let identity = punch_identity(&hole, &console_hashed, console_sid);
                    identity_hash = Some(identity.request_id);
                    let punched = punch_candidates(
                        &hole.socket,
                        &identity,
                        &console_candidates,
                        Duration::from_secs(5),
                    )?;
                    punch_peer = Some(punched.peer);
                    punch_done = true;
                    accept_req = hole.next_req_id;
                    hole.next_req_id = hole.next_req_id.wrapping_add(1);
                    accept_attempts = 1;
                    send_session_body(
                        &start.access_token,
                        &start.account_id_decimal,
                        &start.console_duid,
                        &session_id,
                        &accept_body(
                            &hole,
                            u32::from(console_sid),
                            accept_req,
                            &selected_candidate(&hole, &punched),
                            &start.account_id_decimal,
                        ),
                    )?;
                    last_accept = Instant::now();
                    continue;
                }
                if message.action == "RESULT" && punch_done && message.req_id == accept_req {
                    if message.error != 0 {
                        return Err(format!(
                            "PSN holepunch: ACCEPT refused (error {})",
                            message.error
                        ));
                    }
                    send_session_body(
                        &start.access_token,
                        &start.account_id_decimal,
                        &start.console_duid,
                        &session_id,
                        &result_body(message.req_id),
                    )?;
                    if !ctrl_ready {
                        ctrl_ready = true;
                        progress(RemotePlayProgress::ControlReady);
                        if !punch_drained {
                            punch_drained = true;
                            let mut identity = punch_identity(&hole, &console_hashed, console_sid);
                            if let Some(request_id) = identity_hash {
                                identity.request_id = request_id;
                            }
                            if let Some(peer) = punch_peer {
                                let _ = respond_to_punch_requests(
                                    &hole.socket,
                                    &identity,
                                    peer,
                                    Duration::from_millis(1000),
                                );
                            }
                        }
                    }
                    continue;
                }
                if message.action == "ACCEPT" {
                    send_session_body(
                        &start.access_token,
                        &start.account_id_decimal,
                        &start.console_duid,
                        &session_id,
                        &result_body(message.req_id),
                    )?;
                    if punch_done && !ctrl_ready {
                        ctrl_ready = true;
                        progress(RemotePlayProgress::ControlReady);
                        if !punch_drained {
                            punch_drained = true;
                            let mut identity = punch_identity(&hole, &console_hashed, console_sid);
                            if let Some(request_id) = identity_hash {
                                identity.request_id = request_id;
                            }
                            if let Some(peer) = punch_peer {
                                let _ = respond_to_punch_requests(
                                    &hole.socket,
                                    &identity,
                                    peer,
                                    Duration::from_millis(1000),
                                );
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    if !got_custom {
        return Err(if member_joined {
            "PS5 Remote Play service stuck (customData1 missing): power cycle the PS5".into()
        } else {
            "the PS5 did not join the PSN session (console on, PSN connected, same local user)"
                .into()
        });
    }
    if !ctrl_ready {
        return Err("PSN holepunch: control socket not established".into());
    }
    let first = base64_decode(&custom_hex);
    if first.is_empty() {
        return Err("PSN customData1: invalid base64".into());
    }
    let second = base64_decode(&String::from_utf8_lossy(&first));
    if second.len() < 16 {
        return Err("PSN customData1: data too short".into());
    }
    let mut custom_data1 = [0_u8; 16];
    custom_data1.copy_from_slice(&second[..16]);
    let peer = punch_peer.ok_or_else(|| "PSN holepunch: missing peer".to_string())?;
    let data = PsnRemotePlayData {
        custom_data1,
        data1,
        data2,
        local_ip: hole.local_ip,
        console_ip: peer.ip().to_string(),
        ctrl_port: peer.port(),
        session_id: session_id.clone(),
        sid_local: hole.sid_local,
        hashed_local: hole.hashed_local,
        next_req_id: hole.next_req_id,
        ctrl_socket: hole.socket,
        websocket: Some(websocket),
    };
    guard.release();
    Ok(data)
}

/// Deletes one PSN session (best effort).
pub fn delete_remote_play_session(token: &str, session_id: &str) {
    delete_session(token, session_id);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_offer_with_candidates() {
        let body = r#"{"action":"OFFER","reqId":7,"error":0,"connRequest":{"sid":4660,"peerSid":22136,"skey":"AA==","localHashedId":"AAECAwQFBgcICQoLDA0ODxAREhM=","candidate":[{"type":"LOCAL","addr":"192.168.1.2","mappedAddr":"0.0.0.0","port":9300,"mappedPort":0}]}}"#;
        let message =
            parse_session_message(&format!("ver=1.0, type=text, body={body}")).expect("parse");
        assert_eq!(message.action, "OFFER");
        assert_eq!(message.sid, 4660);
        assert_eq!(message.peer_sid, 22136);
        assert_eq!(message.candidates.len(), 1);
        assert_eq!(message.candidates[0].port, 9300);
    }

    #[test]
    fn parses_result_without_connection() {
        let message = parse_session_message(
            r#"ver=1.0, type=text, body={"action":"RESULT","reqId":4,"error":0,"connRequest":{}}"#,
        )
        .expect("parse");
        assert!(message.has_conn_request);
        assert_eq!(message.req_id, 4);
    }

    #[test]
    fn accept_serializes_in_the_expected_field_order() {
        let state = HolepunchState {
            socket: UdpSocket::bind_local().expect("socket"),
            local_ip: "192.168.1.8".into(),
            local_port: 64530,
            public_ip: "203.0.113.2".into(),
            public_port: 4321,
            have_stun: true,
            sid_local: 4575,
            hashed_local: [7; 20],
            next_req_id: 0,
            local_candidates: Vec::new(),
        };
        let selected = PunchCandidate {
            candidate_type: "LOCAL".into(),
            address: "192.168.1.171".into(),
            mapped_address: "192.168.1.8".into(),
            port: 9303,
            mapped_port: 64530,
        };
        let text = accept_body(&state, 2076, 2, &selected, "42").to_string();
        assert!(text.starts_with(
            r#"{"action":"ACCEPT","reqId":2,"error":0,"connRequest":{"sid":4575,"peerSid":2076,"skey":"#,
        ));
        assert!(text.contains(
            r#""candidate":[{"type":"LOCAL","addr":"192.168.1.171","mappedAddr":"192.168.1.8","port":9303,"mappedPort":64530}]"#,
        ));
    }

    #[test]
    fn offers_include_the_reference_fields() {
        let state = HolepunchState {
            socket: UdpSocket::bind_local().expect("socket"),
            local_ip: "192.168.1.2".into(),
            local_port: 1234,
            public_ip: "203.0.113.2".into(),
            public_port: 4321,
            have_stun: true,
            sid_local: 1,
            hashed_local: [7; 20],
            next_req_id: 0,
            local_candidates: Vec::new(),
        };
        let body = offer_body(&state, &[], 0, 3, "42");
        assert_eq!(body["action"], "OFFER");
        assert_eq!(body["connRequest"]["natType"], 2);
        assert_eq!(
            body["connRequest"]["localPeerAddr"]["platform"],
            "REMOTE_PLAY"
        );
        assert_eq!(body["connRequest"]["sid"], 1);
    }
}
