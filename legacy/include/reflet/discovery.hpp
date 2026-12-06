#pragma once

#include <chrono>
#include <string>
#include <vector>

namespace reflet {

struct DiscoveredHost {
  std::string address;
  std::string name;
  std::string type;
  std::string id;
  std::string system_version;
  bool standby{false};
};

// Sends an SRCH datagram to the PS5 (9302) and PS4 (987) discovery ports and
// collects answers until the timeout expires.
std::vector<DiscoveredHost> discover_consoles(std::chrono::milliseconds timeout);

// Local IPv4 addresses with prefix length, e.g. "192.168.1.8/24".
std::vector<std::string> local_ipv4_addresses();

}  // namespace reflet
