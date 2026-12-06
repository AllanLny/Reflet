//! Local-network console session.
//!
//! Ports the C++ reference's local path: HTTP session init, RpCrypt CTRL
//! login, the Takion handshake, BIG/BANG key exchange, STREAMINFO and the
//! audio/video loop with controller feedback. No PSN tokens are involved.

use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use reflet_core::audio_header::parse_audio_header;
use reflet_core::crypto::{base64_decode, base64_encode, hex_decode};
use reflet_core::ctrl::{
    parse_session_id, CtrlChannel, CTRL_HEARTBEAT_REPLY, CTRL_HEARTBEAT_REQUEST, CTRL_LOGIN,
    CTRL_LOGIN_PIN_REPLY, CTRL_LOGIN_PIN_REQUEST, CTRL_SESSION_ID,
};
use reflet_core::ecdh::Ecdh;
use reflet_core::feedback::{self, ControllerState, HistoryEvent};
use reflet_core::gkcrypt::GkCrypt;
use reflet_core::http::{parse_response_head, TcpClient};
use reflet_core::launch_spec::{build_launch_spec, LaunchMode};
use reflet_core::messages::{
    decode_bang, decode_stream_info, encode_big, encode_controller_connection, encode_disconnect,
    encode_type_only, BigMessage, PAYLOAD_STREAM_INFO_ACK,
};
use reflet_core::rpcrypt::RpCrypt;
use reflet_core::takion::{
    decode_message_header, encode_message_header, parse_av_packet, AvPacket, ChunkType,
    MessageHeader, PacketType, ARWND, COOKIE_SIZE, MESSAGE_HEADER_SIZE, STREAM_COUNT,
};
use reflet_media::audio::AudioOutput;
use reflet_media::hevc::HevcDecoder;
use reflet_media::input::GamepadInput;
use reflet_media::opus::OpusDecoder;
use reflet_media::video::{VideoConfig, VideoDecoder};
use reflet_stream_window::FrameSink;

/// Controller state sends at this cadence even when nothing changes.
const FEEDBACK_INTERVAL: Duration = Duration::from_millis(200);
/// History retransmit schedule, in milliseconds.
const HISTORY_TAIL_MS: [u64; 4] = [20, 50, 100, 200];

/// Console connection settings loaded from the existing configuration.
#[derive(Clone, Debug)]
pub struct ConsoleConfig {
    /// Console address.
    pub host: String,
    /// TCP control port.
    pub control_port: u16,
    /// UDP media port.
    pub media_port: u16,
    /// 16-byte registration key.
    pub regist_key: Vec<u8>,
    /// 16-byte RP key.
    pub rp_key: Vec<u8>,
    /// Requested stream mode.
    pub mode: LaunchMode,
    /// MTU.
    pub mtu: u32,
    /// Round-trip time sent in the launch spec.
    pub rtt_ms: u32,
    /// Console PIN, when the console asks for one.
    pub pin: String,
    /// Output volume.
    pub volume: u8,
    /// Output mute.
    pub muted: bool,
}

impl Default for ConsoleConfig {
    fn default() -> Self {
        Self {
            host: String::new(),
            control_port: 9295,
            media_port: 9296,
            regist_key: Vec::new(),
            rp_key: Vec::new(),
            mode: LaunchMode {
                width: 1920,
                height: 1080,
                fps: 60,
                max_bitrate_kbps: 50_000,
                hdr: true,
            },
            mtu: 1454,
            rtt_ms: 1,
            pin: String::new(),
            volume: 80,
            muted: false,
        }
    }
}

/// Parses the legacy `config.conf` format.
pub fn parse_console_config(text: &str) -> Result<ConsoleConfig, String> {
    let mut config = ConsoleConfig::default();
    let mut pairs = BTreeMap::new();
    for line in text.lines() {
        if let Some((key, value)) = line.split_once('=') {
            pairs.insert(key.trim().to_string(), value.trim().to_string());
        }
    }
    if let Some(value) = pairs.get("host") {
        config.host = value.clone();
    }
    if let Some(value) = pairs.get("regist_key") {
        config.regist_key = hex_decode(value);
    }
    if let Some(value) = pairs.get("rp_key") {
        config.rp_key = hex_decode(value);
    }
    if let Some(value) = pairs.get("width").and_then(|value| value.parse().ok()) {
        config.mode.width = value;
    }
    if let Some(value) = pairs.get("height").and_then(|value| value.parse().ok()) {
        config.mode.height = value;
    }
    if let Some(value) = pairs.get("fps").and_then(|value| value.parse().ok()) {
        config.mode.fps = value;
    }
    if let Some(value) = pairs.get("hdr") {
        config.mode.hdr = value == "1" || value.eq_ignore_ascii_case("true");
    }
    if let Some(value) = pairs
        .get("bitrate_kbps")
        .and_then(|value| value.parse().ok())
    {
        config.mode.max_bitrate_kbps = value;
    }
    Ok(config)
}

/// Existing legacy configuration file, when present.
pub fn legacy_config_path() -> Option<std::path::PathBuf> {
    config_paths().into_iter().find(|path| path.exists())
}

/// Reads one key from the legacy configuration.
pub fn legacy_config_value(key: &str) -> Option<String> {
    let text = fs::read_to_string(legacy_config_path()?).ok()?;
    for line in text.lines() {
        if let Some((name, value)) = line.split_once('=') {
            if name.trim() == key {
                return Some(value.trim().to_string());
            }
        }
    }
    None
}

/// Updates one key in the legacy configuration, keeping a `.bak` copy and 0600.
pub fn update_legacy_config_value(key: &str, value: &str) -> Result<(), String> {
    let path = legacy_config_path().ok_or_else(|| "no legacy configuration".to_string())?;
    let text = fs::read_to_string(&path)
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    let backup = path.with_extension("conf.bak");
    fs::copy(&path, &backup)
        .map_err(|error| format!("cannot back up {}: {error}", path.display()))?;
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    let prefix = format!("{key}=");
    let mut found = false;
    for line in &mut lines {
        if line.starts_with(&prefix) {
            *line = format!("{key}={value}");
            found = true;
        }
    }
    if !found {
        lines.push(format!("{key}={value}"));
    }
    let mut updated = lines.join("\n");
    updated.push('\n');
    let temporary = path.with_extension("conf.tmp");
    fs::write(&temporary, updated)
        .map_err(|error| format!("cannot write {}: {error}", temporary.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&temporary, fs::Permissions::from_mode(0o600));
    }
    fs::rename(&temporary, &path)
        .map_err(|error| format!("cannot replace {}: {error}", path.display()))?;
    Ok(())
}

