//! Local-network console session.
//!
//! Ports the C++ reference's local path: HTTP session init, RpCrypt CTRL
//! login, the Takion handshake, BIG/BANG key exchange, STREAMINFO and the
//! audio/video loop with controller feedback. No PSN tokens are involved.

use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use reflet_core::audio_header::{parse_audio_header, AudioFormat};
use reflet_core::audio_levels::AudioLevels;
use reflet_core::crypto::{base64_decode, base64_encode, hex_decode};
use reflet_core::ctrl::{
    parse_session_id, CtrlChannel, CTRL_CHALLENGE_REQUEST, CTRL_HEARTBEAT_REPLY,
    CTRL_HEARTBEAT_REQUEST, CTRL_LOGIN, CTRL_LOGIN_PIN_REQUEST, CTRL_SESSION_ID,
};
use reflet_core::ecdh::Ecdh;
use reflet_core::fec;
use reflet_core::feedback::{self, ControllerOutput, ControllerState};
use reflet_core::gkcrypt::{GkCrypt, KeyState};
use reflet_core::http::{parse_response_head, TcpClient};
use reflet_core::launch_spec::{build_launch_spec, LaunchMode};
use reflet_core::messages::{
    decode_bang, decode_senkusha_client_mtu, decode_server_settings, decode_stream_info,
    encode_big, encode_client_info, encode_client_metric, encode_controller_connection,
    encode_disconnect, encode_periodic_timestamp, encode_senkusha_client_mtu_command,
    encode_senkusha_echo_command, encode_senkusha_mtu_command, encode_stream_info,
    encode_type_only, BigMessage, ClientInfoMessage, ClientMetricStage, ServerSettings, StreamInfo,
    PAYLOAD_STREAM_INFO, PAYLOAD_STREAM_INFO_ACK,
};
use reflet_core::rpcrypt::RpCrypt;
use reflet_core::stream_controls::{AudioCommand, InputControl, StreamControls};
#[cfg(test)]
use reflet_core::takion::AvPacket;
use reflet_core::takion::{
    decode_message_header, encode_message_header, format_v7_av_ping, parse_av_packet,
    parse_v7_av_ping_header, AvPingHeader, ChunkType, MessageHeader, PacketType, ARWND,
    COOKIE_SIZE, MESSAGE_HEADER_SIZE, STREAM_COUNT,
};
#[cfg(any(target_os = "macos", target_os = "windows"))]
use reflet_media::input::ControllerService;
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
use reflet_media::input::GamepadInput;
use reflet_media::video::{new_decoder, NullDecoder, VideoConfig, VideoDecoder};
use reflet_stream_window::FrameSink;

use crate::audio_worker::{AudioPacket, AudioWorker};
use crate::control_channel::{ControlMessage, ControlReassembler};
use crate::feedback_thread::FeedbackUpstream;
use crate::video_worker::{VideoSnapshot, VideoWorker};

/// Chiaki's proactive ctrl HEARTBEAT_REP interval on the RUDP (PSN) path:
/// the console's client-liveness watchdog counts on periodic replies, not
/// only on answers to its own requests.
const CTRL_HEARTBEAT_REP_INTERVAL: Duration = Duration::from_millis(4950);

/// End a session when the console stops sending media for this long.
const SESSION_IDLE_TIMEOUT: Duration = Duration::from_secs(5);
/// Reported packet loss is clamped at this fraction (chiaki's default
/// packet_loss_max): the console's controller thrashes on higher values.
const PACKET_LOSS_MAX: f64 = 0.05;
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
                max_bitrate_kbps: 25_000,
                hdr: false,
            },
            mtu: 1454,
            rtt_ms: 1,
            volume: 80,
            muted: false,
        }
    }
}

/// Parses the `config.conf` format.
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

/// Existing configuration file, when present.
pub fn config_path() -> Option<std::path::PathBuf> {
    config_paths().into_iter().find(|path| path.exists())
}

/// Reads one key from the configuration.
pub fn config_value(key: &str) -> Option<String> {
    let text = fs::read_to_string(config_path()?).ok()?;
    for line in text.lines() {
        if let Some((name, value)) = line.split_once('=') {
            if name.trim() == key {
                return Some(value.trim().to_string());
            }
        }
    }
    None
}

