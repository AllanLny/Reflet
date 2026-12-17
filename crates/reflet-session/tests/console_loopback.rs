//! In-process fake PS5 console speaking the local session protocol.
//!
//! The test exercises the real handshake, encryption, Takion framing, video
//! reassembly, platform video decoder and Opus audio worker over loopback.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use reflet_core::audio_levels::AudioLevels;
use reflet_core::crypto::{base64_decode, base64_encode};
use reflet_core::ctrl::{encode_ctrl_header, CtrlHeader, CTRL_SESSION_ID};
use reflet_core::ecdh::Ecdh;
use reflet_core::gkcrypt::GkCrypt;
use reflet_core::messages::{encode_stream_info, Resolution, StreamInfo, PAYLOAD_BANG};
use reflet_core::protobuf::{ProtoReader, ProtoWriter};
use reflet_core::rpcrypt::RpCrypt;
use reflet_core::takion::{
    decode_message_header, encode_message_header, ChunkType, MessageHeader, PacketType,
    STREAM_COUNT,
};
use reflet_session::console::{ConsoleConfig, ConsoleSession};
use reflet_stream_window::FrameSink;

const NONCE: [u8; 16] = [0x33; 16];
const RP_KEY: [u8; 16] = [0x22; 16];
const REGIST_KEY: [u8; 16] = [0x11; 16];
const SERVER_TAG: u32 = 0x1234_5678;
const VIDEO: &[u8] = include_bytes!("../assets/loopback.h265");
const AUDIO: &[u8] = include_bytes!("../assets/loopback_audio.opus");

struct FakeMedia {
    extradata: Vec<u8>,
    video_units: Vec<Vec<u8>>,
    audio_packets: Vec<Vec<u8>>,
}

impl FakeMedia {
    fn load() -> Self {
        let (extradata, units) = split_access_units(VIDEO);
        let video_units = units
            .into_iter()
            .map(|unit| {
                let mut framed = vec![0, 0];
                framed.extend_from_slice(&unit);
                framed
            })
            .collect::<Vec<_>>();
        let mut audio_packets = Vec::new();
        let mut offset = 0;
        while offset + 4 <= AUDIO.len() {
            let length = u32::from_be_bytes([
                AUDIO[offset],
                AUDIO[offset + 1],
                AUDIO[offset + 2],
                AUDIO[offset + 3],
            ]) as usize;
            offset += 4;
            if length == 0 || offset + length > AUDIO.len() {
                break;
            }
            audio_packets.push(AUDIO[offset..offset + length].to_vec());
            offset += length;
        }
        assert_eq!(video_units.len(), 12, "fixture has 12 access units");
        // The Takion audio header stores the unit size in one byte.
        audio_packets.retain(|packet| packet.len() <= 255);
        assert!(
            audio_packets.len() >= 3,
            "fixture has enough short audio packets"
        );
        Self {
            extradata,
            video_units,
            audio_packets,
        }
    }
}

fn split_annex_b(data: &[u8]) -> Vec<&[u8]> {
    let mut nals = Vec::new();
    let mut index = 0;
    let mut start = None;
    while index + 3 <= data.len() {
        let prefix = if index + 4 <= data.len() && data[index..index + 4] == [0, 0, 0, 1] {
            4
        } else if data[index..index + 3] == [0, 0, 1] {
            3
        } else {
            0
        };
        if prefix != 0 {
            if let Some(begin) = start {
                let mut end = index;
                while end > begin && data[end - 1] == 0 {
                    end -= 1;
                }
                if end > begin {
                    nals.push(&data[begin..end]);
                }
            }
            index += prefix;
            start = Some(index);
        } else {
            index += 1;
        }
    }
    if let Some(begin) = start {
        let mut end = data.len();
        while end > begin && data[end - 1] == 0 {
            end -= 1;
        }
        if end > begin {
            nals.push(&data[begin..end]);
        }
    }
    nals
}

fn split_access_units(data: &[u8]) -> (Vec<u8>, Vec<Vec<u8>>) {
    let mut extradata = Vec::new();
    let mut units = Vec::new();
    let mut current = Vec::new();
    for nal in split_annex_b(data) {
        let nal_type = (nal[0] >> 1) & 0x3f;
        if matches!(nal_type, 32..=34) {
            extradata.extend_from_slice(&[0, 0, 0, 1]);
            extradata.extend_from_slice(nal);
        } else if nal_type < 32 {
            current.extend_from_slice(&[0, 0, 0, 1]);
            current.extend_from_slice(nal);
            units.push(std::mem::take(&mut current));
        } else if !current.is_empty() {
            current.extend_from_slice(&[0, 0, 0, 1]);
            current.extend_from_slice(nal);
        }
    }
    (extradata, units)
}