fn config_paths() -> Vec<std::path::PathBuf> {
    let mut paths = Vec::new();
    if let Some(path) = std::env::var_os("REFLET_CONSOLE_CONFIG") {
        paths.push(std::path::PathBuf::from(path));
    }
    if let Some(home) = std::env::var_os("HOME") {
        let home = std::path::PathBuf::from(home);
        paths.push(home.join("Library/Application Support/reflet/config.conf"));
        paths.push(home.join("Library/Application Support/asobou/config.conf"));
    }
    if let Some(data) = crate::paths::data_dir() {
        paths.push(data.join("console.conf"));
    }
    paths
}

/// Loads the first configuration file that exists, with environment overrides.
pub fn load_console_config() -> Result<ConsoleConfig, String> {
    let mut config = None;
    for path in config_paths() {
        if let Ok(text) = fs::read_to_string(&path) {
            config = Some(parse_console_config(&text)?);
            break;
        }
    }
    let mut config = config.unwrap_or_default();
    if let Ok(value) = std::env::var("REFLET_CONSOLE_HOST") {
        config.host = value;
    }
    if let Ok(value) = std::env::var("REFLET_REGIST_KEY") {
        config.regist_key = hex_decode(&value);
    }
    if let Ok(value) = std::env::var("REFLET_RP_KEY") {
        config.rp_key = hex_decode(&value);
    }
    if let Ok(value) = std::env::var("REFLET_PIN") {
        config.pin = value;
    }
    if let Ok(value) = std::env::var("REFLET_VOLUME") {
        config.volume = value.parse().unwrap_or(80).min(100);
    }
    if let Ok(value) = std::env::var("REFLET_HDR") {
        config.mode.hdr = value != "0";
    }
    if let Ok(value) = std::env::var("REFLET_FPS") {
        config.mode.fps = value.parse().unwrap_or(config.mode.fps);
    }
    if let Ok(value) = std::env::var("REFLET_WIDTH") {
        config.mode.width = value.parse().unwrap_or(config.mode.width);
    }
    if let Ok(value) = std::env::var("REFLET_HEIGHT") {
        config.mode.height = value.parse().unwrap_or(config.mode.height);
    }
    if let Ok(value) = std::env::var("REFLET_BITRATE") {
        config.mode.max_bitrate_kbps = value.parse().unwrap_or(config.mode.max_bitrate_kbps);
    }
    config.muted = std::env::var("REFLET_MUTED").is_ok();
    if config.host.is_empty() {
        return Err("no console host configured".to_string());
    }
    if config.regist_key.len() != 16 || config.rp_key.len() != 16 {
        return Err("console configuration lacks 16-byte registration keys".to_string());
    }
    Ok(config)
}

fn init_request(config: &ConsoleConfig) -> String {
    format!(
        "GET /sie/ps5/rp/sess/init HTTP/1.1\r\nHost: {}:{}\r\nUser-Agent: remoteplay Windows\r\nConnection: close\r\nContent-Length: 0\r\nRP-Registkey: {}\r\nRp-Version: 1.0\r\n\r\n",
        config.host,
        config.control_port,
        reflet_core::crypto::hex_encode(&config.regist_key),
    )
}

fn default_did() -> Result<Vec<u8>, String> {
    let mut did = vec![0x00, 0x18, 0x00, 0x00, 0x00, 0x07, 0x00, 0x40, 0x00, 0x80];
    did.extend(random_bytes(16)?);
    did.extend([0_u8; 6]);
    Ok(did)
}

fn ctrl_request(config: &ConsoleConfig, crypt: &RpCrypt, counter: &mut u64) -> String {
    let did = default_did().unwrap_or_else(|_| vec![0x11; 32]);
    let auth = base64_encode(&crypt.encrypt(0, &config.regist_key));
    let did = base64_encode(&crypt.encrypt(1, &did));
    let mut ostype = b"Win10.0.0".to_vec();
    ostype.push(0);
    let ostype = base64_encode(&crypt.encrypt(2, &ostype));
    let bitrate = base64_encode(&crypt.encrypt(3, &[0, 0, 0, 0]));
    let streaming_type: u32 = if config.mode.hdr { 3 } else { 2 };
    let streaming = base64_encode(&crypt.encrypt(4, &streaming_type.to_le_bytes()));
    *counter = 5;
    format!(
        "GET /sie/ps5/rp/sess/ctrl HTTP/1.1\r\nHost: {}:{}\r\nUser-Agent: remoteplay Windows\r\nConnection: keep-alive\r\nContent-Length: 0\r\nRP-Auth: {auth}\r\nRP-Version: 1.0\r\nRP-Did: {did}\r\nRP-ControllerType: 3\r\nRP-ClientType: 11\r\nRP-OSType: {ostype}\r\nRP-ConPath: 1\r\nRP-PadProcNo: 3\r\nRP-StartBitrate: {bitrate}\r\nRP-StreamingType: {streaming}\r\n\r\n",
        config.host, config.control_port,
    )
}

fn bind_media_socket(host: &str, port: u16) -> Result<UdpSocket, String> {
    let socket = socket2::Socket::new(
        socket2::Domain::IPV4,
        socket2::Type::DGRAM,
        Some(socket2::Protocol::UDP),
    )
    .map_err(|error| format!("cannot create UDP socket: {error}"))?;
    let _ = socket.set_recv_buffer_size(8 * 1024 * 1024);
    let local: SocketAddr = "0.0.0.0:0"
        .parse()
        .map_err(|error| format!("bad local address: {error}"))?;
    socket
        .bind(&local.into())
        .map_err(|error| format!("cannot bind UDP socket: {error}"))?;
    let udp: UdpSocket = socket.into();
    udp.connect((host, port))
        .map_err(|error| format!("cannot connect UDP socket: {error}"))?;
    Ok(udp)
}

fn random_bytes(count: usize) -> Result<Vec<u8>, String> {
    let mut bytes = vec![0_u8; count];
    getrandom::fill(&mut bytes).map_err(|error| format!("random source failed: {error}"))?;
    Ok(bytes)
}

fn be32(data: &[u8]) -> u32 {
    u32::from_be_bytes([data[0], data[1], data[2], data[3]])
}

