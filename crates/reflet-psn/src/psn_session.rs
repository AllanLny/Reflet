//! PSN streaming transport: registration, init/CTRL over RUDP and CTRL link.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use reflet_core::ctrl::{decode_ctrl_header, CtrlLink, CtrlMessage};
use reflet_core::rpcrypt::RpCrypt;

use crate::regist::{register_console_psn, RegisteredHost, RegistrationInput, RegistrationMode};
use crate::remote_play::{delete_remote_play_session, PsnRemotePlayData, PsnStreamStart};
use crate::rudp::{Rudp, RudpError, RudpMessage, RudpPacketType};
use crate::udp::UdpSocket;

/// PSN session owning the CTRL RUDP link and the push WebSocket.
pub struct PsnSession {
    start: PsnStreamStart,
    custom_data1: [u8; 16],
    data1: [u8; 16],
    data2: [u8; 16],
    local_ip: String,
    console_ip: String,
    ctrl_port: u16,
    session_id: String,
    next_req_id: u32,
    websocket: Option<crate::websocket::PsnWebSocket>,
    rudp: Arc<Mutex<Rudp<UdpSocket>>>,
    registered: bool,
    init_phase: bool,
    remote_counter: u16,
    delete_on_drop: bool,
}

impl PsnSession {
    /// Builds the transport from a completed PSN CTRL holepunch.
    pub fn new(start: PsnStreamStart, data: PsnRemotePlayData) -> Self {
        let PsnRemotePlayData {
            custom_data1,
            data1,
            data2,
            local_ip,
            console_ip,
            ctrl_port,
            session_id,
            next_req_id,
            ctrl_socket,
            websocket,
            ..
        } = data;
        let rudp = Arc::new(Mutex::new(Rudp::new(ctrl_socket)));
        Self {
            start,
            custom_data1,
            data1,
            data2,
            local_ip,
            console_ip,
            ctrl_port,
            session_id,
            next_req_id,
            websocket,
            rudp,
            registered: false,
            init_phase: true,
            remote_counter: 0,
            delete_on_drop: true,
        }
    }

    /// Registers the console over the CTRL RUDP link.
    pub fn register(
        &mut self,
        input: &RegistrationInput,
        mode: RegistrationMode,
    ) -> Result<RegisteredHost, String> {
        let mut filled = input.clone();
        filled.psn = true;
        filled.host = self.local_ip.clone();
        filled.psn_custom_data1 = self.custom_data1;
        filled.psn_data1 = self.data1;
        filled.psn_data2 = self.data2;
        if filled.account_id_base64.is_empty() {
            filled.account_id_base64 = self.start.account_id_base64.clone();
        }
        let mut rudp = self
            .rudp
            .lock()
            .map_err(|_| "RUDP lock poisoned".to_string())?;
        let (host, remote_counter) = register_console_psn(&mut rudp, &filled, mode, true)?;
        self.remote_counter = remote_counter;
        self.registered = true;
        Ok(host)
    }

    /// Registers with the standard PSN account mode in this session.
    pub fn register_default(&mut self) -> Result<RegisteredHost, String> {
        let input = RegistrationInput {
            account_id_base64: self.start.account_id_base64.clone(),
            psn: true,
            ..RegistrationInput::default()
        };
        self.register(&input, RegistrationMode::AccountId)
    }

    /// Marks the transport as using keys already registered on the console.
    pub fn use_existing_registration(&mut self) {
        self.registered = true;
    }

    /// Sends a session-init or CTRL HTTP request over RUDP.
    pub fn http_request(&mut self, request: &[u8]) -> Result<Vec<u8>, String> {
        if !self.registered {
            return Err("PSN session not registered".into());
        }
        let mut rudp = self
            .rudp
            .lock()
            .map_err(|_| "RUDP lock poisoned".to_string())?;
        let remote = start_rudp(&mut rudp)?;
        self.remote_counter = remote;
        let ctrl = rudp
            .send_recv(
                request,
                remote,
                RudpPacketType::SessionMessage,
                RudpPacketType::CtrlMessage,
                2,
                3,
            )
            .map_err(|error| error.to_string())?;
        if self.init_phase {
            let _ = rudp.send_recv(
                &[],
                ctrl.remote_counter,
                RudpPacketType::Ack,
                RudpPacketType::Finish,
                0,
                3,
            );
            self.init_phase = false;
        } else {
            rudp.send_ack(ctrl.remote_counter)
                .map_err(|error| error.to_string())?;
        }
        self.remote_counter = ctrl.remote_counter;
        ctrl.data
            .get(2..)
            .map(Vec::from)
            .ok_or_else(|| "empty PSN RUDP HTTP response".into())
    }

