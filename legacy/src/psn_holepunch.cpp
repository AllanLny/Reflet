// SPDX-License-Identifier: AGPL-3.0-only
// Punch exchange ported from chiaki-ng lib/src/remote/holepunch.c
// (v1.10.1, commit 43728af): check_candidates, send_response_ps.

#include "reflet/psn_holepunch.hpp"

#include <algorithm>
#include <cctype>
#include <cstring>
#include <random>

namespace reflet {

namespace {

constexpr std::uint32_t kStunMagicCookie = 0x2112A442u;
constexpr std::uint16_t kStunXorMappedAddress = 0x0020;

void write_u32_be(std::uint8_t* out, std::uint32_t value) {
  out[0] = static_cast<std::uint8_t>(value >> 24);
  out[1] = static_cast<std::uint8_t>(value >> 16);
  out[2] = static_cast<std::uint8_t>(value >> 8);
  out[3] = static_cast<std::uint8_t>(value);
}

std::uint32_t read_u32_be(const std::uint8_t* in) {
  return (static_cast<std::uint32_t>(in[0]) << 24) |
         (static_cast<std::uint32_t>(in[1]) << 16) |
         (static_cast<std::uint32_t>(in[2]) << 8) | static_cast<std::uint32_t>(in[3]);
}

void write_u16_be(std::uint8_t* out, std::uint16_t value) {
  out[0] = static_cast<std::uint8_t>(value >> 8);
  out[1] = static_cast<std::uint8_t>(value);
}

bool parse_ipv4(std::string_view text, std::array<std::uint8_t, 4>& out) {
  std::size_t part = 0;
  int value = 0;
  bool digit = false;
  for (char c : text) {
    if (c >= '0' && c <= '9') {
      value = value * 10 + (c - '0');
      if (value > 255) return false;
      digit = true;
    } else if (c == '.' && part < 3) {
      if (!digit) return false;
      out[part++] = static_cast<std::uint8_t>(value);
      value = 0;
      digit = false;
    } else {
      return false;
    }
  }
  if (!digit || part != 3) return false;
  out[3] = static_cast<std::uint8_t>(value);
  return true;
}

std::string format_ipv4(std::span<const std::uint8_t, 4> address) {
  return std::to_string(address[0]) + "." + std::to_string(address[1]) + "." +
         std::to_string(address[2]) + "." + std::to_string(address[3]);
}

}  // namespace

Bytes build_punch_request(const PunchPacket& packet) {
  Bytes buffer(kPunchPacketSize, 0);
  write_u32_be(buffer.data(), kPunchRequestType);
  std::memcpy(buffer.data() + 0x04, packet.hashed_local.data(), 20);
  std::memcpy(buffer.data() + 0x24, packet.hashed_console.data(), 20);
  write_u16_be(buffer.data() + 0x44, packet.sid_local);
  write_u16_be(buffer.data() + 0x46, packet.sid_console);
  std::memcpy(buffer.data() + 0x4b, packet.request_id.data(), 5);
  return buffer;
}

Bytes build_punch_confirmation(const PunchPacket& packet,
                               std::span<const std::uint8_t> request,
                               std::span<const std::uint8_t, 4> console_address,
                               std::uint16_t console_port) {
  Bytes buffer(kPunchPacketSize, 0);
  write_u32_be(buffer.data(), kPunchResponseType);
  std::memcpy(buffer.data() + 0x04, packet.hashed_local.data(), 20);
  std::memcpy(buffer.data() + 0x24, packet.hashed_console.data(), 20);
  write_u16_be(buffer.data() + 0x44, packet.sid_local);
  write_u16_be(buffer.data() + 0x46, packet.sid_console);
  if (request.size() >= 0x50) {
    std::memcpy(buffer.data() + 0x4b, request.data() + 0x4b, 5);
  } else {
    std::memcpy(buffer.data() + 0x4b, packet.request_id.data(), 5);
  }
  write_u16_be(buffer.data() + 0x50, packet.sid_local);
  write_u16_be(buffer.data() + 0x52, packet.sid_console);
  write_u16_be(buffer.data() + 0x54, packet.sid_local);
  for (std::size_t i = 0; i < 4; ++i) buffer[0x50 + i] ^= console_address[i];
  buffer[0x54] ^= static_cast<std::uint8_t>(console_port >> 8);
  buffer[0x55] ^= static_cast<std::uint8_t>(console_port);
  return buffer;
}

bool is_punch_request(std::span<const std::uint8_t> data) {
  return data.size() == kPunchPacketSize &&
         read_u32_be(data.data()) == kPunchRequestType;
}

bool parse_punch_response(std::span<const std::uint8_t> data,
                          std::span<const std::uint8_t> request_id) {
  if (data.size() != kPunchPacketSize || request_id.size() != 5) return false;
  if (read_u32_be(data.data()) != kPunchResponseType) return false;
  return std::memcmp(data.data() + 0x4b, request_id.data(), 5) == 0;
}

bool is_private_ipv4(std::string_view address) {
  std::array<std::uint8_t, 4> ip{};
  if (!parse_ipv4(address, ip)) return false;
  if (ip[0] == 10 || ip[0] == 127) return true;
  if (ip[0] == 192 && ip[1] == 168) return true;
  if (ip[0] == 172 && (ip[1] & 0xF0) == 16) return true;
  if (ip[0] == 169 && ip[1] == 254) return true;
  return false;
}

std::string repair_psn_session_body(std::string body) {
  const std::string key = "\"localPeerAddr\":";
  std::vector<std::size_t> insertions;
  std::size_t search = 0;
  while ((search = body.find(key, search)) != std::string::npos) {
    std::size_t value = search + key.size();
    while (value < body.size() &&
           std::isspace(static_cast<unsigned char>(body[value])) != 0) {
      ++value;
    }
    if (value < body.size() && (body[value] == ',' || body[value] == '}')) {
      insertions.push_back(value);
    }
    search = value;
  }
  for (auto it = insertions.rbegin(); it != insertions.rend(); ++it) {
    body.insert(*it, "{}");
  }
  return body;
}

bool stun_public_endpoint(UdpSocket& socket, std::string& address, std::uint16_t& port) {
  std::array<std::uint8_t, 20> request{};
  request[0] = 0x00;
  request[1] = 0x01;
  request[2] = 0x00;
  request[3] = 0x00;
  write_u32_be(request.data() + 4, kStunMagicCookie);
  std::random_device device;
  for (std::size_t i = 8; i < request.size(); i += 4) {
    write_u32_be(request.data() + i, device());
  }

  for (int attempt = 0; attempt < 2; ++attempt) {
    auto sent = socket.send_to(request, "stun.l.google.com", 19302);
    if (!sent) continue;

    UdpPeer peer;
    auto response = socket.recv_from(std::chrono::milliseconds(1000), peer, 512);
    if (!response) continue;
    const Bytes& data = response.value();
    if (data.size() < 20 || data[0] != 0x01 || data[1] != 0x01) continue;
    if (!std::equal(request.begin() + 8, request.end(), data.begin() + 8)) continue;

    const std::size_t length =
        (static_cast<std::size_t>(data[2]) << 8) | static_cast<std::size_t>(data[3]);
    const std::size_t end = std::min(data.size(), 20 + length);
    std::size_t offset = 20;
    while (offset + 4 <= end) {
      const std::uint16_t type =
          static_cast<std::uint16_t>((data[offset] << 8) | data[offset + 1]);
      const std::uint16_t attribute_length = static_cast<std::uint16_t>(
          (data[offset + 2] << 8) | data[offset + 3]);
      offset += 4;
      if (type == kStunXorMappedAddress && attribute_length >= 8 && offset + 8 <= end) {
        port = static_cast<std::uint16_t>(
            ((static_cast<std::uint16_t>(data[offset + 2]) << 8) | data[offset + 3]) ^
            0x2112u);
        std::array<std::uint8_t, 4> ip{};
        ip[0] = static_cast<std::uint8_t>(data[offset + 4] ^ 0x21);
        ip[1] = static_cast<std::uint8_t>(data[offset + 5] ^ 0x12);
        ip[2] = static_cast<std::uint8_t>(data[offset + 6] ^ 0xA4);
        ip[3] = static_cast<std::uint8_t>(data[offset + 7] ^ 0x42);
        address = format_ipv4(ip);
        return true;
      }
      offset += (attribute_length + 3) & ~std::size_t{3};
    }
  }
  return false;
}

Result<PunchOutcome> punch_candidates(UdpSocket& socket, const PunchPacket& identity,
                                      const std::vector<PunchCandidate>& candidates,
                                      std::chrono::milliseconds deadline) {
  std::vector<const PunchCandidate*> usable;
  for (const PunchCandidate& candidate : candidates) {
    std::array<std::uint8_t, 4> ip{};
    if (candidate.port != 0 && parse_ipv4(candidate.address, ip)) {
      usable.push_back(&candidate);
    }
  }
  if (usable.empty()) {
    return Error{ErrorCode::invalid_argument, "no IPv4 PSN holepunch candidate"};
  }

  const Bytes request = build_punch_request(identity);
  const auto deadline_at = std::chrono::steady_clock::now() + deadline;

  while (std::chrono::steady_clock::now() < deadline_at) {
    for (const PunchCandidate* candidate : usable) {
      auto sent = socket.send_to(request, candidate->address, candidate->port);
      if (!sent && sent.error().code == ErrorCode::unavailable) return sent.error();
    }

    while (std::chrono::steady_clock::now() < deadline_at) {
      UdpPeer peer;
      auto received = socket.recv_from(std::chrono::milliseconds(250), peer, 1500);
      if (!received) {
        if (received.error().code == ErrorCode::io) break;
        if (received.error().code == ErrorCode::protocol) continue;
        return received.error();
      }

      const Bytes& data = received.value();
      std::array<std::uint8_t, 4> peer_ip{};
      if (!parse_ipv4(peer.address, peer_ip)) continue;

      if (is_punch_request(data)) {
        Bytes confirmation =
            build_punch_confirmation(identity, data, peer_ip, peer.port);
        auto sent = socket.send_to(confirmation, peer.address, peer.port);
        if (!sent && sent.error().code == ErrorCode::unavailable) return sent.error();
        continue;
      }

      if (!parse_punch_response(data, identity.request_id)) continue;

      PunchOutcome outcome;
      outcome.peer = peer;
      outcome.local = is_private_ipv4(peer.address);
      for (const PunchCandidate* candidate : usable) {
        if (candidate->address == peer.address && candidate->port == peer.port) {
          outcome.candidate = *candidate;
          if (candidate->type == "LOCAL") outcome.local = true;
          break;
        }
      }
      if (outcome.candidate.address.empty()) {
        outcome.candidate.type = "DERIVED";
        outcome.candidate.address = peer.address;
        outcome.candidate.port = peer.port;
      }

      auto connected = socket.connect_peer(peer.address, peer.port);
      if (!connected) return connected.error();
      return outcome;
    }
  }

  return Error{ErrorCode::io, "PSN holepunch: no candidate responded"};
}

Result<void> respond_to_punch_requests(UdpSocket& socket, const PunchPacket& identity,
                                       const UdpPeer& peer,
                                       std::chrono::milliseconds timeout) {
  std::array<std::uint8_t, 4> peer_ip{};
  if (!parse_ipv4(peer.address, peer_ip)) {
    return Error{ErrorCode::invalid_argument, "invalid PSN holepunch peer address"};
  }

  const auto deadline_at = std::chrono::steady_clock::now() + timeout;
  while (std::chrono::steady_clock::now() < deadline_at) {
    auto received = socket.recv(std::chrono::milliseconds(250), 1500);
    if (!received) {
      if (received.error().code == ErrorCode::io) continue;
      return received.error();
    }
    if (!is_punch_request(received.value())) continue;

    Bytes confirmation =
        build_punch_confirmation(identity, received.value(), peer_ip, peer.port);
    auto sent = socket.send(confirmation);
    if (!sent) return sent.error();
  }
  return Result<void>{};
}

}  // namespace reflet
