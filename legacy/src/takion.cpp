#include "reflet/takion.hpp"

namespace reflet {

namespace {
constexpr std::uint8_t kBaseTypeMask = 0x0f;

std::uint16_t be16(std::span<const std::uint8_t> data) {
  return static_cast<std::uint16_t>((data[0] << 8) | data[1]);
}

std::uint32_t be32(std::span<const std::uint8_t> data) {
  return (static_cast<std::uint32_t>(data[0]) << 24) |
         (static_cast<std::uint32_t>(data[1]) << 16) |
         (static_cast<std::uint32_t>(data[2]) << 8) | data[3];
}
}  // namespace

PacketType base_type_of(std::uint8_t first_byte) {
  return static_cast<PacketType>(first_byte & kBaseTypeMask);
}

Bytes encode_message_header(const MessageHeader& header) {
  Bytes out;
  out.reserve(kMessageHeaderSize);
  put_u32(out, header.tag);
  put_u32(out, 0);
  put_u32(out, header.key_pos_low);
  out.push_back(static_cast<std::uint8_t>(header.chunk_type));
  out.push_back(header.chunk_flags);
  put_u16(out, static_cast<std::uint16_t>(header.payload_size + 4));
  return out;
}

bool decode_message_header(std::span<const std::uint8_t> datagram, MessageHeader& header) {
  if (datagram.size() < kMessageHeaderSize) return false;
  header.tag = be32(datagram.subspan(0));
  header.key_pos_low = be32(datagram.subspan(8));
  header.chunk_type = static_cast<ChunkType>(datagram[0x0c]);
  header.chunk_flags = datagram[0x0d];
  header.payload_size = be16(datagram.subspan(0x0e));
  if (header.payload_size < 4) return false;
  if (datagram.size() != static_cast<std::size_t>(header.payload_size) + 0x0c) return false;
  header.payload_size = static_cast<std::uint16_t>(header.payload_size - 4);
  return true;
}

int mac_offset(PacketType type) {
  switch (type) {
    case PacketType::Control:
      return 5;
    case PacketType::Video:
    case PacketType::Audio:
      return 0x0a;
    case PacketType::Congestion:
      return 7;
    default:
      return -1;
  }
}

int key_pos_offset(PacketType type) {
  switch (type) {
    case PacketType::Control:
      return 0x09;
    case PacketType::Video:
    case PacketType::Audio:
      return 0x0e;
    case PacketType::Congestion:
      return 0x0b;
    default:
      return -1;
  }
}

bool parse_av_packet(std::span<const std::uint8_t> datagram, bool v12, AvPacket& packet) {
  packet = AvPacket{};
  if (datagram.empty()) return false;

  PacketType type = base_type_of(datagram[0]);
  if (type != PacketType::Video && type != PacketType::Audio) return false;

  packet.is_video = type == PacketType::Video;
  packet.uses_nalu_info = ((datagram[0] >> 4) & 1) != 0;

  std::span<const std::uint8_t> av = datagram.subspan(1);
  const std::size_t header_size =
      v12 ? (packet.is_video ? 0x17 : 0x13) : (packet.is_video ? 0x17 : 0x12);
  if (av.size() < header_size + 1) return false;
  if (av.size() < 0x12) return false;

  packet.packet_index = be16(av.subspan(0));
  packet.frame_index = be16(av.subspan(2));
  const std::uint32_t packed = be32(av.subspan(4));
  if (packet.is_video) {
    packet.unit_index = static_cast<std::uint16_t>((packed >> 0x15) & 0x7ff);
    packet.units_in_frame_total = static_cast<std::uint16_t>(((packed >> 0x0a) & 0x7ff) + 1);
    packet.units_in_frame_fec = static_cast<std::uint16_t>(packed & 0x3ff);
  } else {
    packet.unit_index = static_cast<std::uint16_t>((packed >> 0x18) & 0xff);
    packet.units_in_frame_total = static_cast<std::uint16_t>(((packed >> 0x10) & 0xff) + 1);
    packet.units_in_frame_fec = static_cast<std::uint16_t>(packed & 0xffff);
  }

  packet.codec = av[8];
  packet.key_pos_low = be32(av.subspan(0x0d));

  // Audio codec 5 is Opus; anything else (or haptics data) is not decodable.
  if (!packet.is_video && packet.codec != 5) return false;

  av = av.subspan(0x11);
  if (packet.is_video) {
    packet.word_at_0x18 = be16(av);
    packet.adaptive_stream_index = static_cast<std::uint8_t>(av[2] >> 5);
    av = av.subspan(3);
    packet.byte_at_0x2c = av[0];
  } else {
    av = av.subspan(1);
    if (v12) {
      // v12 audio header is 0x13 bytes: this byte flags haptics payloads and
      // comes before the first Opus unit.
      if (av.empty()) return false;
      packet.is_haptics = av[0] == 0x02;
      av = av.subspan(1);
    }
  }

  if (packet.uses_nalu_info) {
    if (av.size() < 3) return false;
    av = av.subspan(3);
  }

  packet.payload = av;
  return true;
}

}  // namespace reflet