    /// Builds a CTRL link over the same RUDP session.
    pub fn make_ctrl_link(&self, crypt: RpCrypt, send_counter: u64) -> RudpCtrlLink {
        RudpCtrlLink::new(self.rudp.clone(), crypt, send_counter)
    }

    /// Switches the RUDP link to the streaming phase.
    pub fn switch_to_stream(&mut self) -> Result<(), String> {
        let mut rudp = self
            .rudp
            .lock()
            .map_err(|_| "RUDP lock poisoned".to_string())?;
        let warmup = Instant::now() + Duration::from_millis(800);
        while Instant::now() < warmup {
            match rudp.recv(Duration::from_millis(200)) {
                Ok(message) => {
                    if message.packet_type == RudpPacketType::CtrlMessage {
                        let _ = rudp.send_ack(message.remote_counter);
                    }
                }
                Err(RudpError::Io(_)) => {}
                Err(error) => return Err(error.to_string()),
            }
        }
        let deadline = Instant::now() + Duration::from_secs(12);
        let mut last_send = None;
        while Instant::now() < deadline {
            let now = Instant::now();
            if last_send
                .is_none_or(|last: Instant| now.duration_since(last) >= Duration::from_secs(2))
            {
                rudp.send_switch_to_stream()
                    .map_err(|error| error.to_string())?;
                last_send = Some(now);
            }
            let left = deadline
                .saturating_duration_since(Instant::now())
                .min(Duration::from_millis(800));
            match rudp.recv(left) {
                Ok(message) => {
                    if message.packet_type == RudpPacketType::StreamConnectionSwitchAck {
                        return Ok(());
                    }
                    if let Some(found) = switch_ack_in(&mut rudp, &message) {
                        if found {
                            return Ok(());
                        }
                    }
                }
                Err(RudpError::Io(_)) => {}
                Err(error) => return Err(error.to_string()),
            }
        }
        Err("PSN: switch to stream ACK missing".into())
    }

    /// Console IP returned by the holepunch.
    pub fn console_ip(&self) -> &str {
        &self.console_ip
    }

    /// CTRL UDP port returned by the holepunch.
    pub fn ctrl_port(&self) -> u16 {
        self.ctrl_port
    }

    /// PSN session id (deleted with the session).
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// Credentials and ids for acting on push notifications during the stream.
    pub fn push_context(&self) -> crate::remote_play::PushContext {
        crate::remote_play::PushContext {
            access_token: self.start.access_token.clone(),
            account_id_decimal: self.start.account_id_decimal.clone(),
            console_duid: self.start.console_duid.clone(),
            session_id: self.session_id.clone(),
        }
    }

    /// Next session message request id.
    pub fn next_req_id(&self) -> u32 {
        self.next_req_id
    }

    /// Push WebSocket kept for the DATA channel.
    pub fn websocket_mut(&mut self) -> Option<&mut crate::websocket::PsnWebSocket> {
        self.websocket.as_mut()
    }

    /// Takes the push WebSocket: the pump thread owns it during the stream.
    pub fn take_websocket(&mut self) -> Option<crate::websocket::PsnWebSocket> {
        self.websocket.take()
    }
}

impl Drop for PsnSession {
    fn drop(&mut self) {
        if self.delete_on_drop {
            delete_remote_play_session(&self.start.access_token, &self.session_id);
        }
    }
}

/// Deletes the PSN session when the stream ends.
pub struct PsnSessionGuard {
    access_token: String,
    session_id: String,
}

impl Drop for PsnSessionGuard {
    fn drop(&mut self) {
        delete_remote_play_session(&self.access_token, &self.session_id);
    }
}

impl PsnSession {
    /// Transfers session cleanup to a guard so the RUDP/CTRL link can outlive
    /// this transport setup object.
    pub fn into_guard(mut self) -> PsnSessionGuard {
        self.delete_on_drop = false;
        PsnSessionGuard {
            access_token: self.start.access_token.clone(),
            session_id: self.session_id.clone(),
        }
    }
}

