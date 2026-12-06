#pragma once

#include <chrono>
#include <cstdint>
#include <span>
#include <string>
#include <string_view>

#include "reflet/bytes.hpp"
#include "reflet/result.hpp"
#include "reflet/rpcrypt.hpp"
#include "reflet/rudp.hpp"
#include "reflet/transport.hpp"

namespace reflet {

inline constexpr std::uint16_t kCtrlSessionId = 0x33;
inline constexpr std::uint16_t kCtrlHeartbeatReq = 0xfe;
inline constexpr std::uint16_t kCtrlHeartbeatRep = 0x1fe;
inline constexpr std::uint16_t kCtrlLoginPinReq = 0x4;
inline constexpr std::uint16_t kCtrlLoginPinRep = 0x8004;
inline constexpr std::uint16_t kCtrlLogin = 0x5;
inline constexpr std::uint16_t kCtrlDualSenseFeatures = 0x13;
inline constexpr std::uint16_t kCtrlDualSenseConnect = 0x11;
inline constexpr std::uint16_t kCtrlMicToggle = 0x36;
inline constexpr std::uint16_t kCtrlDisplayDevices = 0x910;

struct CtrlHeader {
  std::uint32_t payload_size{0};
  std::uint16_t type{0};
  std::uint16_t reserved{0};
};

Bytes encode_ctrl_header(const CtrlHeader& header);
bool decode_ctrl_header(std::span<const std::uint8_t> data, CtrlHeader& header);

class CtrlLink {
 public:
  struct Message {
    std::uint16_t type{0};
    Bytes payload;
  };

  virtual ~CtrlLink() = default;
  virtual Result<bool> send(std::uint16_t type,
                            std::span<const std::uint8_t> payload) = 0;
  virtual Result<Message> recv(std::chrono::milliseconds timeout) = 0;
  virtual void close() {}
};

class CtrlChannel : public CtrlLink {
 public:
  using Message = CtrlLink::Message;

  explicit CtrlChannel(RpCrypt crypt);

  Result<bool> connect(std::string_view host, std::uint16_t port,
                       std::chrono::milliseconds timeout);
  Result<bool> send_raw(std::span<const std::uint8_t> data);
  Result<Bytes> recv_http_head(std::chrono::milliseconds timeout);
  Result<bool> send(std::uint16_t type, std::span<const std::uint8_t> payload) override;
  Result<Message> recv(std::chrono::milliseconds timeout) override;

  void set_send_counter(std::uint64_t counter) { send_counter_ = counter; }
  void set_recv_counter(std::uint64_t counter) { recv_counter_ = counter; }
  void close() override { tcp_.close(); }

 private:
  Result<Bytes> read_exact(std::size_t count, std::chrono::milliseconds timeout);

  RpCrypt crypt_;
  TcpClient tcp_;
  Bytes pending_;
  std::uint64_t send_counter_{0};
  std::uint64_t recv_counter_{0};
};

// CTRL frames carried by the RUDP CTRL socket (PSN). The RUDP message data is
// a 2-byte counter followed by the encrypted 8-byte CTRL frame.
class RudpCtrlLink : public CtrlLink {
 public:
  RudpCtrlLink(Rudp& rudp, RpCrypt crypt, std::uint64_t send_counter = 0);

  Result<bool> send(std::uint16_t type,
                    std::span<const std::uint8_t> payload) override;
  Result<Message> recv(std::chrono::milliseconds timeout) override;

 private:
  Rudp& rudp_;
  RpCrypt crypt_;
  std::uint64_t send_counter_{0};
  std::uint64_t recv_counter_{0};
  Bytes recv_buf_;
};

// Returns the session id from a SESSION_ID payload (first byte 0x4a).
bool parse_session_id(std::span<const std::uint8_t> payload, std::string& session_id);

}  // namespace reflet
