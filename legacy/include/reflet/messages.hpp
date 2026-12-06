#pragma once

#include <cstdint>
#include <span>
#include <string>
#include <vector>

#include "reflet/bytes.hpp"

namespace reflet {

inline constexpr std::uint32_t kPayloadBig = 0;
inline constexpr std::uint32_t kPayloadBang = 1;
inline constexpr std::uint32_t kPayloadHeartbeat = 3;
inline constexpr std::uint32_t kPayloadDisconnect = 8;
inline constexpr std::uint32_t kPayloadStreamInfo = 13;
inline constexpr std::uint32_t kPayloadStreamInfoAck = 14;
inline constexpr std::uint32_t kPayloadFpsChange = 20;
inline constexpr std::uint32_t kPayloadTakionProtocolRequest = 31;
inline constexpr std::uint32_t kPayloadTakionProtocolRequestAck = 32;

Bytes encode_takion_protocol_request(std::span<const std::uint32_t> versions);
bool decode_takion_protocol_ack(std::span<const std::uint8_t> takion_message,
                                std::uint32_t& version);
Bytes encode_disconnect(const std::string& reason);

struct BigMessage {
  std::uint32_t client_version{0};
  std::string session_key;
  std::string launch_spec_base64;
  Bytes encrypted_key;
  Bytes ecdh_pub_key;
  Bytes ecdh_sig;
};

Bytes encode_big(const BigMessage& message);

struct BangMessage {
  std::uint32_t server_version{0};
  std::uint32_t token{0};
  bool encrypted_key_accepted{false};
  bool version_accepted{false};
  std::string session_key;
  Bytes ecdh_pub_key;
  Bytes ecdh_sig;
};

bool decode_bang(std::span<const std::uint8_t> takion_message, BangMessage& message);

struct Resolution {
  std::uint32_t width{0};
  std::uint32_t height{0};
  Bytes video_header;
};

struct StreamInfo {
  std::vector<Resolution> resolutions;
  Bytes audio_header;
  std::uint32_t congestion_control_interval{0};
};

Bytes encode_stream_info(const StreamInfo& info);
bool decode_stream_info(std::span<const std::uint8_t> takion_message, StreamInfo& info);

Bytes encode_fps_change(std::uint32_t fps);
Bytes encode_controller_connection(std::uint32_t controller_id, bool connected,
                                   std::uint32_t controller_type);
Bytes encode_type_only(std::uint32_t type);

}  // namespace reflet