fn start_rudp(rudp: &mut Rudp<UdpSocket>) -> Result<u16, String> {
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
    let cookie = init
        .data
        .get(8..)
        .ok_or_else(|| "RUDP INIT response is too short".to_string())?;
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
    Ok(cookie_response.remote_counter)
}

fn switch_ack_in(rudp: &mut Rudp<UdpSocket>, message: &RudpMessage) -> Option<bool> {
    let mut current = Some(message);
    while let Some(raw) = current {
        if raw.packet_type == RudpPacketType::CtrlMessage
            || raw.subtype == 0x12
            || raw.subtype == 0x26
            || raw.subtype == 0x36
        {
            let _ = rudp.send_ack(raw.remote_counter);
            let offset = match raw.subtype {
                0x12 => 8,
                0x26 => 6,
                _ => 2,
            };
            if raw.data.len() >= offset + 8 {
                if let Some(header) = decode_ctrl_header(&raw.data[offset..]) {
                    if header.message_type == 0x34 {
                        return Some(true);
                    }
                }
            }
        }
        current = raw.sub.as_deref();
    }
    None
}

/// CTRL link carried by RUDP frames.
pub struct RudpCtrlLink {
    rudp: Arc<Mutex<Rudp<UdpSocket>>>,
    crypt: RpCrypt,
    send_counter: u64,
    recv_counter: u64,
    recv_buf: Vec<u8>,
}

impl RudpCtrlLink {
    /// Builds a CTRL link over an existing RUDP session.
    pub fn new(rudp: Arc<Mutex<Rudp<UdpSocket>>>, crypt: RpCrypt, send_counter: u64) -> Self {
        Self {
            rudp,
            crypt,
            send_counter,
            recv_counter: std::env::var("REFLET_CTRL_RECV_COUNTER")
                .ok()
                .and_then(|value| value.parse().ok())
                .unwrap_or(1),
            recv_buf: Vec::new(),
        }
    }

    fn take_frame(&mut self) -> Option<Result<CtrlMessage, String>> {
        if self.recv_buf.len() < 8 {
            return None;
        }
        let header = decode_ctrl_header(&self.recv_buf)?;
        let size = 8 + header.payload_size as usize;
        if self.recv_buf.len() < size {
            return None;
        }
        let payload = self.recv_buf[8..size].to_vec();
        self.recv_buf.drain(..size);
        let payload = if payload.is_empty() {
            payload
        } else {
            let decrypted = self.crypt.decrypt(self.recv_counter, &payload);
            self.recv_counter += 1;
            decrypted
        };
        if std::env::var_os("REFLET_CTRL_TRACE").is_some() {
            eprintln!(
                "ctrl RUDP: frame type=0x{:x} payload={}",
                header.message_type,
                payload.len()
            );
            if header.message_type != 0xfe {
                eprintln!(
                    "ctrl RUDP: payload hex={}",
                    reflet_core::crypto::hex_encode(&payload)
                );
            }
        }
        Some(Ok(CtrlMessage {
            message_type: header.message_type,
            payload,
        }))
    }
}

impl CtrlLink for RudpCtrlLink {
    fn send(&mut self, message_type: u16, payload: &[u8]) -> Result<(), String> {
        let encrypted = if payload.is_empty() {
            Vec::new()
        } else {
            let value = self.crypt.encrypt(self.send_counter, payload);
            self.send_counter += 1;
            value
        };
        let header = reflet_core::ctrl::CtrlHeader {
            payload_size: encrypted.len() as u32,
            message_type,
            reserved: 0,
        };
        let mut frame = reflet_core::ctrl::encode_ctrl_header(&header);
        frame.extend_from_slice(&encrypted);
        let mut rudp = self
            .rudp
            .lock()
            .map_err(|_| "RUDP lock poisoned".to_string())?;
        rudp.send_ctrl_message(&frame)
            .map_err(|error| error.to_string())
    }