struct FakeConsole {
    control_port: u16,
    media_port: u16,
    stop: Arc<AtomicBool>,
    feedback_packets: Arc<AtomicUsize>,
    av_sent: Arc<AtomicBool>,
    tcp: Option<JoinHandle<()>>,
    udp: Option<JoinHandle<()>>,
}

impl FakeConsole {
    fn start() -> Self {
        let media = FakeMedia::load();

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind control");
        let control_port = listener.local_addr().expect("control addr").port();
        let stop = Arc::new(AtomicBool::new(false));
        let feedback_packets = Arc::new(AtomicUsize::new(0));
        let av_sent = Arc::new(AtomicBool::new(false));

        let stop_tcp = Arc::clone(&stop);
        let rpcrypt = RpCrypt::auth(&NONCE, &RP_KEY).expect("server rpcrypt");
        let tcp = thread::spawn(move || run_tcp_server(listener, stop_tcp, rpcrypt));

        let socket = UdpSocket::bind("127.0.0.1:0").expect("bind media");
        let media_port = socket.local_addr().expect("media addr").port();
        socket
            .set_read_timeout(Some(Duration::from_millis(50)))
            .expect("udp timeout");
        let stop_udp = Arc::clone(&stop);
        let feedback_udp = Arc::clone(&feedback_packets);
        let av_sent_udp = Arc::clone(&av_sent);
        let rpcrypt_udp = RpCrypt::auth(&NONCE, &RP_KEY).expect("udp rpcrypt");
        let udp = thread::spawn(move || {
            run_udp_server(
                socket,
                stop_udp,
                feedback_udp,
                av_sent_udp,
                rpcrypt_udp,
                media,
            )
        });

        Self {
            control_port,
            media_port,
            stop,
            feedback_packets,
            av_sent,
            tcp: Some(tcp),
            udp: Some(udp),
        }
    }

    fn config(&self) -> ConsoleConfig {
        ConsoleConfig {
            host: "127.0.0.1".to_string(),
            control_port: self.control_port,
            media_port: self.media_port,
            regist_key: REGIST_KEY.to_vec(),
            rp_key: RP_KEY.to_vec(),
            mode: reflet_core::launch_spec::LaunchMode {
                width: 64,
                height: 64,
                fps: 60,
                max_bitrate_kbps: 1_000,
                hdr: false,
            },
            mtu: 1200,
            rtt_ms: 1,
            volume: 80,
            muted: false,
        }
    }

    fn finish(mut self) -> usize {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.udp.take() {
            let _ = handle.join();
        }
        if let Some(handle) = self.tcp.take() {
            let _ = handle.join();
        }
        self.feedback_packets.load(Ordering::Relaxed)
    }
}

fn read_http_head(stream: &mut TcpStream) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
    let mut data = Vec::new();
    let mut buffer = [0_u8; 1024];
    loop {
        if data.windows(4).any(|window| window == b"\r\n\r\n") {
            break;
        }
        match stream.read(&mut buffer) {
            Ok(0) | Err(_) => break,
            Ok(read) => data.extend_from_slice(&buffer[..read]),
        }
    }
}

fn run_tcp_server(listener: TcpListener, stop: Arc<AtomicBool>, rpcrypt: RpCrypt) {
    if let Ok((mut stream, _)) = listener.accept() {
        read_http_head(&mut stream);
        let response = format!(
            "HTTP/1.1 200 OK\r\nRP-Nonce: {}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            base64_encode(&NONCE)
        );
        let _ = stream.write_all(response.as_bytes());
        let _ = stream.flush();
    }

    let Ok((mut stream, _)) = listener.accept() else {
        return;
    };
    read_http_head(&mut stream);
    let _ =
        stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: keep-alive\r\n\r\n");
    let _ = stream.flush();
    let mut payload = vec![0x4a];
    payload.extend_from_slice(b"RefletE2eTestSessionId000000000001");
    let encrypted = rpcrypt.encrypt(0, &payload);
    let header = CtrlHeader {
        payload_size: encrypted.len() as u32,
        message_type: CTRL_SESSION_ID,
        reserved: 0,
    };
    let mut frame = encode_ctrl_header(&header);
    frame.extend_from_slice(&encrypted);
    let _ = stream.write_all(&frame);
    let _ = stream.flush();

    let _ = stream.set_read_timeout(Some(Duration::from_millis(50)));
    let mut buffer = [0_u8; 4096];
    while !stop.load(Ordering::Relaxed) {
        match stream.read(&mut buffer) {
            Ok(0) => break,
            Ok(_) => {}
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) => {}
            Err(_) => break,
        }
    }
}

