#include "reflet/psn_websocket.hpp"

#if defined(__APPLE__)
#import <Foundation/Foundation.h>
#include <Network/Network.h>
#include <Security/SecProtocolOptions.h>

#include <dispatch/dispatch.h>

#include <chrono>
#include <cstdlib>
#include <cstring>

#include "reflet/crypto.hpp"

namespace {

bool wait_semaphore(dispatch_semaphore_t semaphore, int timeout_ms) {
  return dispatch_semaphore_wait(
             semaphore, dispatch_time(DISPATCH_TIME_NOW,
                                      static_cast<int64_t>(timeout_ms) * NSEC_PER_MSEC)) == 0;
}

dispatch_data_t make_dispatch_data(const void* bytes, std::size_t size) {
  void* copy = malloc(size == 0 ? 1 : size);
  if (copy == nullptr) return nullptr;
  if (size > 0) std::memcpy(copy, bytes, size);
  return dispatch_data_create(copy, size, nullptr, DISPATCH_DATA_DESTRUCTOR_FREE);
}

bool ws_send_bytes(nw_connection_t connection, const void* bytes, std::size_t size,
                   int timeout_ms) {
  dispatch_data_t data = make_dispatch_data(bytes, size);
  if (data == nullptr) return false;
  __block bool ok = false;
  dispatch_semaphore_t semaphore = dispatch_semaphore_create(0);
  nw_connection_send(connection, data, NW_CONNECTION_FINAL_MESSAGE_CONTEXT, true,
                     ^(nw_error_t error) {
                       ok = (error == nullptr);
                       dispatch_semaphore_signal(semaphore);
                     });
  return wait_semaphore(semaphore, timeout_ms) && ok;
}

std::string lowercase(std::string value) {
  for (char& c : value) {
    if (c >= 'A' && c <= 'Z') c = static_cast<char>(c - 'A' + 'a');
  }
  return value;
}

}  // namespace