    fn recv(&mut self, timeout: Duration) -> Result<CtrlMessage, String> {
        let trace = std::env::var_os("REFLET_CTRL_TRACE").is_some();
        let deadline = Instant::now() + timeout;
        let mut probed = false;
        loop {
            if let Some(frame) = self.take_frame() {
                return frame;
            }
            let now = Instant::now();
            let left = deadline.saturating_duration_since(now);
            if left.is_zero() {
                if probed {
                    return Err("ctrl RUDP receive timed out".into());
                }
                probed = true;
            }
            let mut rudp = self
                .rudp
                .lock()
                .map_err(|_| "RUDP lock poisoned".to_string())?;
            let wait = if left.is_zero() { Duration::ZERO } else { left };
            let message = match rudp.recv(wait) {
                Ok(message) => message,
                Err(RudpError::Io(_)) => {
                    if probed || Instant::now() >= deadline {
                        return Err("ctrl RUDP receive timed out".into());
                    }
                    continue;
                }
                Err(error) => return Err(error.to_string()),
            };
            if trace {
                eprintln!(
                    "ctrl RUDP: raw type=0x{:04x} subtype=0x{:02x} data={}",
                    message.packet_type as u16,
                    message.subtype,
                    message.data.len()
                );
            }
            let mut finished = false;
            let mut current = Some(&message);
            while let Some(raw) = current {
                if trace {
                    eprintln!(
                        "ctrl RUDP: type=0x{:04x} subtype=0x{:02x} data={}",
                        raw.packet_type as u16,
                        raw.subtype,
                        raw.data.len()
                    );
                }
                if raw.packet_type == RudpPacketType::Finish || raw.subtype == 0xC0 {
                    finished = true;
                } else if raw.packet_type == RudpPacketType::CtrlMessage
                    || raw.subtype == 0x12
                    || raw.subtype == 0x26
                    || raw.subtype == 0x36
                {
                    rudp.send_ack(raw.remote_counter)
                        .map_err(|error| error.to_string())?;
                    let offset = match raw.subtype {
                        0x12 => 8,
                        0x26 => 6,
                        _ => 2,
                    };
                    if raw.data.len() > offset {
                        self.recv_buf.extend_from_slice(&raw.data[offset..]);
                    }
                }
                current = raw.sub.as_deref();
            }
            drop(rudp);
            if finished {
                return Err("the console closed the PSN CTRL channel (FINISH)".into());
            }
        }
    }
}

/// DATA channel established after the second PSN holepunch.
pub struct PsnDataChannel {
    /// Connected UDP socket.
    pub socket: UdpSocket,
    /// Console address.
    pub peer_address: String,
    /// Console port.
    pub peer_port: u16,
}

