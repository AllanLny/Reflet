#pragma once

#include <array>
#include <chrono>
#include <cstdint>
#include <span>
#include <string>
#include <string_view>
#include <vector>

#include "reflet/bytes.hpp"
#include "reflet/result.hpp"
#include "reflet/transport.hpp"

namespace reflet {

// 88-byte UDP punch packets used by the PSN holepunch protocol.
inline constexpr std::size_t kPunchPacketSize = 88;
inline constexpr std::uint32_t kPunchRequestType = 0x06000000;
inline constexpr std::uint32_t kPunchResponseType = 0x07000000;

struct PunchPacket {
  std::array<std::uint8_t, 20> hashed_local{};
  std::array<std::uint8_t, 20> hashed_console{};
  std::uint16_t sid_local{0};
  std::uint16_t sid_console{0};
  std::array<std::uint8_t, 5> request_id{};
};

struct PunchCandidate {
  std::string type;  // LOCAL, STATIC, STUN or DERIVED
  std::string address;
  std::string mapped_address;
  std::uint16_t port{0};
  std::uint16_t mapped_port{0};
};

struct PunchOutcome {
  PunchCandidate candidate;
  UdpPeer peer;
  bool local{false};
};

Bytes build_punch_request(const PunchPacket& packet);
Bytes build_punch_confirmation(const PunchPacket& packet,
                               std::span<const std::uint8_t> request,
                               std::span<const std::uint8_t, 4> console_address,
                               std::uint16_t console_port);

bool is_punch_request(std::span<const std::uint8_t> data);

// Returns true when `data` is a punch response carrying the same request id.
bool parse_punch_response(std::span<const std::uint8_t> data,
                          std::span<const std::uint8_t> request_id);

bool is_private_ipv4(std::string_view address);

// The console sometimes emits `"localPeerAddr":` without a value (not valid JSON).
// Inserts `{}` when the value is missing so the message can be parsed.
std::string repair_psn_session_body(std::string body);

// Sends a STUN binding request from `socket` (which must be bound but not connected)
// and fills the XOR-MAPPED-ADDRESS. Returns false on timeout or malformed response.
bool stun_public_endpoint(UdpSocket& socket, std::string& address, std::uint16_t& port);

// Punches the console candidates from `socket`, answers console punch requests,
// selects the first candidate that responds and connects the socket to it.
Result<PunchOutcome> punch_candidates(UdpSocket& socket, const PunchPacket& identity,
                                      const std::vector<PunchCandidate>& candidates,
                                      std::chrono::milliseconds deadline);

// Keeps answering late punch requests from the connected console peer.
Result<void> respond_to_punch_requests(UdpSocket& socket, const PunchPacket& identity,
                                       const UdpPeer& peer,
                                       std::chrono::milliseconds timeout);

}  // namespace reflet
