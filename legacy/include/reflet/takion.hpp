#pragma once

#include <cstdint>
#include <span>

#include "reflet/bytes.hpp"

namespace reflet {

enum class PacketType : std::uint8_t {
  Control = 0,
  FeedbackHistory = 1,
  Video = 2,
  Audio = 3,
  Handshake = 4,
  Congestion = 5,
  FeedbackState = 6,
  ClientInfo = 8,
};

enum class ChunkType : std::uint8_t {
  Data = 0,
  Init = 1,
  InitAck = 2,
  DataAck = 3,
  Cookie = 0xa,
  CookieAck = 0xb,
};

enum class MessageDataType : std::uint8_t {
  Protobuf = 0,
  Rumble = 7,
  PadInfo = 9,
  TriggerEffects = 11,
};

inline constexpr std::size_t kMessageHeaderSize = 0x10;
inline constexpr std::uint32_t kArwnd = 0x19000;
inline constexpr std::uint16_t kStreamCount = 0x64;
inline constexpr std::size_t kCookieSize = 0x20;
inline constexpr std::uint32_t kSessionPort = 9295;
inline constexpr std::uint32_t kStreamPort = 9296;

struct MessageHeader {
  std::uint32_t tag{0};
  std::uint32_t key_pos_low{0};
  ChunkType chunk_type{ChunkType::Data};
  std::uint8_t chunk_flags{0};
  std::uint16_t payload_size{0};
};

// payload_size in the header counts payload + 4, matching the wire format.
Bytes encode_message_header(const MessageHeader& header);
bool decode_message_header(std::span<const std::uint8_t> datagram, MessageHeader& header);

PacketType base_type_of(std::uint8_t first_byte);
int mac_offset(PacketType type);
int key_pos_offset(PacketType type);

struct AvPacket {
  bool is_video{false};
  bool uses_nalu_info{false};
  // v12 audio only: the flag byte at 0x12 marks DualSense haptics payloads,
  // which must not be fed to the Opus decoder.
  bool is_haptics{false};
  std::uint16_t packet_index{0};
  std::uint16_t frame_index{0};
  std::uint16_t unit_index{0};
  std::uint16_t units_in_frame_total{0};
  std::uint16_t units_in_frame_fec{0};
  std::uint8_t codec{0};
  std::uint32_t key_pos_low{0};
  std::uint16_t word_at_0x18{0};
  std::uint8_t adaptive_stream_index{0};
  std::uint8_t byte_at_0x2c{0};
  std::span<const std::uint8_t> payload{};
};

// v9 headers: 0x17 video / 0x12 audio. v12: 0x17 video / 0x13 audio.
bool parse_av_packet(std::span<const std::uint8_t> datagram, bool v12, AvPacket& packet);

}  // namespace reflet