fn be16(data: &[u8]) -> u16 {
    u16::from_be_bytes([data[0], data[1]])
}

/// Assembles source units into one HEVC access unit.
#[derive(Default)]
struct FrameAssembler {
    frame_index: u16,
    units: Vec<Option<Vec<u8>>>,
    active: bool,
}

impl FrameAssembler {
    fn push(&mut self, packet: &AvPacket<'_>, payload: &[u8]) -> Option<Vec<u8>> {
        if packet.units_in_frame_total < packet.units_in_frame_fec {
            return None;
        }
        let sources = (packet.units_in_frame_total - packet.units_in_frame_fec) as usize;
        if sources == 0 {
            return None;
        }
        if !self.active || self.frame_index != packet.frame_index {
            self.frame_index = packet.frame_index;
            self.units = vec![None; sources];
            self.active = true;
        }
        if packet.unit_index as usize >= self.units.len() || payload.len() < 2 {
            self.active = false;
            return None;
        }
        self.units[packet.unit_index as usize] = Some(payload[2..].to_vec());
        if self.units.iter().all(Option::is_some) {
            let mut frame = Vec::new();
            for unit in self.units.drain(..) {
                frame.extend(unit.expect("checked above"));
            }
            self.active = false;
            return Some(frame);
        }
        None
    }
}

/// Connected console session.
pub struct ConsoleSession {
    config: ConsoleConfig,
    rpcrypt: RpCrypt,
    session_id: String,
    udp: UdpSocket,
    tag_local: u32,
    tag_remote: u32,
    seq_local: u32,
    local_crypt: Option<GkCrypt>,
    remote_crypt: Option<GkCrypt>,
    key_pos_local: u64,
    fragments: BTreeMap<u32, Vec<u8>>,
    video: HevcDecoder,
    audio: Option<OpusDecoder>,
    audio_slots: BTreeMap<u16, Vec<u8>>,
    audio_next: u16,
    audio_started: bool,
    audio_stall: u8,
    assembler: FrameAssembler,
    sink: FrameSink,
    state_seq: u16,
    history: VecDeque<HistoryEvent>,
    history_seq: u16,
    history_last: Option<(u16, u8, Vec<u8>, Instant, usize)>,
    handshake_key: Vec<u8>,
    ecdh: Ecdh,
    remote_disconnected: bool,
    trace: bool,
    packets: u64,
    video_units: u64,
    assembled: u64,
    decoded: u64,
    audio_packets: u64,
    decode_micros: u64,
    first_frame_logged: bool,
}

impl ConsoleSession {
    /// Runs the handshake and returns a session ready for the AV loop.
    pub fn connect(config: ConsoleConfig, sink: FrameSink) -> Result<Self, String> {
        eprintln!(
            "console: connecting to {}:{} (udp {})",
            config.host, config.control_port, config.media_port
        );
        let mut tcp =
            TcpClient::connect(&config.host, config.control_port, Duration::from_secs(5))?;
        tcp.send_all(init_request(&config).as_bytes())?;
        let (head, _) = tcp.recv_head(Duration::from_secs(5))?;
        let head = parse_response_head(&head)
            .ok_or_else(|| "malformed session init response".to_string())?;
        if head.status != 200 {
            return Err(format!(
                "session init returned HTTP {} ({})",
                head.status,
                head.header("RP-Application-Reason").unwrap_or("no reason")
            ));
        }
        let nonce = base64_decode(
            head.header("RP-Nonce")
                .ok_or_else(|| "session init response has no RP-Nonce".to_string())?,
        );
        if nonce.len() != 16 {
            return Err("RP-Nonce is not 16 bytes".to_string());
        }
        eprintln!("console: nonce received");

        let rpcrypt = RpCrypt::auth(&nonce, &config.rp_key)
            .ok_or_else(|| "RpCrypt auth failed".to_string())?;
        let mut counter = 0;
        let request = ctrl_request(&config, &rpcrypt, &mut counter);
        let mut ctrl = CtrlChannel::connect(
            &config.host,
            config.control_port,
            rpcrypt.clone(),
            Duration::from_secs(5),
        )?;
        ctrl.send_raw(request.as_bytes())?;
        let head = ctrl.recv_http_head(Duration::from_secs(5))?;
        let head =
            parse_response_head(&head).ok_or_else(|| "malformed CTRL HTTP response".to_string())?;
        if head.status != 200 {
            return Err(format!(
                "CTRL returned HTTP {} ({})",
                head.status,
                head.header("RP-Application-Reason").unwrap_or("no reason")
            ));
        }
        ctrl.set_send_counter(counter);
        ctrl.set_recv_counter(0);
        eprintln!("console: CTRL HTTP 200, logging in");
        let session_id = ctrl_login(&mut ctrl, &config)?;
        eprintln!("console: session id={session_id}");

        let udp = bind_media_socket(&config.host, config.media_port)?;
        udp.set_read_timeout(Some(Duration::from_millis(10)))
            .map_err(|error| format!("cannot configure UDP timeout: {error}"))?;

        let tag_local = (be32(&random_bytes(4)?) & 0x7fff_ffff) | 1;
        let seq_local = be32(&random_bytes(4)?) & 0x7fff_ffff;
        let mut session = Self {
            config,
            rpcrypt,
            session_id,
            udp,
            tag_local,
            tag_remote: 0,
            seq_local,
            local_crypt: None,
            remote_crypt: None,
            key_pos_local: 0,
            fragments: BTreeMap::new(),
            video: HevcDecoder::new(),
            audio: None,
            audio_slots: BTreeMap::new(),
            audio_next: 0,
            audio_started: false,
            audio_stall: 0,
            assembler: FrameAssembler::default(),
            sink,
            state_seq: 0,
            history: VecDeque::new(),
            history_seq: 0,
            history_last: None,
            handshake_key: random_bytes(16)?,
            ecdh: Ecdh::generate().map_err(|error| format!("ECDH failed: {error:?}"))?,
            remote_disconnected: false,
            trace: std::env::var("REFLET_STREAM_TRACE").is_ok(),
            packets: 0,
            video_units: 0,
            assembled: 0,
            decoded: 0,
            audio_packets: 0,
            decode_micros: 0,
            first_frame_logged: false,
        };
        session.handshake()?;
        Ok(session)
    }

    /// Console address.
    pub fn host(&self) -> &str {
        &self.config.host
    }

