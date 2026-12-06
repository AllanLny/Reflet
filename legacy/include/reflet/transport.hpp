#pragma once

#include <chrono>
#include <cstdint>
#include <span>
#include <string>
#include <string_view>

#include "reflet/bytes.hpp"
#include "reflet/result.hpp"

namespace reflet {

struct UdpPeer {
  std::string address;
  std::uint16_t port{0};
};

class TcpClient {
 public:
  TcpClient() = default;
  ~TcpClient();
  TcpClient(const TcpClient&) = delete;
  TcpClient& operator=(const TcpClient&) = delete;

  Result<bool> connect(std::string_view host, std::uint16_t port,
                       std::chrono::milliseconds timeout);
  Result<bool> send_all(std::span<const std::uint8_t> data);
  // Reads until the HTTP header terminator, or the peer closes.
  Result<Bytes> recv_head(std::chrono::milliseconds timeout);
  Result<Bytes> recv_exact(std::size_t count, std::chrono::milliseconds timeout);
  // Reads until the peer closes the connection.
  Result<Bytes> recv_all(std::chrono::milliseconds timeout);
  void close();

  bool is_open() const { return fd_ >= 0; }

 private:
  int fd_{-1};
};

class UdpSocket {
 public:
  UdpSocket() = default;
  ~UdpSocket();
  UdpSocket(UdpSocket&& other) noexcept;
  UdpSocket& operator=(UdpSocket&& other) noexcept;
  UdpSocket(const UdpSocket&) = delete;
  UdpSocket& operator=(const UdpSocket&) = delete;

  Result<bool> open(std::string_view host, std::uint16_t port);
  // Binds an IPv4 socket to INADDR_ANY without connecting it.
  Result<bool> open_local(std::uint16_t port = 0);
  std::uint16_t local_port() const;
  Result<bool> send(std::span<const std::uint8_t> data);
  Result<bool> send_to(std::span<const std::uint8_t> data, std::string_view host,
                       std::uint16_t port);
  Result<Bytes> recv(std::chrono::milliseconds timeout, std::size_t max_size = 2048);
  Result<Bytes> recv_from(std::chrono::milliseconds timeout, UdpPeer& peer,
                          std::size_t max_size = 2048);
  Result<bool> connect_peer(std::string_view host, std::uint16_t port);
  // Bytes the kernel is still holding for this socket. Growing backlog is the
  // direct signature of a receive loop that cannot keep up with the stream.
  Result<int> pending_bytes() const;
  void close();

  bool is_open() const { return fd_ >= 0; }

 private:
  int fd_{-1};
};

}  // namespace reflet
