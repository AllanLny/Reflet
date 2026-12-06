#pragma once

#include <chrono>
#include <condition_variable>
#include <cstdint>
#include <mutex>
#include <span>
#include <string>
#include <utility>
#include <vector>

#include "reflet/bytes.hpp"

namespace reflet {

struct WsFrame {
  std::uint8_t opcode{0};
  bool fin{true};
  Bytes payload;
};

// Parses one WebSocket frame from the start of `data`.
// Returns true when a complete frame is available and fills `consumed`.
bool ws_parse_frame(std::span<const std::uint8_t> data, WsFrame& frame, std::size_t& consumed);

// Builds a masked client frame.
Bytes ws_build_frame(std::uint8_t opcode, std::span<const std::uint8_t> payload);

// SHA-1, used for the Sec-WebSocket-Accept check.
Bytes sha1(std::span<const std::uint8_t> data);

// Minimal WebSocket client over TLS (wss) using Network.framework.
class PsnWebSocket {
 public:
  PsnWebSocket();
  ~PsnWebSocket();
  PsnWebSocket(const PsnWebSocket&) = delete;
  PsnWebSocket& operator=(const PsnWebSocket&) = delete;

  bool connect(const std::string& host, const std::string& path,
               const std::vector<std::pair<std::string, std::string>>& headers,
               std::string& error);
  // Waits up to timeout_ms for the next non-control frame.
  bool read(int timeout_ms, WsFrame& frame, std::string& error);
  bool send(std::uint8_t opcode, std::span<const std::uint8_t> payload);
  void close();

 private:
  void* connection_{nullptr};
  Bytes buffer_;
  bool open_{false};
  bool ping_started_{false};
  std::chrono::steady_clock::time_point last_ping_{};
  std::mutex recv_mutex_;
  std::condition_variable recv_cv_;
  std::string recv_buffer_;
  bool recv_failed_{false};
  std::string recv_error_;
  bool wait_for_raw(int timeout_ms, std::string& out);
  bool recv_failure(std::string& error);
  void start_receive_loop();
};

}  // namespace reflet
