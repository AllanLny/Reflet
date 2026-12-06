#pragma once

#include <chrono>
#include <cstddef>
#include <cstdint>
#include <memory>
#include <span>

#include "reflet/bytes.hpp"
#include "reflet/result.hpp"
#include "reflet/transport.hpp"

namespace reflet {

// SCE RUDP, the UDP framing used by "Remote Play over Internet". C++ port of
// chiaki-ng lib/src/remote/rudp.c (AGPL-3.0); see NOTICE.md. The background
// resend thread from rudpsendbuffer.c is not ported: send_recv retries the
// registration exchange itself.

enum class RudpPacketType : std::uint16_t {
  InitRequest = 0x8030,
  InitResponse = 0xD000,
  CookieRequest = 0x9030,
  CookieResponse = 0xA030,
  SessionMessage = 0x2030,
  StreamConnectionSwitchAck = 0x242E,
  Ack = 0x2430,
  CtrlMessage = 0x0230,
  Unknown = 0x022F,
  Finish = 0xC000,
};

inline constexpr std::uint32_t kRudpConstant = 0x244F244F;
inline constexpr std::size_t kRudpHeaderSize = 8;
inline constexpr std::size_t kRudpDatagramSize = 1500;
inline constexpr std::chrono::milliseconds kRudpTimeout{1000};

struct RudpMessage {
  RudpPacketType type{RudpPacketType::Unknown};
  std::uint8_t subtype{0};
  std::uint16_t remote_counter{0};
  Bytes data;
  std::unique_ptr<RudpMessage> sub;
};

// Size fields are big-endian: the high nibble is 0xC, the low 12 bits count
// the message header plus its own data (a nested message follows).
Result<Bytes> encode_rudp_message(const RudpMessage& message);
bool decode_rudp_message(std::span<const std::uint8_t> datagram, RudpMessage& message);

class RudpTransport {
 public:
  virtual ~RudpTransport() = default;
  virtual Result<bool> send(std::span<const std::uint8_t> data) = 0;
  virtual Result<Bytes> recv(std::chrono::milliseconds timeout) = 0;
};

class UdpSocketTransport final : public RudpTransport {
 public:
  explicit UdpSocketTransport(UdpSocket& socket) : socket_(socket) {}

  Result<bool> send(std::span<const std::uint8_t> data) override;
  Result<Bytes> recv(std::chrono::milliseconds timeout) override;

 private:
  UdpSocket& socket_;
};

class Rudp {
 public:
  explicit Rudp(RudpTransport& transport);

  Rudp(const Rudp&) = delete;
  Rudp& operator=(const Rudp&) = delete;

  void reset_counter_header();
  std::uint16_t local_counter() const { return counter_; }
  std::uint32_t header() const { return header_; }

  Result<bool> send_init();
  Result<bool> send_cookie(std::span<const std::uint8_t> response);
  Result<bool> send_session_message(std::uint16_t remote_counter,
                                    std::span<const std::uint8_t> message);
  Result<bool> send_ctrl_message(std::span<const std::uint8_t> message);
  Result<bool> send_switch_to_stream();
  Result<bool> send_ack(std::uint16_t remote_counter);
  Result<bool> send_raw(std::span<const std::uint8_t> message);

  Result<RudpMessage> recv(std::chrono::milliseconds timeout = kRudpTimeout);

  // Sends one of INIT_REQUEST, COOKIE_REQUEST, SESSION_MESSAGE or ACK, then
  // waits for the expected response type, descending into nested messages.
  // Timeouts consume one of `tries`; other receive errors abort.
  Result<RudpMessage> send_recv(std::span<const std::uint8_t> data,
                                std::uint16_t remote_counter,
                                RudpPacketType send_type, RudpPacketType recv_type,
                                std::size_t min_data_size = 0, std::size_t tries = 3,
                                std::chrono::milliseconds timeout = kRudpTimeout);

 private:
  std::uint16_t next_counter();

  RudpTransport& transport_;
  std::uint16_t counter_{0};
  std::uint32_t header_{0};
};

}  // namespace reflet
