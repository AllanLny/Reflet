#pragma once

#include <array>
#include <cstdint>
#include <memory>
#include <string>
#include <vector>

#include "reflet/result.hpp"
#include "reflet/transport.hpp"

namespace reflet {

struct PsnConsole {
  std::string name;
  std::string duid;
  bool remote_play_enabled{false};
};

struct PsnSession {
  std::string account_id_base64;
  std::string account_id_decimal;
  std::string access_token;   // kept in memory only
  std::string refresh_token;  // persisted (0600) to restore the session
  std::vector<PsnConsole> consoles;
};

struct PsnRemotePlayData {
  std::array<std::uint8_t, 16> custom_data1{};
  std::array<std::uint8_t, 16> data1{};
  std::array<std::uint8_t, 16> data2{};
  std::string local_ip;    // regist HOST header (chiaki regist_local_ip)
  std::string console_ip;  // selected holepunch candidate
  std::uint16_t ctrl_port{0};
  std::string session_id;  // PSN session, for best-effort cleanup
  UdpSocket ctrl_socket;   // connected UDP socket for the RUDP control channel
  std::uint16_t sid_local{0};
  std::array<std::uint8_t, 20> hashed_local{};
  unsigned int next_req_id{0};
  // PsnWebSocket kept open after the CTRL punch so the DATA OFFER can be
  // received and the DATA channel punched. Type-erased to keep this header
  // portable; it is owned by the macOS implementation.
  std::shared_ptr<void> websocket;
};

// Exchanges an NPSSO cookie for an OAuth token, then lists the account consoles.
// macOS implementation (NSURLSession); requires network access.
Result<PsnSession> psn_login(const std::string& npsso);

// Remote Play OAuth: exchanges the browser redirect code for a token, resolves the
// account id, and lists the account consoles. Opens no browser itself.
Result<PsnSession> psn_login_code(const std::string& code, const std::string& duid);

// Refreshes an expired session from a stored refresh token.
Result<PsnSession> psn_refresh(const std::string& refresh_token);

// Parses a `ver=1.0, type=text, body=...` session message payload and returns a
// short human-readable summary (used by diagnostics).
std::string psn_session_message_summary(const std::string& payload);

// Creates a PSN remote-play session for the console, punches the control hole and
// waits for the console to publish its registration data (customData1). The returned
// ctrl_socket is connected to the console and carries the RUDP registration.
// The returned data1/data2 are random per attempt. Requires the access token from
// psn_login.
Result<PsnRemotePlayData> psn_remote_play_data(const std::string& access_token,
                                               const std::string& account_id_decimal,
                                               const std::string& console_duid,
                                               const std::string& client_duid);

// Best-effort deletion of a PSN remote-play session (after registration or on abort).
void psn_delete_session(const std::string& access_token, const std::string& session_id);

}  // namespace reflet
