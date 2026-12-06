#pragma once

#include <cstdint>
#include <string>

namespace reflet {

struct AppConfig {
  std::string host;
  std::string regist_key_hex;
  std::string rp_key_hex;
  std::string account_id;
  std::string console_duid;
  std::string client_duid;
  std::string psn_refresh_token;
  std::string psn_session_id;
  std::string stream_mode;  // "psn" or "local"
  std::uint16_t width{1920};
  std::uint16_t height{1080};
  std::uint8_t fps{60};
  bool hdr{false};
  std::uint32_t bitrate_kbps{15000};
  int audio_volume{80};
  bool audio_muted{false};
  // "auto" follows macOS, "light"/"dark" force the appearance.
  std::string appearance{"auto"};
  std::uint32_t registration_variant{0};
};

std::string config_path();
AppConfig load_config();

// Deterministic local account id (base64 of 8 bytes) derived from a pseudo,
// like the local accounts the reference client creates without PSN.
std::string account_id_for_pseudo(const std::string& pseudo);

// Remote Play client device id: 0000000700410080 + 16 random bytes (hex).
std::string make_client_duid();
bool save_config(const AppConfig& config);

// Native settings window; returns the process exit code.
int run_ui();

}  // namespace reflet