    /// Session id returned by the console.
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    fn handshake(&mut self) -> Result<(), String> {
        eprintln!("console: Takion handshake");
        self.takion_handshake()?;
        eprintln!("console: sending BIG");
        self.send_big()?;
        eprintln!("console: reading BANG");
        self.read_bang()?;
        eprintln!("console: controller connection");
        let controller = encode_controller_connection(0, true, 6);
        self.send_data(1, &controller, true, true)?;
        eprintln!("console: reading STREAMINFO");
        self.read_stream_info()?;
        eprintln!("console: sending STREAMINFO ack");
        let ack = encode_type_only(PAYLOAD_STREAM_INFO_ACK);
        self.send_data(9, &ack, true, true)?;
        eprintln!("console: connected");
        Ok(())
    }

    fn takion_handshake(&mut self) -> Result<(), String> {
        let mut cookie = None;
        for _ in 0..3 {
            self.send_init()?;
            match self.read_init_ack() {
                Ok(value) => {
                    cookie = Some(value);
                    break;
                }
                Err(error) => eprintln!("console: INIT_ACK retry: {error}"),
            }
        }
        let cookie = cookie.ok_or_else(|| "Takion INIT_ACK timed out".to_string())?;
        for _ in 0..3 {
            self.send_cookie(&cookie)?;
            match self.read_cookie_ack() {
                Ok(()) => {
                    eprintln!(
                        "console: Takion ready (tags {} -> {})",
                        self.tag_local, self.tag_remote
                    );
                    return Ok(());
                }
                Err(error) => eprintln!("console: COOKIE_ACK retry: {error}"),
            }
        }
        Err("Takion COOKIE_ACK timed out".to_string())
    }

    fn send_packet(&mut self, payload: &[u8], chunk: ChunkType, tag: u32) -> Result<(), String> {
        let header = MessageHeader {
            tag,
            key_pos_low: 0,
            chunk_type: chunk,
            chunk_flags: 0,
            payload_size: payload.len() as u16,
        };
        let mut datagram = vec![PacketType::Control as u8];
        datagram.extend(encode_message_header(&header));
        datagram.extend(payload);
        self.udp
            .send(&datagram)
            .map(|_| ())
            .map_err(|error| format!("UDP send failed: {error}"))
    }

    fn send_init(&mut self) -> Result<(), String> {
        let mut payload = Vec::with_capacity(16);
        payload.extend(self.tag_local.to_be_bytes());
        payload.extend(ARWND.to_be_bytes());
        payload.extend(STREAM_COUNT.to_be_bytes());
        payload.extend(STREAM_COUNT.to_be_bytes());
        payload.extend(self.seq_local.to_be_bytes());
        self.send_packet(&payload, ChunkType::Init, 0)
    }

    fn read_init_ack(&mut self) -> Result<Vec<u8>, String> {
        let datagram = self
            .recv_datagram(Duration::from_secs(5))?
            .ok_or_else(|| "INIT_ACK timed out".to_string())?;
        if datagram.len() < 1 + MESSAGE_HEADER_SIZE {
            return Err("malformed INIT_ACK".to_string());
        }
        let header = decode_message_header(&datagram[1..])
            .ok_or_else(|| "malformed INIT_ACK header".to_string())?;
        if header.chunk_type != ChunkType::InitAck || header.tag != self.tag_local {
            return Err("unexpected INIT_ACK".to_string());
        }
        let payload = &datagram[1 + MESSAGE_HEADER_SIZE..];
        if payload.len() < 48 {
            return Err("INIT_ACK payload too short".to_string());
        }
        let remote = be32(payload);
        if remote == 0 {
            return Err("INIT_ACK remote tag is 0".to_string());
        }
        let out = be16(&payload[8..]);
        let incoming = be16(&payload[10..]);
        if out == 0 || incoming == 0 || out > STREAM_COUNT || incoming < STREAM_COUNT {
            return Err("INIT_ACK stream counts rejected".to_string());
        }
        self.tag_remote = remote;
        Ok(payload[16..16 + COOKIE_SIZE].to_vec())
    }

    fn send_cookie(&mut self, cookie: &[u8]) -> Result<(), String> {
        let tag = self.tag_remote;
        self.send_packet(cookie, ChunkType::Cookie, tag)
    }

    fn read_cookie_ack(&mut self) -> Result<(), String> {
        let datagram = self
            .recv_datagram(Duration::from_secs(5))?
            .ok_or_else(|| "COOKIE_ACK timed out".to_string())?;
        if datagram.len() < 1 + MESSAGE_HEADER_SIZE {
            return Err("malformed COOKIE_ACK".to_string());
        }
        let header = decode_message_header(&datagram[1..])
            .ok_or_else(|| "malformed COOKIE_ACK header".to_string())?;
        if header.chunk_type != ChunkType::CookieAck || header.tag != self.tag_local {
            return Err("unexpected COOKIE_ACK".to_string());
        }
        Ok(())
    }

    fn send_data(
        &mut self,
        channel: u16,
        data: &[u8],
        first: bool,
        last: bool,
    ) -> Result<(), String> {
        let mut key_pos = 0;
        if self.local_crypt.is_some() {
            key_pos = self.key_pos_local;
            let advance = data.len() + data.len() % 16;
            self.key_pos_local += advance as u64;
        }
        let prefix = if first { 9 } else { 8 };
        let header = MessageHeader {
            tag: self.tag_remote,
            key_pos_low: key_pos as u32,
            chunk_type: ChunkType::Data,
            chunk_flags: if last { 1 } else { 0 },
            payload_size: (prefix + data.len()) as u16,
        };
        let mut datagram = vec![PacketType::Control as u8];
        datagram.extend(encode_message_header(&header));
        datagram.extend(self.seq_local.to_be_bytes());
        self.seq_local = self.seq_local.wrapping_add(1);
        datagram.extend(channel.to_be_bytes());
        datagram.extend(0_u16.to_be_bytes());
        if first {
            datagram.push(0);
        }
        datagram.extend(data);
        if let Some(crypt) = &self.local_crypt {
            let mut hashed = datagram.clone();
            hashed[9..13].fill(0);
            let mac = crypt.gmac(key_pos, &hashed);
            datagram[5..9].copy_from_slice(&mac);
        }
        self.udp
            .send(&datagram)
            .map(|_| ())
            .map_err(|error| format!("UDP send failed: {error}"))
    }

