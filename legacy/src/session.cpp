#include "reflet/session.hpp"

#include <algorithm>
#include <cstdio>
#include <cstdlib>
#include <random>
#include <utility>
#include <vector>

#include "reflet/crypto.hpp"
#include "reflet/ctrl.hpp"
#include "reflet/http.hpp"
#include "reflet/protobuf.hpp"
#include "reflet/psn_stream.hpp"
#include "reflet/takion.hpp"

namespace reflet {

const char* error_name(ErrorCode code) {
  switch (code) {
    case ErrorCode::ok:
      return "ok";
    case ErrorCode::not_implemented:
      return "not_implemented";
    case ErrorCode::invalid_argument:
      return "invalid_argument";
    case ErrorCode::unavailable:
      return "unavailable";
    case ErrorCode::io:
      return "io";
    case ErrorCode::protocol:
      return "protocol";
  }
  return "unknown";
}

namespace {

std::string init_request(const SessionConfig& config, bool truncate_key) {
  std::string path = config.ps5 ? "/sie/ps5/rp/sess/init" : "/sie/ps4/rp/sess/init";
  std::string request = "GET " + path + " HTTP/1.1\r\n";
  request += "Host: " + config.console_host + ":" +
             std::to_string(config.control_port) + "\r\n";
  request += "User-Agent: remoteplay Windows\r\n";
  request += "Connection: close\r\n";
  request += "Content-Length: 0\r\n";
  std::size_t key_size = config.regist_key.size();
  if (truncate_key) {
    for (std::size_t i = 0; i < key_size; ++i) {
      if (config.regist_key[i] == 0) {
        key_size = i;
        break;
      }
    }
  }
  const std::span<const std::uint8_t> key(config.regist_key.data(), key_size);
  request += "RP-Registkey: " + hex_encode(key) + "\r\n";
  request += "Rp-Version: " + config.rp_version + "\r\n";
  request += "\r\n";
  return request;
}

std::string ctrl_request(const SessionConfig& config, const RpCrypt& crypt,
                         std::uint64_t& next_counter, bool truncate_key,
                         const std::string& auth_mode = "regist",
                         bool include_optional = true,
                         const std::string& version_override = "") {
  std::size_t key_size = config.regist_key.size();
  if (truncate_key || auth_mode == "regist-trunc") {
    for (std::size_t i = 0; i < key_size; ++i) {
      if (config.regist_key[i] == 0) {
        key_size = i;
        break;
      }
    }
  }
  const std::span<const std::uint8_t> regist_key(config.regist_key.data(), key_size);
  const std::span<const std::uint8_t> auth_key =
      auth_mode == "morning" ? std::span<const std::uint8_t>(config.morning)
                             : regist_key;
  const std::string auth = base64_encode(crypt.encrypt(0, auth_key));
  const std::string did = base64_encode(crypt.encrypt(1, config.did));
  Bytes ostype_bytes(config.ostype.begin(), config.ostype.end());
  ostype_bytes.push_back(0);
  const std::string ostype = base64_encode(crypt.encrypt(2, ostype_bytes));

  std::uint64_t counter = 3;
  std::string optional;
  if (config.ps5 && include_optional) {
    optional += "RP-PadProcNo: 3\r\n";
    const std::string bitrate = base64_encode(crypt.encrypt(counter++, Bytes(4, 0)));
    const std::uint32_t streaming_type = config.mode.hdr ? 3 : 2;
    Bytes streaming_bytes{
        static_cast<std::uint8_t>(streaming_type & 0xff),
        static_cast<std::uint8_t>((streaming_type >> 8) & 0xff),
        static_cast<std::uint8_t>((streaming_type >> 16) & 0xff),
        static_cast<std::uint8_t>((streaming_type >> 24) & 0xff)};
    const std::string streaming = base64_encode(crypt.encrypt(counter++, streaming_bytes));
    optional += "RP-StartBitrate: " + bitrate + "\r\n";
    optional += "RP-StreamingType: " + streaming + "\r\n";
  }

  const std::string path = config.ps5 ? "/sie/ps5/rp/sess/ctrl" : "/sie/ps4/rp/sess/ctrl";
  std::string request = "GET " + path + " HTTP/1.1\r\n";
  request += "Host: " + config.console_host + ":" +
             std::to_string(config.control_port) + "\r\n";
  request += "User-Agent: remoteplay Windows\r\n";
  request += "Connection: keep-alive\r\n";
  request += "Content-Length: 0\r\n";
  request += "RP-Auth: " + auth + "\r\n";
  request += "RP-Version: " +
             (version_override.empty() ? config.rp_version : version_override) + "\r\n";
  request += "RP-Did: " + did + "\r\n";
  request += "RP-ControllerType: 3\r\n";
  request += "RP-ClientType: 11\r\n";
  request += "RP-OSType: " + ostype + "\r\n";
  request += "RP-ConPath: 1\r\n";
  request += optional;
  request += "\r\n";
  next_counter = counter;
  return request;
}

}  // namespace

Session::Session(SessionConfig config) : config_(std::move(config)) {}

Result<bool> Session::request_nonce() {
  auto connected = tcp_.connect(config_.console_host, config_.control_port,
                                std::chrono::milliseconds(5000));
  if (!connected) return connected;

  std::string request = init_request(config_, false);

  Bytes request_bytes(request.begin(), request.end());
  auto sent = tcp_.send_all(request_bytes);
  if (!sent) return sent;

  auto head_bytes = tcp_.recv_head(std::chrono::milliseconds(5000));
  if (!head_bytes) return head_bytes.error();

  std::string_view head(reinterpret_cast<const char*>(head_bytes.value().data()),
                        head_bytes.value().size());
  HttpResponseHead response;
  if (!parse_http_response_head(head, response)) {
    return Error{ErrorCode::protocol, "malformed session init response"};
  }
  if (response.status != 200) {
    std::string message = "session init returned HTTP " + std::to_string(response.status);
    const std::string* reason = http_header_value(response.headers, "RP-Application-Reason");
    if (reason) message += " (RP-Application-Reason: " + *reason + ")";
    const std::string* version = http_header_value(response.headers, "RP-Version");
    if (version) message += " (RP-Version: " + *version + ")";
    return Error{ErrorCode::protocol, message};
  }

  const std::string* nonce_header = http_header_value(response.headers, "RP-Nonce");
  if (!nonce_header) {
    return Error{ErrorCode::protocol, "session init response has no RP-Nonce"};
  }
  nonce_ = base64_decode(*nonce_header);
  if (nonce_.size() != 16) {
    return Error{ErrorCode::protocol, "RP-Nonce is not 16 bytes"};
  }
  return true;
}

Result<bool> Session::request_nonce_psn() {
  if (config_.psn == nullptr) {
    return Error{ErrorCode::invalid_argument, "session PSN absente"};
  }
  auto response = config_.psn->http_request(init_request(config_, true));
  if (!response) return response.error();

  std::string_view head(reinterpret_cast<const char*>(response.value().data()),
                        response.value().size());
  HttpResponseHead parsed;
  if (!parse_http_response_head(head, parsed)) {
    return Error{ErrorCode::protocol, "malformed session init response (PSN)"};
  }
  if (parsed.status != 200) {
    std::string message = "session init returned HTTP " + std::to_string(parsed.status);
    const std::string* reason = http_header_value(parsed.headers, "RP-Application-Reason");
    if (reason) message += " (RP-Application-Reason: " + *reason + ")";
    const std::string* version = http_header_value(parsed.headers, "RP-Version");
    if (version) message += " (RP-Version: " + *version + ")";
    return Error{ErrorCode::protocol, message};
  }
  const std::string* nonce_header = http_header_value(parsed.headers, "RP-Nonce");
  if (nonce_header == nullptr) {
    return Error{ErrorCode::protocol, "session init response has no RP-Nonce"};
  }
  nonce_ = base64_decode(*nonce_header);
  if (nonce_.size() != 16) {
    return Error{ErrorCode::protocol, "RP-Nonce is not 16 bytes"};
  }
  return true;
}

Result<bool> Session::send_packet(const Bytes& payload, ChunkType chunk, std::uint32_t tag) {
  Bytes datagram;
  datagram.push_back(static_cast<std::uint8_t>(PacketType::Control));
  MessageHeader header;
  header.tag = tag;
  header.key_pos_low = 0;
  header.chunk_type = chunk;
  header.chunk_flags = 0;
  header.payload_size = static_cast<std::uint16_t>(payload.size());
  Bytes encoded = encode_message_header(header);
  datagram.insert(datagram.end(), encoded.begin(), encoded.end());
  datagram.insert(datagram.end(), payload.begin(), payload.end());
  return udp_.send(datagram);
}

Result<bool> Session::send_init() {
  Bytes payload;
  put_u32(payload, tag_local_);
  put_u32(payload, kArwnd);
  put_u16(payload, kStreamCount);
  put_u16(payload, kStreamCount);
  put_u32(payload, seq_local_);
  return send_packet(payload, ChunkType::Init, 0);
}

Result<bool> Session::read_init_ack(std::uint8_t* cookie) {
  auto datagram = udp_.recv(std::chrono::milliseconds(5000));
  if (!datagram) return datagram.error();

  const Bytes& data = datagram.value();
  if (data.size() < 1 + kMessageHeaderSize) {
    return Error{ErrorCode::protocol, "malformed INIT_ACK"};
  }
  // The datagram starts with the Takion packet type byte; the message header
  // follows it (chiaki parses from buf + 1).
  const std::span<const std::uint8_t> message =
      std::span<const std::uint8_t>(data).subspan(1);
  MessageHeader header;
  if (!decode_message_header(message, header)) {
    return Error{ErrorCode::protocol, "malformed INIT_ACK"};
  }
  if (header.chunk_type != ChunkType::InitAck) {
    return Error{ErrorCode::protocol, "expected INIT_ACK"};
  }
  if (header.tag != tag_local_) {
    return Error{ErrorCode::protocol, "INIT_ACK tag mismatch"};
  }
  if (header.payload_size < 24) {
    return Error{ErrorCode::protocol, "INIT_ACK payload too short"};
  }
  Reader reader(message.subspan(kMessageHeaderSize, header.payload_size));
  std::uint32_t remote = 0;
  if (!reader.u32(remote)) return Error{ErrorCode::protocol, "INIT_ACK missing tag"};
  if (remote == 0) return Error{ErrorCode::protocol, "INIT_ACK remote tag is 0"};
  tag_remote_ = remote;

  std::uint32_t arwnd = 0;
  std::uint16_t out = 0;
  std::uint16_t in = 0;
  std::uint32_t seq = 0;
  if (!reader.u32(arwnd) || !reader.u16(out) || !reader.u16(in) || !reader.u32(seq)) {
    return Error{ErrorCode::protocol, "INIT_ACK truncated"};
  }
  if (out == 0 || in == 0 || out > kStreamCount || in < kStreamCount) {
    return Error{ErrorCode::protocol, "INIT_ACK stream counts rejected"};
  }

  std::span<const std::uint8_t> cookie_span;
  if (!reader.take(kCookieSize, cookie_span)) {
    return Error{ErrorCode::protocol, "INIT_ACK cookie truncated"};
  }
  std::copy_n(cookie_span.begin(), kCookieSize, cookie);
  return true;
}

Result<bool> Session::send_cookie(const std::uint8_t* cookie) {
  Bytes payload(cookie, cookie + kCookieSize);
  return send_packet(payload, ChunkType::Cookie, tag_remote_);
}

Result<bool> Session::read_cookie_ack() {
  auto datagram = udp_.recv(std::chrono::milliseconds(5000));
  if (!datagram) return datagram.error();
  if (datagram.value().size() < 1 + kMessageHeaderSize) {
    return Error{ErrorCode::protocol, "malformed COOKIE_ACK"};
  }
  MessageHeader header;
  const std::span<const std::uint8_t> message =
      std::span<const std::uint8_t>(datagram.value()).subspan(1);
  if (!decode_message_header(message, header)) {
    return Error{ErrorCode::protocol, "malformed COOKIE_ACK"};
  }
  if (header.chunk_type != ChunkType::CookieAck) {
    return Error{ErrorCode::protocol, "expected COOKIE_ACK"};
  }
  if (header.tag != tag_local_) {
    return Error{ErrorCode::protocol, "COOKIE_ACK tag mismatch"};
  }
  return true;
}

Result<bool> Session::open_ctrl() {
  CtrlChannel ctrl(rpcrypt_);
  auto connected = ctrl.connect(config_.console_host, config_.control_port,
                                std::chrono::milliseconds(5000));
  if (!connected) return connected;

  std::uint64_t counter = 0;
  const std::string request = ctrl_request(config_, rpcrypt_, counter, false);
  Bytes request_bytes(request.begin(), request.end());
  auto sent = ctrl.send_raw(request_bytes);
  if (!sent) return sent;

  auto head = ctrl.recv_http_head(std::chrono::milliseconds(5000));
  if (!head) return head.error();
  std::string_view head_text(reinterpret_cast<const char*>(head.value().data()),
                             head.value().size());
  HttpResponseHead response;
  if (!parse_http_response_head(head_text, response)) {
    return Error{ErrorCode::protocol, "malformed CTRL HTTP response"};
  }
  if (response.status != 200) {
    std::string message = "CTRL request returned HTTP " + std::to_string(response.status);
    const std::string* reason = http_header_value(response.headers, "RP-Application-Reason");
    if (reason) message += " (RP-Application-Reason: " + *reason + ")";
    return Error{ErrorCode::protocol, message};
  }
  ctrl.set_send_counter(counter);
  ctrl.set_recv_counter(0);
  auto result = open_ctrl(ctrl, false);
  ctrl.close();
  return result;
}

Result<bool> Session::apply_ctrl_session_id(CtrlLink& ctrl,
                                           std::span<const std::uint8_t> payload) {
  if (!parse_session_id(payload, session_id_)) {
    // The console answers "InvalidSessionId" until the launch spec is sent;
    // chiaki generates a time-based fallback and keeps going.
    const auto seconds = std::chrono::duration_cast<std::chrono::seconds>(
                             std::chrono::steady_clock::now().time_since_epoch())
                             .count();
    Bytes random(48);
    arc4random_buf(random.data(), random.size());
    session_id_ = std::to_string(seconds) + base64_encode(random);
    std::fprintf(stderr, "ctrl: invalid SESSION_ID, fallback=%s\n",
                 session_id_.c_str());
  }
  if (config_.ps5) {
    // chiaki's ctrl_enable_features: needed before the stream starts.
    static constexpr std::uint8_t dualsense[] = {0x00, 0x40, 0x00};
    static constexpr std::uint8_t connect[] = {
        0xa0, 0xab, 0x51, 0xbd, 0xd1, 0x7e, 0x00, 0x00,
        0xff, 0xff, 0xff, 0xff, 0xff, 0x00, 0x00};
    static constexpr std::uint8_t display[] = {0x00, 0x00, 0x00, 0x00};
    static constexpr std::uint8_t mic_toggle[] = {0x00, 0x01, 0x01, 0x59};
    auto sent = ctrl.send(kCtrlDualSenseFeatures, dualsense);
    if (!sent) return sent;
    sent = ctrl.send(kCtrlDualSenseConnect, connect);
    if (!sent) return sent;
    sent = ctrl.send(kCtrlMicToggle, mic_toggle);
    if (!sent) return sent;
    sent = ctrl.send(kCtrlMicToggle, mic_toggle);
    if (!sent) return sent;
    sent = ctrl.send(kCtrlDisplayDevices, display);
    if (!sent) return sent;
  }
  return true;
}

Result<bool> Session::wait_ctrl_session_id(CtrlLink& ctrl,
                                           std::chrono::milliseconds timeout) {
  bool heartbeat_seen = false;
  auto last_heartbeat_rep = std::chrono::steady_clock::now();
  const auto deadline = std::chrono::steady_clock::now() + std::chrono::seconds(40);
  while (std::chrono::steady_clock::now() < deadline) {
    auto message = ctrl.recv(timeout);
    if (!message) return message.error();

    switch (message.value().type) {
      case kCtrlHeartbeatReq: {
        auto sent = ctrl.send(kCtrlHeartbeatRep, {});
        if (!sent) return sent;
        heartbeat_seen = true;
        last_heartbeat_rep = std::chrono::steady_clock::now();
        break;
      }
      case kCtrlLoginPinReq: {
        if (config_.pin.empty()) {
          return Error{ErrorCode::protocol,
                       "console requested a PIN; pass --pin with the 8-digit code"};
        }
        Bytes pin(config_.pin.begin(), config_.pin.end());
        auto sent = ctrl.send(kCtrlLoginPinRep, pin);
        if (!sent) return sent;
        break;
      }
      case kCtrlSessionId:
        return apply_ctrl_session_id(ctrl, message.value().payload);
      default:
        break;
    }

    if (heartbeat_seen &&
        std::chrono::steady_clock::now() - last_heartbeat_rep >=
            std::chrono::milliseconds(4950)) {
      auto sent = ctrl.send(kCtrlHeartbeatRep, {});
      if (!sent) return sent;
      last_heartbeat_rep = std::chrono::steady_clock::now();
    }
  }
  return Error{ErrorCode::io, "ctrl session id not received"};
}

Result<bool> Session::open_ctrl(CtrlLink& ctrl, bool keep_open,
                                std::chrono::milliseconds timeout,
                                bool stop_after_login) {
  bool heartbeat_seen = false;
  auto last_heartbeat_rep = std::chrono::steady_clock::now();
  for (int attempt = 0; attempt < 64; ++attempt) {
    auto message = ctrl.recv(timeout);
    if (!message) return message.error();

    switch (message.value().type) {
      case kCtrlHeartbeatReq: {
        auto sent = ctrl.send(kCtrlHeartbeatRep, {});
        if (!sent) return sent;
        heartbeat_seen = true;
        last_heartbeat_rep = std::chrono::steady_clock::now();
        break;
      }
      case kCtrlLoginPinReq: {
        if (config_.pin.empty()) {
          return Error{ErrorCode::protocol,
                       "console requested a PIN; pass --pin with the 8-digit code"};
        }
        Bytes pin(config_.pin.begin(), config_.pin.end());
        auto sent = ctrl.send(kCtrlLoginPinRep, pin);
        if (!sent) return sent;
        break;
      }
      case kCtrlLogin: {
        if (!message.value().payload.empty() && message.value().payload[0] != 0) {
          std::fprintf(stderr,
                       "ctrl: login state=%u (1 = wrong PIN; the console may continue)\n",
                       static_cast<unsigned>(message.value().payload[0]));
        } else if (stop_after_login) {
          return true;
        }
        break;
      }
      case kCtrlSessionId: {
        auto applied = apply_ctrl_session_id(ctrl, message.value().payload);
        if (!applied) return applied;
        if (!keep_open) ctrl.close();
        return true;
      }
      default:
        break;
    }

    if (heartbeat_seen &&
        std::chrono::steady_clock::now() - last_heartbeat_rep >=
            std::chrono::milliseconds(4950)) {
      auto sent = ctrl.send(kCtrlHeartbeatRep, {});
      if (!sent) return sent;
      last_heartbeat_rep = std::chrono::steady_clock::now();
    }
  }
  return Error{ErrorCode::io, "ctrl session id not received"};
}

Result<bool> Session::takion_handshake() {
  if (config_.psn == nullptr) {
    auto opened = udp_.open(config_.console_host, config_.media_port);
    if (!opened) return opened;
  }

  std::uint8_t cookie[kCookieSize]{};
  bool acked = false;
  for (int attempt = 0; attempt < 3 && !acked; ++attempt) {
    auto sent = send_init();
    if (!sent) return sent;
    auto received = read_init_ack(cookie);
    if (received) {
      acked = true;
    } else if (received.error().code != ErrorCode::io) {
      return received;
    }
  }
  if (!acked) return Error{ErrorCode::io, "Takion INIT_ACK timed out"};

  bool cookie_acked = false;
  for (int attempt = 0; attempt < 3 && !cookie_acked; ++attempt) {
    auto sent = send_cookie(cookie);
    if (!sent) return sent;
    auto received = read_cookie_ack();
    if (received) {
      cookie_acked = true;
    } else if (received.error().code != ErrorCode::io) {
      return received;
    }
  }
  if (!cookie_acked) return Error{ErrorCode::io, "Takion COOKIE_ACK timed out"};

  return true;
}

std::string Session::build_launch_spec() const {
  const VideoMode& mode = config_.mode;
  std::string spec = "{";
  spec += "\"sessionId\":\"sessionId4321\",";
  spec += "\"streamResolutions\":[{\"resolution\":{\"width\":" + std::to_string(mode.width) +
          ",\"height\":" + std::to_string(mode.height) + "},\"maxFps\":" +
          std::to_string(mode.fps) + ",\"score\":10}],";
  spec += "\"network\":{\"bwKbpsSent\":" + std::to_string(mode.max_bitrate_kbps) +
          ",\"bwLoss\":0.001000,\"mtu\":" + std::to_string(config_.mtu) + ",\"rtt\":" +
          std::to_string(config_.rtt_ms) + ",\"ports\":[53,2053]},";
  spec += "\"slotId\":1,";
  spec +=
      "\"appSpecification\":{\"minFps\":30,\"minBandwidth\":0,\"extTitleId\":\"ps3\","
      "\"version\":1,\"timeLimit\":1,\"startTimeout\":100,\"afkTimeout\":100,"
      "\"afkTimeoutDisconnect\":100},";
  spec +=
      "\"konan\":{\"ps3AccessToken\":\"accessToken\",\"ps3RefreshToken\":\"refreshToken\"},";
  spec +=
      "\"requestGameSpecification\":{\"model\":\"bravia_tv\",\"platform\":\"android\","
      "\"audioChannels\":\"5.1\",\"language\":\"sp\",\"acceptButton\":\"X\","
      "\"connectedControllers\":[\"xinput\",\"ds3\",\"ds4\"],\"yuvCoefficient\":\"bt601\","
      "\"videoEncoderProfile\":\"hw4.1\",\"audioEncoderProfile\":\"audio1\"";
  if (config_.ps5) spec += ",\"adaptiveStreamMode\": \"resize\"";
  spec += "},";
  spec +=
      "\"userProfile\":{\"onlineId\":\"psnId\",\"npId\":\"npId\",\"region\":\"US\","
      "\"languagesUsed\":[\"en\",\"jp\"]},";
  spec += "\"videoCodec\":\"hevc\",";
  spec += std::string("\"dynamicRange\":\"") + (mode.hdr ? "HDR" : "SDR") + "\",";
  spec += "\"handshakeKey\":\"" + base64_encode(handshake_key_) + "\"";
  spec += "}";
  return spec;
}

Result<bool> Session::send_data(std::uint16_t channel, std::span<const std::uint8_t> data,
                                bool first, bool last) {
  std::uint64_t key_pos = 0;
  if (local_crypt_) {
    key_pos = key_pos_local_;
    key_pos_local_ += data.size() + data.size() % kGkBlockSize;
  }

  Bytes datagram;
  datagram.push_back(static_cast<std::uint8_t>(PacketType::Control));
  MessageHeader header;
  header.tag = tag_remote_;
  header.key_pos_low = static_cast<std::uint32_t>(key_pos);
  header.chunk_type = ChunkType::Data;
  header.chunk_flags = last ? 1 : 0;
  header.payload_size = static_cast<std::uint16_t>((first ? 9 : 8) + data.size());
  Bytes encoded = encode_message_header(header);
  datagram.insert(datagram.end(), encoded.begin(), encoded.end());
  put_u32(datagram, seq_local_++);
  put_u16(datagram, channel);
  put_u16(datagram, 0);
  if (first) datagram.push_back(0);
  datagram.insert(datagram.end(), data.begin(), data.end());

  if (local_crypt_) {
    Bytes hashed = datagram;
    std::fill(hashed.begin() + 9, hashed.begin() + 13, 0);
    Bytes mac = local_crypt_->gmac(key_pos, hashed);
    std::copy(mac.begin(), mac.end(), datagram.begin() + 5);
  }
  return udp_.send(datagram);
}

Result<bool> Session::send_data_ack(std::uint32_t seq) {
  std::uint64_t key_pos = 0;
  if (local_crypt_) {
    const std::size_t packet_size = 1 + kMessageHeaderSize + 0xc;
    key_pos = key_pos_local_;
    key_pos_local_ += packet_size + packet_size % kGkBlockSize;
  }

  Bytes datagram;
  datagram.push_back(static_cast<std::uint8_t>(PacketType::Control));
  MessageHeader header;
  header.tag = tag_remote_;
  header.key_pos_low = static_cast<std::uint32_t>(key_pos);
  header.chunk_type = ChunkType::DataAck;
  header.chunk_flags = 0;
  header.payload_size = 0xc;
  Bytes encoded = encode_message_header(header);
  datagram.insert(datagram.end(), encoded.begin(), encoded.end());
  put_u32(datagram, seq);
  put_u32(datagram, kArwnd);
  put_u16(datagram, 0);
  put_u16(datagram, 0);

  if (local_crypt_) {
    Bytes hashed = datagram;
    std::fill(hashed.begin() + 9, hashed.begin() + 13, 0);
    Bytes mac = local_crypt_->gmac(key_pos, hashed);
    std::copy(mac.begin(), mac.end(), datagram.begin() + 5);
  }
  return udp_.send(datagram);
}

Result<bool> Session::send_microphone_enable() {
  // chiaki's enable_microphone: STREAMINFO carrying the client's mic audio
  // header (bits=1, channels=16, 48000 Hz, 480 samples, unknown=1).
  static constexpr std::uint8_t kAudioHeader[] = {
      0x01, 0x10, 0x00, 0x00, 0xbb, 0x80, 0x00,
      0x00, 0x01, 0xe0, 0x00, 0x00, 0x00, 0x01};
  StreamInfo info;
  info.audio_header.assign(kAudioHeader, kAudioHeader + sizeof(kAudioHeader));
  Bytes message = encode_stream_info(info);
  return send_data(1, message, true, true);
}

Result<bool> Session::send_heartbeat() {
  Bytes message = encode_type_only(kPayloadHeartbeat);
  return send_data(1, message, true, true);
}

Result<bool> Session::send_disconnect() {
  if (!connected_ || !local_crypt_) return true;
  Bytes message = encode_disconnect("Client Disconnecting");
  return send_data(1, message, true, true);
}

Result<bool> Session::send_controller_connection() {
  Bytes message = encode_controller_connection(0, true, 6);
  return send_data(1, message, true, true);
}

Result<Session::DataMessage> Session::recv_data_message(std::uint16_t channel, bool ack) {
  for (int attempt = 0; attempt < 64; ++attempt) {
    auto datagram = udp_.recv(std::chrono::milliseconds(5000));
    if (!datagram) return datagram.error();
    const Bytes& data = datagram.value();
    if (data.size() < 1 + kMessageHeaderSize + 9) continue;
    const std::span<const std::uint8_t> message_view =
        std::span<const std::uint8_t>(data).subspan(1);

    MessageHeader header;
    if (!decode_message_header(message_view, header)) {
      if (std::getenv("REFLET_TAKION_TRACE") != nullptr) {
        std::fprintf(stderr, "takion rx: malformed (%zu o)\n", data.size());
      }
      continue;
    }
    if (std::getenv("REFLET_TAKION_TRACE") != nullptr) {
      unsigned channel_trace = 0xffffu;
      if (message_view.size() >= kMessageHeaderSize + 6) {
        channel_trace = static_cast<unsigned>(
            (message_view[kMessageHeaderSize + 4] << 8) |
            message_view[kMessageHeaderSize + 5]);
      }
      std::fprintf(stderr, "takion rx: chunk=0x%x flags=0x%x size=%zu ch=%u\n",
                   static_cast<unsigned>(header.chunk_type), header.chunk_flags,
                   data.size(), channel_trace);
      if (header.chunk_type == ChunkType::DataAck &&
          message_view.size() >= kMessageHeaderSize + 4) {
        const std::uint32_t acked =
            (static_cast<std::uint32_t>(message_view[kMessageHeaderSize]) << 24) |
            (static_cast<std::uint32_t>(message_view[kMessageHeaderSize + 1]) << 16) |
            (static_cast<std::uint32_t>(message_view[kMessageHeaderSize + 2]) << 8) |
            message_view[kMessageHeaderSize + 3];
        std::fprintf(stderr, "takion ack: seq=0x%x\n", acked);
      }
    }
    if (header.chunk_type != ChunkType::Data) continue;

    std::uint16_t message_channel =
        static_cast<std::uint16_t>((message_view[kMessageHeaderSize + 4] << 8) |
                                   message_view[kMessageHeaderSize + 5]);
    if (channel != 0xffff && message_channel != channel) continue;

    // Single-fragment assumption: the console answers in one datagram.
    if ((header.chunk_flags & 0x1) == 0) continue;
    std::size_t end = kMessageHeaderSize + header.payload_size;
    if (end > message_view.size()) continue;

    const std::size_t payload_size = header.payload_size;
    const std::size_t prefix = data_fragments_.empty() ? 9 : 8;
    if (payload_size < prefix) continue;

    DataMessage fragment;
    fragment.seq =
        (static_cast<std::uint32_t>(message_view[kMessageHeaderSize]) << 24) |
        (static_cast<std::uint32_t>(message_view[kMessageHeaderSize + 1]) << 16) |
        (static_cast<std::uint32_t>(message_view[kMessageHeaderSize + 2]) << 8) |
        message_view[kMessageHeaderSize + 3];
    fragment.channel = message_channel;
    fragment.payload.assign(message_view.begin() + kMessageHeaderSize + prefix,
                            message_view.begin() + end);
    data_fragments_[fragment.seq] = std::move(fragment.payload);

    if ((header.chunk_flags & 0x1) == 0) continue;

    DataMessage message;
    message.channel = message_channel;
    for (const auto& entry : data_fragments_) {
      message.seq = entry.first;
      message.payload.insert(message.payload.end(), entry.second.begin(), entry.second.end());
    }
    data_fragments_.clear();

    if (ack) {
      auto acked = send_data_ack(message.seq);
      if (!acked) return acked.error();
    }
    return message;
  }
  return Error{ErrorCode::io, "no matching data message"};
}

Result<bool> Session::send_big() {
  if (!ecdh_.ok()) return Error{ErrorCode::unavailable, "ECDH key generation failed"};

  handshake_key_.resize(kHandshakeKeySize);
  std::random_device device;
  for (std::size_t i = 0; i < handshake_key_.size(); i += 4) {
    std::uint32_t value = device();
    for (std::size_t j = 0; j < 4 && i + j < handshake_key_.size(); ++j) {
      handshake_key_[i + j] = static_cast<std::uint8_t>(value >> (8 * j));
    }
  }

  std::string spec = build_launch_spec();
  if (spec.empty()) return Error{ErrorCode::protocol, "launch spec formatting failed"};
  if (std::getenv("REFLET_PSN_DEBUG") != nullptr) {
    std::fprintf(stderr, "psn-debug: launch spec=%s\n", spec.c_str());
  }

  // chiaki encrypts a zero buffer with RpCrypt counter 0 (the keystream), then
  // XORs it with the JSON plaintext (including the trailing NUL).
  spec.push_back('\0');
  Bytes spec_plain(spec.begin(), spec.end());
  Bytes zeros(spec_plain.size(), 0);
  Bytes spec_enc = rpcrypt_.encrypt(0, zeros);
  if (spec_enc.size() != spec_plain.size()) {
    return Error{ErrorCode::protocol, "launch spec encryption failed"};
  }
  for (std::size_t i = 0; i < spec_enc.size(); ++i) {
    spec_enc[i] ^= spec_plain[i];
  }

  BigMessage big;
  // The stream connection always uses 12 on PS5 (9 on PS4), regardless of the
  // version negotiated during Senkusha.
  big.client_version = config_.ps5 ? 12 : 9;
  big.session_key = session_id_;
  big.launch_spec_base64 = base64_encode(spec_enc);
  big.encrypted_key = {0, 0, 0, 0};
  big.ecdh_pub_key = ecdh_.public_key();
  big.ecdh_sig = ecdh_.sign(handshake_key_);

  Bytes message = encode_big(big);
  if (std::getenv("REFLET_PSN_DEBUG") != nullptr) {
    std::fprintf(stderr, "psn-debug: big raw=");
    for (std::uint8_t byte : message) std::fprintf(stderr, "%02x", byte);
    std::fprintf(stderr, "\n");
    std::fprintf(stderr,
                 "psn-debug: big v=%u session_key=%zu spec_b64=%zu ecdh_key=%zu "
                 "ecdh_sig=%zu encoded=%zu\n",
                 big.client_version, big.session_key.size(),
                 big.launch_spec_base64.size(), big.ecdh_pub_key.size(),
                 big.ecdh_sig.size(), message.size());
  }
  // chiaki subtracts 50 bytes from the measured MTU before fragmenting.
  const std::size_t safe_mtu =
      config_.mtu > 50 ? static_cast<std::size_t>(config_.mtu) - 50 : config_.mtu;
  std::size_t offset = 0;
  bool first = true;
  while (offset < message.size()) {
    std::size_t limit = first ? safe_mtu - 26 : safe_mtu - 25;
    std::size_t chunk = std::min(limit, message.size() - offset);
    bool last = offset + chunk >= message.size();
    auto sent = send_data(1, std::span<const std::uint8_t>(message).subspan(offset, chunk),
                          first, last);
    if (!sent) return sent;
    offset += chunk;
    first = false;
  }
  return true;
}

Result<bool> Session::read_stream_info() {
  auto message = recv_data_message(0xffff);
  if (!message) return message.error();

  StreamInfo info;
  if (!decode_stream_info(message.value().payload, info)) {
    return Error{ErrorCode::protocol, "malformed STREAMINFO"};
  }
  resolutions_ = info.resolutions;
  audio_header_ = info.audio_header;

  if (config_.audio_enabled) {
    const AudioFormatInfo format = parse_opus_header(audio_header_);
    audio_ = std::make_unique<AudioSink>();
    auto started = audio_->start(audio_header_);
    if (!started) {
      std::fprintf(stderr, "audio: output unavailable (%s)\n",
                   started.error().message.c_str());
      audio_.reset();
    } else {
      audio_->set_volume(config_.audio_volume);
      audio_->set_muted(config_.audio_muted);
      std::fprintf(stderr, "audio: %d channels, %d Hz, header=", format.channels,
                   format.sample_rate);
      for (std::uint8_t byte : audio_header_) std::fprintf(stderr, "%02x", byte);
      std::fprintf(stderr, "\n");
    }
  }

  decoder_ = std::make_unique<VideoDecoder>();
  if (decoder_->available() && !resolutions_.empty()) {
    const Resolution& profile = resolutions_.front();
    std::fprintf(stderr, "psn-connect: decoder available, header=%zu\n",
                 profile.video_header.size());
    if (!profile.video_header.empty()) {
      auto configured = decoder_->configure(profile.video_header, static_cast<std::uint16_t>(profile.width),
                                           static_cast<std::uint16_t>(profile.height));
      if (!configured) {
        std::fprintf(stderr, "psn-connect: decoder configure failed\n");
        decoder_.reset();
      }
    }
  } else {
    std::fprintf(stderr, "psn-connect: decoder unavailable\n");
  }
  return true;
}

Result<std::vector<Session::AvData>> Session::run_stream(std::size_t limit,
                                                         std::chrono::milliseconds budget) {
  std::vector<AvData> out;
  if (!remote_crypt_) {
    return Error{ErrorCode::unavailable, "stream keys are not derived"};
  }

  // Wait briefly for the first datagram, then drain everything already queued.
  // Sampling a fixed small number of packets per pass is what let the kernel
  // buffer grow without bound, so the picture fell further behind with no way
  // to catch up.
  const auto first_wait = config_.psn != nullptr ? std::chrono::milliseconds(8)
                                                 : std::chrono::milliseconds(500);
  const bool collect = budget.count() > 0;
  const auto collect_deadline = std::chrono::steady_clock::now() + budget;
  const bool stats = std::getenv("REFLET_STREAM_STATS") != nullptr;
  for (std::size_t i = 0; i < limit; ++i) {
    if (std::getenv("REFLET_TAKION_TRACE") != nullptr && i % 100 == 0) {
      std::fprintf(stderr, "stream progress: i=%zu decoded=%u\n", i,
                   decoder_ ? decoder_->decoded_count() : 0);
    }
    if (config_.psn != nullptr) {
      auto polled = poll_psn_ctrl(std::chrono::milliseconds(0));
      if (!polled) return polled.error();
      const auto heartbeat_now = std::chrono::steady_clock::now();
      if (last_heartbeat_.time_since_epoch().count() == 0 ||
          heartbeat_now - last_heartbeat_ >= std::chrono::seconds(1)) {
        auto heartbeat = send_heartbeat();
        if (!heartbeat) return heartbeat.error();
        last_heartbeat_ = heartbeat_now;
      }
    }
    auto datagram = udp_.recv(collect ? std::chrono::milliseconds(250)
                                      : (i == 0 ? first_wait : std::chrono::milliseconds(0)));
    if (!datagram) {
      if (datagram.error().code != ErrorCode::io) return datagram.error();
      if (collect) {
        // Fixed-sample mode keeps waiting, as --stream has always done.
        if (std::chrono::steady_clock::now() >= collect_deadline) {
          if (out.empty()) return datagram.error();
          break;
        }
        continue;
      }
      // An empty socket is a normal outcome, not a session error: hand control
      // back so the caller can present and sample input.
      break;
    }
    const Bytes& data = datagram.value();
    if (data.empty()) continue;
    last_packet_ = std::chrono::steady_clock::now();
    if (std::getenv("REFLET_TAKION_TRACE") != nullptr) {
      std::fprintf(stderr, "stream rx: type=0x%02x size=%zu\n",
                   static_cast<unsigned>(data[0] & 0x0f), data.size());
      if ((data[0] & 0x0f) == 0 && data.size() > 1 + kMessageHeaderSize + 9) {
        const auto head = std::span<const std::uint8_t>(data).subspan(1);
        MessageHeader h;
        if (decode_message_header(head, h) && h.chunk_type == ChunkType::Data) {
          const std::uint16_t ch =
              static_cast<std::uint16_t>((head[kMessageHeaderSize + 4] << 8) |
                                         head[kMessageHeaderSize + 5]);
          const std::uint8_t* proto = head.data() + kMessageHeaderSize + 9;
          std::fprintf(stderr, "stream ctrl: ch=%u proto=%02x %02x %02x\n", ch,
                       proto[0], proto[1], proto[2]);
        }
      }
    }

    PacketType type = base_type_of(data[0]);
    if (type == PacketType::Control) {
      handle_control_packet(data);
      continue;
    }
    if (type != PacketType::Video && type != PacketType::Audio) continue;

    AvPacket packet;
    if (!parse_av_packet(data, config_.ps5, packet)) continue;

    AvData frame;
    frame.video = packet.is_video;
    frame.frame_index = packet.frame_index;
    frame.codec = packet.codec;
    frame.payload.assign(packet.payload.begin(), packet.payload.end());
    remote_crypt_->crypt(packet.key_pos_low + kGkBlockSize, frame.payload.data(),
                         frame.payload.size());
    if (stats) {
      ++rx_packets_;
      rx_bytes_ += data.size();
      if (packet.is_video) ++rx_units_;
    }

    if (std::getenv("REFLET_TAKION_TRACE") != nullptr && packet.is_video) {
      std::fprintf(stderr,
                   "av: frame=%u unit=%u/%u fec=%u codec=%u size=%zu\n",
                   packet.frame_index, packet.unit_index, packet.units_in_frame_total,
                   packet.units_in_frame_fec, packet.codec, frame.payload.size());
    }

    if (packet.is_video && decoder_ && decoder_->available()) {
      auto assembled = assembler_.push(packet, frame.payload);
      if (assembled) {
        if (stats) ++rx_frames_;
        const std::uint32_t fps = config_.mode.fps == 0 ? 60 : config_.mode.fps;
        const std::int64_t pts_us =
            static_cast<std::int64_t>(assembled->frame_index) * 1000000 / fps;
        if (std::getenv("REFLET_TAKION_TRACE") != nullptr) {
          std::fprintf(stderr, "decode: frame=%u bytes=%zu\n",
                       assembled->frame_index, assembled->data.size());
        }
        auto decoded = decoder_->decode(assembled->data, pts_us);
        if (std::getenv("REFLET_TAKION_TRACE") != nullptr) {
          std::fprintf(stderr, "decode: returned ok=%d\n", decoded ? 1 : 0);
        }
        if (!decoded && std::getenv("REFLET_TAKION_TRACE") != nullptr) {
          std::fprintf(stderr, "decode failed: %s\n", decoded.error().message.c_str());
        }
      }
    }
    if (!packet.is_video && audio_) {
      ++rx_audio_packets_;
      push_audio_unit(packet, frame.payload);
      if (!audio_diag_done_) {
        const auto now = std::chrono::steady_clock::now();
        if (audio_diag_since_.time_since_epoch().count() == 0) audio_diag_since_ = now;
        if (now - audio_diag_since_ >= std::chrono::seconds(3)) {
          std::fprintf(stderr,
                       "audio: %llu packets, %llu units, %llu failures, %llu haptics\n",
                       static_cast<unsigned long long>(rx_audio_packets_),
                       static_cast<unsigned long long>(audio_units_decoded_),
                       static_cast<unsigned long long>(audio_decode_failures_),
                       static_cast<unsigned long long>(audio_haptics_dropped_));
          audio_diag_done_ = true;
        }
      }
    }
    if (stats) {
      const auto now = std::chrono::steady_clock::now();
      if (stats_since_.time_since_epoch().count() == 0) stats_since_ = now;
      const auto elapsed = std::chrono::duration_cast<std::chrono::milliseconds>(
                               now - stats_since_)
                               .count();
      if (elapsed >= 1000) {
        const double seconds = static_cast<double>(elapsed) / 1000.0;
        int backlog = 0;
        if (auto pending = udp_.pending_bytes()) backlog = pending.value();
        std::fprintf(stderr,
                     "stream stats: %.0f pkts/s %.1f Mbit/s %.0f units/s %.1f au/s "
                     "decode=%u socket_backlog=%d audio=%.0f pak/s units=%llu "
                     "fail=%llu underruns=%u\n",
                     static_cast<double>(rx_packets_) / seconds,
                     static_cast<double>(rx_bytes_) * 8.0 / seconds / 1e6,
                     static_cast<double>(rx_units_) / seconds,
                     static_cast<double>(rx_frames_) / seconds,
                     decoder_ ? decoder_->decoded_count() : 0U, backlog,
                     static_cast<double>(rx_audio_packets_) / seconds,
                     static_cast<unsigned long long>(audio_units_decoded_),
                     static_cast<unsigned long long>(audio_decode_failures_),
                     audio_ ? audio_->underruns() : 0U);
        rx_packets_ = 0;
        rx_bytes_ = 0;
        rx_units_ = 0;
        rx_frames_ = 0;
        rx_audio_packets_ = 0;
        stats_since_ = now;
      }
    }
    out.push_back(std::move(frame));
  }
  return out;
}

void* Session::last_decoded_frame() const {
  return decoder_ ? decoder_->last_frame() : nullptr;
}

namespace {

// 16-bit serial number comparison, wrap-aware.
bool audio_seq_gt(std::uint16_t a, std::uint16_t b) {
  return static_cast<std::int16_t>(static_cast<std::uint16_t>(a - b)) > 0;
}

}  // namespace

bool Session::store_audio_frame(std::uint16_t index, const std::uint8_t* data,
                                std::size_t size) {
  for (const AudioSlot& slot : audio_slots_) {
    if (slot.occupied && slot.index == index) return false;
  }

  int free_slot = -1;
  for (std::size_t i = 0; i < kAudioSlots; ++i) {
    if (!audio_slots_[i].occupied) {
      free_slot = static_cast<int>(i);
      break;
    }
  }
  if (free_slot < 0) {
    // Full: drop the newest, like chiaki, unless the incoming frame is older.
    int newest = -1;
    for (std::size_t i = 0; i < kAudioSlots; ++i) {
      if (!audio_slots_[i].occupied) continue;
      if (newest < 0 || audio_seq_gt(audio_slots_[i].index, audio_slots_[newest].index)) {
        newest = static_cast<int>(i);
      }
    }
    if (newest < 0) return false;
    if (audio_seq_gt(index, audio_slots_[newest].index)) return false;
    free_slot = newest;
    --audio_slot_count_;
  }

  AudioSlot& slot = audio_slots_[free_slot];
  slot.index = index;
  slot.occupied = true;
  slot.data.assign(data, data + size);
  ++audio_slot_count_;
  return true;
}

void Session::drain_audio_frames() {
  if (!audio_playback_started_) {
    if (audio_slot_count_ < 3) return;
    int oldest = -1;
    for (std::size_t i = 0; i < kAudioSlots; ++i) {
      if (!audio_slots_[i].occupied) continue;
      if (oldest < 0 || audio_seq_gt(audio_slots_[oldest].index, audio_slots_[i].index)) {
        oldest = static_cast<int>(i);
      }
    }
    if (oldest < 0) return;
    audio_next_index_ = audio_slots_[oldest].index;
    audio_playback_started_ = true;
  }

  for (;;) {
    int found = -1;
    for (std::size_t i = 0; i < kAudioSlots; ++i) {
      if (audio_slots_[i].occupied && audio_slots_[i].index == audio_next_index_) {
        found = static_cast<int>(i);
        break;
      }
    }
    if (found < 0) {
      // Missing frame: wait for it, but jump to the oldest buffered frame if it
      // never arrives, so a loss cannot stall playback forever.
      if (audio_slot_count_ > 0 && ++audio_stall_ >= 8) {
        int oldest = -1;
        for (std::size_t i = 0; i < kAudioSlots; ++i) {
          if (!audio_slots_[i].occupied) continue;
          if (oldest < 0 ||
              audio_seq_gt(audio_slots_[oldest].index, audio_slots_[i].index)) {
            oldest = static_cast<int>(i);
          }
        }
        if (oldest < 0) break;
        audio_next_index_ = audio_slots_[oldest].index;
        audio_stall_ = 0;
        continue;
      }
      break;
    }

    AudioSlot& slot = audio_slots_[found];
    if (audio_ && !slot.data.empty()) {
      auto submitted = audio_->submit(slot.data);
      if (submitted) {
        ++audio_units_decoded_;
      } else {
        ++audio_decode_failures_;
      }
    }
    slot.occupied = false;
    slot.data.clear();
    --audio_slot_count_;
    ++audio_next_index_;
    audio_stall_ = 0;
  }
}

void Session::push_audio_unit(const AvPacket& packet, const Bytes& payload) {
  if (!audio_) return;
  if (packet.is_haptics) {
    ++audio_haptics_dropped_;
    return;
  }

  // Audio framing: unit size in the high byte, source units in bits 0-3, FEC
  // units in bits 4-7. Units are consecutive Opus packets of unit_size bytes.
  const std::uint8_t unit_size =
      static_cast<std::uint8_t>((packet.units_in_frame_fec >> 8) & 0xff);
  const std::uint8_t source_units =
      static_cast<std::uint8_t>(packet.units_in_frame_fec & 0x0f);
  const std::uint8_t fec_units =
      static_cast<std::uint8_t>((packet.units_in_frame_fec >> 4) & 0x0f);
  if (unit_size == 0 || source_units == 0) return;
  if (static_cast<std::uint16_t>(source_units + fec_units) !=
      packet.units_in_frame_total) {
    return;
  }
  if (payload.size() !=
      static_cast<std::size_t>(unit_size) * packet.units_in_frame_total) {
    return;
  }

  for (std::uint8_t i = 0; i < source_units; ++i) {
    store_audio_frame(static_cast<std::uint16_t>(packet.frame_index + i),
                      payload.data() + static_cast<std::size_t>(i) * unit_size,
                      unit_size);
  }
  // FEC units protect earlier frames; nothing to decode from them here.
  drain_audio_frames();
}

void Session::set_audio_volume(int volume_0_100) {
  config_.audio_volume = std::clamp(volume_0_100, 0, 100);
  if (audio_) audio_->set_volume(config_.audio_volume);
}

void Session::set_audio_muted(bool muted) {
  config_.audio_muted = muted;
  if (audio_) audio_->set_muted(muted);
}

int Session::audio_volume() const { return config_.audio_volume; }

bool Session::audio_muted() const { return config_.audio_muted; }

std::uint32_t Session::audio_underruns() const {
  return audio_ ? audio_->underruns() : 0;
}

Result<bool> Session::send_feedback_state(const ControllerState& state) {
  if (!local_crypt_) return Error{ErrorCode::unavailable, "session keys not derived"};
  Bytes payload = encode_feedback_state(state);

  std::uint64_t key_pos = key_pos_local_;
  std::size_t advance = payload.size() + kGkBlockSize;
  key_pos_local_ += advance + advance % kGkBlockSize;
  local_crypt_->crypt(key_pos + kGkBlockSize, payload.data(), payload.size());

  Bytes packet;
  packet.push_back(static_cast<std::uint8_t>(PacketType::FeedbackState));
  put_u16(packet, state_seq_++);
  packet.push_back(0);
  put_u32(packet, static_cast<std::uint32_t>(key_pos));
  put_u32(packet, 0);
  packet.insert(packet.end(), payload.begin(), payload.end());

  Bytes mac = local_crypt_->gmac(key_pos, packet);
  std::copy(mac.begin(), mac.end(), packet.begin() + 8);
  return udp_.send(packet);
}

Result<bool> Session::send_history_packet(std::uint16_t seq, std::uint8_t event_count,
                                          std::span<const std::uint8_t> payload) {
  if (!local_crypt_) return Error{ErrorCode::unavailable, "session keys not derived"};
  Bytes data(payload.begin(), payload.end());

  std::uint64_t key_pos = key_pos_local_;
  std::size_t advance = data.size() + kGkBlockSize;
  key_pos_local_ += advance + advance % kGkBlockSize;
  local_crypt_->crypt(key_pos + kGkBlockSize, data.data(), data.size());

  Bytes packet;
  packet.push_back(static_cast<std::uint8_t>(PacketType::FeedbackHistory));
  put_u16(packet, seq);
  packet.push_back(static_cast<std::uint8_t>(event_count > 0 ? event_count - 1 : 0));
  put_u32(packet, static_cast<std::uint32_t>(key_pos));
  put_u32(packet, 0);
  packet.insert(packet.end(), data.begin(), data.end());

  Bytes mac = local_crypt_->gmac(key_pos, packet);
  std::copy(mac.begin(), mac.end(), packet.begin() + 8);
  return udp_.send(packet);
}

Result<bool> Session::send_feedback_history(std::span<const HistoryEvent> events) {
  if (!local_crypt_) return Error{ErrorCode::unavailable, "session keys not derived"};
  if (events.empty()) return true;

  for (const HistoryEvent& event : events) {
    history_events_.push_back(event);
    ++history_seq_;  // one sequence number per event, like chiaki
  }
  while (history_events_.size() > 16) history_events_.pop_front();

  // Repeat the most recent events so a lost packet cannot leave a button
  // stuck: the console dedupes by event sequence numbers.
  const std::size_t repeat = std::min<std::size_t>(history_events_.size(), 8);
  Bytes payload;
  for (std::size_t i = history_events_.size() - repeat; i < history_events_.size(); ++i) {
    const HistoryEvent& event = history_events_[i];
    payload.insert(payload.end(), event.buf, event.buf + event.len);
  }
  if (payload.size() > 255) payload.resize(255);

  const std::uint16_t seq = static_cast<std::uint16_t>(history_seq_ - 1);
  {
    std::fprintf(stderr, "feedback: history seq=%u count=%zu window=%zu bytes=", seq,
                 repeat, history_events_.size());
    for (std::uint8_t byte : payload) std::fprintf(stderr, "%02x", byte);
    std::fprintf(stderr, "\n");
  }
  auto sent = send_history_packet(seq, static_cast<std::uint8_t>(repeat), payload);
  if (sent) {
    history_last_payload_ = payload;
    history_last_count_ = static_cast<std::uint8_t>(repeat);
    history_last_seq_ = seq;
    history_last_sent_ = std::chrono::steady_clock::now();
    history_tail_index_ = 0;
  }
  return sent;
}

void Session::poll_feedback() {
  // History is sent once over UDP without acknowledgement. chiaki repeats the
  // last packet at these offsets so a lost release is still delivered.
  static constexpr std::uint64_t kTailMs[] = {20, 50, 100, 200};
  constexpr std::uint8_t kTailCount = 4;
  if (history_last_payload_.empty() || history_tail_index_ >= kTailCount) return;
  const auto now = std::chrono::steady_clock::now();
  if (now < history_last_sent_ + std::chrono::milliseconds(kTailMs[history_tail_index_])) {
    return;
  }
  auto sent = send_history_packet(history_last_seq_, history_last_count_,
                                  history_last_payload_);
  if (sent) ++history_tail_index_;
}

double Session::seconds_since_packet() const {
  if (last_packet_.time_since_epoch().count() == 0) return 0.0;
  return std::chrono::duration<double>(std::chrono::steady_clock::now() - last_packet_)
      .count();
}

void Session::handle_control_packet(std::span<const std::uint8_t> datagram) {
  if (datagram.size() < 1 + kMessageHeaderSize + 9) return;
  auto message = datagram.subspan(1);
  MessageHeader header;
  if (!decode_message_header(message, header)) return;
  if (header.chunk_type != ChunkType::Data) return;
  auto payload = message.subspan(kMessageHeaderSize);
  if (payload.size() < 9 || payload[8] != 0) return;  // protobuf payloads only

  ProtoReader outer(payload.subspan(9));
  ProtoField field;
  std::uint32_t type = 0;
  std::span<const std::uint8_t> inner;
  while (outer.next(field)) {
    if (field.number == 1 && field.wire == 0) {
      type = static_cast<std::uint32_t>(field.varint);
    }
    if (field.number == 10 && field.wire == 2) inner = field.bytes;
  }

  if (type == kPayloadDisconnect) {
    std::string reason;
    if (!inner.empty()) {
      ProtoReader inner_reader(inner);
      ProtoField inner_field;
      while (inner_reader.next(inner_field)) {
        if (inner_field.number == 1 && inner_field.wire == 2) {
          reason.assign(inner_field.bytes.begin(), inner_field.bytes.end());
        }
      }
    }
    remote_disconnected_ = true;
    std::fprintf(stderr, "stream: remote disconnect: %s\n",
                 reason.empty() ? "(no reason)" : reason.c_str());
  } else if (type != kPayloadHeartbeat && type != kPayloadStreamInfoAck) {
    std::fprintf(stderr, "stream: control message type=%u\n", type);
  }
}

std::uint32_t Session::decoded_frames() const {
  return decoder_ ? decoder_->decoded_count() : 0;
}

Result<bool> Session::send_stream_info_ack() {
  Bytes message = encode_type_only(kPayloadStreamInfoAck);
  return send_data(9, message, true, true);
}

void Session::start_takion_session() {
  std::random_device device;
  tag_local_ = (static_cast<std::uint32_t>(device()) & 0x7fffffffu) | 1u;
  seq_local_ = static_cast<std::uint32_t>(device()) & 0x7fffffffu;
  tag_remote_ = 0;
}

Result<bool> Session::negotiate_takion_version() {
  const std::uint32_t versions[] = {9};
  auto sent = send_data(
      1, encode_takion_protocol_request(versions), true, true);
  if (!sent) return sent;

  const auto deadline = std::chrono::steady_clock::now() + std::chrono::seconds(10);
  while (std::chrono::steady_clock::now() < deadline) {
    auto message = recv_data_message(0xffff, true);
    if (!message) {
      if (message.error().code == ErrorCode::io) continue;
      return message.error();
    }
    std::uint32_t version = 0;
    std::fprintf(stderr, "takion ack candidate: %zu bytes\n",
                 message.value().payload.size());
    if (decode_takion_protocol_ack(message.value().payload, version)) {
      takion_version_ = version;
      std::fprintf(stderr, "psn-connect: takion version=%u\n", version);
      return true;
    }
  }
  return Error{ErrorCode::io, "Takion protocol ack timed out"};
}

Result<bool> Session::send_senkusha_big() {
  // chiaki's Senkusha opening BIG: client_version 9 with empty fields.
  static constexpr std::uint8_t kMinimalBig[] = {
      0x08, 0x00, 0x12, 0x08, 0x08, 0x09,
      0x12, 0x00, 0x1a, 0x00, 0x22, 0x00};
  return send_data(1, kMinimalBig, true, true);
}

Result<bool> Session::read_bang(bool establish_crypto) {
  const auto deadline = std::chrono::steady_clock::now() + std::chrono::seconds(30);
  while (std::chrono::steady_clock::now() < deadline) {
    auto message = recv_data_message(0xffff, true);
    if (!message) {
      if (message.error().code == ErrorCode::io) continue;
      return message.error();
    }
    if (!decode_bang(message.value().payload, bang_)) {
      return Error{ErrorCode::protocol, "BANG rejected or malformed"};
    }
    if (std::getenv("REFLET_PSN_DEBUG") != nullptr) {
      std::fprintf(stderr, "psn-debug: bang raw=");
      for (std::uint8_t byte : message.value().payload) {
        std::fprintf(stderr, "%02x", byte);
      }
      std::fprintf(stderr, "\n");
      std::fprintf(stderr,
                   "psn-debug: bang server=%u token=%u key_ok=%d version_ok=%d "
                   "session_key=%zu ecdh_key=%zu ecdh_sig=%zu\n",
                   bang_.server_version, bang_.token,
                   bang_.encrypted_key_accepted ? 1 : 0,
                   bang_.version_accepted ? 1 : 0, bang_.session_key.size(),
                   bang_.ecdh_pub_key.size(), bang_.ecdh_sig.size());
    }
    if (!establish_crypto) return true;
    if (!bang_.encrypted_key_accepted) {
      return Error{ErrorCode::protocol, "console rejected the encrypted key"};
    }

    auto secret = ecdh_.derive_secret(bang_.ecdh_pub_key, handshake_key_, bang_.ecdh_sig);
    if (!secret) return secret.error();

    local_crypt_ = std::make_unique<GkCrypt>(2, handshake_key_, secret.value());
    remote_crypt_ = std::make_unique<GkCrypt>(3, handshake_key_, secret.value());
    key_pos_local_ = 0;
    connected_ = true;
    return true;
  }
  return Error{ErrorCode::io, "BANG timed out"};
}

Result<bool> Session::connect_psn() {
  if (config_.psn == nullptr) {
    return Error{ErrorCode::invalid_argument, "session PSN absente"};
  }
  auto nonce = request_nonce_psn();
  if (!nonce) {
    std::fprintf(stderr, "psn-connect: PSN init failed: %s\n", nonce.error().message.c_str());
    return nonce;
  }
  std::fprintf(stderr, "psn-connect: init PSN ok (nonce=%zu morning=%zu regist=%zu)\n",
               nonce_.size(), config_.morning.size(), config_.regist_key.size());

  const std::int32_t target = [] {
    if (const char* value = std::getenv("REFLET_RP_TARGET")) {
      return static_cast<std::int32_t>(std::stol(value));
    }
    return 1000100;
  }();
  Bytes morning = config_.morning;
  if (const char* source = std::getenv("REFLET_RP_MORNING")) {
    if (std::string(source) == "regist") morning = config_.regist_key;
  }
  std::fprintf(stderr, "psn-connect: RpCrypt target=%d nonce=%zu morning=%zu\n", target,
               nonce_.size(), morning.size());
  rpcrypt_ = RpCrypt::auth(target, nonce_, morning);

  if (const char* port = std::getenv("REFLET_CTRL_PORT")) {
    config_.control_port = static_cast<std::uint16_t>(std::stoul(port));
  }
  if (const char* did = std::getenv("REFLET_CTRL_DID")) {
    const std::string value(did);
    if (value == "zero") {
      config_.did.assign(32, 0);
    } else if (value == "default") {
      config_.did = {0x00, 0x18, 0x00, 0x00, 0x00, 0x07, 0x00, 0x40, 0x00, 0x80};
      std::random_device random;
      for (int i = 0; i < 16; ++i) config_.did.push_back(static_cast<std::uint8_t>(random()));
      for (int i = 0; i < 6; ++i) config_.did.push_back(0);
    } else {
      Bytes parsed = hex_decode(value);
      if (parsed.size() == 32) config_.did = std::move(parsed);
    }
  }
  if (const char* ostype = std::getenv("REFLET_CTRL_OSTYPE")) {
    config_.ostype = ostype;
  }

  std::uint64_t counter = 0;
  std::vector<std::pair<std::string, bool>> variants;
  const char* auth_env = std::getenv("REFLET_CTRL_AUTH");
  const char* optional_env = std::getenv("REFLET_CTRL_OPTIONAL");
  const char* version_env = std::getenv("REFLET_CTRL_VERSION");
  if (auth_env != nullptr) {
    variants.emplace_back(auth_env, optional_env == nullptr || std::string(optional_env) != "0");
  } else if (std::getenv("REFLET_CTRL_MATRIX") != nullptr) {
    for (const char* auth : {"regist", "regist-trunc", "morning"}) {
      for (bool optional : {true, false}) variants.emplace_back(auth, optional);
    }
  } else {
    variants.emplace_back("regist", true);
  }
  std::optional<Bytes> response_bytes;
  std::string last_status = "no response";
  for (const auto& [auth_mode, include_optional] : variants) {
    counter = 0;
    const std::string request =
        ctrl_request(config_, rpcrypt_, counter, false, auth_mode, include_optional,
                     version_env != nullptr ? version_env : "");
    if (std::getenv("REFLET_CTRL_TRACE") != nullptr) {
      std::fprintf(stderr, "----- CTRL request -----\n%s------------------------\n",
                   request.c_str());
    }
    std::fprintf(stderr,
                 "psn-connect: CTRL essai auth=%s optional=%d key=%zu version=%s\n",
                 auth_mode.c_str(), include_optional ? 1 : 0, config_.regist_key.size(),
                 version_env != nullptr ? version_env : config_.rp_version.c_str());
    auto attempt = config_.psn->http_request(request);
    if (!attempt) {
      std::fprintf(stderr, "psn-connect: ctrl HTTP failed: %s\n",
                   attempt.error().message.c_str());
      last_status = attempt.error().message;
      continue;
    }
    std::string_view attempt_text(reinterpret_cast<const char*>(attempt.value().data()),
                                  attempt.value().size());
    HttpResponseHead attempt_head;
    if (!parse_http_response_head(attempt_text, attempt_head)) {
      last_status = "unparsed HTTP response";
      continue;
    }
    std::fprintf(stderr, "psn-connect: CTRL essai -> HTTP %d\n", attempt_head.status);
    if (std::getenv("REFLET_CTRL_TRACE") != nullptr) {
      std::fprintf(stderr, "----- CTRL response -----\n%.*s\n-------------------------\n",
                   static_cast<int>(attempt_text.size()), attempt_text.data());
    }
    const std::string* reason =
        http_header_value(attempt_head.headers, "RP-Application-Reason");
    last_status = "HTTP " + std::to_string(attempt_head.status);
    if (reason != nullptr) last_status += " " + *reason;
    if (attempt_head.status == 200) {
      response_bytes = std::move(attempt.value());
      break;
    }
  }
  if (!response_bytes) {
    return Error{ErrorCode::protocol,
                 "CTRL request failed after variants (" + last_status + ")"};
  }
  std::string_view head_text(reinterpret_cast<const char*>(response_bytes->data()),
                             response_bytes->size());
  HttpResponseHead parsed;
  if (!parse_http_response_head(head_text, parsed)) {
    return Error{ErrorCode::protocol, "malformed CTRL HTTP response (PSN)"};
  }
  if (parsed.status != 200) {
    std::string message = "CTRL request returned HTTP " + std::to_string(parsed.status);
    const std::string* reason =
        http_header_value(parsed.headers, "RP-Application-Reason");
    if (reason) message += " (RP-Application-Reason: " + *reason + ")";
    return Error{ErrorCode::protocol, message};
  }

  auto link = config_.psn->make_ctrl_link(rpcrypt_, counter + 1);
  if (!link) return Error{ErrorCode::protocol, "lien CTRL PSN indisponible"};
  // The console only sends SESSION_ID once the DATA hole is punched, so log in
  // on CTRL, punch DATA, then wait for the id (same order as chiaki).
  auto ctrl = open_ctrl(*link, true, std::chrono::milliseconds(15000),
                        /*stop_after_login=*/true);
  if (!ctrl) return ctrl;

  auto data = config_.psn->punch_data();
  if (!data) {
    std::fprintf(stderr, "psn-connect: DATA failed: %s\n", data.error().message.c_str());
    return data.error();
  }
  udp_ = std::move(data.value().socket);
  std::fprintf(stderr, "psn-connect: DATA punche %s:%u\n",
               data.value().peer_address.c_str(), data.value().peer_port);

  auto session_id = wait_ctrl_session_id(*link, std::chrono::milliseconds(15000));
  if (!session_id) {
    std::fprintf(stderr, "psn-connect: SESSION_ID failed: %s\n",
                 session_id.error().message.c_str());
    return session_id;
  }
  psn_ctrl_ = std::move(link);
  std::fprintf(stderr, "psn-connect: ctrl session id=%s\n", session_id_.c_str());

  // chiaki's Senkusha phase runs before the switch: negotiate the Takion
  // version, send the minimal BIG and wait for its BANG.
  auto senkusha_handshake = takion_handshake();
  if (!senkusha_handshake) return senkusha_handshake;
  std::fprintf(stderr, "psn-connect: senkusha takion ok\n");

  auto version = negotiate_takion_version();
  if (!version) {
    std::fprintf(stderr, "psn-connect: senkusha version failed: %s\n",
                 version.error().message.c_str());
    return version;
  }
  auto senkusha = send_senkusha_big();
  if (!senkusha) return senkusha;
  std::fprintf(stderr, "psn-connect: senkusha big ok\n");
  auto senkusha_bang = read_bang(false);
  if (!senkusha_bang) {
    std::fprintf(stderr, "psn-connect: senkusha bang failed: %s\n",
                 senkusha_bang.error().message.c_str());
    return senkusha_bang;
  }
  std::fprintf(stderr, "psn-connect: senkusha bang ok\n");

  auto switched = config_.psn->switch_to_stream();
  if (!switched) return switched;
  std::fprintf(stderr, "psn-connect: switch stream ok\n");

  // The stream uses a fresh Takion connection after the switch.
  start_takion_session();
  auto handshake = takion_handshake();
  if (!handshake) return handshake;
  std::fprintf(stderr, "psn-connect: takion ok\n");

  auto big = send_big();
  if (!big) return big;
  std::fprintf(stderr, "psn-connect: big ok\n");

  auto bang = read_bang();
  if (!bang) return bang;
  std::fprintf(stderr, "psn-connect: bang ok\n");

  auto stream_info = read_stream_info();
  if (!stream_info) return stream_info;
  std::fprintf(stderr, "psn-connect: stream info ok (%lu profils)\n",
               (unsigned long)resolutions_.size());

  auto ack = send_stream_info_ack();
  if (!ack) return ack;
  std::fprintf(stderr, "psn-connect: stream info ack ok\n");

  auto controller = send_controller_connection();
  if (!controller) return controller;
  std::fprintf(stderr, "psn-connect: controller ok\n");

  auto microphone = send_microphone_enable();
  if (!microphone) return microphone;
  std::fprintf(stderr, "psn-connect: microphone ok\n");

  ControllerState idle{};
  auto feedback = send_feedback_state(idle);
  if (!feedback) return feedback;
  std::fprintf(stderr, "psn-connect: feedback ok\n");

  std::fprintf(stderr, "psn-connect: connected\n");

  return true;
}

Result<bool> Session::poll_psn_ctrl(std::chrono::milliseconds timeout) {
  if (!psn_ctrl_) return true;
  auto message = psn_ctrl_->recv(timeout);
  if (!message) {
    if (message.error().code == ErrorCode::io) return true;
    return message.error();
  }
  switch (message.value().type) {
    case kCtrlHeartbeatReq: {
      auto sent = psn_ctrl_->send(kCtrlHeartbeatRep, {});
      if (!sent) return sent;
      break;
    }
    case kCtrlLoginPinReq: {
      if (config_.pin.empty()) {
        return Error{ErrorCode::protocol,
                     "console requested a PIN; pass --pin with the 8-digit code"};
      }
      Bytes pin(config_.pin.begin(), config_.pin.end());
      auto sent = psn_ctrl_->send(kCtrlLoginPinRep, pin);
      if (!sent) return sent;
      break;
    }
    case kCtrlLogin: {
      if (!message.value().payload.empty() && message.value().payload[0] != 0) {
        std::fprintf(stderr,
                     "ctrl: login state=%u (1 = wrong PIN; the console may continue)\n",
                     static_cast<unsigned>(message.value().payload[0]));
      }
      break;
    }
    case kCtrlSessionId: {
      if (!parse_session_id(message.value().payload, session_id_)) {
        return Error{ErrorCode::protocol, "invalid SESSION_ID payload"};
      }
      break;
    }
    default:
      break;
  }
  return true;
}

Result<bool> Session::connect() {
  if (config_.regist_key.size() != 16) {
    return Error{ErrorCode::invalid_argument,
                 "a 16-byte RP-Regist-Key from registration is required"};
  }
  if (config_.morning.size() != 16) {
    return Error{ErrorCode::invalid_argument,
                 "a 16-byte RP-Key (morning) from registration is required"};
  }
  if (config_.did.empty()) {
    config_.did = {0x00, 0x18, 0x00, 0x00, 0x00, 0x07, 0x00, 0x40, 0x00, 0x80};
    std::random_device random;
    for (int i = 0; i < 16; ++i) {
      config_.did.push_back(static_cast<std::uint8_t>(random()));
    }
    for (int i = 0; i < 6; ++i) {
      config_.did.push_back(0);
    }
  }
  if (config_.did.size() != 32) {
    return Error{ErrorCode::invalid_argument,
                 "a 32-byte RP-Did is required for the CTRL request"};
  }
  if (config_.ostype.empty()) config_.ostype = "Win10.0.0";

  start_takion_session();

  if (config_.psn != nullptr) return connect_psn();

  auto nonce = request_nonce();
  if (!nonce) return nonce;
  tcp_.close();

  const std::int32_t target = config_.ps5 ? 1000100 : 1000;
  rpcrypt_ = RpCrypt::auth(target, nonce_, config_.morning);

  auto ctrl = open_ctrl();
  if (!ctrl) return ctrl;

  auto handshake = takion_handshake();
  if (!handshake) return handshake;

  auto big = send_big();
  if (!big) return big;

  auto bang = read_bang();
  if (!bang) return bang;

  auto controller = send_controller_connection();
  if (!controller) return controller;

  auto stream_info = read_stream_info();
  if (!stream_info) return stream_info;

  auto ack = send_stream_info_ack();
  if (!ack) return ack;

  return true;
}

void Session::disconnect() {
  if (connected_) {
    auto disconnected = send_disconnect();
    (void)disconnected;
  }
  if (audio_) {
    audio_->stop();
    audio_.reset();
  }
  psn_ctrl_.reset();
  tcp_.close();
  udp_.close();
  connected_ = false;
}

}  // namespace reflet