fn be32(data: &[u8]) -> u32 {
    u32::from_be_bytes([data[0], data[1], data[2], data[3]])
}

fn control_datagram(tag: u32, chunk: ChunkType, payload: &[u8]) -> Vec<u8> {
    let header = MessageHeader {
        tag,
        key_pos_low: 0,
        chunk_type: chunk,
        chunk_flags: 0,
        payload_size: payload.len() as u16,
    };
    let mut datagram = vec![PacketType::Control as u8];
    datagram.extend(encode_message_header(&header));
    datagram.extend_from_slice(payload);
    datagram
}

fn data_datagram(tag: u32, seq: u32, channel: u16, data: &[u8]) -> Vec<u8> {
    let header = MessageHeader {
        tag,
        key_pos_low: 0,
        chunk_type: ChunkType::Data,
        chunk_flags: 1,
        payload_size: (9 + data.len()) as u16,
    };
    let mut datagram = vec![PacketType::Control as u8];
    datagram.extend(encode_message_header(&header));
    datagram.extend_from_slice(&seq.to_be_bytes());
    datagram.extend_from_slice(&channel.to_be_bytes());
    datagram.extend_from_slice(&0_u16.to_be_bytes());
    datagram.push(0);
    datagram.extend_from_slice(data);
    datagram
}

fn stream_info(media: &FakeMedia) -> StreamInfo {
    StreamInfo {
        resolutions: vec![Resolution {
            width: 64,
            height: 64,
            video_header: media.extradata.clone(),
        }],
        audio_header: vec![2, 0, 0, 0, 0xbb, 0x80, 0, 0, 0x01, 0xe0, 0, 0, 0, 0],
        congestion_control_interval: 0,
        start_timeout: 100,
        afk_timeout: 100,
        afk_timeout_disconnect: 100,
    }
}

fn build_bang(rpcrypt: &RpCrypt, data: &[u8]) -> Option<(Vec<u8>, GkCrypt)> {
    let mut reader = ProtoReader::new(data);
    let mut inner = None;
    while let Some(field) = reader.next_field() {
        if field.number == 2 && field.wire == 2 {
            inner = Some(field.bytes.to_vec());
        }
    }
    let inner = inner?;
    let mut launch_spec = None;
    let mut client_pub = None;
    let mut client_sig = None;
    let mut reader = ProtoReader::new(&inner);
    while let Some(field) = reader.next_field() {
        match field.number {
            3 => launch_spec = Some(field.bytes.to_vec()),
            5 => client_pub = Some(field.bytes.to_vec()),
            6 => client_sig = Some(field.bytes.to_vec()),
            _ => {}
        }
    }
    let encrypted = base64_decode(&String::from_utf8_lossy(&launch_spec?));
    let zeros = vec![0_u8; encrypted.len()];
    let mask = rpcrypt.encrypt(0, &zeros);
    let plain: Vec<u8> = encrypted
        .iter()
        .zip(mask.iter())
        .map(|(byte, mask)| byte ^ mask)
        .collect();
    let text = String::from_utf8_lossy(&plain);
    let marker = "\"handshakeKey\":\"";
    let start = text.find(marker)? + marker.len();
    let end = text[start..].find('"')? + start;
    let handshake_key = base64_decode(&text[start..end]);
    let client_pub = client_pub?;
    let client_sig = client_sig?;

    let server_ecdh = Ecdh::generate().ok()?;
    let secret = server_ecdh
        .derive_secret(&client_pub, &handshake_key, &client_sig)
        .ok()?;
    let crypt = GkCrypt::new(3, &handshake_key, &secret)?;

    let mut inner = ProtoWriter::new();
    inner.uint32(1, 1);
    inner.uint32(2, 1);
    inner.boolean(3, true);
    inner.boolean(4, true);
    inner.string(5, "sessionId4321");
    inner.bytes(8, server_ecdh.public_key());
    inner.bytes(9, &server_ecdh.sign(&handshake_key));
    let mut outer = ProtoWriter::new();
    outer.uint32(1, PAYLOAD_BANG);
    outer.message(3, &inner);
    Some((outer.into_vec(), crypt))
}