/// Updates one key in the configuration, keeping a `.bak` copy and 0600.
pub fn update_config_value(key: &str, value: &str) -> Result<(), String> {
    let path = config_path().ok_or_else(|| "no configuration file".to_string())?;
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
    if let Some(data) = crate::paths::data_dir() {
        paths.push(data.join("config.conf"));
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

fn init_request_psn(config: &ConsoleConfig) -> String {
    let mut key_size = config.regist_key.len();
    if let Some(position) = config.regist_key.iter().position(|byte| *byte == 0) {
        key_size = position;
    }
    format!(
        "GET /sie/ps5/rp/sess/init HTTP/1.1\r\nHost: {}:{}\r\nUser-Agent: remoteplay Windows\r\nConnection: close\r\nContent-Length: 0\r\nRP-Registkey: {}\r\nRp-Version: 1.0\r\n\r\n",
        config.host,
        config.control_port,
        reflet_core::crypto::hex_encode(&config.regist_key[..key_size]),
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

fn parse_fake_input(value: &str) -> Option<(u64, Option<u64>)> {
    let (press, release) = value.split_once(':')?;
    let press = press.parse().ok()?;
    let release = if release.is_empty() {
        None
    } else {
        Some(release.parse().ok()?)
    };
    Some((press, release))
}

/// Returns true when the access unit contains an HEVC IRAP picture
/// (BLA/CRA/IDR), which is a safe restart point after a lost frame.
fn is_hevc_keyframe(data: &[u8]) -> bool {
    let mut index = 0;
    while index + 3 <= data.len() {
        let start = if index + 4 <= data.len() && data[index..index + 4] == [0, 0, 0, 1] {
            index + 4
        } else if data[index..index + 3] == [0, 0, 1] {
            index + 3
        } else {
            index += 1;
            continue;
        };
        let Some(first) = data.get(start) else {
            return false;
        };
        let nal_type = (first >> 1) & 0x3f;
        if (16..=21).contains(&nal_type) {
            return true;
        }
        index = start;
    }
    false
}

/// One video packet held while waiting for an earlier sequence number.
struct PendingVideoPacket {
    frame_index: u16,
    unit_index: u16,
    units_in_frame_total: u16,
    units_in_frame_fec: u16,
    payload: Vec<u8>,
}

/// Reorders video packets by Takion packet index with a bounded wait.
struct VideoReorderBuffer {
    pending: BTreeMap<u16, PendingVideoPacket>,
    next: Option<u16>,
    since: Instant,
    max_pending: usize,
}

impl VideoReorderBuffer {
    fn new() -> Self {
        Self {
            pending: BTreeMap::new(),
            next: None,
            since: Instant::now(),
            max_pending: 256,
        }
    }

    /// Stores one packet; returns true when the buffer overflowed and was
    /// cleared, which callers report as lost frames and an IDR request.
    fn insert(&mut self, packet_index: u16, packet: PendingVideoPacket) -> bool {
        self.pending.insert(packet_index, packet);
        if self.next.is_none() {
            self.next = Some(packet_index);
            self.since = Instant::now();
        }
        if self.pending.len() > self.max_pending {
            self.pending.clear();
            self.next = None;
            return true;
        }
        false
    }

    /// Drains packets in order. When `force` is set or the oldest gap waited
    /// longer than 16 ms, the next available packet is taken to avoid a stall.
    fn drain(&mut self, force: bool, now: Instant) -> Vec<PendingVideoPacket> {
        let mut drained = Vec::new();
        while let Some(next) = self.next {
            if let Some(packet) = self.pending.remove(&next) {
                drained.push(packet);
                self.next = Some(next.wrapping_add(1));
                self.since = now;
                continue;
            }
            if self.pending.is_empty() {
                self.next = None;
                break;
            }
            if force || now.saturating_duration_since(self.since) >= Duration::from_millis(16) {
                if let Some(&first) = self.pending.keys().next() {
                    self.next = Some(first);
                    self.since = now;
                    continue;
                }
            }
            break;
        }
        drained
    }
}

/// One completed access unit and the FEC facts for diagnostics.
struct AssembledFrame {
    data: Vec<u8>,
    recovered: bool,
    is_keyframe: bool,
    units_received: u16,
    units_expected: u16,
}

/// Session-side view of the platform input backend.
enum SessionInput {
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    Controller(ControllerService),
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    Gilrs(GamepadInput),
}

impl SessionInput {
    fn new(input_control: Option<InputControl>) -> Option<Self> {
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        {
            match ControllerService::start_with(input_control) {
                Ok(service) => Some(Self::Controller(service)),
                Err(error) => {
                    eprintln!("console: HID controller service unavailable: {error}");
                    None
                }
            }
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            let _ = input_control;
            GamepadInput::new().map(Self::Gilrs)
        }
    }

    fn active_name(&self) -> Option<String> {
        match self {
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            Self::Controller(service) => service.active_name(),
            #[cfg(not(any(target_os = "macos", target_os = "windows")))]
            Self::Gilrs(pad) => pad.active_name(),
        }
    }

    /// Number of valid input reports received since the service started.
    fn report_count(&self) -> u64 {
        match self {
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            Self::Controller(service) => service.report_count(),
            #[cfg(not(any(target_os = "macos", target_os = "windows")))]
            Self::Gilrs(_) => 0,
        }
    }

    /// Number of input reports ignored because they came from a non-active
    /// interface of the controller.
    fn ignored_report_count(&self) -> u64 {
        match self {
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            Self::Controller(service) => service.ignored_report_count(),
            #[cfg(not(any(target_os = "macos", target_os = "windows")))]
            Self::Gilrs(_) => 0,
        }
    }

    fn apply_output(&mut self, event: ControllerOutput) {
        match self {
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            Self::Controller(service) => service.apply_output(event),
            #[cfg(not(any(target_os = "macos", target_os = "windows")))]
            Self::Gilrs(pad) => pad.apply_output(event),
        }
    }

    fn take_states(&mut self) -> Vec<ControllerState> {
        match self {
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            Self::Controller(service) => service
                .take_events()
                .into_iter()
                .map(|event| event.state)
                .collect(),
            #[cfg(not(any(target_os = "macos", target_os = "windows")))]
            Self::Gilrs(pad) => vec![pad.poll()],
        }
    }
}

/// Assembles source and parity units into one HEVC access unit.
///
/// Mirrors chiaki-ng's frame processor: every unit is stored at a 16-byte
/// aligned stride, parity units are accepted after the sources, and missing
/// source units are reconstructed with FEC before the frame is flushed.
#[derive(Default)]
struct FrameAssembler {
    frame_index: u16,
    sources: usize,
    parity: usize,
    unit_size: usize,
    stride: usize,
    buffer: Vec<u8>,
    unit_sizes: Vec<usize>,
    total_units: u16,
    received: u16,
    last_completed: Option<u16>,
    active: bool,
    failed: bool,
}

impl FrameAssembler {
    fn reset(&mut self) {
        self.sources = 0;
        self.parity = 0;
        self.unit_size = 0;
        self.stride = 0;
        self.buffer.clear();
        self.unit_sizes.clear();
        self.total_units = 0;
        self.received = 0;
        self.active = false;
    }

    fn take_failed(&mut self) -> bool {
        let failed = self.failed;
        self.failed = false;
        failed
    }

    #[cfg(test)]
    fn push(&mut self, packet: &AvPacket<'_>, payload: &[u8]) -> Option<AssembledFrame> {
        self.push_unit(
            packet.frame_index,
            packet.unit_index,
            packet.units_in_frame_total,
            packet.units_in_frame_fec,
            payload,
        )
    }

    fn push_unit(
        &mut self,
        frame_index: u16,
        unit_index: u16,
        units_in_frame_total: u16,
        units_in_frame_fec: u16,
        payload: &[u8],
    ) -> Option<AssembledFrame> {
        if units_in_frame_total < units_in_frame_fec {
            self.reset();
            return None;
        }
        let sources = (units_in_frame_total - units_in_frame_fec) as usize;
        if sources == 0 || payload.is_empty() {
            self.reset();
            return None;
        }
        if self
            .last_completed
            .is_some_and(|last| !Self::frame_after(frame_index, last))
        {
            return None;
        }

        if !self.active || self.frame_index != frame_index {
            self.reset();
            self.frame_index = frame_index;
            self.sources = sources;
            self.parity = usize::from(units_in_frame_fec.max(1));
            self.total_units = units_in_frame_total;
            let padding = if (unit_index as usize) < self.sources && payload.len() >= 2 {
                usize::from(be16(payload))
            } else {
                0
            };
            self.unit_size = payload.len() + padding;
            if self.unit_size == 0 {
                self.reset();
                return None;
            }
            self.stride = (self.unit_size + 15) & !15;
            self.buffer = vec![0_u8; self.stride * (self.sources + self.parity)];
            self.unit_sizes = vec![0_usize; self.sources + self.parity];
            self.active = true;
        }

        let index = unit_index as usize;
        if index >= self.sources + self.parity {
            self.reset();
            return None;
        }
        if payload.len() > self.unit_size || self.unit_sizes[index] != 0 {
            return None;
        }
        let offset = self.stride * index;
        self.buffer[offset..offset + payload.len()].copy_from_slice(payload);
        self.unit_sizes[index] = payload.len();
        self.received += 1;

        let all_sources = self.unit_sizes[..self.sources]
            .iter()
            .all(|size| *size != 0);
        let last = index + 1 == usize::from(self.total_units);
        if !all_sources && !last {
            return None;
        }
        if all_sources {
            self.assemble(false)
        } else {
            self.try_fec()
        }
    }

    fn try_fec(&mut self) -> Option<AssembledFrame> {
        let erasures: Vec<usize> = self
            .unit_sizes
            .iter()
            .enumerate()
            .filter_map(|(index, size)| (*size == 0).then_some(index))
            .collect();
        if erasures.len() > self.parity
            || fec::decode(
                &mut self.buffer,
                self.unit_size,
                self.stride,
                self.sources,
                self.parity,
                &erasures,
            )
            .is_err()
        {
            self.failed = true;
            self.reset();
            return None;
        }

        for index in 0..self.sources {
            if self.unit_sizes[index] != 0 {
                continue;
            }
            let offset = self.stride * index;
            let padding = usize::from(be16(&self.buffer[offset..]));
            if padding >= self.unit_size {
                self.failed = true;
                self.reset();
                return None;
            }
            self.unit_sizes[index] = self.unit_size - padding;
        }
        self.assemble(true)
    }

    fn assemble(&mut self, recovered: bool) -> Option<AssembledFrame> {
        let mut data = Vec::new();
        for index in 0..self.sources {
            let size = self.unit_sizes[index];
            if size < 2 {
                self.failed = true;
                self.reset();
                return None;
            }
            let begin = self.stride * index + 2;
            let end = begin + (size - 2);
            if end > self.buffer.len() {
                self.failed = true;
                self.reset();
                return None;
            }
            data.extend_from_slice(&self.buffer[begin..end]);
        }
        let frame_index = self.frame_index;
        let is_keyframe = is_hevc_keyframe(&data);
        let frame = AssembledFrame {
            data,
            recovered,
            is_keyframe,
            units_received: self.received,
            units_expected: self.total_units,
        };
        self.last_completed = Some(frame_index);
        self.reset();
        Some(frame)
    }

    fn frame_after(candidate: u16, reference: u16) -> bool {
        (candidate.wrapping_sub(reference) as i16) > 0
    }
}

/// Unacknowledged Takion data packet kept for retransmission. The datagram
/// is rebuilt with a fresh key position on every resend: the console ignores
/// byte-identical dupes whose key position is already behind its receive
/// window, so identical retransmission can never fill a lost gap.
struct PendingTakionPacket {
    seq: u32,
    channel: u16,
    data: Vec<u8>,
    first: bool,
    last: bool,
    tries: u64,
    last_send: Instant,
}

/// Reliable Takion data send buffer. Every data packet is re-encrypted with a
/// fresh key position and retransmitted until the console's cumulative
/// DATA_ACK passes its sequence. The resend interval backs off from 200 ms to
/// 1 s after 5 tries.
struct TakionSendBuffer {
    packets: Vec<PendingTakionPacket>,
}

impl TakionSendBuffer {
    const CAPACITY: usize = 1024;
    const RESEND_TIMEOUT_FAST: Duration = Duration::from_millis(200);
    const RESEND_TIMEOUT_SLOW: Duration = Duration::from_millis(1000);
    const FAST_TRIES: u64 = 5;
    const MAX_TRIES: u64 = 150;

    fn new() -> Self {
        Self {
            packets: Vec::new(),
        }
    }

    fn push(
        &mut self,
        seq: u32,
        channel: u16,
        data: Vec<u8>,
        first: bool,
        last: bool,
    ) -> Result<(), String> {
        if self.packets.len() >= Self::CAPACITY {
            return Err("Takion send buffer overflow".into());
        }
        if self.packets.iter().any(|packet| packet.seq == seq) {
            return Err("duplicate Takion seq in send buffer".into());
        }
        self.packets.push(PendingTakionPacket {
            seq,
            channel,
            data,
            first,
            last,
            tries: 0,
            last_send: Instant::now(),
        });
        Ok(())
    }

    fn ack(&mut self, cumulative: u32) {
        self.packets
            .retain(|packet| !(packet.seq == cumulative || seq_num_32_lt(packet.seq, cumulative)));
    }

    /// Retransmits timed-out packets. Chiaki gives up after MAX_TRIES by
    /// acking the packet away.
    fn service(&mut self, now: Instant, trace: bool, send: ResendFn) -> Result<(), String> {
        for packet in &mut self.packets {
            let timeout = if packet.tries < Self::FAST_TRIES {
                Self::RESEND_TIMEOUT_FAST
            } else {
                Self::RESEND_TIMEOUT_SLOW
            };
            if now.duration_since(packet.last_send) < timeout {
                continue;
            }
            if packet.tries >= Self::MAX_TRIES {
                if trace {
                    eprintln!(
                        "takion: send buffer giving up on seq {} after {} tries",
                        packet.seq, packet.tries
                    );
                }
                packet.tries = u64::MAX;
                continue;
            }
            if trace {
                eprintln!(
                    "takion: send buffer resend seq {} tries {}",
                    packet.seq, packet.tries
                );
            }
            send(
                packet.seq,
                packet.channel,
                &packet.data,
                packet.first,
                packet.last,
            )?;
            packet.last_send = now;
            packet.tries += 1;
        }
        self.packets.retain(|packet| packet.tries < u64::MAX);
        Ok(())
    }
}

/// Callback used by the send buffer to retransmit one packet.
type ResendFn<'a> = &'a mut dyn FnMut(u32, u16, &[u8], bool, bool) -> Result<(), String>;

/// Encrypts and frames Takion DATA packets; each call consumes a fresh key
/// position, which is what makes a retransmission a new packet on the wire.
struct DataSender<'a> {
    tag: u32,
    crypt: Option<&'a GkCrypt>,
    key_pos_local: &'a AtomicU64,
}

impl DataSender<'_> {
    fn build(&self, seq: u32, channel: u16, data: &[u8], first: bool, last: bool) -> Vec<u8> {
        let mut key_pos = 0;
        if self.crypt.is_some() {
            let advance = data.len() + data.len() % 16;
            key_pos = self
                .key_pos_local
                .fetch_add(advance as u64, Ordering::Relaxed);
        }
        let prefix = if first { 9 } else { 8 };
        let header = MessageHeader {
            tag: self.tag,
            key_pos_low: key_pos as u32,
            chunk_type: ChunkType::Data,
            chunk_flags: if last { 1 } else { 0 },
            payload_size: (prefix + data.len()) as u16,
        };
        let mut datagram = vec![PacketType::Control as u8];
        datagram.extend(encode_message_header(&header));
        datagram.extend(seq.to_be_bytes());
        datagram.extend(channel.to_be_bytes());
        datagram.extend(0_u16.to_be_bytes());
        if first {
            datagram.push(0);
        }
        datagram.extend(data);
        if let Some(crypt) = self.crypt {
            let mut hashed = datagram.clone();
            hashed[9..13].fill(0);
            let mac = crypt.gmac(key_pos, &hashed);
            datagram[5..9].copy_from_slice(&mac);
        }
        datagram
    }
}

/// Wraparound-aware 32-bit sequence comparison (chiaki chiaki_seq_num_32_lt).
fn seq_num_32_lt(a: u32, b: u32) -> bool {
    (a as i32).wrapping_sub(b as i32) < 0
}

/// Counters observed by one console session.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SessionStats {
    /// Total Takion AV datagrams processed.
    pub packets: u64,
    /// Video units received.
    pub video_units: u64,
    /// Access units assembled from video frames.
    pub assembled: u64,
    /// Audio packets received.
    pub audio_packets: u64,
    /// Frames reconstructed from FEC.
    pub fec_recovered: u64,
    /// Frames reported lost.
    pub frames_lost: u64,
    /// Invalid encrypted packets rejected.
    pub invalid_packets: u64,
    /// Control messages received on the Takion channel.
    pub control_rx: u64,
}

/// Connected console session.
pub struct ConsoleSession {
    config: ConsoleConfig,
    rpcrypt: RpCrypt,
    session_id: String,
    udp: Arc<UdpSocket>,
    ctrl: Option<Box<dyn reflet_core::ctrl::CtrlLink>>,
    psn_guard: Option<reflet_psn::psn_session::PsnSessionGuard>,
    /// Stop flag of the PSN push WebSocket pump.
    push_stop: Arc<AtomicBool>,
    /// Pump thread keeping the PSN push WebSocket alive.
    push_pump: Option<JoinHandle<()>>,
    tag_local: u32,
    tag_remote: u32,
    seq_local: u32,
    local_crypt: Option<Arc<GkCrypt>>,
    remote_crypt: Option<GkCrypt>,
    remote_key_state: KeyState,
    gmac_buf: Vec<u8>,
    invalid_packets: u64,
    verify_gmac: bool,
    congestion_sent: u64,
    key_pos_local: Arc<AtomicU64>,
    fragments: BTreeMap<u32, Vec<u8>>,
    fragment_last: Option<u32>,
    control: ControlReassembler,
    control_rx: u64,
    control_acked: u64,
    takion_send_buffer: TakionSendBuffer,
    last_takion_resend: Instant,
    /// Video statistics of the current second, taken once for the client
    /// metrics and the trace line.
    last_video_delta: VideoSnapshot,
    /// Window-driven controls (on-screen PS, audio device, controller pick).
    controls: Option<Arc<StreamControls>>,
    /// Audio device commands queued by the window.
    audio_commands: Option<mpsc::Receiver<AudioCommand>>,
    /// On-screen buttons held in the previous loop pass.
    virtual_prev: u32,
    metric_frame_base: u64,
    host_heartbeat_last: Instant,
    heartbeat_reply_pending: bool,
    last_client_heartbeat: Instant,
    /// Last proactive ctrl HEARTBEAT_REP (chiaki RUDP keepalive).
    last_ctrl_rep: Instant,
    /// Session key echoed by the console in BANG (Sony CLIENTINFO handshake).
    bang_session_key: String,
    /// Server settings advertised by the console (SERVERSETTINGS).
    server_settings: Option<ServerSettings>,
    /// Last proactive PERIODICTIMESTAMP (Sony Remote Play app cadence).
    last_periodic_ts: Instant,
    video: Box<dyn VideoDecoder>,
    audio_format: Option<AudioFormat>,
    audio_worker: Option<AudioWorker>,
    assembler: FrameAssembler,
    video_reorder: VideoReorderBuffer,
    /// Last frame index handed to the assembler (frame-level loss tracking).
    video_frame_last: Option<u16>,
    sink: FrameSink,
    video_worker: Option<VideoWorker>,
    video_pts_us: u64,
    feedback: Option<FeedbackUpstream>,
    output_events: VecDeque<ControllerOutput>,
    last_idr_request: Option<Instant>,
    last_packet: Instant,
    handshake_key: Vec<u8>,
    ecdh: Ecdh,
    remote_disconnected: bool,
    trace: bool,
    packets: u64,
    video_units: u64,
    assembled: u64,
    audio_packets: u64,
    fec_recovered: u64,
    frames_lost: u64,
    stats_received: u32,
    stats_lost: u32,
    last_video_packet: Option<u16>,
    last_audio_packet: Option<u16>,
    congestion_at: Instant,
    quality_target_bitrate: u32,
    quality_loss: u64,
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
        let session_id = ctrl_login(&mut ctrl)?;
        eprintln!("console: session id={session_id}");

        let udp = bind_media_socket(&config.host, config.media_port)?;
        udp.set_read_timeout(Some(Duration::from_millis(10)))
            .map_err(|error| format!("cannot configure UDP timeout: {error}"))?;
        let udp = Arc::new(udp);

        let tag_local = (be32(&random_bytes(4)?) & 0x7fff_ffff) | 1;
        let seq_local = be32(&random_bytes(4)?) & 0x7fff_ffff;
        let mut session = Self {
            config,
            rpcrypt,
            session_id,
            udp,
            ctrl: Some(Box::new(ctrl)),
            psn_guard: None,
            push_stop: Arc::new(AtomicBool::new(false)),
            push_pump: None,
            tag_local,
            tag_remote: 0,
            seq_local,
            local_crypt: None,
            remote_crypt: None,
            remote_key_state: KeyState::default(),
            gmac_buf: Vec::new(),
            invalid_packets: 0,
            verify_gmac: std::env::var_os("REFLET_VERIFY_GMAC").is_some(),
            congestion_sent: 0,
            key_pos_local: Arc::new(AtomicU64::new(0)),
            fragments: BTreeMap::new(),
            fragment_last: None,
            control: ControlReassembler::default(),
            control_rx: 0,
            control_acked: 0,
            takion_send_buffer: TakionSendBuffer::new(),
            last_takion_resend: Instant::now(),
            last_video_delta: VideoSnapshot::default(),
            controls: None,
            audio_commands: None,
            virtual_prev: 0,
            metric_frame_base: 0,
            host_heartbeat_last: Instant::now(),
            heartbeat_reply_pending: false,
            last_client_heartbeat: Instant::now(),
            last_ctrl_rep: Instant::now(),
            bang_session_key: String::new(),
            server_settings: None,
            last_periodic_ts: Instant::now(),
            video: new_decoder(),
            audio_format: None,
            audio_worker: None,
            assembler: FrameAssembler::default(),
            video_reorder: VideoReorderBuffer::new(),
            video_frame_last: None,
            sink,
            video_worker: None,
            video_pts_us: 0,
            feedback: None,
            output_events: VecDeque::new(),
            last_idr_request: None,
            last_packet: Instant::now(),
            handshake_key: random_bytes(16)?,
            ecdh: Ecdh::generate().map_err(|error| format!("ECDH failed: {error:?}"))?,
            remote_disconnected: false,
            trace: std::env::var("REFLET_STREAM_TRACE").is_ok(),
            packets: 0,
            video_units: 0,
            assembled: 0,
            audio_packets: 0,
            fec_recovered: 0,
            frames_lost: 0,
            stats_received: 0,
            stats_lost: 0,
            last_video_packet: None,
            last_audio_packet: None,
            congestion_at: Instant::now(),
            quality_target_bitrate: 0,
            quality_loss: 0,
            first_frame_logged: false,
        };
        session.handshake()?;
        Ok(session)
    }

    fn start_takion_session(&mut self) {
        let mut tag = [0_u8; 4];
        let _ = getrandom::fill(&mut tag);
        self.tag_local = (be32(&tag) & 0x7fff_ffff) | 1;
        let mut seq = [0_u8; 4];
        let _ = getrandom::fill(&mut seq);
        self.seq_local = be32(&seq) & 0x7fff_ffff;
        self.tag_remote = 0;
        self.control.reset();
        self.takion_send_buffer = TakionSendBuffer::new();
    }

    fn negotiate_takion_version(&mut self) -> Result<(), String> {
        // PS5 stream sessions negotiate version 12 (chiaki: protocol_version =
        // target is PS5 ? 12 : 9). The v9 path is the PS4-era session
        // whose watchdog rejects v12-shaped feedback (0x1c bytes).
        let request = reflet_core::messages::encode_takion_protocol_request(&[12]);
        self.send_data(1, &request, true, true)?;
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            match self.recv_data_message(0xffff, true) {
                Ok(payload) => {
                    if let Some(version) =
                        reflet_core::messages::decode_takion_protocol_ack(&payload)
                    {
                        eprintln!("console: Takion version={version}");
                        return Ok(());
                    }
                }
                Err(error) if error.contains("timed out") => {}
                Err(error) => return Err(error),
            }
        }
        Err("Takion protocol ack timed out".into())
    }

    /// Runs the senkusha negotiation on the current crypt-off Takion session
    /// (chiaki senkusha.c): BIG/BANG, echo RTT test, MTU in/out tests and the
    /// session disconnect, before the stream connection starts.
    fn run_senkusha(&mut self) -> Result<(), String> {
        static SENKUSHA_BIG: [u8; 12] = [
            0x08, 0x00, 0x12, 0x08, 0x08, 0x09, 0x12, 0x00, 0x1a, 0x00, 0x22, 0x00,
        ];
        eprintln!("senkusha: BIG");
        self.send_data(1, &SENKUSHA_BIG, true, true)?;
        self.read_bang(false)?;

        let expect = Duration::from_secs(5);
        let seq = self.seq_local;
        eprintln!("senkusha: echo on");
        self.send_data(8, &encode_senkusha_echo_command(true), true, true)?;
        self.wait_senkusha_data_ack(seq, expect)?;

        let mut rtt_acc = 0_u64;
        let mut pongs = 0_u64;
        for ping_index in 0..10_u16 {
            let tag = self.senkusha_random_tag()?;
            let packet = format_v7_av_ping(0, ping_index, tag, 0x224);
            let start = Instant::now();
            self.udp
                .send(&packet)
                .map_err(|error| format!("senkusha ping send failed: {error}"))?;
            if self
                .wait_senkusha_pong(tag, 0, ping_index, Duration::from_millis(1000))?
                .is_some()
            {
                rtt_acc += start.elapsed().as_micros() as u64;
                pongs += 1;
            }
        }
        if pongs == 0 {
            return Err("senkusha: no pong received".into());
        }
        let rtt_us = rtt_acc / pongs;
        eprintln!("senkusha: rtt {rtt_us} us");

        let seq = self.seq_local;
        self.send_data(8, &encode_senkusha_echo_command(false), true, true)?;
        self.wait_senkusha_data_ack(seq, expect)?;

        let mtu_timeout = ((rtt_us * 5) / 1000).clamp(5, 500);
        let mtu_in = self.senkusha_mtu_in_test(mtu_timeout)?;
        eprintln!("senkusha: mtu_in {mtu_in}");
        let mtu_out = self.senkusha_mtu_out_test(mtu_in, mtu_timeout)?;
        eprintln!("senkusha: mtu_out {mtu_out}");

        eprintln!("senkusha: disconnecting");
        self.send_data(1, &encode_disconnect("Client Disconnecting"), true, true)?;
        Ok(())
    }

    fn senkusha_random_tag(&self) -> Result<u32, String> {
        let bytes = random_bytes(4)?;
        Ok(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    /// Waits for the Takion DATA_ACK of one of our senkusha messages.
    fn wait_senkusha_data_ack(&mut self, seq: u32, timeout: Duration) -> Result<(), String> {
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let Some(datagram) = self.recv_datagram(left)? else {
                return Err("senkusha: data ack timed out".into());
            };
            if datagram.len() < 1 + MESSAGE_HEADER_SIZE + 4 {
                continue;
            }
            if datagram[0] & 0x0f != PacketType::Control as u8 {
                continue;
            }
            let Some(header) = decode_message_header(&datagram[1..]) else {
                continue;
            };
            if header.chunk_type != ChunkType::DataAck {
                continue;
            }
            let acked = be32(&datagram[1 + MESSAGE_HEADER_SIZE..]);
            if acked == seq {
                return Ok(());
            }
        }
    }

    /// Waits for the console to echo one senkusha ping back.
    fn wait_senkusha_pong(
        &mut self,
        tag: u32,
        frame_index: u16,
        unit_index: u16,
        timeout: Duration,
    ) -> Result<Option<AvPingHeader>, String> {
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let Some(datagram) = self.recv_datagram(left)? else {
                return Ok(None);
            };
            let Some(header) = parse_v7_av_ping_header(&datagram) else {
                continue;
            };
            if !header.is_video
                && header.frame_index == frame_index
                && header.unit_index == unit_index
                && header.tag == tag
            {
                return Ok(Some(header));
            }
        }
    }

    /// Waits for an echoed video packet carrying the given frame index (the
    /// MTU in test response).
    fn wait_senkusha_video_frame(
        &mut self,
        frame_index: u16,
        timeout: Duration,
    ) -> Result<bool, String> {
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let Some(datagram) = self.recv_datagram(left)? else {
                return Ok(false);
            };
            let Some(header) = parse_v7_av_ping_header(&datagram) else {
                continue;
            };
            if header.is_video && header.frame_index == frame_index {
                return Ok(true);
            }
        }
    }

    /// Reads one complete senkusha protobuf message (single Data fragment).
    fn recv_senkusha_message(&mut self, timeout: Duration) -> Result<Option<Vec<u8>>, String> {
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let Some(datagram) = self.recv_datagram(left)? else {
                return Ok(None);
            };
            if datagram.len() < 1 + MESSAGE_HEADER_SIZE + 9 {
                continue;
            }
            if datagram[0] & 0x0f != PacketType::Control as u8 {
                continue;
            }
            let Some(header) = decode_message_header(&datagram[1..]) else {
                continue;
            };
            if header.chunk_type != ChunkType::Data {
                continue;
            }
            let payload = &datagram[1 + MESSAGE_HEADER_SIZE..];
            if payload.len() < 9 {
                continue;
            }
            return Ok(Some(payload[9..].to_vec()));
        }
    }

    /// Binary MTU search of the inbound path (chiaki senkusha_run_mtu_in_test).
    fn senkusha_mtu_in_test(&mut self, timeout_ms: u64) -> Result<u32, String> {
        let mut min = 576_u32;
        let mut max = 1454_u32;
        let mut cur = max;
        let mut request_id = 0_u32;
        while (max - min) > 1 {
            let mut success = false;
            for _attempt in 0..3 {
                request_id += 1;
                let id = request_id;
                self.send_data(8, &encode_senkusha_mtu_command(id, cur, 1), true, true)?;
                if self.wait_senkusha_video_frame(id as u16, Duration::from_millis(timeout_ms))? {
                    success = true;
                    break;
                }
            }
            if success {
                min = cur;
            } else {
                max = cur;
            }
            cur = min + (max - min) / 2;
        }
        Ok(min)
    }

    /// Binary MTU search of the outbound path (chiaki senkusha_run_mtu_out_test).
    fn senkusha_mtu_out_test(&mut self, mtu_in: u32, timeout_ms: u64) -> Result<u32, String> {
        self.send_data(
            8,
            &encode_senkusha_client_mtu_command(1, true, mtu_in, mtu_in),
            true,
            true,
        )?;
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut console_seen = false;
        while Instant::now() < deadline {
            let left = deadline.saturating_duration_since(Instant::now());
            if let Some(message) = self.recv_senkusha_message(left)? {
                if let Some(command) = decode_senkusha_client_mtu(&message) {
                    if command.id == 1 {
                        console_seen = true;
                        break;
                    }
                }
            }
        }
        if !console_seen {
            return Err("senkusha: client MTU command timeout".into());
        }

        let padding = b"CHIAKI";
        let mut min = 576_u32;
        let mut max = 1454_u32;
        let mut cur = mtu_in;
        while (max - min) > 1 {
            let mut success = false;
            for attempt in 0..3_u32 {
                let tag = self.senkusha_random_tag()?;
                let mut packet = format_v7_av_ping(0, attempt as u16, tag, 0x1a);
                while packet.len() + 0x1c < cur as usize {
                    let index = packet.len() - 0x1a;
                    packet.push(padding[index % padding.len()]);
                }
                self.udp
                    .send(&packet)
                    .map_err(|error| format!("senkusha mtu ping send failed: {error}"))?;
                if self
                    .wait_senkusha_pong(tag, 0, attempt as u16, Duration::from_millis(timeout_ms))?
                    .is_some()
                {
                    success = true;
                    break;
                }
            }
            if success {
                min = cur;
            } else {
                max = cur;
            }
            cur = min + (max - min) / 2;
        }

        let seq = self.seq_local;
        self.send_data(
            8,
            &encode_senkusha_client_mtu_command(2, false, max, mtu_in),
            true,
            true,
        )?;
        self.wait_senkusha_data_ack(seq, Duration::from_secs(5))?;
        Ok(min)
    }

    fn send_heartbeat(&mut self) -> Result<(), String> {
        let message = encode_type_only(reflet_core::messages::PAYLOAD_HEARTBEAT);
        self.send_data(1, &message, true, true)?;
        Ok(())
    }

    /// Installs the window-driven controls before the stream starts.
    pub fn set_controls(
        &mut self,
        controls: Arc<StreamControls>,
        audio_commands: mpsc::Receiver<AudioCommand>,
    ) {
        self.controls = Some(controls);
        self.audio_commands = Some(audio_commands);
    }

    fn send_microphone_enable(&mut self) -> Result<(), String> {
        static AUDIO_HEADER: [u8; 14] = [
            0x01, 0x10, 0x00, 0x00, 0xbb, 0x80, 0x00, 0x00, 0x01, 0xe0, 0x00, 0x00, 0x00, 0x01,
        ];
        let info = StreamInfo {
            resolutions: Vec::new(),
            audio_header: AUDIO_HEADER.to_vec(),
            congestion_control_interval: 0,
            ..Default::default()
        };
        let message = encode_stream_info(&info);
        self.send_data(1, &message, true, true)?;
        Ok(())
    }

    /// Connects through the PSN CTRL/DATA channels using already registered keys.
    pub fn connect_psn(
        mut config: ConsoleConfig,
        sink: FrameSink,
        mut psn: reflet_psn::psn_session::PsnSession,
    ) -> Result<Self, String> {
        config.host = psn.console_ip().to_string();
        config.control_port = psn.ctrl_port();
        eprintln!("psn-connect: registering console in this session");
        let host = psn.register_default()?;
        if let Err(error) = crate::psn::save_registration(&host, &config.host) {
            eprintln!("psn-connect: cannot save the registration: {error}");
        }
        config.regist_key = host.rp_regist_key.clone();
        config.rp_key = host.rp_key.clone();
        if config.regist_key.len() != 16 || config.rp_key.len() != 16 {
            return Err("PSN registration returned invalid keys".into());
        }
        eprintln!(
            "psn-connect: init {}:{} (regist key {} bytes)",
            config.host,
            config.control_port,
            config.regist_key.len()
        );
        let response = psn.http_request(init_request_psn(&config).as_bytes())?;
        let head = parse_response_head(&response)
            .ok_or_else(|| "malformed PSN session init response".to_string())?;
        if head.status != 200 {
            return Err(format!(
                "PSN session init returned HTTP {} ({})",
                head.status,
                head.header("RP-Application-Reason").unwrap_or("no reason")
            ));
        }
        let nonce = base64_decode(
            head.header("RP-Nonce")
                .ok_or_else(|| "PSN session init has no RP-Nonce".to_string())?,
        );
        if nonce.len() != 16 {
            return Err("PSN RP-Nonce is not 16 bytes".into());
        }
        let rpcrypt = RpCrypt::auth(&nonce, &config.rp_key)
            .ok_or_else(|| "PSN RpCrypt auth failed".to_string())?;

        let mut counter = 0;
        let request = ctrl_request(&config, &rpcrypt, &mut counter);
        let response = psn.http_request(request.as_bytes())?;
        let head = parse_response_head(&response)
            .ok_or_else(|| "malformed PSN CTRL HTTP response".to_string())?;
        if head.status != 200 {
            return Err(format!(
                "PSN CTRL returned HTTP {} ({})",
                head.status,
                head.header("RP-Application-Reason").unwrap_or("no reason")
            ));
        }
        let mut ctrl: Box<dyn reflet_core::ctrl::CtrlLink> =
            Box::new(psn.make_ctrl_link(rpcrypt.clone(), counter + 1));
        ctrl_login_psn(&mut *ctrl)?;
        eprintln!("psn-connect: CTRL logged in, punching DATA");
        let data = psn.punch_data()?;
        let udp = data.socket.into_std();
        let socket_ref = socket2::SockRef::from(&udp);
        let _ = socket_ref.set_recv_buffer_size(8 * 1024 * 1024);
        let _ = socket_ref.set_send_buffer_size(1024 * 1024);
        udp.set_read_timeout(Some(Duration::from_millis(10)))
            .map_err(|error| format!("cannot configure PSN DATA timeout: {error}"))?;
        let udp = Arc::new(udp);
        eprintln!(
            "psn-connect: DATA punched {}:{}",
            data.peer_address, data.peer_port
        );
        let session_id = wait_ctrl_session_id(&mut *ctrl)?;
        eprintln!("psn-connect: session id={session_id}");

        let tag_local = (be32(&random_bytes(4)?) & 0x7fff_ffff) | 1;
        let seq_local = be32(&random_bytes(4)?) & 0x7fff_ffff;
        let mut session = Self {
            config,
            rpcrypt,
            session_id,
            udp,
            ctrl: Some(ctrl),
            psn_guard: None,
            push_stop: Arc::new(AtomicBool::new(false)),
            push_pump: None,
            tag_local,
            tag_remote: 0,
            seq_local,
            local_crypt: None,
            remote_crypt: None,
            remote_key_state: KeyState::default(),
            gmac_buf: Vec::new(),
            invalid_packets: 0,
            verify_gmac: std::env::var_os("REFLET_VERIFY_GMAC").is_some(),
            congestion_sent: 0,
            key_pos_local: Arc::new(AtomicU64::new(0)),
            fragments: BTreeMap::new(),
            fragment_last: None,
            control: ControlReassembler::default(),
            control_rx: 0,
            control_acked: 0,
            takion_send_buffer: TakionSendBuffer::new(),
            last_takion_resend: Instant::now(),
            last_video_delta: VideoSnapshot::default(),
            controls: None,
            audio_commands: None,
            virtual_prev: 0,
            metric_frame_base: 0,
            host_heartbeat_last: Instant::now(),
            heartbeat_reply_pending: false,
            last_client_heartbeat: Instant::now(),
            last_ctrl_rep: Instant::now(),
            bang_session_key: String::new(),
            server_settings: None,
            last_periodic_ts: Instant::now(),
            video: new_decoder(),
            audio_format: None,
            audio_worker: None,
            assembler: FrameAssembler::default(),
            video_reorder: VideoReorderBuffer::new(),
            video_frame_last: None,
            sink,
            video_worker: None,
            video_pts_us: 0,
            feedback: None,
            output_events: VecDeque::new(),
            last_idr_request: None,
            last_packet: Instant::now(),
            handshake_key: random_bytes(16)?,
            ecdh: Ecdh::generate().map_err(|error| format!("ECDH failed: {error:?}"))?,
            remote_disconnected: false,
            trace: std::env::var("REFLET_STREAM_TRACE").is_ok(),
            packets: 0,
            video_units: 0,
            assembled: 0,
            audio_packets: 0,
            fec_recovered: 0,
            frames_lost: 0,
            stats_received: 0,
            stats_lost: 0,
            last_video_packet: None,
            last_audio_packet: None,
            congestion_at: Instant::now(),
            quality_target_bitrate: 0,
            quality_loss: 0,
            first_frame_logged: false,
        };
        eprintln!("psn-connect: senkusha Takion");
        session.takion_handshake()?;
        session.negotiate_takion_version()?;
        session.run_senkusha()?;
        eprintln!("psn-connect: switching to stream");
        psn.switch_to_stream()?;
        session.start_takion_session();
        session.handshake()?;
        session.send_microphone_enable()?;
        // the feedback thread sends the initial neutral state on startup
        let push_context = psn.push_context();
        let push_websocket = psn.take_websocket();
        session.psn_guard = Some(psn.into_guard());
        if let Some(websocket) = push_websocket {
            session.start_push_pump(websocket, push_context);
        }
        eprintln!("psn-connect: microphone and initial feedback sent");
        eprintln!("psn-connect: connected");
        Ok(session)
    }

    /// Starts the thread that keeps the PSN push WebSocket alive for the whole
    /// session: the push service drops idle websockets and the PSN session
    /// membership lives on this connection.
    fn start_push_pump(
        &mut self,
        websocket: reflet_psn::websocket::PsnWebSocket,
        context: reflet_psn::remote_play::PushContext,
    ) {
        self.push_stop.store(false, Ordering::Relaxed);
        let stop = Arc::clone(&self.push_stop);
        self.push_pump = Some(
            std::thread::Builder::new()
                .name("reflet-psn-push".into())
                .spawn(move || pump_psn_push(websocket, stop, context))
                .expect("PSN push pump thread"),
        );
    }

    /// Console address.
    pub fn host(&self) -> &str {
        &self.config.host
    }

    /// Session id returned by the console.
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// Snapshot of the session counters, useful for diagnostics and tests.
    pub fn stats(&self) -> SessionStats {
        SessionStats {
            packets: self.packets,
            video_units: self.video_units,
            assembled: self.assembled,
            audio_packets: self.audio_packets,
            fec_recovered: self.fec_recovered,
            frames_lost: self.frames_lost,
            invalid_packets: self.invalid_packets,
            control_rx: self.control_rx,
        }
    }

    fn handshake(&mut self) -> Result<(), String> {
        eprintln!("console: Takion handshake");
        self.takion_handshake()?;
        eprintln!("console: sending BIG");
        self.send_big()?;
        eprintln!("console: reading BANG");
        self.read_bang(true)?;
        eprintln!("console: controller connection");
        let controller = encode_controller_connection(0, true, 6);
        self.send_data(1, &controller, true, true)?;
        eprintln!("console: reading STREAMINFO");
        self.read_stream_info()?;
        eprintln!("console: sending STREAMINFO ack");
        let ack = encode_type_only(PAYLOAD_STREAM_INFO_ACK);
        self.send_data(9, &ack, true, true)?;
        // Sony Remote Play app handshake: report the crypto state to the
        // console right after the stream info ack.
        let client_info = ClientInfoMessage {
            session_key: self.bang_session_key.clone(),
            gcm_tag: 0,
            key_pos: 0,
        };
        if std::env::var_os("REFLET_SONY_EXTRAS").is_some() {
            self.send_data(1, &encode_client_info(&client_info), true, true)?;
            eprintln!("console: CLIENTINFO sent");
        }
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
        let seq = self.seq_local;
        self.seq_local = self.seq_local.wrapping_add(1);
        self.send_data_seq(seq, channel, data, first, last)
    }

    fn send_data_seq(
        &mut self,
        seq: u32,
        channel: u16,
        data: &[u8],
        first: bool,
        last: bool,
    ) -> Result<(), String> {
        let datagram = DataSender {
            tag: self.tag_remote,
            crypt: self.local_crypt.as_deref(),
            key_pos_local: &self.key_pos_local,
        }
        .build(seq, channel, data, first, last);
        self.udp
            .send(&datagram)
            .map(|_| ())
            .map_err(|error| format!("UDP send failed: {error}"))?;
        self.takion_send_buffer
            .push(seq, channel, data.to_vec(), first, last)
    }

    /// Sends only a cumulative DATA_ACK. Out-of-order fragments are held until
    /// the gap is filled, so the cumulative sequence is the safe acknowledgement.
    fn send_data_ack(&mut self, seq: u32) -> Result<(), String> {
        let mut key_pos = 0;
        if self.local_crypt.is_some() {
            let packet_size = 1 + MESSAGE_HEADER_SIZE + 0xc;
            let advance = packet_size as u64 + (packet_size % 16) as u64;
            key_pos = self.key_pos_local.fetch_add(advance, Ordering::Relaxed);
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
                self.last_packet = Instant::now();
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
            if header.chunk_type != ChunkType::Data {
                continue;
            }
            let end = MESSAGE_HEADER_SIZE + header.payload_size as usize;
            if end > message.len() {
                continue;
            }
            let payload = &message[MESSAGE_HEADER_SIZE..end];
            if payload.len() < 8 {
                continue;
            }
            let channel = be16(&payload[4..]);
            if channel_filter != 0xffff && channel != channel_filter {
                continue;
            }
            let seq = be32(payload);
            self.fragments.insert(seq, payload[8..].to_vec());
            if header.chunk_flags & 1 != 0 {
                self.fragment_last = Some(seq);
            }
            if self.fragments.len() > 64 {
                self.fragments.clear();
                self.fragment_last = None;
                continue;
            }
            let Some(last_seq) = self.fragment_last else {
                continue;
            };
            if !self.fragments.contains_key(&last_seq) {
                continue;
            }
            let first_seq = *self
                .fragments
                .keys()
                .next()
                .ok_or_else(|| "empty control fragment".to_string())?;
            let mut expected = first_seq;
            let mut gap = false;
            for &fragment_seq in self.fragments.keys() {
                if fragment_seq != expected {
                    gap = true;
                    break;
                }
                expected = fragment_seq.wrapping_add(1);
            }
            if gap {
                continue;
            }
            let mut data = Vec::new();
            for (&fragment_seq, fragment) in &self.fragments {
                // The first fragment carries one extra header byte.
                let skip = usize::from(fragment_seq == first_seq);
                if fragment.len() < skip {
                    continue;
                }
                data.extend_from_slice(&fragment[skip..]);
            }
            self.fragments.clear();
            self.fragment_last = None;
            if ack {
                self.send_data_ack(last_seq)?;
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

    fn read_bang(&mut self, establish_crypto: bool) -> Result<(), String> {
        let payload = self.recv_data_message(0xffff, true)?;
        let bang = decode_bang(&payload).ok_or_else(|| "BANG rejected or malformed".to_string())?;
        eprintln!(
            "console: BANG server={} token={} key_ok={} version_ok={}",
            bang.server_version, bang.token, bang.encrypted_key_accepted, bang.version_accepted
        );
        self.bang_session_key = bang.session_key.clone();
        if !establish_crypto {
            return Ok(());
        }
        if !bang.encrypted_key_accepted {
            return Err("console rejected the encrypted key".to_string());
        }
        let secret = self
            .ecdh
            .derive_secret(&bang.ecdh_pub_key, &self.handshake_key, &bang.ecdh_sig)
            .map_err(|error| format!("ECDH secret failed: {error:?}"))?;
        self.local_crypt = GkCrypt::new(2, &self.handshake_key, &secret).map(Arc::new);
        self.remote_crypt = GkCrypt::new(3, &self.handshake_key, &secret);
        if self.local_crypt.is_none() || self.remote_crypt.is_none() {
            return Err("session key derivation failed".to_string());
        }
        self.key_pos_local.store(0, Ordering::Relaxed);
        // Feedback leaves on its own thread: a slow or blocked feedback send
        // must never stall the AV drain, the control heartbeats or the
        // presentation (chiaki sends feedback from a dedicated thread).
        if let Some(crypt) = self.local_crypt.clone() {
            if std::env::var_os("REFLET_NO_FEEDBACK").is_none() {
                self.feedback = Some(FeedbackUpstream::start(
                    crypt,
                    Arc::clone(&self.udp),
                    Arc::clone(&self.key_pos_local),
                    self.trace,
                ));
            }
        }
        Ok(())
    }

    fn read_stream_info(&mut self) -> Result<(), String> {
        let mut payload = Vec::new();
        for _ in 0..32 {
            payload = self.recv_data_message(0xffff, true)?;
            let mut reader = reflet_core::protobuf::ProtoReader::new(&payload);
            let mut message_type = 0;
            while let Some(field) = reader.next_field() {
                if field.number == 1 && field.wire == 0 {
                    message_type = field.varint as u32;
                    break;
                }
            }
            if message_type == PAYLOAD_STREAM_INFO {
                break;
            }
            eprintln!("console: ignoring control message type {message_type} before STREAMINFO");
        }
        let preview = &payload[..payload.len().min(48)];
        eprintln!(
            "console: STREAMINFO payload len={} hex={:02x?}",
            payload.len(),
            preview
        );
        let info =
            decode_stream_info(&payload).ok_or_else(|| "malformed STREAMINFO".to_string())?;
        let Some(resolution) = info.resolutions.first() else {
            return Err("STREAMINFO has no resolution".to_string());
        };
        eprintln!(
            "console: STREAMINFO {}x{} header={} bytes audio_header={} start_timeout={} afk_timeout={} afk_timeout_disconnect={}",
            resolution.width,
            resolution.height,
            resolution.video_header.len(),
            info.audio_header.len(),
            info.start_timeout,
            info.afk_timeout,
            info.afk_timeout_disconnect
        );
        self.video
            .configure(&VideoConfig {
                width: resolution.width,
                height: resolution.height,
                extradata: resolution.video_header.clone(),
            })
            .map_err(|error| format!("video decoder setup failed: {error:?}"))?;
        eprintln!("console: video decoder {}", self.video.name());
        let format = parse_audio_header(&info.audio_header);
        self.audio_format = Some(format);
        Ok(())
    }

    /// Runs the AV loop until `stop` is set or the console disconnects.
    pub fn run(&mut self, stop: &AtomicBool) -> Result<(), String> {
        self.run_with_levels(stop, AudioLevels::default())
    }

    /// Runs the AV loop with shared audio levels.
    pub fn run_with_levels(
        &mut self,
        stop: &AtomicBool,
        levels: AudioLevels,
    ) -> Result<(), String> {
        let mut last_state = ControllerState::default();
        let mut last_pushed_state = ControllerState::default();
        match self.audio_format {
            Some(format) => {
                match AudioWorker::start(
                    format,
                    levels,
                    f32::from(self.config.volume) / 100.0,
                    self.config.muted,
                    self.audio_commands.take(),
                ) {
                    Ok(worker) => self.audio_worker = Some(worker),
                    Err(error) => eprintln!("console: audio output unavailable: {error}"),
                }
            }
            None => eprintln!("console: audio stream was not negotiated"),
        }
        eprintln!(
            "console: requested {}x{} @ {} fps, HDR={}, {} kbps",
            self.config.mode.width,
            self.config.mode.height,
            self.config.mode.fps,
            self.config.mode.hdr,
            self.config.mode.max_bitrate_kbps
        );
        let mut stats_at = Instant::now();
        let fake_input = std::env::var("REFLET_FAKE_INPUT")
            .ok()
            .and_then(|value| parse_fake_input(&value));
        let stream_started = Instant::now();
        let mut input = SessionInput::new(
            self.controls
                .as_ref()
                .map(|controls| controls.input.clone()),
        );
        if let Some(pad) = &input {
            eprintln!(
                "console: controller {}",
                pad.active_name().unwrap_or_else(|| "none".into())
            );
        } else {
            eprintln!("console: no controller backend");
        }
        if let Some(mut previous) = self.video_worker.take() {
            previous.close_and_join();
        }
        let decoder = std::mem::replace(&mut self.video, Box::new(NullDecoder));
        self.video_worker = Some(VideoWorker::start(decoder, self.sink.clone(), self.trace));
        let _ = self.udp.set_read_timeout(Some(Duration::from_millis(1)));
        let mut recv_buf = vec![0_u8; 64 * 1024];
        let mut payload_buf = Vec::with_capacity(64 * 1024);
        let mut idle_warned = false;
        while !stop.load(Ordering::Relaxed) {
            if self.ctrl.is_some() {
                self.poll_psn_ctrl()?;
            }
            // Bound the AV drain so control ACKs, heartbeats and feedback
            // pushes always get a turn: an inbound burst must never starve the
            // outbound paths the console times out on.
            for _ in 0..64 {
                match self.udp.recv(&mut recv_buf) {
                    Ok(size) => {
                        self.last_packet = Instant::now();
                        self.handle_datagram(&recv_buf[..size], &mut payload_buf)?;
                    }
                    Err(error)
                        if matches!(
                            error.kind(),
                            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                        ) =>
                    {
                        break;
                    }
                    Err(error) => return Err(format!("UDP receive failed: {error}")),
                }
            }
            self.service_control(Instant::now())?;
            self.drain_video_reorder(false);
            if self.remote_disconnected {
                break;
            }
            let idle = self.last_packet.elapsed();
            if idle >= Duration::from_secs(30) {
                return Err("console stopped sending media for 30 s".to_string());
            }
            if idle >= SESSION_IDLE_TIMEOUT {
                if !idle_warned {
                    eprintln!("console: no media for {idle:?}; keeping the session alive");
                    let _ = self.send_idr_request();
                    idle_warned = true;
                }
            } else {
                idle_warned = false;
            }
            if self
                .video_worker
                .as_ref()
                .is_some_and(VideoWorker::take_idr_request)
            {
                if let Err(error) = self.send_idr_request() {
                    eprintln!("console: IDR request failed: {error}");
                }
            }
            while let Some(event) = self.output_events.pop_front() {
                if let Some(input) = &mut input {
                    input.apply_output(event);
                }
            }

            let states = input
                .as_mut()
                .map(SessionInput::take_states)
                .unwrap_or_default();
            let mut state = last_state;
            for next in states {
                if feedback::input_changed(&next, &state) || next.touch != state.touch {
                    if self.trace {
                        eprintln!("controller: {next:?}");
                    }
                    if let Some(upstream) = &self.feedback {
                        upstream.push_events(feedback::diff_buttons(&state, &next));
                    }
                    state = next;
                }
            }
            if let Some(controls) = &self.controls {
                let held = controls.buttons.poll(Instant::now());
                if held != self.virtual_prev {
                    let previous = ControllerState {
                        buttons: self.virtual_prev,
                        ..ControllerState::default()
                    };
                    let current = ControllerState {
                        buttons: held,
                        ..ControllerState::default()
                    };
                    if let Some(upstream) = &self.feedback {
                        upstream.push_events(feedback::diff_buttons(&previous, &current));
                    }
                    self.virtual_prev = held;
                }
            }
            if let Some((press_ms, release_ms)) = fake_input {
                let elapsed = stream_started.elapsed().as_millis() as u64;
                let active = match release_ms {
                    // One-shot window [press_ms, release_ms).
                    Some(release) => elapsed >= press_ms && elapsed < release,
                    // Periodic pulse: press_ms is the period and the button is
                    // held for the first 500 ms of each period. This feeds the
                    // console's AFK detector without a human on the pad.
                    None => elapsed % press_ms.max(1) < 500,
                };
                let mut fake = state;
                if active {
                    fake.buttons |= feedback::DPAD_DOWN;
                } else {
                    fake.buttons &= !feedback::DPAD_DOWN;
                }
                if feedback::input_changed(&fake, &state) {
                    if let Some(upstream) = &self.feedback {
                        upstream.push_events(feedback::diff_buttons(&state, &fake));
                    }
                    state = fake;
                }
            }
            last_state = state;
            let current = last_state;
            if feedback::input_changed(&current, &last_pushed_state) {
                if let Some(upstream) = &self.feedback {
                    upstream.push_state(current);
                }
                last_pushed_state = current;
            }
            if self.congestion_at.elapsed() >= Duration::from_millis(200) {
                if let Err(error) = self.send_congestion() {
                    eprintln!("console: congestion send failed: {error}");
                }
            }
            if stats_at.elapsed() >= Duration::from_secs(1) {
                let counters = self
                    .feedback
                    .as_ref()
                    .map(FeedbackUpstream::counters)
                    .unwrap_or_default();
                let hid_reports = input.as_ref().map(SessionInput::report_count).unwrap_or(0);
                let hid_ignored = input
                    .as_ref()
                    .map(SessionInput::ignored_report_count)
                    .unwrap_or(0);
                eprintln!(
                    "feedback: state={} hist={} tails={} qdrops={} pdrops={} err={} send_max_us={} key_pos={} hid_reports={} hid_ignored={}",
                    counters.state_sent,
                    counters.history_packets,
                    counters.tails,
                    counters.queue_drops,
                    counters.pending_drops,
                    counters.send_errors,
                    counters.send_max_us,
                    self.key_pos_local.load(Ordering::Relaxed),
                    hid_reports,
                    hid_ignored,
                );
            }
            if self.trace && stats_at.elapsed() >= Duration::from_secs(1) {
                let seconds = stats_at.elapsed().as_secs_f64();
                let video = self
                    .video_worker
                    .as_ref()
                    .map(VideoWorker::take_delta)
                    .unwrap_or_default();
                self.last_video_delta = video;
                let audio = self
                    .audio_worker
                    .as_ref()
                    .map(AudioWorker::snapshot)
                    .unwrap_or_default();
                eprintln!(
                    "stream: {:.0} pkt/s, {:.0} units/s, {:.1} au/s, decoded={}, empty={}, dropped={}, errors={}, skipped_idr={}, queue={}, {:.0} audio/s, decode={} ms/s, fec_rec={}, lost={}, invalid={}, audio_q={}..{} ms, underruns={}, audio_fec={}, plc={}, adrop={}, atrim={}, ctrl={}/{} cong={}",
                    self.packets as f64 / seconds,
                    self.video_units as f64 / seconds,
                    self.assembled as f64 / seconds,
                    video.decoded,
                    video.empty,
                    video.dropped,
                    video.errors,
                    video.skipped_waiting_idr,
                    video.queue_depth,
                    self.audio_packets as f64 / seconds,
                    video.decode_micros / 1000,
                    self.fec_recovered,
                    self.frames_lost,
                    self.invalid_packets,
                    audio.queued_min_ms,
                    audio.queued_max_ms,
                    audio.underruns,
                    audio.fec_recovered,
                    audio.plc_frames,
                    audio.dropped,
                    audio.trimmed,
                    self.control_rx,
                    self.control_acked,
                    self.congestion_sent,
                );
                self.packets = 0;
                self.video_units = 0;
                self.assembled = 0;
                self.audio_packets = 0;
                self.fec_recovered = 0;
                self.frames_lost = 0;
                self.invalid_packets = 0;
                stats_at = Instant::now();
            }
        }
        if let Some(mut worker) = self.video_worker.take() {
            worker.close_and_join();
        }
        let _ = self.send_disconnect();
        Ok(())
    }

    fn poll_psn_ctrl(&mut self) -> Result<(), String> {
        let Some(ctrl) = self.ctrl.as_mut() else {
            return Ok(());
        };
        // chiaki sends a ctrl HEARTBEAT_REP every 4950 ms on the RUDP path
        // (CTRL_RUDP_HEARTBEAT_REP_INTERVAL_MS): the console's liveness
        // watchdog expects it, replies to its requests alone are not enough.
        if self.last_ctrl_rep.elapsed() >= CTRL_HEARTBEAT_REP_INTERVAL {
            ctrl.send(CTRL_HEARTBEAT_REPLY, &[])?;
            self.last_ctrl_rep = Instant::now();
        }
        match ctrl.recv(Duration::from_millis(1)) {
            Ok(message) => match message.message_type {
                CTRL_HEARTBEAT_REQUEST => {
                    ctrl.send(CTRL_HEARTBEAT_REPLY, &[])?;
                    // chiaki anchors the proactive rep interval on the request
                    // (heartbeat_rep_last_ms): no proactive rep is sent before
                    // the console has asked for one.
                    self.last_ctrl_rep = Instant::now();
                }
                CTRL_LOGIN_PIN_REQUEST => {
                    return Err(
                        "PIN authentication is disabled; pair the console through PSN.".to_string(),
                    );
                }
                CTRL_SESSION_ID => {
                    self.session_id = apply_session_id(ctrl.as_mut(), &message.payload)?;
                }
                CTRL_CHALLENGE_REQUEST => {
                    // Asobi parses and validates the challenge (kind < 4) but
                    // sends no reply for the 8-byte form; chiaki ignores unknown
                    // ctrl types. Trace only.
                    if self.trace {
                        eprintln!(
                            "control: challenge 0x41 ({} bytes) observed, no reply (Asobi behavior)",
                            message.payload.len()
                        );
                    }
                }
                CTRL_LOGIN => {}
                _ => {
                    if self.trace {
                        eprintln!(
                            "control: unknown psn ctrl type={:#06x} payload={:02x?}",
                            message.message_type, message.payload
                        );
                    }
                }
            },
            Err(error) if error.contains("timed out") => {}
            Err(error) => return Err(error),
        }
        Ok(())
    }

    fn handle_datagram(
        &mut self,
        datagram: &[u8],
        payload_buf: &mut Vec<u8>,
    ) -> Result<(), String> {
        let Some(packet_type) = datagram
            .first()
            .and_then(|byte| PacketType::from_base(*byte))
        else {
            return Ok(());
        };
        if packet_type == PacketType::Control {
            self.handle_control(datagram)?;
            return Ok(());
        }
        if packet_type != PacketType::Video && packet_type != PacketType::Audio {
            return Ok(());
        }
        let verified_key_pos = if let Some(crypt) = &self.remote_crypt {
            if datagram.len() < 18 {
                return Ok(());
            }
            let key_pos = self.remote_key_state.request_pos(be32(&datagram[14..18]));
            if self.verify_gmac {
                let mut buffer = std::mem::take(&mut self.gmac_buf);
                buffer.clear();
                buffer.extend_from_slice(datagram);
                buffer[10..14].fill(0);
                let mac = crypt.gmac(key_pos, &buffer);
                self.gmac_buf = buffer;
                if mac.as_slice() != &datagram[10..14] {
                    self.invalid_packets += 1;
                    return Ok(());
                }
            }
            self.remote_key_state.commit(key_pos);
            Some(key_pos)
        } else {
            None
        };
        let Some(packet) = parse_av_packet(datagram, true) else {
            return Ok(());
        };
        self.packets += 1;
        self.note_packet(packet.is_video, packet.packet_index);
        payload_buf.clear();
        payload_buf.extend_from_slice(packet.payload);
        if let (Some(crypt), Some(key_pos)) = (&self.remote_crypt, verified_key_pos) {
            crypt.crypt(key_pos + 16, payload_buf.as_mut_slice());
        }
        let payload = payload_buf.as_slice();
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
            let overflow = self.video_reorder.insert(
                packet.packet_index,
                PendingVideoPacket {
                    frame_index: packet.frame_index,
                    unit_index: packet.unit_index,
                    units_in_frame_total: packet.units_in_frame_total,
                    units_in_frame_fec: packet.units_in_frame_fec,
                    payload: payload.to_vec(),
                },
            );
            if overflow {
                self.frames_lost += 1;
                let _ = self.send_idr_request();
            } else {
                self.drain_video_reorder(false);
            }
        } else {
            self.audio_packets += 1;
            if let Some(worker) = &self.audio_worker {
                worker.push(AudioPacket {
                    frame_index: packet.frame_index,
                    units_in_frame_fec: packet.units_in_frame_fec,
                    units_in_frame_total: packet.units_in_frame_total,
                    payload: payload.to_vec(),
                    haptics: packet.is_haptics,
                });
            }
        }
        Ok(())
    }

    fn drain_video_reorder(&mut self, force: bool) {
        let packets = self.video_reorder.drain(force, Instant::now());
        for packet in packets {
            self.process_video_packet(packet);
        }
    }

    fn process_video_packet(&mut self, packet: PendingVideoPacket) {
        // chiaki videoreceiver: a frame gap is reported at the FRAME level so
        // the console marks exactly those frames corrupt and repairs.
        let frame = packet.frame_index;
        if let Some(prev) = self.video_frame_last {
            if frame != prev && frame != prev.wrapping_add(1) {
                let _ = self.send_corrupt_frame(prev.wrapping_add(1), frame.wrapping_sub(1));
                self.frames_lost += 1;
            }
        }
        self.video_frame_last = Some(frame);
        if let Some(assembled) = self.assembler.push_unit(
            packet.frame_index,
            packet.unit_index,
            packet.units_in_frame_total,
            packet.units_in_frame_fec,
            &packet.payload,
        ) {
            self.assembled += 1;
            if assembled.recovered {
                self.fec_recovered += 1;
                if self.trace {
                    eprintln!(
                        "stream: FEC recovered frame={} units={}/{}",
                        packet.frame_index, assembled.units_received, assembled.units_expected
                    );
                }
            }
            if let Some(worker) = &self.video_worker {
                let pts_us = self.video_pts_us;
                let frame_duration = 1_000_000 / u64::from(self.config.mode.fps.max(1));
                self.video_pts_us = self.video_pts_us.saturating_add(frame_duration);
                worker.push(
                    packet.frame_index,
                    assembled.data,
                    assembled.is_keyframe,
                    pts_us,
                );
            }
        }
        if self.assembler.take_failed() {
            self.frames_lost += 1;
            if let Err(error) = self.send_idr_request() {
                eprintln!("console: IDR request failed: {error}");
            }
        }
    }

    fn handle_control(&mut self, datagram: &[u8]) -> Result<(), String> {
        if datagram.len() < 1 + MESSAGE_HEADER_SIZE {
            return Ok(());
        }
        let Some(header) = decode_message_header(&datagram[1..]) else {
            return Ok(());
        };
        match header.chunk_type {
            ChunkType::Data => self.handle_control_data(datagram, header),
            ChunkType::DataAck => self.handle_data_ack(datagram, header),
            ChunkType::Heartbeat => {
                // SCTP path keepalive: echo the heartbeat info back as a
                // HEARTBEAT_ACK so the console's association watchdog stays
                // fed. Asobi's real SCTP stack does this; chiaki's minimal
                // takion subset drops the chunk, which is why it dies on PSN.
                let info = &datagram[1 + MESSAGE_HEADER_SIZE..];
                self.send_raw_chunk(ChunkType::HeartbeatAck, info)?;
                if self.trace {
                    eprintln!("takion: heartbeat chunk acked ({} info bytes)", info.len());
                }
                Ok(())
            }
            ChunkType::HeartbeatAck => {
                if self.trace {
                    eprintln!("takion: heartbeat ack received");
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// Sends a raw Takion chunk without the DATA framing (SCTP HEARTBEAT /
    /// HEARTBEAT_ACK): header + info only, no seq/channel.
    fn send_raw_chunk(&mut self, chunk_type: ChunkType, info: &[u8]) -> Result<(), String> {
        let mut key_pos = 0;
        if self.local_crypt.is_some() {
            let advance = info.len() + info.len() % 16;
            key_pos = self
                .key_pos_local
                .fetch_add(advance as u64, Ordering::Relaxed);
        }
        let header = MessageHeader {
            tag: self.tag_remote,
            key_pos_low: key_pos as u32,
            chunk_type,
            chunk_flags: 0,
            payload_size: info.len() as u16,
        };
        let mut datagram = vec![PacketType::Control as u8];
        datagram.extend(encode_message_header(&header));
        datagram.extend(info);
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

    fn handle_control_data(
        &mut self,
        datagram: &[u8],
        header: MessageHeader,
    ) -> Result<(), String> {
        let end = 1 + MESSAGE_HEADER_SIZE + header.payload_size as usize;
        if end > datagram.len() {
            return Ok(());
        }
        let payload = &datagram[1 + MESSAGE_HEADER_SIZE..end];
        if payload.len() < 9 {
            return Ok(());
        }
        let seq = be32(payload);
        let channel = be16(&payload[4..]);
        let last = header.chunk_flags & 1 != 0;
        let messages = self.control.push(seq, channel, payload[8..].to_vec(), last);
        let mut acknowledged = false;
        for message in messages {
            self.control_rx = self.control_rx.saturating_add(1);
            if self.trace {
                eprintln!(
                    "control: data seq={}..{} channel={} type={} len={}",
                    message.first_seq,
                    message.last_seq,
                    message.channel,
                    message.data_type,
                    message.payload.len()
                );
                if message.data_type == reflet_core::messages::PAYLOAD_BIG as u8 {
                    eprintln!(
                        "control: big payload hex={}",
                        reflet_core::crypto::hex_encode(&message.payload)
                    );
                } else if message.payload.len() > 2 {
                    eprintln!(
                        "control: payload hex={}",
                        reflet_core::crypto::hex_encode(&message.payload)
                    );
                }
            }
            self.handle_control_message(&message)?;
            // Acknowledge the complete message, never the first fragment.
            self.send_data_ack(message.last_seq)?;
            self.control_acked = self.control_acked.saturating_add(1);
            acknowledged = true;
        }
        if !acknowledged {
            // A retransmitted fragment is not dispatched again, but the console
            // still needs the cumulative ACK. Otherwise one lost ACK makes it
            // retransmit the same heartbeat until its send window closes.
            if let Some(last_acked) = self.control.ack_high() {
                self.send_data_ack(last_acked)?;
                self.control_acked = self.control_acked.saturating_add(1);
            }
        }
        Ok(())
    }

    fn handle_control_message(&mut self, message: &ControlMessage) -> Result<(), String> {
        if message.data_type != reflet_core::takion::MessageDataType::Protobuf as u8 {
            self.handle_controller_output(message.data_type, &message.payload);
            return Ok(());
        }
        let mut reader = reflet_core::protobuf::ProtoReader::new(&message.payload);
        let mut message_type = 0;
        let mut inner = None;
        while let Some(field) = reader.next_field() {
            if field.number == 1 && field.wire == 0 {
                message_type = field.varint as u32;
            } else if field.number == 10 && field.wire == 2 {
                inner = Some(field.bytes.to_vec());
            }
        }
        match message_type {
            reflet_core::messages::PAYLOAD_HEARTBEAT => {
                self.host_heartbeat_last = Instant::now();
                self.heartbeat_reply_pending = true;
                if self.trace {
                    eprintln!("control: host heartbeat");
                }
            }
            reflet_core::messages::PAYLOAD_SERVER_SETTINGS => {
                if let Some(settings) = decode_server_settings(&message.payload) {
                    self.server_settings = Some(settings);
                    eprintln!(
                        "console: SERVERSETTINGS idr_period={} send_periodic_timestamp={}",
                        settings.idr_period, settings.send_periodic_timestamp
                    );
                }
            }
            reflet_core::messages::PAYLOAD_DISCONNECT => {
                let mut reason = String::new();
                if let Some(inner) = inner {
                    let mut reader = reflet_core::protobuf::ProtoReader::new(&inner);
                    while let Some(field) = reader.next_field() {
                        if field.number == 1 && field.wire == 2 {
                            reason = String::from_utf8_lossy(field.bytes).into_owned();
                        }
                    }
                }
                eprintln!(
                    "console: remote disconnect: {reason} (control rx={} acked={})",
                    self.control_rx, self.control_acked
                );
                self.remote_disconnected = true;
            }
            reflet_core::messages::PAYLOAD_FPS_CHANGE => {
                if let Some(fps) = reflet_core::messages::decode_fps_change(&message.payload) {
                    self.apply_fps(fps);
                }
            }
            reflet_core::messages::PAYLOAD_CONNECTION_QUALITY => {
                if let Some(inner) = &inner {
                    let mut reader = reflet_core::protobuf::ProtoReader::new(inner);
                    while let Some(field) = reader.next_field() {
                        match (field.number, field.wire) {
                            (1, 0) => self.quality_target_bitrate = field.varint as u32,
                            (6, 0) => self.quality_loss = field.varint,
                            _ => {}
                        }
                    }
                }
                if self.trace {
                    eprintln!(
                        "control: quality target={} kbps loss={}",
                        self.quality_target_bitrate, self.quality_loss
                    );
                }
            }
            reflet_core::messages::PAYLOAD_CORRUPT_FRAME => {
                self.frames_lost += 1;
                if let Err(error) = self.send_idr_request() {
                    eprintln!("console: IDR request failed: {error}");
                }
                if self.trace {
                    eprintln!("control: corrupt frame notification");
                }
            }
            _ => {
                if self.trace {
                    eprintln!(
                        "control: message type={message_type} len={}",
                        message.payload.len()
                    );
                }
            }
        }
        Ok(())
    }

    fn handle_data_ack(&mut self, datagram: &[u8], header: MessageHeader) -> Result<(), String> {
        let end = 1 + MESSAGE_HEADER_SIZE + header.payload_size as usize;
        if end > datagram.len() {
            return Ok(());
        }
        let payload = &datagram[1 + MESSAGE_HEADER_SIZE..end];
        if payload.len() < 0xc {
            return Ok(());
        }
        let seq = be32(payload);
        self.takion_send_buffer.ack(seq);
        let gap_blocks = usize::from(be16(&payload[8..]));
        if payload.len() < 0xc + gap_blocks * 4 {
            return Ok(());
        }
        if self.trace {
            eprintln!("control: data ack seq={seq} gaps={gap_blocks}");
        }
        Ok(())
    }

    fn service_control(&mut self, now: Instant) -> Result<(), String> {
        if now.duration_since(self.last_takion_resend) >= Duration::from_millis(100) {
            self.last_takion_resend = now;
            let udp = &self.udp;
            let trace = self.trace;
            let tag = self.tag_remote;
            let crypt = self.local_crypt.clone();
            let key_pos_local = self.key_pos_local.clone();
            if let Err(error) = self.takion_send_buffer.service(
                now,
                trace,
                &mut |seq, channel, data, first, last| {
                    let datagram = DataSender {
                        tag,
                        crypt: crypt.as_deref(),
                        key_pos_local: &key_pos_local,
                    }
                    .build(seq, channel, data, first, last);
                    udp.send(&datagram)
                        .map(|_| ())
                        .map_err(|error| format!("UDP send failed: {error}"))
                },
            ) {
                if self.trace {
                    eprintln!("takion: send buffer service: {error}");
                }
            }
        }
        // chiaki has no heartbeat-reply path: the console's Takion heartbeats
        // are ignored and only our own 1 Hz heartbeat is sent. Echoing every
        // console heartbeat triples the DATA rate and the loss surface.
        let echo_enabled = std::env::var_os("REFLET_HEARTBEAT_ECHO").is_some();
        let reply_due = echo_enabled
            && self.heartbeat_reply_pending
            && now.duration_since(self.last_client_heartbeat) >= Duration::from_millis(20);
        if reply_due || now.duration_since(self.last_client_heartbeat) >= Duration::from_secs(1) {
            self.send_heartbeat()?;
            self.last_client_heartbeat = now;
            self.heartbeat_reply_pending = false;
        }
        let host_age = now.duration_since(self.host_heartbeat_last);
        if self.trace && host_age >= Duration::from_secs(5) && host_age < Duration::from_secs(6) {
            eprintln!("control: no host heartbeat for {host_age:?}");
        }
        // Sony Remote Play app upstream: periodic timestamps and real
        // per-second pipeline metrics keep the console's stream health
        // monitor fed (takion.proto ClientMetric, categories VIDEO_DECODE
        // and VIDEO_DECODEDPICTUREDROP).
        if std::env::var_os("REFLET_SONY_EXTRAS").is_some()
            && now.duration_since(self.last_periodic_ts) >= Duration::from_secs(1)
        {
            self.last_periodic_ts = now;
            let timestamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_micros() as u64)
                .unwrap_or(0);
            self.send_data(
                1,
                &encode_periodic_timestamp(&timestamp.to_le_bytes(), 1),
                true,
                true,
            )?;
            let video = self.last_video_delta;
            let mut stages = Vec::new();
            if video.decoded > 0 {
                let average =
                    video.decode_micros.checked_div(video.decoded).unwrap_or(0) as f32 / 1000.0;
                stages.push(ClientMetricStage {
                    category: 6,
                    start_frame: self.metric_frame_base as i32,
                    end_frame: (self.metric_frame_base + video.decoded) as i32,
                    count: video.decoded as i32,
                    average,
                    std_dev: 0.0,
                    min_val: average,
                    max_val: average,
                });
            }
            if video.dropped > 0 {
                stages.push(ClientMetricStage {
                    category: 7,
                    start_frame: self.metric_frame_base as i32,
                    end_frame: (self.metric_frame_base + video.decoded) as i32,
                    count: video.dropped as i32,
                    average: 0.0,
                    std_dev: 0.0,
                    min_val: 0.0,
                    max_val: 0.0,
                });
            }
            self.metric_frame_base += video.decoded;
            if !stages.is_empty() {
                self.send_data(1, &encode_client_metric(&stages), true, true)?;
            }
            if self.trace {
                eprintln!("control: periodic timestamp + client metric sent");
            }
        }
        Ok(())
    }

    fn handle_controller_output(&mut self, data_type: u8, data: &[u8]) {
        use reflet_core::takion::MessageDataType;
        let event = if data_type == MessageDataType::Rumble as u8 {
            if data.len() < 3 {
                return;
            }
            Some(ControllerOutput::Rumble {
                left: data[1],
                right: data[2],
            })
        } else if data_type == MessageDataType::TriggerEffects as u8 {
            if data.len() < 25 {
                return;
            }
            let mut left = [0_u8; 10];
            let mut right = [0_u8; 10];
            left.copy_from_slice(&data[5..15]);
            right.copy_from_slice(&data[15..25]);
            Some(ControllerOutput::TriggerEffects {
                type_left: data[1],
                left,
                type_right: data[2],
                right,
            })
        } else if data_type == MessageDataType::PadInfo as u8 {
            match data.len() {
                0x19 => Some(ControllerOutput::PadInfo {
                    player_index: data[8],
                    led: [data[9], data[10], data[11]],
                    haptic_intensity: data[20],
                    trigger_intensity: data[21],
                    motion_reset: data[12] != 0,
                }),
                0x11 => Some(ControllerOutput::PadInfo {
                    player_index: data[0],
                    led: [data[1], data[2], data[3]],
                    haptic_intensity: data[12],
                    trigger_intensity: data[13],
                    motion_reset: data[4] != 0,
                }),
                _ => None,
            }
        } else {
            if self.trace {
                let end = data.len().min(32);
                eprintln!(
                    "control: type={data_type} len={} bytes={:02x?}",
                    data.len(),
                    &data[..end]
                );
            }
            None
        };
        if let Some(event) = event {
            self.output_events.push_back(event);
            while self.output_events.len() > 32 {
                self.output_events.pop_front();
            }
        }
    }

    fn note_packet(&mut self, is_video: bool, packet_index: u16) {
        let last = if is_video {
            &mut self.last_video_packet
        } else {
            &mut self.last_audio_packet
        };
        if let Some(previous) = *last {
            let gap = packet_index.wrapping_sub(previous).wrapping_sub(1);
            if gap > 0 && gap < 512 {
                self.stats_lost = self.stats_lost.saturating_add(u32::from(gap));
            }
        }
        *last = Some(packet_index);
        self.stats_received = self.stats_received.saturating_add(1);
    }

    fn send_congestion(&mut self) -> Result<(), String> {
        self.congestion_at = Instant::now();
        self.congestion_sent += 1;
        let received = self.stats_received.min(u32::from(u16::MAX)) as u16;
        let lost = self.stats_lost.min(u32::from(u16::MAX)) as u16;
        self.stats_received = 0;
        self.stats_lost = 0;
        // Chiaki clamps the reported loss at packet_loss_max (default 5%):
        // the console's congestion controller thrashes on the raw wifi loss
        // figures and that is what ends the session.
        let total = u32::from(received) + u32::from(lost);
        let (received, lost) = if total > 0 {
            let loss = f64::from(lost) / f64::from(total);
            if loss > PACKET_LOSS_MAX {
                let lost = (f64::from(total) * PACKET_LOSS_MAX) as u16;
                ((total as u16).saturating_sub(lost), lost)
            } else {
                (received, lost)
            }
        } else {
            (received, lost)
        };
        let Some(crypt) = &self.local_crypt else {
            return Ok(());
        };
        let advance = 15_u64;
        let key_pos = self
            .key_pos_local
            .fetch_add(advance + (advance % 16), Ordering::Relaxed);
        let mut packet = [0_u8; 15];
        packet[0] = PacketType::Congestion as u8;
        packet[3..5].copy_from_slice(&received.to_be_bytes());
        packet[5..7].copy_from_slice(&lost.to_be_bytes());
        packet[11..15].copy_from_slice(&(key_pos as u32).to_be_bytes());
        let key_pos_bytes = [packet[11], packet[12], packet[13], packet[14]];
        packet[11..15].fill(0);
        let mac = crypt.gmac(key_pos, &packet);
        packet[11..15].copy_from_slice(&key_pos_bytes);
        packet[7..11].copy_from_slice(&mac);
        self.udp
            .send(&packet)
            .map(|_| ())
            .map_err(|error| format!("congestion send failed: {error}"))
    }

    fn send_idr_request(&mut self) -> Result<(), String> {
        if let Some(last) = self.last_idr_request {
            if last.elapsed() < Duration::from_millis(500) {
                return Ok(());
            }
        }
        self.last_idr_request = Some(Instant::now());
        let message = encode_type_only(reflet_core::messages::PAYLOAD_IDR_REQUEST);
        self.send_data(2, &message, true, true)
    }

    /// Reports a lost packet range to the console (chiaki CORRUPTFRAME parity,
    /// channel 2) so its encoder marks the frames lost and repairs instead of
    /// assuming a healthy receiver.
    fn send_corrupt_frame(&mut self, start: u16, end: u16) -> Result<(), String> {
        let message = reflet_core::messages::encode_corrupt_frame(u32::from(start), u32::from(end));
        self.send_data(2, &message, true, true)
    }

    fn apply_fps(&mut self, fps: u32) {
        if !(1..=240).contains(&fps) {
            eprintln!("console: ignoring FPSCHANGE {fps}");
            return;
        }
        if fps != self.config.mode.fps {
            eprintln!("console: FPSCHANGE {} -> {fps}", self.config.mode.fps);
        }
        self.config.mode.fps = fps;
    }

    /// Sends the disconnect message and stops the console session.
    pub fn shutdown(&mut self) {
        let _ = self.send_disconnect();
        self.push_stop.store(true, Ordering::Relaxed);
        if let Some(pump) = self.push_pump.take() {
            let _ = pump.join();
        }
    }

    fn send_disconnect(&mut self) -> Result<(), String> {
        if self.local_crypt.is_none() {
            return Ok(());
        }
        let message = encode_disconnect("Client Disconnecting");
        self.send_data(1, &message, true, true)
    }
}

impl Drop for ConsoleSession {
    fn drop(&mut self) {
        self.push_stop.store(true, Ordering::Relaxed);
        if let Some(pump) = self.push_pump.take() {
            let _ = pump.join();
        }
    }
}

/// Pumps the PSN push WebSocket for the whole session: pings every 5 s (the
/// push service drops idle websockets), lets tungstenite answer server pings,
/// ACKs console OFFERs like chiaki's push thread does, and polls the session
/// view every 30 s as a diagnostic window into the sessionManager state.
fn pump_psn_push(
    mut websocket: reflet_psn::websocket::PsnWebSocket,
    stop: Arc<AtomicBool>,
    context: reflet_psn::remote_play::PushContext,
) {
    eprintln!("psn: push pump started");
    let mut last_ping = Instant::now();
    let mut last_view = Instant::now();
    while !stop.load(Ordering::Relaxed) {
        if last_ping.elapsed() >= Duration::from_secs(5) {
            if let Err(error) = websocket.send_ping() {
                eprintln!("psn: push ping failed: {error}");
                break;
            }
            eprintln!("psn: push ping sent");
            last_ping = Instant::now();
        }
        if last_view.elapsed() >= Duration::from_secs(30) {
            last_view = Instant::now();
            match reflet_psn::remote_play::session_view_summary(&context) {
                Ok(summary) => eprintln!("psn: session view {summary}"),
                Err(error) => eprintln!("psn: session view failed: {error}"),
            }
        }
        match websocket.read() {
            Ok(Some(frame)) => {
                if frame.opcode != 1 {
                    eprintln!(
                        "psn: push frame opcode={} len={}",
                        frame.opcode,
                        frame.payload.len()
                    );
                    continue;
                }
                let text = String::from_utf8_lossy(&frame.payload).into_owned();
                match reflet_psn::remote_play::parse_push_notification(&text) {
                    Some(notification) => {
                        eprintln!(
                            "psn: push notification type={} session={:?} action={:?} req={:?}",
                            notification.data_type,
                            notification.session_id,
                            notification.action,
                            notification.req_id
                        );
                        if notification.action.as_deref() == Some("OFFER") {
                            if let Some(req_id) = notification.req_id {
                                match reflet_psn::remote_play::ack_session_offer(&context, req_id) {
                                    Ok(()) => eprintln!("psn: push OFFER {req_id} acked"),
                                    Err(error) => eprintln!("psn: push OFFER ack failed: {error}"),
                                }
                            }
                        }
                    }
                    None => eprintln!("psn: push payload={text}"),
                }
            }
            Ok(None) => {}
            Err(error) => {
                eprintln!("psn: push WebSocket ended: {error}");
                break;
            }
        }
    }
    websocket.close();
}

fn ctrl_login(ctrl: &mut dyn reflet_core::ctrl::CtrlLink) -> Result<String, String> {
    let deadline = Instant::now() + Duration::from_secs(40);
    let mut heartbeat_seen = false;
    let mut last_heartbeat = Instant::now();
    loop {
        let message = ctrl.recv(Duration::from_secs(15))?;
        match message.message_type {
            CTRL_HEARTBEAT_REQUEST => {
                ctrl.send(CTRL_HEARTBEAT_REPLY, &[])?;
                heartbeat_seen = true;
                last_heartbeat = Instant::now();
            }
            CTRL_LOGIN_PIN_REQUEST => {
                return Err(
                    "PIN authentication is disabled; pair the console through PSN.".to_string(),
                );
            }
            CTRL_LOGIN => {
                if let Some(state) = message.payload.first() {
                    if *state != 0 {
                        eprintln!("console: login state {state}");
                    }
                }
            }
            CTRL_SESSION_ID => {
                return apply_session_id(ctrl, &message.payload);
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

fn apply_session_id(
    ctrl: &mut dyn reflet_core::ctrl::CtrlLink,
    payload: &[u8],
) -> Result<String, String> {
    if let Some(first) = payload.first() {
        if *first != 0x4a {
            eprintln!(
                "console: ctrl SESSION_ID marker {first:#x} payload={:02x?} (chiaki behavior)",
                payload
            );
        }
    }
    let session_id = parse_session_id(payload).unwrap_or_else(|| {
        let seconds = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_secs())
            .unwrap_or(0);
        let random = random_bytes(48).unwrap_or_default();
        let fallback = format!("{seconds}{}", base64_encode(&random));
        eprintln!("console: ctrl SESSION_ID unusable; fallback chiaki={fallback}");
        fallback
    });
    ctrl.send(0x13, &[0x00, 0x40, 0x00])?;
    ctrl.send(
        0x11,
        &[
            0xa0, 0xab, 0x51, 0xbd, 0xd1, 0x7e, 0x00, 0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0x00,
            0x00,
        ],
    )?;
    ctrl.send(0x36, &[0x00, 0x01, 0x01, 0x59])?;
    ctrl.send(0x36, &[0x00, 0x01, 0x01, 0x59])?;
    ctrl.send(0x910, &[0x00, 0x00, 0x00, 0x00])?;
    Ok(session_id)
}

fn ctrl_login_psn(ctrl: &mut dyn reflet_core::ctrl::CtrlLink) -> Result<(), String> {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let message = ctrl.recv(Duration::from_secs(15))?;
        match message.message_type {
            CTRL_HEARTBEAT_REQUEST => {
                ctrl.send(CTRL_HEARTBEAT_REPLY, &[])?;
            }
            CTRL_LOGIN_PIN_REQUEST => {
                return Err(
                    "PIN authentication is disabled; pair the console through PSN.".to_string(),
                );
            }
            CTRL_LOGIN => {
                let state = message.payload.first().copied().unwrap_or(0);
                if state != 0 {
                    // state 2 is not defined in chiaki: log the
                    // whole payload so the console-side reason is visible
                    eprintln!(
                        "console: PSN login state {state} payload={:02x?}",
                        message.payload
                    );
                } else {
                    return Ok(());
                }
            }
            CTRL_SESSION_ID => {
                eprintln!("console: early PSN SESSION_ID before DATA punch");
            }
            _ => {}
        }
        if Instant::now() > deadline {
            return Err("PSN CTRL login timed out".into());
        }
    }
}

fn wait_ctrl_session_id(ctrl: &mut dyn reflet_core::ctrl::CtrlLink) -> Result<String, String> {
    let deadline = Instant::now() + Duration::from_secs(40);
    loop {
        let message = ctrl.recv(Duration::from_secs(15))?;
        match message.message_type {
            CTRL_HEARTBEAT_REQUEST => {
                ctrl.send(CTRL_HEARTBEAT_REPLY, &[])?;
            }
            CTRL_LOGIN_PIN_REQUEST => {
                return Err(
                    "PIN authentication is disabled; pair the console through PSN.".to_string(),
                );
            }
            CTRL_SESSION_ID => {
                return apply_session_id(ctrl, &message.payload);
            }
            _ => {}
        }
        if Instant::now() > deadline {
            return Err("PSN SESSION_ID timed out".into());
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
    let (controls, audio_commands) = reflet_core::stream_controls::StreamControls::channel();
    let mut session = ConsoleSession::connect(config.clone(), sink.clone())?;
    session.set_controls(Arc::clone(&controls), audio_commands);
    eprintln!(
        "console: session {} ready on {}",
        session.session_id(),
        session.host()
    );
    let levels = AudioLevels::default();
    levels.set_volume(f32::from(config.volume) / 100.0);
    levels.set_muted(config.muted);
    let stop = Arc::new(AtomicBool::new(false));
    let worker = {
        let stop = Arc::clone(&stop);
        let levels = levels.clone();
        std::thread::spawn(move || {
            let result = session.run_with_levels(&stop, levels);
            stop.store(true, Ordering::Relaxed);
            result
        })
    };
    let result = reflet_stream_window::open_window_with_label_and_stop_and_levels(
        sink,
        "",
        Some(Arc::clone(&stop)),
        levels,
        Some(controls),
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
    fn parses_console_config() {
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
    fn a_repair_unit_alone_does_not_break_the_next_frame() {
        let mut assembler = FrameAssembler::default();
        let packet = |unit_index: u16, total: u16, fec: u16| AvPacket {
            is_video: true,
            uses_nalu_info: false,
            is_haptics: false,
            packet_index: 0,
            frame_index: 3,
            unit_index,
            units_in_frame_total: total,
            units_in_frame_fec: fec,
            codec: 1,
            key_pos_low: 0,
            word_at_0x18: 0,
            adaptive_stream_index: 0,
            byte_at_0x2c: 0,
            payload: &[],
        };
        assert!(assembler
            .push(&packet(2, 3, 1), &[0x00, 0x02, 0xff, 0xff])
            .is_none());
        assert!(assembler.take_failed());
        assert!(assembler
            .push(&packet(0, 3, 1), &[0x00, 0x02, 0xaa, 0xbb])
            .is_none());
        let frame = assembler
            .push(&packet(1, 3, 1), &[0x00, 0x01, 0xcc])
            .expect("frame");
        assert_eq!(frame.data, vec![0xaa, 0xbb, 0xcc]);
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
        assert_eq!(frame.data, vec![0xaa, 0xbb, 0xcc]);
    }

    #[test]
    fn fec_recovers_a_missing_source_unit() {
        let source0 = [0x00, 0x02, 0xaa, 0xbb];
        let source1 = [0x00, 0x02, 0xcc, 0xdd];
        let parity = {
            let mut buffer = vec![0_u8; 3 * 16];
            buffer[..source0.len()].copy_from_slice(&source0);
            buffer[16..16 + source1.len()].copy_from_slice(&source1);
            fec::encode(&mut buffer, 6, 16, 2, 1).expect("fec encode");
            buffer[32..38].to_vec()
        };
        let packet = |unit_index: u16| AvPacket {
            is_video: true,
            uses_nalu_info: false,
            is_haptics: false,
            packet_index: 0,
            frame_index: 9,
            unit_index,
            units_in_frame_total: 3,
            units_in_frame_fec: 1,
            codec: 1,
            key_pos_low: 0,
            word_at_0x18: 0,
            adaptive_stream_index: 0,
            byte_at_0x2c: 0,
            payload: &[],
        };
        let mut assembler = FrameAssembler::default();
        assert!(assembler.push(&packet(0), &source0).is_none());
        let frame = assembler
            .push(&packet(2), &parity)
            .expect("FEC-recovered frame");
        assert!(frame.recovered);
        assert_eq!(frame.data, vec![0xaa, 0xbb, 0xcc, 0xdd]);
        assert_eq!(frame.units_received, 2);
        assert_eq!(frame.units_expected, 3);
    }

    #[test]
    fn detects_hevc_irap_access_units() {
        let idr = [0, 0, 0, 1, 19 << 1, 0xaa];
        let delta = [0, 0, 1, 1 << 1, 0xbb];
        assert!(is_hevc_keyframe(&idr));
        assert!(!is_hevc_keyframe(&delta));
        assert!(!is_hevc_keyframe(&[]));
    }

    fn pending(frame_index: u16) -> PendingVideoPacket {
        PendingVideoPacket {
            frame_index,
            unit_index: 0,
            units_in_frame_total: 1,
            units_in_frame_fec: 0,
            payload: Vec::new(),
        }
    }

    fn drained_frames(packets: &[PendingVideoPacket]) -> Vec<u16> {
        packets.iter().map(|packet| packet.frame_index).collect()
    }

    #[test]
    fn reorder_buffer_reassembles_missing_packet_indices() {
        let mut buffer = VideoReorderBuffer::new();
        let now = Instant::now();
        assert!(!buffer.insert(0, pending(0)));
        assert!(!buffer.insert(2, pending(20)));
        assert_eq!(drained_frames(&buffer.drain(false, now)), vec![0]);

        assert!(!buffer.insert(1, pending(10)));
        assert_eq!(drained_frames(&buffer.drain(false, now)), vec![10, 20]);
        assert!(buffer.next.is_none());
        assert!(buffer.pending.is_empty());
    }

    #[test]
    fn reorder_buffer_skips_a_gap_after_timeout_or_force() {
        let mut buffer = VideoReorderBuffer::new();
        let now = Instant::now();
        assert!(!buffer.insert(0, pending(0)));
        assert!(!buffer.insert(2, pending(2)));
        assert_eq!(drained_frames(&buffer.drain(false, now)), vec![0]);
        assert!(buffer
            .drain(false, now + Duration::from_millis(5))
            .is_empty());
        assert_eq!(
            drained_frames(&buffer.drain(false, now + Duration::from_millis(16))),
            vec![2]
        );

        let mut buffer = VideoReorderBuffer::new();
        assert!(!buffer.insert(0, pending(0)));
        assert!(!buffer.insert(2, pending(2)));
        assert_eq!(drained_frames(&buffer.drain(false, now)), vec![0]);
        assert_eq!(
            drained_frames(&buffer.drain(true, now + Duration::from_millis(1))),
            vec![2]
        );
    }

    #[test]
    fn reorder_buffer_wraps_packet_indices() {
        let mut buffer = VideoReorderBuffer::new();
        let now = Instant::now();
        assert!(!buffer.insert(u16::MAX, pending(1)));
        assert!(!buffer.insert(0, pending(2)));
        assert_eq!(drained_frames(&buffer.drain(false, now)), vec![1, 2]);
        assert!(buffer.next.is_none());
    }

    #[test]
    fn reorder_buffer_overflows_and_resets() {
        let mut buffer = VideoReorderBuffer::new();
        for index in 0..=256_u16 {
            let overflow = buffer.insert(index, pending(index));
            assert_eq!(overflow, index == 256);
        }
        assert!(buffer.pending.is_empty());
        assert!(buffer.next.is_none());
    }
}