    fn send_data_ack(&mut self, seq: u32) -> Result<(), String> {
        let mut key_pos = 0;
        if self.local_crypt.is_some() {
            let packet_size = 1 + MESSAGE_HEADER_SIZE + 0xc;
            key_pos = self.key_pos_local;
            self.key_pos_local += packet_size as u64 + (packet_size % 16) as u64;
        }
        let header = MessageHeader {
            tag: self.tag_remote,
            key_pos_low: key_pos as u32,
            chunk_type: ChunkType::DataAck,
            chunk_flags: 0,
            payload_size: 0xc,
        };
        let mut datagram = vec![PacketType::Control as u8];
        datagram.extend(encode_message_header(&header));
        datagram.extend(seq.to_be_bytes());
        datagram.extend(ARWND.to_be_bytes());
        datagram.extend(0_u16.to_be_bytes());
        datagram.extend(0_u16.to_be_bytes());
        if let Some(crypt) = &self.local_crypt {
            let mut hashed = datagram.clone();
            hashed[9..13].fill(0);
            let mac = crypt.gmac(key_pos, &hashed);
            datagram[5..9].copy_from_slice(&mac);
        }
        self.udp
            .send(&datagram)
            .map(|_| ())
            .map_err(|error| format!("UDP ack failed: {error}"))
    }