namespace reflet {

PsnWebSocket::PsnWebSocket() = default;

PsnWebSocket::~PsnWebSocket() { close(); }

bool PsnWebSocket::connect(const std::string& host, const std::string& path,
                           const std::vector<std::pair<std::string, std::string>>& headers,
                           std::string& error) {
  if (connection_ != nullptr) close();
  {
    std::lock_guard<std::mutex> lock(recv_mutex_);
    recv_failed_ = false;
    recv_error_.clear();
    recv_buffer_.clear();
  }

  dispatch_queue_t queue = dispatch_queue_create("reflet.psn.websocket", DISPATCH_QUEUE_SERIAL);
  nw_parameters_t parameters = nw_parameters_create_secure_tcp(
      ^(nw_protocol_options_t tls_options) {
        sec_protocol_options_set_tls_server_name((sec_protocol_options_t)tls_options,
                                                 host.c_str());
        sec_protocol_options_set_peer_authentication_required(
            (sec_protocol_options_t)tls_options, true);
      },
      NW_PARAMETERS_DEFAULT_CONFIGURATION);
  nw_endpoint_t endpoint = nw_endpoint_create_host(host.c_str(), "443");
  nw_connection_t connection = nw_connection_create(endpoint, parameters);
  if (connection == nullptr) {
    error = "could not create connection";
    return false;
  }

  __block bool ready = false;
  __block bool failed = false;
  dispatch_semaphore_t state_semaphore = dispatch_semaphore_create(0);
  nw_connection_set_queue(connection, queue);
  nw_connection_set_state_changed_handler(connection, ^(nw_connection_state_t state,
                                                        nw_error_t err) {
    if (state == nw_connection_state_ready && err == nullptr) {
      ready = true;
      dispatch_semaphore_signal(state_semaphore);
    } else if (state == nw_connection_state_failed || state == nw_connection_state_cancelled) {
      failed = true;
      dispatch_semaphore_signal(state_semaphore);
    }
  });
  nw_connection_start(connection);

  if (!wait_semaphore(state_semaphore, 15000) || !ready || failed) {
    error = "TLS connection failed";
    nw_connection_cancel(connection);
    return false;
  }
  connection_ = (__bridge_retained void*)connection;
  start_receive_loop();

  std::uint8_t key_bytes[16];
  arc4random_buf(key_bytes, sizeof(key_bytes));
  NSString* key = [[NSData dataWithBytes:key_bytes length:sizeof(key_bytes)]
      base64EncodedStringWithOptions:0];

  std::string request = "GET " + path + " HTTP/1.1\r\n";
  request += "Host: " + host + "\r\n";
  request += "Upgrade: websocket\r\n";
  request += "Connection: Upgrade\r\n";
  request += "Sec-WebSocket-Key: " + std::string(key.UTF8String ?: "") + "\r\n";
  request += "Sec-WebSocket-Version: 13\r\n";
  for (const auto& header : headers) {
    request += header.first + ": " + header.second + "\r\n";
  }
  request += "\r\n";

  if (!ws_send_bytes(connection, request.data(), request.size(), 15000)) {
    error = "could not send the handshake";
    close();
    return false;
  }
  NSLog(@"psn: ws handshake sent (%zu bytes)", request.size());

  std::string response;
  const auto deadline = std::chrono::steady_clock::now() + std::chrono::seconds(15);
  std::size_t header_end = std::string::npos;
  while (std::chrono::steady_clock::now() < deadline) {
    std::string chunk;
    if (!wait_for_raw(500, chunk)) {
      std::string failure;
      if (recv_failure(failure)) {
        error = "handshake : " + failure;
        close();
        return false;
      }
      continue;
    }
    if (!chunk.empty()) {
      NSLog(@"psn: ws received %zu bytes", chunk.size());
      response.append(chunk);
    }
    header_end = response.find("\r\n\r\n");
    if (header_end != std::string::npos) break;
  }
  if (header_end == std::string::npos) {
    error = "handshake: incomplete response";
    close();
    return false;
  }

  const std::string head = response.substr(0, header_end);
  const std::size_t first_line_end = head.find("\r\n");
  const std::string status_line = head.substr(0, first_line_end);
  if (status_line.find(" 101 ") == std::string::npos) {
    error = "handshake HTTP : " + status_line;
    close();
    return false;
  }

  bool accept_ok = false;
  bool protocol_ok = false;
  const std::string accept_source =
      std::string(key.UTF8String ?: "") + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
  const Bytes accept_digest = sha1(std::span<const std::uint8_t>(
      reinterpret_cast<const std::uint8_t*>(accept_source.data()), accept_source.size()));
  const std::string expected_accept = base64_encode(accept_digest);
  std::size_t line_start = first_line_end == std::string::npos ? head.size() : first_line_end + 2;
  while (line_start < head.size()) {
    const std::size_t line_end = head.find("\r\n", line_start);
    const std::string line = head.substr(line_start, line_end == std::string::npos
                                                          ? std::string::npos
                                                          : line_end - line_start);
    const std::size_t colon = line.find(':');
    if (colon != std::string::npos) {
      const std::string name = lowercase(line.substr(0, colon));
      std::string value = line.substr(colon + 1);
      while (!value.empty() && value.front() == ' ') value.erase(value.begin());
      if (name == "sec-websocket-accept" && value == expected_accept) accept_ok = true;
      if (name == "sec-websocket-protocol" && value.find("np-pushpacket") != std::string::npos) {
        protocol_ok = true;
      }
    }
    if (line_end == std::string::npos) break;
    line_start = line_end + 2;
  }
  if (!accept_ok) {
    error = "handshake: invalid Sec-WebSocket-Accept";
    close();
    return false;
  }
  if (!protocol_ok) {
    error = "handshake: missing np-pushpacket subprotocol";
    close();
    return false;
  }

  const std::string rest = response.substr(header_end + 4);
  buffer_.assign(rest.begin(), rest.end());
  open_ = true;
  ping_started_ = false;
  NSLog(@"psn: ws handshake ok (101, np-pushpacket)");
  return true;
}

bool PsnWebSocket::wait_for_raw(int timeout_ms, std::string& out) {
  std::unique_lock<std::mutex> lock(recv_mutex_);
  recv_cv_.wait_for(lock, std::chrono::milliseconds(timeout_ms),
                    [this] { return !recv_buffer_.empty() || recv_failed_; });
  if (!recv_buffer_.empty()) {
    out.swap(recv_buffer_);
    return true;
  }
  return false;
}

bool PsnWebSocket::recv_failure(std::string& error) {
  std::lock_guard<std::mutex> lock(recv_mutex_);
  if (!recv_failed_) return false;
  error = recv_error_;
  return true;
}

void PsnWebSocket::start_receive_loop() {
  nw_connection_t connection = (__bridge nw_connection_t)connection_;
  __block void (^receive)(void) = nullptr;
  receive = ^{
    nw_connection_receive(
        connection, 1, 65536,
        ^(dispatch_data_t content, nw_content_context_t context, bool is_complete,
          nw_error_t err) {
          (void)context;
          if (err != nullptr) {
            {
              std::lock_guard<std::mutex> lock(recv_mutex_);
              recv_failed_ = true;
              recv_error_ = "network error (" +
                            std::to_string(nw_error_get_error_code(err)) + ")";
            }
            recv_cv_.notify_all();
            return;
          }
          if (content != nullptr) {
            const void* mapped = nullptr;
            std::size_t mapped_size = 0;
            dispatch_data_t map =
                dispatch_data_create_map(content, &mapped, &mapped_size);
            if (map != nullptr && mapped != nullptr && mapped_size > 0) {
              std::lock_guard<std::mutex> lock(recv_mutex_);
              recv_buffer_.append(static_cast<const char*>(mapped), mapped_size);
            }
            recv_cv_.notify_all();
          }
          if (is_complete) {
            {
              std::lock_guard<std::mutex> lock(recv_mutex_);
              recv_failed_ = true;
              recv_error_ = "connection closed";
            }
            recv_cv_.notify_all();
            return;
          }
          receive();
        });
  };
  receive();
}

bool PsnWebSocket::read(int timeout_ms, WsFrame& frame, std::string& error) {
  if (!open_ || connection_ == nullptr) {
    error = "websocket ferme";
    return false;
  }
  const auto deadline = std::chrono::steady_clock::now() + std::chrono::milliseconds(timeout_ms);

  while (std::chrono::steady_clock::now() < deadline) {
    const auto ping_now = std::chrono::steady_clock::now();
    if (!ping_started_) {
      ping_started_ = true;
      last_ping_ = ping_now;
    } else if (ping_now - last_ping_ >= std::chrono::seconds(5)) {
      // The PSN push service drops idle websockets after a few seconds.
      send(0x9, {});
      last_ping_ = ping_now;
    }
    if (!buffer_.empty()) {
      WsFrame parsed;
      std::size_t consumed = 0;
      if (ws_parse_frame(buffer_, parsed, consumed)) {
        buffer_.erase(buffer_.begin(), buffer_.begin() + static_cast<std::ptrdiff_t>(consumed));
        if (parsed.opcode == 0x9) {
          send(0xA, parsed.payload);
          continue;
        }
        if (parsed.opcode == 0xA) continue;
        if (parsed.opcode == 0x8) {
          error = "session fermee par Sony";
          return false;
        }
        frame = std::move(parsed);
        return true;
      }
    }

    int remaining_ms = 200;
    const auto now = std::chrono::steady_clock::now();
    if (now < deadline) {
      remaining_ms = static_cast<int>(
          std::chrono::duration_cast<std::chrono::milliseconds>(deadline - now).count());
      if (remaining_ms > 500) remaining_ms = 500;
      if (remaining_ms < 1) remaining_ms = 1;
    }

    std::string chunk;
    if (!wait_for_raw(remaining_ms, chunk)) {
      std::string failure;
      if (recv_failure(failure)) {
        error = failure;
        return false;
      }
      continue;
    }
    if (!chunk.empty()) {
      buffer_.insert(buffer_.end(), chunk.begin(), chunk.end());
    }
  }
  error = "timeout";
  return false;
}

bool PsnWebSocket::send(std::uint8_t opcode, std::span<const std::uint8_t> payload) {
  if (connection_ == nullptr) return false;
  Bytes frame = ws_build_frame(opcode, payload);
  return ws_send_bytes((__bridge nw_connection_t)connection_, frame.data(), frame.size(), 5000);
}

void PsnWebSocket::close() {
  open_ = false;
  buffer_.clear();
  {
    std::lock_guard<std::mutex> lock(recv_mutex_);
    recv_failed_ = true;
    recv_error_ = "websocket ferme";
    recv_buffer_.clear();
  }
  recv_cv_.notify_all();
  if (connection_ != nullptr) {
    nw_connection_t connection = (__bridge_transfer nw_connection_t)connection_;
    nw_connection_cancel(connection);
    connection_ = nullptr;
  }
}

}  // namespace reflet

#else

namespace reflet {

PsnWebSocket::PsnWebSocket() = default;
PsnWebSocket::~PsnWebSocket() = default;

bool PsnWebSocket::connect(const std::string&, const std::string&,
                           const std::vector<std::pair<std::string, std::string>>&,
                           std::string& error) {
  error = "websocket unavailable on this platform";
  return false;
}

bool PsnWebSocket::read(int, WsFrame&, std::string& error) {
  error = "websocket unavailable on this platform";
  return false;
}

bool PsnWebSocket::send(std::uint8_t, std::span<const std::uint8_t>) { return false; }

void PsnWebSocket::close() {}

}  // namespace reflet

#endif
