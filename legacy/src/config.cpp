#include "reflet/config.hpp"

#include <algorithm>
#include <random>
#include <sys/stat.h>

#include "reflet/crypto.hpp"

#include <cstdlib>
#include <fstream>
#include <map>
#include <sstream>

namespace reflet {

namespace {

std::map<std::string, std::string> read_pairs(const std::string& path) {
  std::map<std::string, std::string> pairs;
  std::ifstream input(path);
  std::string line;
  while (std::getline(input, line)) {
    std::size_t equals = line.find('=');
    if (equals == std::string::npos) continue;
    pairs[line.substr(0, equals)] = line.substr(equals + 1);
  }
  return pairs;
}

}  // namespace

std::string config_path() {
  const char* home = std::getenv("HOME");
  std::string base = home != nullptr ? home : ".";
  return base + "/Library/Application Support/reflet/config.conf";
}

std::string account_id_for_pseudo(const std::string& pseudo) {
  Bytes digest = sha256(std::span<const std::uint8_t>(
      reinterpret_cast<const std::uint8_t*>(pseudo.data()), pseudo.size()));
  Bytes raw(digest.begin(), digest.begin() + 8);
  return base64_encode(raw);
}

std::string make_client_duid() {
  static const char* kHex = "0123456789abcdef";
  std::random_device device;
  // The PSN sessionManager accepts the PS5-style client id used by the
  // official app; a PC-style prefix (0000000a...) is rejected with 401.
  std::string duid = "0000000700410080";
  for (int i = 0; i < 16; ++i) {
    std::uint8_t byte = static_cast<std::uint8_t>(device());
    duid.push_back(kHex[byte >> 4]);
    duid.push_back(kHex[byte & 0x0f]);
  }
  return duid;
}

namespace {

// One-time, read-only migration from the pre-rename location. The legacy file
// is never modified: it is copied only when the new one does not exist yet.
void migrate_legacy_config() {
  const std::string target = config_path();
  {
    std::ifstream existing(target);
    if (existing.good()) return;
  }
  const char* home = std::getenv("HOME");
  const std::string root = std::string(home != nullptr ? home : ".");
  const std::string legacy =
      root + "/Library/Application Support/asobou/config.conf";
  std::ifstream source(legacy, std::ios::binary);
  if (!source.good()) return;

  const std::size_t slash = target.find_last_of('/');
  if (slash != std::string::npos) {
    const std::string directory = target.substr(0, slash);
    std::system(("mkdir -p \"" + directory + "\"").c_str());
  }
  std::ofstream copy(target, std::ios::binary);
  if (!copy) return;
  copy << source.rdbuf();
  copy.close();
  ::chmod(target.c_str(), S_IRUSR | S_IWUSR);
}

}  // namespace

AppConfig load_config() {
  AppConfig config;
  // The app used to be called "asobou": carry the pairing over once instead of
  // asking the user to register again.
  migrate_legacy_config();
  auto pairs = read_pairs(config_path());
  auto get = [&](const char* key, std::string& out) {
    auto found = pairs.find(key);
    if (found != pairs.end()) out = found->second;
  };
  get("host", config.host);
  get("regist_key", config.regist_key_hex);
  get("rp_key", config.rp_key_hex);
  get("account_id", config.account_id);
  get("console_duid", config.console_duid);
  get("client_duid", config.client_duid);
  get("psn_refresh_token", config.psn_refresh_token);
  get("psn_session_id", config.psn_session_id);
  get("stream_mode", config.stream_mode);
  if (pairs.count("width")) config.width = static_cast<std::uint16_t>(std::stoul(pairs["width"]));
  if (pairs.count("height")) config.height = static_cast<std::uint16_t>(std::stoul(pairs["height"]));
  if (pairs.count("fps")) config.fps = static_cast<std::uint8_t>(std::stoul(pairs["fps"]));
  if (pairs.count("hdr")) config.hdr = pairs["hdr"] == "1";
  if (pairs.count("bitrate_kbps")) {
    config.bitrate_kbps = static_cast<std::uint32_t>(std::stoul(pairs["bitrate_kbps"]));
  }
  if (pairs.count("audio_volume")) {
    config.audio_volume = std::clamp(std::stoi(pairs["audio_volume"]), 0, 100);
  }
  if (pairs.count("audio_muted")) config.audio_muted = pairs["audio_muted"] == "1";
  if (pairs.count("appearance")) {
    const std::string& value = pairs["appearance"];
    if (value == "light" || value == "dark" || value == "auto") config.appearance = value;
  }
  if (pairs.count("registration_variant")) {
    config.registration_variant = static_cast<std::uint32_t>(std::stoul(pairs["registration_variant"]));
  }
  return config;
}

bool save_config(const AppConfig& config) {
  std::string path = config_path();
  std::size_t slash = path.find_last_of('/');
  if (slash != std::string::npos) {
    std::string directory = path.substr(0, slash);
    std::string command = "mkdir -p \"" + directory + "\"";
    if (std::system(command.c_str()) != 0) return false;
  }

  std::ofstream output(path);
  if (!output) return false;
  output << "host=" << config.host << "\n";
  output << "regist_key=" << config.regist_key_hex << "\n";
  output << "rp_key=" << config.rp_key_hex << "\n";
  output << "account_id=" << config.account_id << "\n";
  output << "console_duid=" << config.console_duid << "\n";
  output << "client_duid=" << config.client_duid << "\n";
  output << "psn_refresh_token=" << config.psn_refresh_token << "\n";
  output << "psn_session_id=" << config.psn_session_id << "\n";
  output << "stream_mode=" << config.stream_mode << "\n";
  output << "width=" << config.width << "\n";
  output << "height=" << config.height << "\n";
  output << "fps=" << static_cast<int>(config.fps) << "\n";
  output << "hdr=" << (config.hdr ? 1 : 0) << "\n";
  output << "bitrate_kbps=" << config.bitrate_kbps << "\n";
  output << "audio_volume=" << std::clamp(config.audio_volume, 0, 100) << "\n";
  output << "audio_muted=" << (config.audio_muted ? 1 : 0) << "\n";
  output << "appearance=" << config.appearance << "\n";
  output << "registration_variant=" << config.registration_variant << "\n";
  output.close();
  ::chmod(path.c_str(), S_IRUSR | S_IWUSR);
  return true;
}

}  // namespace reflet
