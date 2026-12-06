#include "reflet/discovery.hpp"

#include <cstring>
#include <string_view>

#if defined(_WIN32)
#else
#include <arpa/inet.h>
#include <netinet/in.h>
#include <ifaddrs.h>
#include <net/if.h>
#include <poll.h>
#include <sys/socket.h>
#include <unistd.h>
#endif

namespace reflet {

namespace {

#if !defined(_WIN32)
std::string header_value(const std::string& text, std::string_view key) {
  std::size_t pos = 0;
  while (pos < text.size()) {
    std::size_t end = text.find('\n', pos);
    if (end == std::string::npos) end = text.size();
    std::string_view line(text.data() + pos, end - pos);
    if (!line.empty() && line.back() == '\r') line.remove_suffix(1);
    std::size_t colon = line.find(':');
    if (colon != std::string_view::npos) {
      std::string_view name = line.substr(0, colon);
      if (name == key) {
        std::string_view value = line.substr(colon + 1);
        while (!value.empty() && value.front() == ' ') value.remove_prefix(1);
        return std::string(value);
      }
    }
    pos = end + 1;
  }
  return {};
}

void send_search_to(int fd, const char* version, struct sockaddr_in addr) {
  std::string request = "SRCH * HTTP/1.1\ndevice-discovery-protocol-version:";
  request += version;
  request += "\n";
  ::sendto(fd, request.c_str(), request.size() + 1, 0, reinterpret_cast<struct sockaddr*>(&addr),
           sizeof(addr));
}

void sweep_local_subnets(int fd) {
  struct ifaddrs* list = nullptr;
  if (::getifaddrs(&list) != 0) return;
  for (struct ifaddrs* entry = list; entry != nullptr; entry = entry->ifa_next) {
    if (entry->ifa_addr == nullptr || entry->ifa_addr->sa_family != AF_INET) continue;
    if ((entry->ifa_flags & IFF_UP) == 0 || (entry->ifa_flags & IFF_LOOPBACK) != 0) continue;

    auto* address = reinterpret_cast<struct sockaddr_in*>(entry->ifa_addr);
    std::uint32_t base = ntohl(address->sin_addr.s_addr) & 0xffffff00u;
    for (std::uint32_t host = 1; host < 255; ++host) {
      struct sockaddr_in target{};
      target.sin_family = AF_INET;
      target.sin_port = htons(9302);
      target.sin_addr.s_addr = htonl(base | host);
      send_search_to(fd, "00030010", target);
      target.sin_port = htons(987);
      send_search_to(fd, "00020020", target);
    }
  }
  ::freeifaddrs(list);
}

std::vector<struct sockaddr_in> broadcast_addresses() {
  std::vector<struct sockaddr_in> out;
  struct ifaddrs* list = nullptr;
  if (::getifaddrs(&list) != 0) return out;
  for (struct ifaddrs* entry = list; entry != nullptr; entry = entry->ifa_next) {
    if (entry->ifa_addr == nullptr || entry->ifa_addr->sa_family != AF_INET) continue;
    if ((entry->ifa_flags & IFF_UP) == 0 || (entry->ifa_flags & IFF_LOOPBACK) != 0) continue;
    auto* broadcast = reinterpret_cast<struct sockaddr_in*>(entry->ifa_broadaddr);
    if (broadcast != nullptr && broadcast->sin_addr.s_addr != 0) out.push_back(*broadcast);
  }
  ::freeifaddrs(list);
  return out;
}

void send_search(int fd, const char* version) {
  std::string request = "SRCH * HTTP/1.1\ndevice-discovery-protocol-version:";
  request += version;
  request += "\n";

  struct sockaddr_in addr{};
  addr.sin_family = AF_INET;
  addr.sin_port = htons(version[3] == '3' ? 9302 : 987);
  addr.sin_addr.s_addr = htonl(INADDR_BROADCAST);
  ::sendto(fd, request.c_str(), request.size() + 1, 0, reinterpret_cast<struct sockaddr*>(&addr),
           sizeof(addr));

  for (struct sockaddr_in broadcast : broadcast_addresses()) {
    broadcast.sin_port = addr.sin_port;
    ::sendto(fd, request.c_str(), request.size() + 1, 0,
             reinterpret_cast<struct sockaddr*>(&broadcast), sizeof(broadcast));
  }
}
#endif

}  // namespace

std::vector<DiscoveredHost> discover_consoles(std::chrono::milliseconds timeout) {
  std::vector<DiscoveredHost> hosts;
#if defined(_WIN32)
  (void)timeout;
  return hosts;
#else
  int fd = ::socket(AF_INET, SOCK_DGRAM, IPPROTO_UDP);
  if (fd < 0) return hosts;

  int broadcast = 1;
  ::setsockopt(fd, SOL_SOCKET, SO_BROADCAST, &broadcast, sizeof(broadcast));

  bool bound = false;
  for (std::uint16_t port = 9301; port <= 9310 && !bound; ++port) {
    if (port == 9302) continue;
    struct sockaddr_in local{};
    local.sin_family = AF_INET;
    local.sin_port = htons(port);
    local.sin_addr.s_addr = htonl(INADDR_ANY);
    if (::bind(fd, reinterpret_cast<struct sockaddr*>(&local), sizeof(local)) == 0) bound = true;
  }
  if (!bound) {
    struct sockaddr_in local{};
    local.sin_family = AF_INET;
    local.sin_port = 0;
    local.sin_addr.s_addr = htonl(INADDR_ANY);
    if (::bind(fd, reinterpret_cast<struct sockaddr*>(&local), sizeof(local)) != 0) {
      ::close(fd);
      return hosts;
    }
  }

  send_search(fd, "00030010");
  send_search(fd, "00020020");
  sweep_local_subnets(fd);

  const auto deadline = std::chrono::steady_clock::now() + timeout;
  while (std::chrono::steady_clock::now() < deadline) {
    struct pollfd entry{};
    entry.fd = fd;
    entry.events = POLLIN;
    int ready = ::poll(&entry, 1, 200);
    if (ready <= 0) continue;

    char buffer[2048];
    struct sockaddr_in from{};
    socklen_t from_len = sizeof(from);
    ssize_t received = ::recvfrom(fd, buffer, sizeof(buffer) - 1, 0,
                                  reinterpret_cast<struct sockaddr*>(&from), &from_len);
    if (received <= 0) continue;
    buffer[received] = '\0';

    std::string text(buffer, static_cast<std::size_t>(received));
    if (text.rfind("HTTP/", 0) != 0) continue;
    if (text.find("HTTP/1.1 200") == std::string::npos &&
        text.find("HTTP/1.1 620") == std::string::npos) {
      continue;
    }
    if (text.find("host-id") == std::string::npos &&
        text.find("host-name") == std::string::npos &&
        text.find("host-type") == std::string::npos) {
      continue;
    }

    DiscoveredHost host;
    host.address = ::inet_ntoa(from.sin_addr);
    bool self = false;
    for (const auto& local : local_ipv4_addresses()) {
      if (local.rfind(host.address + "/", 0) == 0) self = true;
    }
    if (self) continue;
    host.name = header_value(text, "host-name");
    host.type = header_value(text, "host-type");
    host.id = header_value(text, "host-id");
    host.system_version = header_value(text, "system-version");
    host.standby = text.rfind("HTTP/1.1 620", 0) == 0;

    bool duplicate = false;
    for (const DiscoveredHost& existing : hosts) {
      if (existing.id == host.id && existing.address == host.address) duplicate = true;
    }
    if (!duplicate) hosts.push_back(std::move(host));
  }

  ::close(fd);
  return hosts;
#endif
}

std::vector<std::string> local_ipv4_addresses() {
  std::vector<std::string> out;
#if !defined(_WIN32)
  struct ifaddrs* list = nullptr;
  if (::getifaddrs(&list) != 0) return out;
  for (struct ifaddrs* entry = list; entry != nullptr; entry = entry->ifa_next) {
    if (entry->ifa_addr == nullptr || entry->ifa_addr->sa_family != AF_INET) continue;
    if ((entry->ifa_flags & IFF_UP) == 0 || (entry->ifa_flags & IFF_LOOPBACK) != 0) continue;
    auto* address = reinterpret_cast<struct sockaddr_in*>(entry->ifa_addr);
    auto* mask = reinterpret_cast<struct sockaddr_in*>(entry->ifa_netmask);
    std::uint32_t bits = 0;
    if (mask != nullptr) {
      std::uint32_t m = ntohl(mask->sin_addr.s_addr);
      while (m & 0x80000000u) { ++bits; m <<= 1; }
    }
    char buffer[64] = {0};
    ::inet_ntop(AF_INET, &address->sin_addr, buffer, sizeof(buffer));
    out.push_back(std::string(buffer) + "/" + std::to_string(bits));
  }
  ::freeifaddrs(list);
#endif
  return out;
}

}  // namespace reflet