fn build_video_packet(
    packet_index: u16,
    frame_index: u16,
    payload: &[u8],
    crypt: &GkCrypt,
) -> Vec<u8> {
    let mut encrypted = payload.to_vec();
    crypt.crypt(16, &mut encrypted);
    let mut packet = vec![PacketType::Video as u8];
    packet.extend_from_slice(&packet_index.to_be_bytes());
    packet.extend_from_slice(&frame_index.to_be_bytes());
    packet.extend_from_slice(&0_u32.to_be_bytes());
    packet.push(1);
    packet.extend_from_slice(&[0_u8; 4]);
    packet.extend_from_slice(&0_u32.to_be_bytes());
    packet.extend_from_slice(&[0_u8; 2]);
    packet.push(0);
    packet.extend_from_slice(&encrypted);
    packet
}

fn build_audio_packet(
    packet_index: u16,
    frame_index: u16,
    payload: &[u8],
    crypt: &GkCrypt,
) -> Vec<u8> {
    assert!(payload.len() <= 255, "audio unit must fit one byte");
    let mut encrypted = payload.to_vec();
    crypt.crypt(16, &mut encrypted);
    let packed = ((payload.len() as u32) << 8) | 1;
    let mut packet = vec![PacketType::Audio as u8];
    packet.extend_from_slice(&packet_index.to_be_bytes());
    packet.extend_from_slice(&frame_index.to_be_bytes());
    packet.extend_from_slice(&packed.to_be_bytes());
    packet.push(5);
    packet.extend_from_slice(&[0_u8; 4]);
    packet.extend_from_slice(&0_u32.to_be_bytes());
    packet.push(0);
    packet.push(0);
    packet.extend_from_slice(&encrypted);
    packet
}

fn send_av_packets(socket: &UdpSocket, addr: SocketAddr, media: &FakeMedia, crypt: &GkCrypt) {
    for (index, unit) in media.video_units.iter().enumerate() {
        let packet = build_video_packet(index as u16, index as u16, unit, crypt);
        let _ = socket.send_to(&packet, addr);
        thread::sleep(Duration::from_millis(1));
    }
    for (index, payload) in media.audio_packets.iter().enumerate() {
        let packet = build_audio_packet(index as u16, index as u16, payload, crypt);
        let _ = socket.send_to(&packet, addr);
    }
}

