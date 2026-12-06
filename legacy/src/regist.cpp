#include "reflet/regist.hpp"

#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <initializer_list>
#include <random>
#include <vector>

#include "reflet/crypto.hpp"
#include "reflet/http.hpp"
#include "reflet/rpcrypt.hpp"
#include "reflet/rudp.hpp"
#include "reflet/transport.hpp"

#if defined(_WIN32)
#else
#include <arpa/inet.h>
#include <netinet/in.h>
#include <sys/socket.h>
#include <unistd.h>
#endif

namespace reflet {

namespace {

constexpr std::size_t kInnerHeaderOffset = 0x1e0;
constexpr std::size_t kAeropauseOffsetA = 0xc7;
constexpr std::size_t kAeropauseOffsetB = 0x191;
constexpr char kClientType[] =
    "dabfa2ec873de5839bee8d3f4c0239c4282c07c25c6077a2931afcf0adc0d34f";
constexpr char kAsobiClientType[] =
    "926dd83c34d023a6f3847f530400bdb4f474a4313";
constexpr char kE4ClientType[] =
    "e4d559592e6d99de76cd21588894e9b80352d534ec11e8e098b46836d8098e16";

std::string local_address_for(const std::string& host) {
#if defined(_WIN32)
  (void)host;
  return "127.0.0.1";
#else
  int fd = ::socket(AF_INET, SOCK_DGRAM, 0);
  if (fd < 0) return "127.0.0.1";
  struct sockaddr_in target{};
  target.sin_family = AF_INET;
  target.sin_port = htons(9295);
  if (::inet_pton(AF_INET, host.c_str(), &target.sin_addr) != 1) {
    ::close(fd);
    return "127.0.0.1";
  }
  std::string result = "127.0.0.1";
  if (::connect(fd, reinterpret_cast<struct sockaddr*>(&target), sizeof(target)) == 0) {
    struct sockaddr_in local{};
    socklen_t length = sizeof(local);
    if (::getsockname(fd, reinterpret_cast<struct sockaddr*>(&local), &length) == 0) {
      char buffer[INET_ADDRSTRLEN] = {0};
      ::inet_ntop(AF_INET, &local.sin_addr, buffer, sizeof(buffer));
      result = buffer;
    }
  }
  ::close(fd);
  return result;
#endif
}

Bytes random_account_id() {
  std::random_device device;
  Bytes raw(8);
  for (std::size_t i = 0; i < raw.size(); i += 4) {
    std::uint32_t value = device();
    for (std::size_t j = 0; j < 4 && i + j < raw.size(); ++j) {
      raw[i + j] = static_cast<std::uint8_t>(value >> (8 * j));
    }
  }
  return raw;
}

std::array<std::uint8_t, 16> random_ambassador() {
  std::array<std::uint8_t, 16> ambassador{};
  std::random_device device;
  for (std::size_t i = 0; i < ambassador.size(); i += 4) {
    std::uint32_t value = device();
    for (std::size_t j = 0; j < 4 && i + j < ambassador.size(); ++j) {
      ambassador[i + j] = static_cast<std::uint8_t>(value >> (8 * j));
    }
  }
  return ambassador;
}

Result<Bytes> registration_http_over_rudp(Rudp& rudp,
                                          std::span<const std::uint8_t> request,
                                          bool finish,
                                          std::uint16_t* remote_counter) {
  auto init = rudp.send_recv({}, 0, RudpPacketType::InitRequest,
                             RudpPacketType::InitResponse, 8, 3);
  if (!init) return init.error();

  const Bytes& init_data = init.value().data;
  Bytes cookie(init_data.begin() + 8, init_data.end());
  auto cookie_response = rudp.send_recv(cookie, 0, RudpPacketType::CookieRequest,
                                        RudpPacketType::CookieResponse, 2, 3);
  if (!cookie_response) return cookie_response.error();

  auto ctrl = rudp.send_recv(request, cookie_response.value().remote_counter,
                             RudpPacketType::SessionMessage,
                             RudpPacketType::CtrlMessage, 2, 3);
  if (!ctrl) return ctrl.error();

  if (remote_counter != nullptr) *remote_counter = ctrl.value().remote_counter;
  Bytes response(ctrl.value().data.begin() + 2, ctrl.value().data.end());

  // The console may drop FINISH; the registration response is already complete.
  // Streaming keeps the RUDP link alive and must not send FINISH, but it must
  // still ACK the registration CTRL message so the next SESSION_MESSAGE can
  // use the received counter.
  if (finish) {
    auto finished = rudp.send_recv({}, ctrl.value().remote_counter, RudpPacketType::Ack,
                                   RudpPacketType::Finish, 0, 3);
    (void)finished;
  } else {
    auto acked = rudp.send_ack(ctrl.value().remote_counter);
    if (!acked) return acked.error();
  }

  if (response.empty() ||
      http_head_end(std::string_view(reinterpret_cast<const char*>(response.data()),
                                     response.size())) == std::string_view::npos) {
    return Error{ErrorCode::protocol, "incomplete HTTP response over RUDP"};
  }
  return response;
}

Bytes decode_registration_value(std::string_view value, std::size_t expected) {
  Bytes decoded = hex_decode(value);
  if (decoded.size() == expected) return decoded;
  Bytes b64 = base64_decode(value);
  if (b64.size() == expected) return b64;
  return decoded;
}

std::string inner_header_for(const RegistrationInput& input, RegistrationMode mode) {
  const char* client_type = kClientType;
  bool random_id = false;
  switch (mode) {
    case RegistrationMode::AccountIdE4:
      client_type = kE4ClientType;
      break;
    case RegistrationMode::AccountId40:
      client_type = kAsobiClientType;
      break;
    case RegistrationMode::LocalIdE4:
      client_type = kE4ClientType;
      random_id = true;
      break;
    case RegistrationMode::LocalId40:
      client_type = kAsobiClientType;
      random_id = true;
      break;
    case RegistrationMode::LocalId:
      random_id = true;
      break;
    case RegistrationMode::OnlineId:
      return "Client-Type: Windows\r\nNp-Online-Id: " + input.online_id + "\r\n";
    case RegistrationMode::AccountId:
    default:
      break;
  }
  const std::string account =
      random_id ? base64_encode(random_account_id()) : normalize_account_id(input.account_id_base64);
  return std::string("Client-Type: ") + client_type + "\r\nNp-AccountId: " + account +
         "\r\n";
}

}  // namespace

std::string account_id_base64_from_uint64(std::uint64_t value) {
  Bytes raw(8);
  const bool big_endian = std::getenv("REFLET_ACCOUNT_BE") != nullptr;
  for (int i = 0; i < 8; ++i) {
    raw[i] = static_cast<std::uint8_t>(big_endian ? (value >> (8 * (7 - i)))
                                                  : (value >> (8 * i)));
  }
  return base64_encode(raw);
}

std::string normalize_account_id(const std::string& account) {
  // Asobi stores local accounts as "local_<uint64>"; the wire format is the
  // base64 of those 8 bytes.
  const std::string prefix = "local_";
  if (account.rfind(prefix, 0) == 0) {
    const std::string digits = account.substr(prefix.size());
    if (!digits.empty() && digits.find_first_not_of("0123456789") == std::string::npos) {
      std::uint64_t value = std::stoull(digits);
      return account_id_base64_from_uint64(value);
    }
  }
  return account;
}

const char* registration_mode_name(RegistrationMode mode) {
  switch (mode) {
    case RegistrationMode::AccountId:
      return "account-id";
    case RegistrationMode::AccountIdE4:
      return "account-id-e4";
    case RegistrationMode::AccountId40:
      return "account-id-40";
    case RegistrationMode::LocalIdE4:
      return "local-id-e4";
    case RegistrationMode::LocalId40:
      return "local-id-40";
    case RegistrationMode::OnlineId:
      return "online-id";
    case RegistrationMode::LocalId:
      return "local-id";
  }
  return "unknown";
}

Bytes build_registration_body(const RpCrypt& crypt, std::string_view inner_header,
                              std::span<const std::uint8_t> aeropause) {
  Bytes body(kInnerHeaderOffset, 'A');

  if (aeropause.size() >= 16) {
    std::memcpy(body.data() + kAeropauseOffsetA, aeropause.data() + 8, 8);
    std::memcpy(body.data() + kAeropauseOffsetB, aeropause.data(), 8);
  }

  Bytes plain(reinterpret_cast<const std::uint8_t*>(inner_header.data()),
              reinterpret_cast<const std::uint8_t*>(inner_header.data()) +
                  inner_header.size());
  Bytes encrypted = crypt.encrypt(0, plain);
  body.insert(body.end(), encrypted.begin(), encrypted.end());
  return body;
}

bool parse_registration_response(std::string_view headers, RegisteredHost& host,
                                 std::string& error) {
  std::vector<HttpHeader> parsed;
  if (!parse_http_headers(headers, parsed)) {
    error = "malformed registration response";
    return false;
  }

  auto value = [&](std::string_view name) -> const std::string* {
    return http_header_value(parsed, name);
  };
  auto first = [&](std::initializer_list<const char*> names) -> const std::string* {
    for (const char* name : names) {
      if (const std::string* found = value(name)) return found;
    }
    return nullptr;
  };

  if (const std::string* key =
          first({"RP-Regist-Key", "PS5-RegistKey", "PS4-RegistKey", "RegistKey"})) {
    host.rp_regist_key = decode_registration_value(*key, 16);
    if (!host.rp_regist_key.empty() && host.rp_regist_key.size() < 16) {
      host.rp_regist_key.resize(16, 0);
    }
  }
  if (const std::string* key = first({"RP-Key", "PS5-Key", "PS4-Key"})) {
    host.rp_key = decode_registration_value(*key, 16);
  }
  if (const std::string* type = first({"RP-Key-Type", "RP-KeyType"})) {
    host.rp_key_type = static_cast<std::uint32_t>(std::stoul(*type));
  }
  if (const std::string* pin = first({"Console-Pin", "PS5-Pin", "PS4-Pin"})) {
    host.console_pin = static_cast<std::uint32_t>(std::stoul(*pin));
  }
  if (const std::string* mac = first({"Server-Mac", "PS5-Mac", "PS4-Mac"})) {
    Bytes decoded = hex_decode(*mac);
    if (decoded.size() == host.server_mac.size()) {
      std::memcpy(host.server_mac.data(), decoded.data(), decoded.size());
    }
  }
  if (const std::string* nickname =
          first({"Server-Nickname", "PS5-Nickname", "PS4-Nickname"})) {
    host.server_nickname = *nickname;
  }
  if (const std::string* ssid = value("AP-Ssid")) host.ap_ssid = *ssid;
  if (const std::string* bssid = value("AP-Bssid")) host.ap_bssid = *bssid;
  if (const std::string* key = value("AP-Key")) host.ap_key = *key;
  if (const std::string* name = value("AP-Name")) host.ap_name = *name;

  if (host.rp_regist_key.size() != 16) {
    std::fprintf(stderr, "regist: inner headers:");
    for (const HttpHeader& header : parsed) {
      std::fprintf(stderr, " %s", header.name.c_str());
    }
    std::fprintf(stderr, "\n");
    error = "registration response lacks a valid RP-Regist-Key";
    return false;
  }
  if (host.rp_key.size() != 16) {
    error = "registration response lacks a valid RP-Key";
    return false;
  }
  return true;
}

Result<RegistrationExchange> prepare_registration(
    const RegistrationInput& input, RegistrationMode mode,
    const std::array<std::uint8_t, 16>& ambassador, const std::string& user_agent) {
  Bytes filler(0x1e0);
  std::random_device device;
  for (std::size_t i = 0; i < filler.size(); ++i) {
    filler[i] = static_cast<std::uint8_t>(device());
  }
  const std::size_t key_0_off = filler[0x18d] & 0x1f;
  const std::size_t key_1_off = (filler[0] >> 3) & 0x1f;

  bool ok = false;
  RpCrypt crypt =
      input.psn ? RpCrypt::registration_psn(1000100, ambassador, key_0_off,
                                            input.psn_custom_data1, input.psn_data1,
                                            input.psn_data2, ok)
                : RpCrypt::registration(1000100, ambassador, key_0_off, input.pin, ok);
  if (!ok) return Error{ErrorCode::protocol, "registration key derivation failed"};

  Bytes aeropause = input.psn ? crypt.aeropause_psn(key_1_off) : crypt.aeropause(key_1_off);
  std::string inner = inner_header_for(input, mode);

  Bytes body = filler;
  std::memcpy(body.data() + 0xc7, aeropause.data() + 8, 8);
  std::memcpy(body.data() + 0x191, aeropause.data(), 8);
  Bytes plain_inner(reinterpret_cast<const std::uint8_t*>(inner.data()),
                    reinterpret_cast<const std::uint8_t*>(inner.data()) + inner.size());
  Bytes encrypted_inner = crypt.encrypt(0, plain_inner);
  body.insert(body.end(), encrypted_inner.begin(), encrypted_inner.end());

  std::string request = "POST /sie/ps5/rp/sess/rgst HTTP/1.1\r\n";
  request += "HOST: " + input.host + "\r\n";
  request += "User-Agent: " + user_agent + "\r\n";
  request += "Connection: close\r\n";
  request += "Content-Length: " + std::to_string(body.size()) + "\r\n";
  request += "RP-Version: " + input.rp_version + "\r\n";
  request += "\r\n";

  RegistrationExchange exchange;
  exchange.body = body;
  exchange.request.assign(request.begin(), request.end());
  exchange.request.insert(exchange.request.end(), body.begin(), body.end());
  exchange.crypt = crypt;
  return exchange;
}

Result<RegisteredHost> parse_registration_exchange(std::span<const std::uint8_t> response,
                                                   const RpCrypt& crypt) {
  std::string_view text(reinterpret_cast<const char*>(response.data()), response.size());
  std::size_t header_end = http_head_end(text);

  HttpResponseHead head;
  if (!parse_http_response_head(text, head)) {
    return Error{ErrorCode::protocol, "malformed registration HTTP response"};
  }
  if (head.status != 200) {
    std::string message = "registration returned HTTP " + std::to_string(head.status);
    const std::string* reason = http_header_value(head.headers, "RP-Application-Reason");
    if (reason != nullptr) message += " (RP-Application-Reason: " + *reason + ")";
    const std::string* version = http_header_value(head.headers, "RP-Version");
    if (version != nullptr) message += " (RP-Version: " + *version + ")";
    if (reason != nullptr && *reason == "80108bff") {
      message += " - invalid or expired PIN: request a new PIN and retry immediately";
    }
    return Error{ErrorCode::protocol, message};
  }
  if (header_end == std::string_view::npos || header_end >= text.size()) {
    return Error{ErrorCode::protocol, "registration response has no body"};
  }

  Bytes encrypted_body(reinterpret_cast<const std::uint8_t*>(text.data() + header_end),
                       reinterpret_cast<const std::uint8_t*>(text.data() + text.size()));
  Bytes plain = crypt.decrypt(0, encrypted_body);

  RegisteredHost host;
  std::string error;
  if (!parse_registration_response(
          std::string_view(reinterpret_cast<const char*>(plain.data()), plain.size()), host,
          error)) {
    return Error{ErrorCode::protocol, error};
  }
  return host;
}

Result<RegisteredHost> registration_over_rudp(Rudp& rudp,
                                              const RegistrationExchange& exchange,
                                              bool finish,
                                              std::uint16_t* remote_counter) {
  rudp.reset_counter_header();
  auto response =
      registration_http_over_rudp(rudp, exchange.request, finish, remote_counter);
  if (!response) return response.error();
  return parse_registration_exchange(response.value(), exchange.crypt);
}

Result<RegisteredHost> register_console(const RegistrationInput& input, RegistrationMode mode,
                                       const std::string& user_agent) {
  auto prepared = prepare_registration(input, mode, random_ambassador(), user_agent);
  if (!prepared) return prepared.error();

  const RegistrationExchange& exchange = prepared.value();
  TcpClient tcp;
  auto connected = tcp.connect(input.host, input.port, std::chrono::milliseconds(5000));
  if (!connected) return connected.error();

  auto sent = tcp.send_all(exchange.request);
  if (!sent) return sent.error();

  auto response = tcp.recv_all(std::chrono::milliseconds(5000));
  if (!response) return response.error();
  tcp.close();

  return parse_registration_exchange(response.value(), exchange.crypt);
}

Result<RegisteredHost> register_console_psn(const RegistrationInput& input,
                                            RegistrationMode mode, Rudp& rudp,
                                            const std::string& user_agent, bool finish,
                                            std::uint16_t* remote_counter) {
  if (!input.psn) {
    return Error{ErrorCode::invalid_argument,
                 "PSN registration requires the custom data from psn_remote_play_data"};
  }
  auto prepared = prepare_registration(input, mode, random_ambassador(), user_agent);
  if (!prepared) return prepared.error();
  return registration_over_rudp(rudp, prepared.value(), finish, remote_counter);
}

Result<RegisteredHost> register_console_psn(const RegistrationInput& input,
                                            RegistrationMode mode, UdpSocket& socket,
                                            const std::string& user_agent, bool finish,
                                            std::uint16_t* remote_counter) {
  UdpSocketTransport transport(socket);
  Rudp rudp(transport);
  return register_console_psn(input, mode, rudp, user_agent, finish, remote_counter);
}

Result<RegisteredHost> register_console_auto(const RegistrationInput& input,
                                             RegistrationMode* used_mode) {
  std::vector<RegistrationMode> modes;
  if (!input.account_id_base64.empty()) {
    modes.push_back(RegistrationMode::AccountId);
    modes.push_back(RegistrationMode::AccountIdE4);
    modes.push_back(RegistrationMode::AccountId40);
  }
  if (!input.online_id.empty()) modes.push_back(RegistrationMode::OnlineId);
  modes.push_back(RegistrationMode::LocalId);
  modes.push_back(RegistrationMode::LocalIdE4);
  modes.push_back(RegistrationMode::LocalId40);

  const char* agents[] = {"remoteplay PS5", "remoteplay Windows", "remoteplay macOS"};
  Error last{ErrorCode::protocol, "no registration mode attempted"};
  for (const char* agent : agents) {
    for (RegistrationMode mode : modes) {
      auto result = register_console(input, mode, agent);
      if (result) {
        if (used_mode != nullptr) *used_mode = mode;
        return result;
      }
      last = result.error();
    }
  }
  return last;
}

}  // namespace reflet