    fn recv_datagram(&mut self, timeout: Duration) -> Result<Option<Vec<u8>>, String> {
        self.udp
            .set_read_timeout(Some(timeout.max(Duration::from_millis(1))))
            .map_err(|error| format!("cannot set UDP timeout: {error}"))?;
        let mut buffer = vec![0_u8; 64 * 1024];
        match self.udp.recv(&mut buffer) {
            Ok(size) => {
                buffer.truncate(size);
                Ok(Some(buffer))
            }
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                Ok(None)
            }
            Err(error) => Err(format!("UDP receive failed: {error}")),
        }
    }

    fn recv_data_message(&mut self, channel_filter: u16, ack: bool) -> Result<Vec<u8>, String> {
        loop {
            let datagram = self
                .recv_datagram(Duration::from_secs(10))?
                .ok_or_else(|| "control message timed out".to_string())?;
            if datagram.len() < 1 + MESSAGE_HEADER_SIZE + 9 {
                continue;
            }
            let message = &datagram[1..];
            let Some(header) = decode_message_header(message) else {
                continue;
            };
            if header.chunk_type != ChunkType::Data || header.chunk_flags & 1 == 0 {
                continue;
            }
            let end = MESSAGE_HEADER_SIZE + header.payload_size as usize;
            if end > message.len() {
                continue;
            }
            let payload = &message[MESSAGE_HEADER_SIZE..end];
            if payload.len() < 6 {
                continue;
            }
            let channel = be16(&payload[4..]);
            if channel_filter != 0xffff && channel != channel_filter {
                continue;
            }
            let prefix = if self.fragments.is_empty() { 9 } else { 8 };
            if payload.len() < prefix {
                continue;
            }
            let seq = be32(payload);
            self.fragments.insert(seq, payload[prefix..].to_vec());
            let mut data = Vec::new();
            for fragment in self.fragments.values() {
                data.extend(fragment);
            }
            let first_seq = *self
                .fragments
                .keys()
                .next()
                .ok_or_else(|| "empty control fragment".to_string())?;
            self.fragments.clear();
            if ack {
                self.send_data_ack(first_seq)?;
            }
            return Ok(data);
        }
    }

    fn send_big(&mut self) -> Result<(), String> {
        let spec = build_launch_spec(
            &self.config.mode,
            self.config.mtu,
            self.config.rtt_ms,
            true,
            &self.handshake_key,
        );
        let mut plain = spec.into_bytes();
        plain.push(0);
        let zeros = vec![0_u8; plain.len()];
        let mut encrypted = self.rpcrypt.encrypt(0, &zeros);
        for (byte, value) in encrypted.iter_mut().zip(plain.iter()) {
            *byte ^= value;
        }
        let big = BigMessage {
            client_version: 12,
            session_key: self.session_id.clone(),
            launch_spec_base64: base64_encode(&encrypted),
            encrypted_key: vec![0, 0, 0, 0],
            ecdh_pub_key: self.ecdh.public_key().to_vec(),
            ecdh_sig: self.ecdh.sign(&self.handshake_key),
        };
        let message = encode_big(&big);
        let safe_mtu = if self.config.mtu > 50 {
            (self.config.mtu - 50) as usize
        } else {
            self.config.mtu as usize
        };
        let mut offset = 0;
        let mut first = true;
        while offset < message.len() {
            let limit = if first {
                safe_mtu.saturating_sub(26)
            } else {
                safe_mtu.saturating_sub(25)
            };
            let chunk = limit.min(message.len() - offset);
            let last = offset + chunk >= message.len();
            self.send_data(1, &message[offset..offset + chunk], first, last)?;
            offset += chunk;
            first = false;
        }
        Ok(())
    }

    fn read_bang(&mut self) -> Result<(), String> {
        let payload = self.recv_data_message(0xffff, true)?;
        let bang = decode_bang(&payload).ok_or_else(|| "BANG rejected or malformed".to_string())?;
        eprintln!(
            "console: BANG server={} token={} key_ok={} version_ok={}",
            bang.server_version, bang.token, bang.encrypted_key_accepted, bang.version_accepted
        );
        if !bang.encrypted_key_accepted {
            return Err("console rejected the encrypted key".to_string());
        }
        let secret = self
            .ecdh
            .derive_secret(&bang.ecdh_pub_key, &self.handshake_key, &bang.ecdh_sig)
            .map_err(|error| format!("ECDH secret failed: {error:?}"))?;
        self.local_crypt = GkCrypt::new(2, &self.handshake_key, &secret);
        self.remote_crypt = GkCrypt::new(3, &self.handshake_key, &secret);
        if self.local_crypt.is_none() || self.remote_crypt.is_none() {
            return Err("session key derivation failed".to_string());
        }
        self.key_pos_local = 0;
        Ok(())
    }

    fn read_stream_info(&mut self) -> Result<(), String> {
        let payload = self.recv_data_message(0xffff, true)?;
        let info =
            decode_stream_info(&payload).ok_or_else(|| "malformed STREAMINFO".to_string())?;
        let Some(resolution) = info.resolutions.first() else {
            return Err("STREAMINFO has no resolution".to_string());
        };
        eprintln!(
            "console: STREAMINFO {}x{} header={} bytes audio_header={}",
            resolution.width,
            resolution.height,
            resolution.video_header.len(),
            info.audio_header.len()
        );
        self.video
            .configure(&VideoConfig {
                width: resolution.width,
                height: resolution.height,
                extradata: resolution.video_header.clone(),
            })
            .map_err(|error| format!("video decoder setup failed: {error:?}"))?;
        let format = parse_audio_header(&info.audio_header);
        match OpusDecoder::new(&format) {
            Ok(decoder) => self.audio = Some(decoder),
            Err(error) => eprintln!("console: audio decoder unavailable: {error:?}"),
        }
        Ok(())
    }

    /// Runs the AV loop until `stop` is set or the console disconnects.
    pub fn run(&mut self, stop: &AtomicBool) -> Result<(), String> {
        let mut last_state = ControllerState::default();
        let mut last_sent_state;
        let mut last_feedback;
        let mut audio_out = AudioOutput::new().ok();
        if let Some(output) = &audio_out {
            output.set_volume(f32::from(self.config.volume) / 100.0);
            output.set_muted(self.config.muted);
        } else {
            eprintln!("console: audio output unavailable");
        }
        eprintln!(
            "console: requested {}x{} @ {} fps, HDR={}, {} kbps",
            self.config.mode.width,
            self.config.mode.height,
            self.config.mode.fps,
            self.config.mode.hdr,
            self.config.mode.max_bitrate_kbps
        );
        self.send_feedback_state(&last_state)?;
        last_sent_state = last_state;
        last_feedback = Instant::now();
        let mut stats_at = Instant::now();
        let mut input = GamepadInput::new();
        if let Some(pad) = &input {
            eprintln!(
                "console: controller {}",
                pad.active_name().unwrap_or_else(|| "none".into())
            );
        } else {
            eprintln!("console: no controller backend");
        }
        while !stop.load(Ordering::Relaxed) {
            let mut received_any = false;
            for index in 0..64 {
                let timeout = if index == 0 {
                    Duration::from_millis(2)
                } else {
                    Duration::from_millis(0)
                };
                let Some(datagram) = self.recv_datagram(timeout)? else {
                    break;
                };
                received_any = true;
                self.handle_datagram(&datagram, &mut audio_out)?;
            }
            if !received_any {
                std::thread::sleep(Duration::from_millis(1));
            }

            let state = if let Some(input) = &mut input {
                input.poll()
            } else {
                last_state
            };
            if state != last_state {
                self.send_history(&last_state, &state)?;
                last_state = state;
            }
            if state != last_sent_state || last_feedback.elapsed() >= FEEDBACK_INTERVAL {
                self.send_feedback_state(&state)?;
                last_sent_state = state;
                last_feedback = Instant::now();
            }
            self.poll_history_tail()?;
            if self.trace && stats_at.elapsed() >= Duration::from_secs(1) {
                let seconds = stats_at.elapsed().as_secs_f64();
                eprintln!(
                    "stream: {:.0} pkt/s, {:.0} units/s, {:.1} au/s, decoded={}, {:.0} audio/s, decode={} ms/s",
                    self.packets as f64 / seconds,
                    self.video_units as f64 / seconds,
                    self.assembled as f64 / seconds,
                    self.decoded,
                    self.audio_packets as f64 / seconds,
                    self.decode_micros / 1000,
                );
                self.packets = 0;
                self.video_units = 0;
                self.assembled = 0;
                self.audio_packets = 0;
                self.decode_micros = 0;
                stats_at = Instant::now();
            }
        }
        let _ = self.send_disconnect();
        Ok(())
    }

    fn handle_datagram(
        &mut self,
        datagram: &[u8],
        audio_out: &mut Option<AudioOutput>,
    ) -> Result<(), String> {
        let Some(packet_type) = datagram
            .first()
            .and_then(|byte| PacketType::from_base(*byte))
        else {
            return Ok(());
        };
        if packet_type == PacketType::Control {
            self.handle_control(datagram);
            return Ok(());
        }
        if packet_type != PacketType::Video && packet_type != PacketType::Audio {
            return Ok(());
        }
        let Some(packet) = parse_av_packet(datagram, true) else {
            return Ok(());
        };
        self.packets += 1;
        let mut payload = packet.payload.to_vec();
        if let Some(crypt) = &self.remote_crypt {
            crypt.crypt(u64::from(packet.key_pos_low) + 16, &mut payload);
        }
        if packet.is_video {
            self.video_units += 1;
            if !self.first_frame_logged {
                eprintln!(
                    "stream: first video packet frame={} unit={}/{} fec={} codec={} payload={}",
                    packet.frame_index,
                    packet.unit_index,
                    packet.units_in_frame_total,
                    packet.units_in_frame_fec,
                    packet.codec,
                    packet.payload.len()
                );
                self.first_frame_logged = true;
            }
            if let Some(access_unit) = self.assembler.push(&packet, &payload) {
                self.assembled += 1;
                let started = Instant::now();
                match self.video.decode(&access_unit) {
                    Ok(frames) => {
                        self.decode_micros += started.elapsed().as_micros() as u64;
                        self.decoded += frames.len() as u64;
                        for frame in frames {
                            if self.trace {
                                let mean = frame
                                    .rgba
                                    .chunks(4)
                                    .step_by(4096)
                                    .map(|pixel| {
                                        u32::from(pixel[0])
                                            + u32::from(pixel[1])
                                            + u32::from(pixel[2])
                                    })
                                    .sum::<u32>()
                                    / (frame.rgba.len() / 4 / 4096).max(1) as u32;
                                eprintln!(
                                    "stream: decoded {}x{} mean={mean}",
                                    frame.width, frame.height
                                );
                            }
                            self.sink.publish(frame);
                        }
                    }
                    Err(error) => eprintln!("console: video decode failed: {error:?}"),
                }
            }
        } else {
            self.audio_packets += 1;
            self.push_audio(&packet, &payload, audio_out);
        }
        Ok(())
    }

    fn handle_control(&mut self, datagram: &[u8]) {
        if datagram.len() < 1 + MESSAGE_HEADER_SIZE + 9 {
            return;
        }
        let Some(header) = decode_message_header(&datagram[1..]) else {
            return;
        };
        if header.chunk_type != ChunkType::Data {
            return;
        }
        let end = 1 + MESSAGE_HEADER_SIZE + header.payload_size as usize;
        if end > datagram.len() {
            return;
        }
        let payload = &datagram[1 + MESSAGE_HEADER_SIZE..end];
        if payload.len() < 9 || payload[8] != 0 {
            return;
        }
        let mut reader = reflet_core::protobuf::ProtoReader::new(&payload[9..]);
        let mut message_type = 0;
        let mut inner = None;
        while let Some(field) = reader.next_field() {
            if field.number == 1 && field.wire == 0 {
                message_type = field.varint as u32;
            } else if field.number == 10 && field.wire == 2 {
                inner = Some(field.bytes.to_vec());
            }
        }
        if message_type == reflet_core::messages::PAYLOAD_DISCONNECT {
            let mut reason = String::new();
            if let Some(inner) = inner {
                let mut reader = reflet_core::protobuf::ProtoReader::new(&inner);
                while let Some(field) = reader.next_field() {
                    if field.number == 1 && field.wire == 2 {
                        reason = String::from_utf8_lossy(field.bytes).into_owned();
                    }
                }
            }
            eprintln!("console: remote disconnect: {reason}");
            self.remote_disconnected = true;
        }
    }

    fn push_audio(
        &mut self,
        packet: &AvPacket<'_>,
        payload: &[u8],
        audio_out: &Option<AudioOutput>,
    ) {
        if packet.is_haptics {
            return;
        }
        let unit_size = ((packet.units_in_frame_fec >> 8) & 0xff) as usize;
        let sources = (packet.units_in_frame_fec & 0x0f) as usize;
        let fec = ((packet.units_in_frame_fec >> 4) & 0x0f) as usize;
        if unit_size == 0 || sources == 0 {
            return;
        }
        if (sources + fec) as u16 != packet.units_in_frame_total {
            return;
        }
        if payload.len() != unit_size * packet.units_in_frame_total as usize {
            return;
        }
        for index in 0..sources {
            let frame = packet.frame_index.wrapping_add(index as u16);
            self.audio_slots
                .entry(frame)
                .or_insert_with(|| payload[index * unit_size..(index + 1) * unit_size].to_vec());
        }
        while self.audio_slots.len() > 16 {
            if let Some(key) = self.audio_slots.keys().next().copied() {
                self.audio_slots.remove(&key);
            }
        }
        if !self.audio_started {
            if self.audio_slots.len() < 3 {
                return;
            }
            self.audio_next = *self.audio_slots.keys().next().expect("non-empty");
            self.audio_started = true;
        }
        loop {
            if let Some(data) = self.audio_slots.remove(&self.audio_next) {
                if let (Some(decoder), Some(output)) = (&mut self.audio, audio_out) {
                    match decoder.decode(&data) {
                        Ok(pcm) => output.push_interleaved_stereo(&pcm),
                        Err(error) => eprintln!("console: opus decode failed: {error:?}"),
                    }
                }
                self.audio_next = self.audio_next.wrapping_add(1);
                self.audio_stall = 0;
            } else {
                if !self.audio_slots.is_empty() && self.audio_stall >= 8 {
                    self.audio_next = *self.audio_slots.keys().next().expect("non-empty");
                    self.audio_stall = 0;
                    continue;
                }
                self.audio_stall = self.audio_stall.saturating_add(1);
                break;
            }
        }
    }

    fn send_feedback_state(&mut self, state: &ControllerState) -> Result<(), String> {
        let Some(crypt) = &self.local_crypt else {
            return Ok(());
        };
        let payload = feedback::encode_feedback_state(state);
        let key_pos = self.key_pos_local;
        let advance = payload.len() + 16;
        self.key_pos_local += advance as u64 + (advance % 16) as u64;
        let mut encrypted = payload;
        crypt.crypt(key_pos + 16, &mut encrypted);
        let mut packet = vec![PacketType::FeedbackState as u8];
        packet.extend(self.state_seq.to_be_bytes());
        self.state_seq = self.state_seq.wrapping_add(1);
        packet.push(0);
        packet.extend((key_pos as u32).to_be_bytes());
        packet.extend(0_u32.to_be_bytes());
        packet.extend(&encrypted);
        let mac = crypt.gmac(key_pos, &packet);
        packet[8..12].copy_from_slice(&mac);
        self.udp
            .send(&packet)
            .map(|_| ())
            .map_err(|error| format!("feedback send failed: {error}"))
    }

    fn send_history(
        &mut self,
        previous: &ControllerState,
        current: &ControllerState,
    ) -> Result<(), String> {
        let events = feedback::diff_buttons(previous, current);
        if events.is_empty() {
            return Ok(());
        }
        for event in &events {
            self.history.push_back(*event);
            self.history_seq = self.history_seq.wrapping_add(1);
        }
        while self.history.len() > 16 {
            self.history.pop_front();
        }
        let seq = self.history_seq.wrapping_sub(1);
        let count = self.history.len().min(8);
        let mut payload = Vec::new();
        for event in self.history.iter().skip(self.history.len() - count) {
            payload.extend_from_slice(&event.buf[..event.len]);
        }
        payload.truncate(255);
        self.send_history_packet(seq, count as u8, payload)
    }

    fn send_history_packet(&mut self, seq: u16, count: u8, payload: Vec<u8>) -> Result<(), String> {
        let Some(crypt) = &self.local_crypt else {
            return Ok(());
        };
        let key_pos = self.key_pos_local;
        let advance = payload.len() + 16;
        self.key_pos_local += advance as u64 + (advance % 16) as u64;
        let mut encrypted = payload.clone();
        crypt.crypt(key_pos + 16, &mut encrypted);
        let mut packet = vec![PacketType::FeedbackHistory as u8];
        packet.extend(seq.to_be_bytes());
        packet.push(count.saturating_sub(1));
        packet.extend((key_pos as u32).to_be_bytes());
        packet.extend(0_u32.to_be_bytes());
        packet.extend(&encrypted);
        let mac = crypt.gmac(key_pos, &packet);
        packet[8..12].copy_from_slice(&mac);
        self.udp
            .send(&packet)
            .map_err(|error| format!("history send failed: {error}"))?;
        self.history_last = Some((seq, count, payload, Instant::now(), 0));
        Ok(())
    }

    fn poll_history_tail(&mut self) -> Result<(), String> {
        let Some((seq, count, payload, sent, index)) = &self.history_last else {
            return Ok(());
        };
        if *index >= HISTORY_TAIL_MS.len() {
            return Ok(());
        }
        if sent.elapsed() < Duration::from_millis(HISTORY_TAIL_MS[*index]) {
            return Ok(());
        }
        let (seq, count, payload) = (*seq, *count, payload.clone());
        self.send_history_packet(seq, count, payload)?;
        if let Some(entry) = &mut self.history_last {
            entry.4 += 1;
        }
        Ok(())
    }

    /// Sends the disconnect message and stops the console session.
    pub fn shutdown(&mut self) {
        let _ = self.send_disconnect();
    }

    fn send_disconnect(&mut self) -> Result<(), String> {
        if self.local_crypt.is_none() {
            return Ok(());
        }
        let message = encode_disconnect("Client Disconnecting");
        self.send_data(1, &message, true, true)
    }
}