fn run_udp_server(
    socket: UdpSocket,
    stop: Arc<AtomicBool>,
    feedback_packets: Arc<AtomicUsize>,
    av_sent_signal: Arc<AtomicBool>,
    rpcrypt: RpCrypt,
    media: FakeMedia,
) {
    let mut client_tag = 0_u32;
    let mut fragments: BTreeMap<u32, Vec<u8>> = BTreeMap::new();
    let mut fragment_last: Option<u32> = None;
    let mut server_seq = 0_u32;
    let mut bang_sent = false;
    let mut av_sent = false;
    let mut crypt: Option<GkCrypt> = None;
    let mut recv_buffer = vec![0_u8; 65_536];

    while !stop.load(Ordering::Relaxed) {
        let (size, addr) = match socket.recv_from(&mut recv_buffer) {
            Ok(received) => received,
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                continue;
            }
            Err(_) => break,
        };
        let datagram = &recv_buffer[..size];
        let Some(kind) = datagram.first().copied().and_then(PacketType::from_base) else {
            continue;
        };
        if kind != PacketType::Control {
            feedback_packets.fetch_add(1, Ordering::Relaxed);
            continue;
        }
        let Some(header) = decode_message_header(&datagram[1..]) else {
            continue;
        };
        match header.chunk_type {
            ChunkType::Init => {
                if datagram.len() < 1 + 16 + 4 {
                    continue;
                }
                client_tag = be32(&datagram[17..21]);
                let mut payload = vec![0_u8; 48];
                payload[0..4].copy_from_slice(&SERVER_TAG.to_be_bytes());
                payload[8..10].copy_from_slice(&STREAM_COUNT.to_be_bytes());
                payload[10..12].copy_from_slice(&STREAM_COUNT.to_be_bytes());
                payload[16..48].copy_from_slice(&[0x5a_u8; 32]);
                let response = control_datagram(client_tag, ChunkType::InitAck, &payload);
                let _ = socket.send_to(&response, addr);
            }
            ChunkType::Cookie => {
                let response = control_datagram(client_tag, ChunkType::CookieAck, &[]);
                let _ = socket.send_to(&response, addr);
            }
            ChunkType::Data => {
                let end = 1 + 16 + header.payload_size as usize;
                if end > datagram.len() {
                    continue;
                }
                let payload = &datagram[17..end];
                if payload.len() < 9 {
                    continue;
                }
                let seq = be32(&payload[0..4]);
                let last = header.chunk_flags & 1 != 0;
                fragments.insert(seq, payload[8..].to_vec());
                if last {
                    fragment_last = Some(seq);
                }
                let Some(last_seq) = fragment_last else {
                    continue;
                };
                if !fragments.contains_key(&last_seq) {
                    continue;
                }
                let Some(&first_seq) = fragments.keys().next() else {
                    continue;
                };
                let mut expected = first_seq;
                let mut gap = false;
                for &key in fragments.keys() {
                    if key != expected {
                        gap = true;
                        break;
                    }
                    expected = expected.wrapping_add(1);
                }
                if gap {
                    continue;
                }
                let mut data = Vec::new();
                for (&key, fragment) in &fragments {
                    let skip = usize::from(key == first_seq);
                    if fragment.len() > skip {
                        data.extend_from_slice(&fragment[skip..]);
                    }
                }
                fragments.clear();
                fragment_last = None;
                if !bang_sent {
                    if let Some((bang, new_crypt)) = build_bang(&rpcrypt, &data) {
                        let bang_datagram = data_datagram(client_tag, server_seq, 1, &bang);
                        server_seq += 1;
                        let _ = socket.send_to(&bang_datagram, addr);
                        let info = encode_stream_info(&stream_info(&media));
                        let info_datagram = data_datagram(client_tag, server_seq, 1, &info);
                        server_seq += 1;
                        let _ = socket.send_to(&info_datagram, addr);
                        crypt = Some(new_crypt);
                        bang_sent = true;
                    }
                }
            }
            ChunkType::DataAck => {
                let end = 1 + 16 + header.payload_size as usize;
                if end > datagram.len() {
                    continue;
                }
                let payload = &datagram[17..end];
                if payload.len() < 12 {
                    continue;
                }
                let seq = be32(&payload[0..4]);
                if bang_sent && seq == 1 && !av_sent {
                    if let Some(crypt) = crypt.as_ref() {
                        send_av_packets(&socket, addr, &media, crypt);
                        av_sent = true;
                        av_sent_signal.store(true, Ordering::Relaxed);
                    }
                }
            }
            _ => {}
        }
    }
}

#[test]
fn console_session_handshake_decodes_media_and_sends_feedback() {
    std::env::set_var("REFLET_NULL_AUDIO", "1");
    let console = FakeConsole::start();
    let config = console.config();
    let sink = FrameSink::new();
    let frames = Arc::new(Mutex::new(Vec::new()));
    let sink_for_waker = sink.clone();
    let frames_for_waker = Arc::clone(&frames);
    sink.set_waker(Box::new(move || {
        if let Some(frame) = sink_for_waker.take_latest() {
            if let Ok(mut collected) = frames_for_waker.lock() {
                collected.push(frame);
            }
        }
    }));

    let mut session = ConsoleSession::connect(config, sink).expect("connect to fake console");
    assert_eq!(session.session_id(), "RefletE2eTestSessionId000000000001");

    let stop = Arc::new(AtomicBool::new(false));
    let stop_watcher = Arc::clone(&stop);
    let av_sent_watcher = Arc::clone(&console.av_sent);
    let watcher = thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && !av_sent_watcher.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(5));
        }
        thread::sleep(Duration::from_millis(150));
        stop_watcher.store(true, Ordering::Relaxed);
    });

    session
        .run_with_levels(&stop, AudioLevels::default())
        .expect("run session");
    watcher.join().expect("watcher");
    let stats = session.stats();
    assert_eq!(stats.assembled, 12, "stats: {stats:?}");
    assert!(stats.audio_packets >= 3, "stats: {stats:?}");
    assert_eq!(stats.invalid_packets, 0, "stats: {stats:?}");
    assert_eq!(stats.video_units, 12, "stats: {stats:?}");
    drop(session);

    let feedback = console.finish();
    assert!(feedback > 0, "client sent no feedback packets");
    let frames = frames.lock().expect("frames");
    assert_eq!(frames.len(), 12, "decoded frames: {}", frames.len());
    for frame in frames.iter() {
        assert_eq!((frame.width, frame.height), (64, 64));
        assert_eq!(frame.pixels.len(), 64 * 64 * 4);
    }
}
