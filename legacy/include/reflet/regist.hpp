#pragma once

#include <array>
#include <cstdint>
#include <span>
#include <string>
#include <string_view>

#include "reflet/bytes.hpp"
#include "reflet/result.hpp"
#include "reflet/rpcrypt.hpp"

namespace reflet {

class Rudp;
class UdpSocket;

struct RegisteredHost {
  std::string server_nickname;
  std::array<std::uint8_t, 6> server_mac{};
  Bytes rp_regist_key;  // 16 bytes, session auth secret
  Bytes rp_key;         // 16 bytes
  std::uint32_t rp_key_type{0};
  std::uint32_t console_pin{0};
  std::string ap_ssid;
  std::string ap_bssid;
  std::string ap_key;
  std::string ap_name;
};

Bytes build_registration_body(const RpCrypt& crypt, std::string_view inner_header,
                              std::span<const std::uint8_t> aeropause);

bool parse_registration_response(std::string_view headers, RegisteredHost& host,
                                 std::string& error);

struct RegistrationInput {
  std::string host;  // console address for TCP; HOST header (local IP) for PSN/RUDP
  std::uint16_t port{9295};
  std::string rp_version{"1.0"};
  std::string account_id_base64;
  std::string online_id;
  std::uint32_t pin{0};
  bool psn{false};
  std::array<std::uint8_t, 16> psn_custom_data1{};
  std::array<std::uint8_t, 16> psn_data1{};
  std::array<std::uint8_t, 16> psn_data2{};
};

enum class RegistrationMode {
  AccountId,    // dabfa2ec... + Np-AccountId
  AccountIdE4,  // e4d55959... + Np-AccountId
  AccountId40,  // 926dd83c... + Np-AccountId
  LocalId,      // dabfa2ec... + random Np-AccountId
  LocalIdE4,    // e4d55959... + random Np-AccountId
  LocalId40,    // 926dd83c... + random Np-AccountId
  OnlineId,     // Client-Type: Windows + Np-Online-Id: <pseudo>
};

// Converts a stored local account id ("local_<uint64>") to the wire format
// used by the console: base64 of the 8 bytes, little-endian.
std::string normalize_account_id(const std::string& account);

// Wire format used by the console: base64 of the 8 bytes, little-endian.
std::string account_id_base64_from_uint64(std::uint64_t value);

const char* registration_mode_name(RegistrationMode mode);

struct RegistrationExchange {
  Bytes request;  // HTTP head + encrypted body
  Bytes body;
  RpCrypt crypt;
};

// Builds the exact HTTP request; exposed so tests can drive a mock console.
Result<RegistrationExchange> prepare_registration(
    const RegistrationInput& input, RegistrationMode mode,
    const std::array<std::uint8_t, 16>& ambassador,
    const std::string& user_agent = "remoteplay PS5");

// Parses (and decrypts) a full HTTP response from the console.
Result<RegisteredHost> parse_registration_exchange(std::span<const std::uint8_t> response,
                                                   const RpCrypt& crypt);

// Carries a prepared registration request over an RUDP control transport
// (Remote Play over Internet): INIT/COOKIE handshake, SESSION_MESSAGE request,
// CTRL_MESSAGE response, ACK/FINISH. Decrypts and parses the response.
Result<RegisteredHost> registration_over_rudp(
    Rudp& rudp, const RegistrationExchange& exchange, bool finish = true,
    std::uint16_t* remote_counter = nullptr);

Result<RegisteredHost> register_console(const RegistrationInput& input, RegistrationMode mode,
                                        const std::string& user_agent);

// PSN registration: same request, transported over RUDP instead of TCP 9295.
// Requires input.psn and the custom data published by psn_remote_play_data.
// input.host is placed in the HOST header (use the client's local IP, as the
// reference does).
Result<RegisteredHost> register_console_psn(
    const RegistrationInput& input, RegistrationMode mode, Rudp& rudp,
    const std::string& user_agent = "remoteplay Windows", bool finish = true,
    std::uint16_t* remote_counter = nullptr);

// Same as above over an already connected UDP socket (PSN holepunch control path).
Result<RegisteredHost> register_console_psn(
    const RegistrationInput& input, RegistrationMode mode, UdpSocket& socket,
    const std::string& user_agent = "remoteplay Windows", bool finish = true,
    std::uint16_t* remote_counter = nullptr);

// Tries the identity variants the input allows and returns the first success.
Result<RegisteredHost> register_console_auto(const RegistrationInput& input,
                                             RegistrationMode* used_mode = nullptr);

}  // namespace reflet