fn ctrl_login(ctrl: &mut CtrlChannel, config: &ConsoleConfig) -> Result<String, String> {
    let deadline = Instant::now() + Duration::from_secs(40);
    let mut heartbeat_seen = false;
    let mut last_heartbeat = Instant::now();
    loop {
        let message = ctrl.recv(Duration::from_secs(5))?;
        match message.message_type {
            CTRL_HEARTBEAT_REQUEST => {
                ctrl.send(CTRL_HEARTBEAT_REPLY, &[])?;
                heartbeat_seen = true;
                last_heartbeat = Instant::now();
            }
            CTRL_LOGIN_PIN_REQUEST => {
                if config.pin.is_empty() {
                    return Err(
                        "console requested a PIN; set REFLET_PIN or pin= in console.conf"
                            .to_string(),
                    );
                }
                ctrl.send(CTRL_LOGIN_PIN_REPLY, config.pin.as_bytes())?;
            }
            CTRL_LOGIN => {
                if let Some(state) = message.payload.first() {
                    if *state != 0 {
                        eprintln!("console: login state {state} (wrong PIN?)");
                    }
                }
            }
            CTRL_SESSION_ID => {
                let session_id = parse_session_id(&message.payload).unwrap_or_else(|| {
                    let seconds = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|duration| duration.as_secs())
                        .unwrap_or(0);
                    let random = random_bytes(48).unwrap_or_default();
                    let fallback = format!("{seconds}{}", base64_encode(&random));
                    eprintln!("console: invalid SESSION_ID, fallback={fallback}");
                    fallback
                });
                ctrl.send(0x13, &[0x00, 0x40, 0x00])?;
                ctrl.send(
                    0x11,
                    &[
                        0xa0, 0xab, 0x51, 0xbd, 0xd1, 0x7e, 0x00, 0x00, 0xff, 0xff, 0xff, 0xff,
                        0xff, 0x00, 0x00,
                    ],
                )?;
                ctrl.send(0x36, &[0x00, 0x01, 0x01, 0x59])?;
                ctrl.send(0x36, &[0x00, 0x01, 0x01, 0x59])?;
                ctrl.send(0x910, &[0x00, 0x00, 0x00, 0x00])?;
                return Ok(session_id);
            }
            _ => {}
        }
        if heartbeat_seen && last_heartbeat.elapsed() >= Duration::from_millis(4950) {
            ctrl.send(CTRL_HEARTBEAT_REPLY, &[])?;
            last_heartbeat = Instant::now();
        }
        if Instant::now() > deadline {
            return Err("SESSION_ID timed out".to_string());
        }
    }
}