impl PsnSession {
    /// Punches the console DATA channel through the push WebSocket.
    pub fn punch_data(&mut self) -> Result<PsnDataChannel, String> {
        use crate::holepunch::{punch_candidates, PunchCandidate, PunchOutcome};
        use crate::remote_play::{
            accept_body, candidate_to_punch, offer_body, parse_session_message, prepare_holepunch,
            punch_identity, result_body, selected_candidate, send_session_body,
        };

        let mut websocket = self
            .websocket
            .take()
            .ok_or_else(|| "PSN DATA channel unavailable: no push notification".to_string())?;
        let mut channel = prepare_holepunch()?;
        channel.next_req_id = self.next_req_id;
        let probe: Vec<PunchCandidate> = channel
            .local_candidates
            .iter()
            .filter(|candidate| candidate.candidate_type != "STUN")
            .cloned()
            .collect();
        let mut offer_seen = false;
        let mut punch_done = false;
        let mut accepted = false;
        let mut offer_req = 0_u32;
        let mut accept_req = 0_u32;
        let mut offer_attempts = 0_u32;
        let mut accept_attempts = 0_u32;
        let mut console_sid = 0_u16;
        let mut console_hashed = [0_u8; 20];
        let mut console_candidates: Vec<PunchCandidate> = Vec::new();
        let mut identity = None;
        let mut outcome: Option<PunchOutcome> = None;
        let mut last_probe = Instant::now();
        let mut last_offer = Instant::now();
        let mut last_accept = Instant::now();
        let deadline = Instant::now() + Duration::from_secs(30);

        let send_probe = |channel: &mut crate::remote_play::HolepunchState,
                          offer_req: &mut u32,
                          last_probe: &mut Instant,
                          probe: &[PunchCandidate]|
         -> Result<(), String> {
            if probe.is_empty() {
                return Err("PSN DATA: no local candidate".into());
            }
            *offer_req = channel.next_req_id;
            channel.next_req_id = channel.next_req_id.wrapping_add(1);
            send_session_body(
                &self.start.access_token,
                &self.start.account_id_decimal,
                &self.start.console_duid,
                &self.session_id,
                &offer_body(
                    channel,
                    probe,
                    0,
                    *offer_req,
                    &self.start.account_id_decimal,
                ),
            )?;
            *last_probe = Instant::now();
            Ok(())
        };
        send_probe(&mut channel, &mut offer_req, &mut last_probe, &probe)?;

        while !accepted && Instant::now() < deadline {
            let now = Instant::now();
            if !offer_seen && now.duration_since(last_probe) >= Duration::from_secs(3) {
                send_probe(&mut channel, &mut offer_req, &mut last_probe, &probe)?;
            }
            if offer_seen && !punch_done && now.duration_since(last_offer) >= Duration::from_secs(5)
            {
                if offer_attempts >= 3 {
                    return Err("PSN DATA: client OFFER without ACK".into());
                }
                send_session_body(
                    &self.start.access_token,
                    &self.start.account_id_decimal,
                    &self.start.console_duid,
                    &self.session_id,
                    &offer_body(
                        &channel,
                        &channel.local_candidates,
                        0,
                        offer_req,
                        &self.start.account_id_decimal,
                    ),
                )?;
                offer_attempts += 1;
                last_offer = now;
            }
            if punch_done && !accepted && now.duration_since(last_accept) >= Duration::from_secs(5)
            {
                if accept_attempts >= 3 {
                    return Err("PSN DATA: ACCEPT not confirmed".into());
                }
                let punched = outcome
                    .as_ref()
                    .ok_or_else(|| "PSN DATA: missing punch outcome".to_string())?;
                send_session_body(
                    &self.start.access_token,
                    &self.start.account_id_decimal,
                    &self.start.console_duid,
                    &self.session_id,
                    &accept_body(
                        &channel,
                        u32::from(console_sid),
                        accept_req,
                        &selected_candidate(&channel, punched),
                        &self.start.account_id_decimal,
                    ),
                )?;
                accept_attempts += 1;
                last_accept = now;
            }
            let Some(frame) = websocket.read()? else {
                continue;
            };
            if frame.opcode != 0x1 {
                continue;
            }
            let Ok(root) = serde_json::from_slice::<serde_json::Value>(&frame.payload) else {
                continue;
            };
            if root.get("dataType").and_then(serde_json::Value::as_str)
                != Some("psn:sessionManager:sys:rps:sessionMessage:created")
            {
                continue;
            }
            let Some(payload) = root
                .pointer("/body/data/sessionMessage/payload")
                .and_then(serde_json::Value::as_str)
            else {
                continue;
            };
            let Some(message) = parse_session_message(payload) else {
                continue;
            };
            if message.action == "OFFER" && message.has_conn_request {
                if !offer_seen {
                    let hashed = reflet_core::crypto::base64_decode(&message.local_hashed_id);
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
                    offer_seen = true;
                    send_session_body(
                        &self.start.access_token,
                        &self.start.account_id_decimal,
                        &self.start.console_duid,
                        &self.session_id,
                        &result_body(message.req_id),
                    )?;
                    offer_req = channel.next_req_id;
                    channel.next_req_id = channel.next_req_id.wrapping_add(1);
                    offer_attempts = 1;
                    send_session_body(
                        &self.start.access_token,
                        &self.start.account_id_decimal,
                        &self.start.console_duid,
                        &self.session_id,
                        &offer_body(
                            &channel,
                            &channel.local_candidates,
                            0,
                            offer_req,
                            &self.start.account_id_decimal,
                        ),
                    )?;
                    last_offer = Instant::now();
                } else {
                    send_session_body(
                        &self.start.access_token,
                        &self.start.account_id_decimal,
                        &self.start.console_duid,
                        &self.session_id,
                        &result_body(message.req_id),
                    )?;
                }
                continue;
            }
            if message.action == "RESULT"
                && offer_seen
                && !punch_done
                && message.req_id == offer_req
            {
                if message.error != 0 {
                    return Err(format!("PSN DATA OFFER refused (error {})", message.error));
                }
                let punch = punch_identity(&channel, &console_hashed, console_sid);
                let punched = punch_candidates(
                    &channel.socket,
                    &punch,
                    &console_candidates,
                    Duration::from_secs(5),
                )?;
                identity = Some(punch);
                outcome = Some(punched.clone());
                punch_done = true;
                accept_req = channel.next_req_id;
                channel.next_req_id = channel.next_req_id.wrapping_add(1);
                accept_attempts = 1;
                send_session_body(
                    &self.start.access_token,
                    &self.start.account_id_decimal,
                    &self.start.console_duid,
                    &self.session_id,
                    &accept_body(
                        &channel,
                        u32::from(console_sid),
                        accept_req,
                        &selected_candidate(&channel, &punched),
                        &self.start.account_id_decimal,
                    ),
                )?;
                last_accept = Instant::now();
                continue;
            }
            if message.action == "RESULT" && punch_done && message.req_id == accept_req {
                if message.error != 0 {
                    return Err(format!("PSN DATA ACCEPT refused (error {})", message.error));
                }
                send_session_body(
                    &self.start.access_token,
                    &self.start.account_id_decimal,
                    &self.start.console_duid,
                    &self.session_id,
                    &result_body(message.req_id),
                )?;
                accepted = true;
                continue;
            }
            if message.action == "ACCEPT" {
                send_session_body(
                    &self.start.access_token,
                    &self.start.account_id_decimal,
                    &self.start.console_duid,
                    &self.session_id,
                    &result_body(message.req_id),
                )?;
                if punch_done {
                    accepted = true;
                }
            }
        }
        if !accepted {
            return Err("PSN DATA: the console did not finish the DATA holepunch".into());
        }
        let punched = outcome.ok_or_else(|| "PSN DATA: missing punch outcome".to_string())?;
        let punch = identity.ok_or_else(|| "PSN DATA: missing punch identity".to_string())?;
        let _ = crate::holepunch::respond_to_punch_requests(
            &channel.socket,
            &punch,
            punched.peer,
            Duration::from_millis(1000),
        );
        // The push WebSocket stays alive for the whole session: the PSN push
        // service drops idle websockets, and the console's remote play session
        // depends on the membership it maintains. The pump thread owns it now.
        self.websocket = Some(websocket);
        self.next_req_id = channel.next_req_id;
        Ok(PsnDataChannel {
            socket: channel.socket,
            peer_address: punched.peer.ip().to_string(),
            peer_port: punched.peer.port(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_link() -> RudpCtrlLink {
        RudpCtrlLink {
            rudp: Arc::new(Mutex::new(Rudp::new(
                UdpSocket::bind_local().expect("socket"),
            ))),
            crypt: RpCrypt::auth(&[0; 16], &[0; 16]).expect("crypt"),
            send_counter: 0,
            recv_counter: 1,
            recv_buf: Vec::new(),
        }
    }

    fn frame(message_type: u16) -> Vec<u8> {
        let header = reflet_core::ctrl::CtrlHeader {
            payload_size: 0,
            message_type,
            reserved: 0,
        };
        reflet_core::ctrl::encode_ctrl_header(&header)
    }

    #[test]
    fn dispatches_multiple_buffered_ctrl_frames() {
        let mut link = test_link();
        link.recv_buf.extend_from_slice(&frame(0xfe));
        link.recv_buf.extend_from_slice(&frame(0x33));
        assert_eq!(
            link.take_frame()
                .expect("first")
                .expect("first frame")
                .message_type,
            0xfe
        );
        assert_eq!(
            link.take_frame()
                .expect("second")
                .expect("second frame")
                .message_type,
            0x33
        );
    }

    #[test]
    fn reassembles_a_fragmented_ctrl_frame() {
        let mut link = test_link();
        let frame = frame(0xfe);
        link.recv_buf.extend_from_slice(&frame[..4]);
        assert!(link.take_frame().is_none());
        link.recv_buf.extend_from_slice(&frame[4..]);
        assert_eq!(
            link.take_frame()
                .expect("frame")
                .expect("frame")
                .message_type,
            0xfe
        );
    }

    #[test]
    fn ctrl_headers_round_trip_through_a_frame_buffer() {
        let header = reflet_core::ctrl::CtrlHeader {
            payload_size: 0,
            message_type: 0xfe,
            reserved: 0,
        };
        let frame = reflet_core::ctrl::encode_ctrl_header(&header);
        let mut link = RudpCtrlLink {
            rudp: Arc::new(Mutex::new(Rudp::new(
                UdpSocket::bind_local().expect("socket"),
            ))),
            crypt: RpCrypt::auth(&[0; 16], &[0; 16]).expect("crypt"),
            send_counter: 0,
            recv_counter: 1,
            recv_buf: frame,
        };
        let message = link.take_frame().expect("frame").expect("message");
        assert_eq!(message.message_type, 0xfe);
    }
}
