#include "reflet/transport.hpp"

#include <cerrno>
#include <cstring>
#include <string>

#if defined(_WIN32)
#define REFLET_POSIX 0
#else
#include <arpa/inet.h>
#include <fcntl.h>
#include <netdb.h>
#include <netinet/in.h>
#include <poll.h>
#include <sys/ioctl.h>
#include <sys/socket.h>
#include <sys/types.h>
#include <unistd.h>
#define REFLET_POSIX 1
#endif

namespace reflet {

namespace {

#if REFLET_POSIX
int poll_fd(int fd, short events, std::chrono::milliseconds timeout) {
  struct pollfd entry{};
  entry.fd = fd;
  entry.events = events;
  int rc = ::poll(&entry, 1, static_cast<int>(timeout.count()));
  if (rc <= 0) return rc;
  return entry.revents;
}

Result<struct sockaddr_in> resolve_ipv4(std::string_view host, std::uint16_t port) {
  std::string host_name(host);
  const std::string service = std::to_string(port);
  struct addrinfo hints{};
  hints.ai_family = AF_INET;
  hints.ai_socktype = SOCK_DGRAM;
  struct addrinfo* result = nullptr;
  if (::getaddrinfo(host_name.c_str(), service.c_str(), &hints, &result) != 0) {
    return Error{ErrorCode::io, "getaddrinfo failed"};
  }
  struct sockaddr_in address{};
  std::memcpy(&address, result->ai_addr, sizeof(address));
  ::freeaddrinfo(result);
  return address;
}
#endif

}  // namespace

TcpClient::~TcpClient() { close(); }

void TcpClient::close() {
#if REFLET_POSIX
  if (fd_ >= 0) ::close(fd_);
#endif
  fd_ = -1;
}

Result<bool> TcpClient::connect(std::string_view host, std::uint16_t port,
                                std::chrono::milliseconds timeout) {
#if !REFLET_POSIX
  (void)host;
  (void)port;
  (void)timeout;
  return Error{ErrorCode::unavailable, "tcp transport is POSIX-only"};
#else
  std::string host_name(host);
  std::string service = std::to_string(port);
  struct addrinfo hints{};
  hints.ai_socktype = SOCK_STREAM;
  hints.ai_family = AF_UNSPEC;
  struct addrinfo* result = nullptr;
  if (::getaddrinfo(host_name.c_str(), service.c_str(), &hints, &result) != 0) {
    return Error{ErrorCode::io, "getaddrinfo failed"};
  }

  Error last{ErrorCode::io, "no address"};
  for (struct addrinfo* entry = result; entry; entry = entry->ai_next) {
    int fd = ::socket(entry->ai_family, entry->ai_socktype, entry->ai_protocol);
    if (fd < 0) continue;
    int flags = ::fcntl(fd, F_GETFL, 0);
    ::fcntl(fd, F_SETFL, flags | O_NONBLOCK);
    int rc = ::connect(fd, entry->ai_addr, entry->ai_addrlen);
    if (rc != 0 && errno != EINPROGRESS) {
      last = Error{ErrorCode::io, std::strerror(errno)};
      ::close(fd);
      continue;
    }
    if (rc != 0) {
      int ready = poll_fd(fd, POLLOUT, timeout);
      if (ready <= 0) {
        last = Error{ErrorCode::io, "connect timed out"};
        ::close(fd);
        continue;
      }
      int so_error = 0;
      socklen_t len = sizeof(so_error);
      ::getsockopt(fd, SOL_SOCKET, SO_ERROR, &so_error, &len);
      if (so_error != 0) {
        last = Error{ErrorCode::io, std::strerror(so_error)};
        ::close(fd);
        continue;
      }
    }
    ::fcntl(fd, F_SETFL, flags);
    fd_ = fd;
    ::freeaddrinfo(result);
    return true;
  }
  ::freeaddrinfo(result);
  return last;
#endif
}

Result<bool> TcpClient::send_all(std::span<const std::uint8_t> data) {
#if !REFLET_POSIX
  (void)data;
  return Error{ErrorCode::unavailable, "tcp transport is POSIX-only"};
#else
  std::size_t sent = 0;
  while (sent < data.size()) {
    ssize_t rc = ::send(fd_, data.data() + sent, data.size() - sent, 0);
    if (rc < 0) {
      if (errno == EINTR) continue;
      return Error{ErrorCode::io, std::strerror(errno)};
    }
    sent += static_cast<std::size_t>(rc);
  }
  return true;
#endif
}

Result<Bytes> TcpClient::recv_head(std::chrono::milliseconds timeout) {
#if !REFLET_POSIX
  (void)timeout;
  return Error{ErrorCode::unavailable, "tcp transport is POSIX-only"};
#else
  Bytes buffer;
  std::uint8_t chunk[1024];
  while (true) {
    std::size_t pos = 0;
    while ((pos = std::string_view(reinterpret_cast<const char*>(buffer.data()), buffer.size())
                       .find("\r\n\r\n", pos)) != std::string_view::npos) {
      return buffer;
    }
    int ready = poll_fd(fd_, POLLIN, timeout);
    if (ready <= 0) return Error{ErrorCode::io, "recv timed out"};
    ssize_t rc = ::recv(fd_, chunk, sizeof(chunk), 0);
    if (rc <= 0) return Error{ErrorCode::io, "connection closed"};
    buffer.insert(buffer.end(), chunk, chunk + rc);
    if (buffer.size() > 64 * 1024) return Error{ErrorCode::protocol, "header too large"};
  }
#endif
}

Result<Bytes> TcpClient::recv_exact(std::size_t count, std::chrono::milliseconds timeout) {
#if !REFLET_POSIX
  (void)count;
  (void)timeout;
  return Error{ErrorCode::unavailable, "tcp transport is POSIX-only"};
#else
  Bytes buffer(count);
  std::size_t received = 0;
  while (received < count) {
    int ready = poll_fd(fd_, POLLIN, timeout);
    if (ready <= 0) return Error{ErrorCode::io, "recv timed out"};
    ssize_t rc = ::recv(fd_, buffer.data() + received, count - received, 0);
    if (rc <= 0) return Error{ErrorCode::io, "connection closed"};
    received += static_cast<std::size_t>(rc);
  }
  return buffer;
#endif
}

Result<Bytes> TcpClient::recv_all(std::chrono::milliseconds timeout) {
#if !REFLET_POSIX
  (void)timeout;
  return Error{ErrorCode::unavailable, "tcp transport is POSIX-only"};
#else
  Bytes buffer;
  std::uint8_t chunk[4096];
  while (true) {
    int ready = poll_fd(fd_, POLLIN, timeout);
    if (ready <= 0) {
      if (buffer.empty()) return Error{ErrorCode::io, "recv timed out"};
      break;
    }
    ssize_t rc = ::recv(fd_, chunk, sizeof(chunk), 0);
    if (rc == 0) break;
    if (rc < 0) return Error{ErrorCode::io, std::strerror(errno)};
    buffer.insert(buffer.end(), chunk, chunk + rc);
    if (buffer.size() > 1024 * 1024) return Error{ErrorCode::protocol, "response too large"};
  }
  return buffer;
#endif
}

UdpSocket::~UdpSocket() { close(); }

UdpSocket::UdpSocket(UdpSocket&& other) noexcept : fd_(other.fd_) { other.fd_ = -1; }

UdpSocket& UdpSocket::operator=(UdpSocket&& other) noexcept {
  if (this != &other) {
    close();
    fd_ = other.fd_;
    other.fd_ = -1;
  }
  return *this;
}

void UdpSocket::close() {
#if REFLET_POSIX
  if (fd_ >= 0) ::close(fd_);
#endif
  fd_ = -1;
}

Result<bool> UdpSocket::open(std::string_view host, std::uint16_t port) {
#if !REFLET_POSIX
  (void)host;
  (void)port;
  return Error{ErrorCode::unavailable, "udp transport is POSIX-only"};
#else
  std::string host_name(host);
  std::string service = std::to_string(port);
  struct addrinfo hints{};
  hints.ai_socktype = SOCK_DGRAM;
  hints.ai_family = AF_UNSPEC;
  struct addrinfo* result = nullptr;
  if (::getaddrinfo(host_name.c_str(), service.c_str(), &hints, &result) != 0) {
    return Error{ErrorCode::io, "getaddrinfo failed"};
  }
  Error last{ErrorCode::io, "no address"};
  for (struct addrinfo* entry = result; entry; entry = entry->ai_next) {
    int fd = ::socket(entry->ai_family, entry->ai_socktype, entry->ai_protocol);
    if (fd < 0) continue;
    if (::connect(fd, entry->ai_addr, entry->ai_addrlen) == 0) {
      close();
      fd_ = fd;
      ::freeaddrinfo(result);
      return true;
    }
    last = Error{ErrorCode::io, std::strerror(errno)};
    ::close(fd);
  }
  ::freeaddrinfo(result);
  return last;
#endif
}

Result<bool> UdpSocket::open_local(std::uint16_t port) {
#if !REFLET_POSIX
  (void)port;
  return Error{ErrorCode::unavailable, "udp transport is POSIX-only"};
#else
  int fd = ::socket(AF_INET, SOCK_DGRAM, 0);
  if (fd < 0) return Error{ErrorCode::io, std::strerror(errno)};

  struct sockaddr_in address{};
  address.sin_family = AF_INET;
  address.sin_addr.s_addr = htonl(INADDR_ANY);
  address.sin_port = htons(port);
  if (::bind(fd, reinterpret_cast<struct sockaddr*>(&address), sizeof(address)) != 0) {
    const Error error{ErrorCode::io, std::strerror(errno)};
    ::close(fd);
    return error;
  }

  close();
  fd_ = fd;
  return true;
#endif
}

std::uint16_t UdpSocket::local_port() const {
#if !REFLET_POSIX
  return 0;
#else
  if (fd_ < 0) return 0;
  struct sockaddr_in address{};
  socklen_t length = sizeof(address);
  if (::getsockname(fd_, reinterpret_cast<struct sockaddr*>(&address), &length) != 0) {
    return 0;
  }
  return ntohs(address.sin_port);
#endif
}

Result<bool> UdpSocket::send(std::span<const std::uint8_t> data) {
#if !REFLET_POSIX
  (void)data;
  return Error{ErrorCode::unavailable, "udp transport is POSIX-only"};
#else
  ssize_t rc = ::send(fd_, data.data(), data.size(), 0);
  if (rc < 0) return Error{ErrorCode::io, std::strerror(errno)};
  return true;
#endif
}

Result<bool> UdpSocket::send_to(std::span<const std::uint8_t> data, std::string_view host,
                                std::uint16_t port) {
#if !REFLET_POSIX
  (void)data;
  (void)host;
  (void)port;
  return Error{ErrorCode::unavailable, "udp transport is POSIX-only"};
#else
  if (fd_ < 0) return Error{ErrorCode::io, "socket is not open"};
  auto address = resolve_ipv4(host, port);
  if (!address) return address.error();
  ssize_t rc = ::sendto(fd_, data.data(), data.size(), 0,
                        reinterpret_cast<const struct sockaddr*>(&address.value()),
                        sizeof(struct sockaddr_in));
  if (rc < 0) return Error{ErrorCode::io, std::strerror(errno)};
  return true;
#endif
}

Result<Bytes> UdpSocket::recv(std::chrono::milliseconds timeout, std::size_t max_size) {
#if !REFLET_POSIX
  (void)timeout;
  (void)max_size;
  return Error{ErrorCode::unavailable, "udp transport is POSIX-only"};
#else
  int ready = poll_fd(fd_, POLLIN, timeout);
  if (ready <= 0) return Error{ErrorCode::io, "recv timed out"};
  Bytes buffer(max_size);
  ssize_t rc = ::recv(fd_, buffer.data(), buffer.size(), 0);
  if (rc < 0) return Error{ErrorCode::io, std::strerror(errno)};
  buffer.resize(static_cast<std::size_t>(rc));
  return buffer;
#endif
}

Result<int> UdpSocket::pending_bytes() const {
#if !REFLET_POSIX
  return Error{ErrorCode::unavailable, "udp transport is POSIX-only"};
#else
  if (fd_ < 0) return Error{ErrorCode::unavailable, "socket is not open"};
  int pending = 0;
  if (::ioctl(fd_, FIONREAD, &pending) != 0)
    return Error{ErrorCode::io, std::strerror(errno)};
  return pending;
#endif
}

Result<Bytes> UdpSocket::recv_from(std::chrono::milliseconds timeout, UdpPeer& peer,
                                   std::size_t max_size) {
#if !REFLET_POSIX
  (void)timeout;
  (void)peer;
  (void)max_size;
  return Error{ErrorCode::unavailable, "udp transport is POSIX-only"};
#else
  if (fd_ < 0) return Error{ErrorCode::io, "socket is not open"};
  int ready = poll_fd(fd_, POLLIN, timeout);
  if (ready <= 0) return Error{ErrorCode::io, "recv timed out"};

  Bytes buffer(max_size);
  struct sockaddr_storage from{};
  socklen_t length = sizeof(from);
  ssize_t rc = ::recvfrom(fd_, buffer.data(), buffer.size(), 0,
                          reinterpret_cast<struct sockaddr*>(&from), &length);
  if (rc < 0) return Error{ErrorCode::io, std::strerror(errno)};
  buffer.resize(static_cast<std::size_t>(rc));
  if (from.ss_family != AF_INET) {
    return Error{ErrorCode::protocol, "IPv6 UDP peer is not supported"};
  }

  const auto* address = reinterpret_cast<const struct sockaddr_in*>(&from);
  char text[INET_ADDRSTRLEN] = {0};
  if (::inet_ntop(AF_INET, &address->sin_addr, text, sizeof(text)) == nullptr) {
    return Error{ErrorCode::protocol, "invalid UDP peer address"};
  }
  peer.address = text;
  peer.port = ntohs(address->sin_port);
  return buffer;
#endif
}

Result<bool> UdpSocket::connect_peer(std::string_view host, std::uint16_t port) {
#if !REFLET_POSIX
  (void)host;
  (void)port;
  return Error{ErrorCode::unavailable, "udp transport is POSIX-only"};
#else
  if (fd_ < 0) return Error{ErrorCode::io, "socket is not open"};
  auto address = resolve_ipv4(host, port);
  if (!address) return address.error();
  if (::connect(fd_, reinterpret_cast<const struct sockaddr*>(&address.value()),
                sizeof(struct sockaddr_in)) != 0) {
    return Error{ErrorCode::io, std::strerror(errno)};
  }
  return true;
#endif
}

}  // namespace reflet