/// Connects and prints the negotiated session without opening a window.
pub fn probe_console() -> Result<(), String> {
    let config = load_console_config()?;
    let mut session = ConsoleSession::connect(config, FrameSink::new())?;
    println!(
        "connected host={} session={}",
        session.host(),
        session.session_id()
    );
    session.shutdown();
    Ok(())
}

/// Connects, opens the native window and streams until it closes.
pub fn run_console_stream() -> Result<(), String> {
    let config = load_console_config()?;
    let sink = FrameSink::new();
    let mut session = ConsoleSession::connect(config.clone(), sink.clone())?;
    eprintln!(
        "console: session {} ready on {}",
        session.session_id(),
        session.host()
    );
    let stop = Arc::new(AtomicBool::new(false));
    let worker = {
        let stop = Arc::clone(&stop);
        std::thread::spawn(move || session.run(&stop))
    };
    let label = format!("HEVC · {}", config.host);
    let result = reflet_stream_window::open_window_with_label_and_stop(
        sink,
        &label,
        Some(Arc::clone(&stop)),
    );
    stop.store(true, Ordering::Relaxed);
    match worker.join() {
        Ok(Ok(())) => result,
        Ok(Err(error)) => {
            eprintln!("console: {error}");
            Err(error)
        }
        Err(_) => Err("console thread panicked".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_legacy_console_config() {
        let text = "host=192.168.1.171\nregist_key=00112233445566778899aabbccddeeff\nrp_key=ffeeddccbbaa99887766554433221100\nwidth=1280\nheight=720\nfps=30\nhdr=0\nbitrate_kbps=15000\n";
        let config = parse_console_config(text).expect("config");
        assert_eq!(config.host, "192.168.1.171");
        assert_eq!(config.regist_key.len(), 16);
        assert_eq!(config.rp_key.len(), 16);
        assert_eq!(config.mode.width, 1280);
        assert_eq!(config.mode.height, 720);
        assert_eq!(config.mode.fps, 30);
        assert!(!config.mode.hdr);
        assert_eq!(config.mode.max_bitrate_kbps, 15_000);
    }

    #[test]
    fn assembles_video_units_and_strips_padding() {
        let mut assembler = FrameAssembler::default();
        let packet = |unit_index: u16| AvPacket {
            is_video: true,
            uses_nalu_info: false,
            is_haptics: false,
            packet_index: 0,
            frame_index: 7,
            unit_index,
            units_in_frame_total: 2,
            units_in_frame_fec: 0,
            codec: 1,
            key_pos_low: 0,
            word_at_0x18: 0,
            adaptive_stream_index: 0,
            byte_at_0x2c: 0,
            payload: &[],
        };
        assert!(assembler
            .push(&packet(0), &[0x00, 0x02, 0xaa, 0xbb])
            .is_none());
        let frame = assembler
            .push(&packet(1), &[0x00, 0x01, 0xcc])
            .expect("frame");
        assert_eq!(frame, vec![0xaa, 0xbb, 0xcc]);
    }
}
