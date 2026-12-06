#include "reflet/psn_websocket.hpp"

#include <cstring>

#include "reflet/crypto.hpp"

namespace reflet {

namespace {

std::uint32_t rol(std::uint32_t value, int bits) {
  return (value << bits) | (value >> (32 - bits));
}

}  // namespace

Bytes sha1(std::span<const std::uint8_t> data) {
  std::uint32_t h[5] = {0x67452301u, 0xEFCDAB89u, 0x98BADCFEu, 0x10325476u, 0xC3D2E1F0u};
  Bytes message(data.begin(), data.end());
  const std::uint64_t bit_length = static_cast<std::uint64_t>(message.size()) * 8;
  message.push_back(0x80);
  while (message.size() % 64 != 56) message.push_back(0);
  for (int i = 7; i >= 0; --i) {
    message.push_back(static_cast<std::uint8_t>((bit_length >> (i * 8)) & 0xff));
  }

  for (std::size_t chunk = 0; chunk < message.size(); chunk += 64) {
    std::uint32_t w[80];
    for (int i = 0; i < 16; ++i) {
      w[i] = (static_cast<std::uint32_t>(message[chunk + i * 4]) << 24) |
             (static_cast<std::uint32_t>(message[chunk + i * 4 + 1]) << 16) |
             (static_cast<std::uint32_t>(message[chunk + i * 4 + 2]) << 8) |
             static_cast<std::uint32_t>(message[chunk + i * 4 + 3]);
    }
    for (int i = 16; i < 80; ++i) {
      w[i] = rol(w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16], 1);
    }

    std::uint32_t a = h[0], b = h[1], c = h[2], d = h[3], e = h[4];
    for (int i = 0; i < 80; ++i) {
      std::uint32_t f = 0;
      std::uint32_t k = 0;
      if (i < 20) {
        f = (b & c) | ((~b) & d);
        k = 0x5A827999u;
      } else if (i < 40) {
        f = b ^ c ^ d;
        k = 0x6ED9EBA1u;
      } else if (i < 60) {
        f = (b & c) | (b & d) | (c & d);
        k = 0x8F1BBCDCu;
      } else {
        f = b ^ c ^ d;
        k = 0xCA62C1D6u;
      }
      const std::uint32_t temp = rol(a, 5) + f + e + k + w[i];
      e = d;
      d = c;
      c = rol(b, 30);
      b = a;
      a = temp;
    }
    h[0] += a;
    h[1] += b;
    h[2] += c;
    h[3] += d;
    h[4] += e;
  }

  Bytes digest(20);
  for (int i = 0; i < 5; ++i) {
    digest[i * 4] = static_cast<std::uint8_t>(h[i] >> 24);
    digest[i * 4 + 1] = static_cast<std::uint8_t>(h[i] >> 16);
    digest[i * 4 + 2] = static_cast<std::uint8_t>(h[i] >> 8);
    digest[i * 4 + 3] = static_cast<std::uint8_t>(h[i]);
  }
  return digest;
}

bool ws_parse_frame(std::span<const std::uint8_t> data, WsFrame& frame,
                    std::size_t& consumed) {
  if (data.size() < 2) return false;
  std::size_t offset = 0;
  const std::uint8_t first = data[offset++];
  const std::uint8_t second = data[offset++];
  frame.fin = (first & 0x80) != 0;
  frame.opcode = first & 0x0f;
  const bool masked = (second & 0x80) != 0;
  std::uint64_t length = second & 0x7f;
  if (length == 126) {
    if (data.size() < offset + 2) return false;
    length = (static_cast<std::uint64_t>(data[offset]) << 8) | data[offset + 1];
    offset += 2;
  } else if (length == 127) {
    if (data.size() < offset + 8) return false;
    length = 0;
    for (int i = 0; i < 8; ++i) {
      length = (length << 8) | data[offset + static_cast<std::size_t>(i)];
    }
    offset += 8;
  }
  std::uint8_t mask[4] = {0, 0, 0, 0};
  if (masked) {
    if (data.size() < offset + 4) return false;
    std::memcpy(mask, data.data() + offset, 4);
    offset += 4;
  }
  if (data.size() < offset + length) return false;
  frame.payload.resize(static_cast<std::size_t>(length));
  for (std::size_t i = 0; i < frame.payload.size(); ++i) {
    frame.payload[i] = data[offset + i];
    if (masked) frame.payload[i] ^= mask[i % 4];
  }
  consumed = offset + static_cast<std::size_t>(length);
  return true;
}

Bytes ws_build_frame(std::uint8_t opcode, std::span<const std::uint8_t> payload) {
  Bytes frame;
  frame.reserve(payload.size() + 14);
  frame.push_back(static_cast<std::uint8_t>(0x80 | (opcode & 0x0f)));
  const std::size_t length = payload.size();
  if (length < 126) {
    frame.push_back(static_cast<std::uint8_t>(0x80 | length));
  } else if (length <= 0xffff) {
    frame.push_back(0x80 | 126);
    frame.push_back(static_cast<std::uint8_t>(length >> 8));
    frame.push_back(static_cast<std::uint8_t>(length));
  } else {
    frame.push_back(0x80 | 127);
    for (int i = 7; i >= 0; --i) {
      frame.push_back(static_cast<std::uint8_t>((static_cast<std::uint64_t>(length) >> (i * 8)) & 0xff));
    }
  }
  std::uint8_t mask[4];
  for (std::size_t i = 0; i < 4; ++i) mask[i] = static_cast<std::uint8_t>(arc4random());
  frame.insert(frame.end(), mask, mask + 4);
  for (std::size_t i = 0; i < payload.size(); ++i) {
    frame.push_back(payload[i] ^ mask[i % 4]);
  }
  return frame;
}

}  // namespace reflet
