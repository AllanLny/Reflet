#include <algorithm>
#include <array>
#include <cmath>
#include <deque>
#include <memory>
#include <string>
#include <cstdint>
#include <iostream>
#include <string>
#include <thread>
#include <utility>

#if defined(__APPLE__)
#include <AudioToolbox/AudioToolbox.h>
#endif

#include "reflet/audio.hpp"
#include "reflet/crypto.hpp"
#include "reflet/config.hpp"
#include "reflet/ctrl.hpp"
#include "reflet/ecdh.hpp"
#include "reflet/fec.hpp"
#include "reflet/feedback.hpp"
#include "reflet/gkcrypt.hpp"
#include "reflet/http.hpp"
#include "reflet/input_mapping.hpp"
#include "reflet/messages.hpp"
#include "reflet/protobuf.hpp"
#include "reflet/onboarding.hpp"
#include "reflet/psn_auth.hpp"
#include "reflet/psn_holepunch.hpp"
#include "reflet/psn_websocket.hpp"
#include "reflet/regist.hpp"
#include "reflet/rpcrypt.hpp"
#include "reflet/rudp.hpp"
#include "reflet/takion.hpp"
#include "reflet/video.hpp"

namespace {

int failures = 0;

void check(bool condition, const char* expression, int line) {
  if (!condition) {
    std::cerr << "line " << line << ": CHECK failed: " << expression << "\n";
    ++failures;
  }
}

#define CHECK(expr) check((expr), #expr, __LINE__)

reflet::Bytes bytes_of(std::string_view text) {
  return reflet::Bytes(text.begin(), text.end());
}

std::string base64url(std::string_view text) {
  std::string out = reflet::base64_encode(bytes_of(text));
  for (char& c : out) {
    if (c == '+') c = '-';
    else if (c == '/') c = '_';
  }
  while (!out.empty() && out.back() == '=') out.pop_back();
  return out;
}

std::string make_jwt(std::string_view payload) {
  return base64url("{\"alg\":\"none\"}") + "." + base64url(payload) + ".sig";
}

struct FakeRudpConsole;

struct FakeRudpTransport : reflet::RudpTransport {
  FakeRudpConsole* console{nullptr};
  std::deque<reflet::Bytes> inbox;
  std::vector<reflet::Bytes> sent;

  reflet::Result<bool> send(std::span<const std::uint8_t> data) override;
  reflet::Result<reflet::Bytes> recv(std::chrono::milliseconds timeout) override {
    (void)timeout;
    if (inbox.empty()) return reflet::Error{reflet::ErrorCode::io, "recv timed out"};
    reflet::Bytes value = std::move(inbox.front());
    inbox.pop_front();
    return value;
  }
  void push(reflet::Bytes data) { inbox.push_back(std::move(data)); }
};

struct FakeRudpConsole {
  FakeRudpTransport* transport{nullptr};
  const reflet::RpCrypt* crypt{nullptr};
  bool refuse{false};
  bool drop_first_init{false};
  bool drop_ack{false};
  reflet::Bytes init_tail{'c', 'o', 'o', 'k', 'i', 'e', '-', '8'};
  std::uint16_t counter{0x0100};
  std::uint16_t cookie_remote_counter{0};
  std::uint16_t ctrl_remote_counter{0};
  int init_attempts{0};
  int ack_attempts{0};
  bool got_init{false};
  bool got_cookie{false};
  bool got_session{false};
  bool sent_finish{false};
  reflet::Bytes request;
  std::string error;

  reflet::Result<bool> handle(std::span<const std::uint8_t> datagram);

  void push(reflet::RudpMessage reply) {
    auto encoded = reflet::encode_rudp_message(reply);
    if (!encoded) {
      error = encoded.error().message;
      return;
    }
    transport->push(std::move(encoded.value()));
  }
};

reflet::Result<bool> FakeRudpTransport::send(std::span<const std::uint8_t> data) {
  sent.emplace_back(data.begin(), data.end());
  if (console == nullptr) return true;
  return console->handle(data);
}

reflet::Result<bool> FakeRudpConsole::handle(std::span<const std::uint8_t> datagram) {
  reflet::RudpMessage message;
  if (!reflet::decode_rudp_message(datagram, message)) {
    error = "malformed RUDP datagram";
    return true;
  }

  switch (message.type) {
    case reflet::RudpPacketType::InitRequest: {
      ++init_attempts;
      if (drop_first_init && init_attempts == 1) return true;
      got_init = true;
      if (message.data.size() != 14) error = "INIT data size";

      const std::uint16_t reply_counter = counter++;
      reflet::RudpMessage reply;
      reply.type = reflet::RudpPacketType::InitResponse;
      reflet::put_u16(reply.data, reply_counter);
      const std::uint8_t fixed[6] = {0x00, 0x00, 0x00, 0x10, 0x00, 0x00};
      reply.data.insert(reply.data.end(), fixed, fixed + 6);
      reply.data.insert(reply.data.end(), init_tail.begin(), init_tail.end());
      push(std::move(reply));
      return true;
    }
    case reflet::RudpPacketType::CookieRequest: {
      got_cookie = true;
      if (message.data.size() != 14 + init_tail.size()) {
        error = "COOKIE data size";
      } else if (!std::equal(init_tail.begin(), init_tail.end(), message.data.begin() + 14)) {
        error = "COOKIE tail mismatch";
      }

      const std::uint16_t reply_counter = counter++;
      cookie_remote_counter = static_cast<std::uint16_t>(reply_counter + 1);
      reflet::RudpMessage reply;
      reply.type = reflet::RudpPacketType::CookieResponse;
      reflet::put_u16(reply.data, reply_counter);
      reply.data.push_back(0x00);
      reply.data.push_back(0x92);
      push(std::move(reply));
      return true;
    }
    case reflet::RudpPacketType::SessionMessage: {
      got_session = true;
      if (message.data.size() != 4) {
        error = "SESSION data size";
      } else {
        const std::uint16_t remote = static_cast<std::uint16_t>(
            (message.data[2] << 8) | message.data[3]);
        if (remote != cookie_remote_counter) error = "SESSION remote counter mismatch";
      }
      if (!message.sub || message.sub->type != reflet::RudpPacketType::CtrlMessage ||
          message.sub->data.size() < 2) {
        error = "SESSION lacks a CTRL payload";
        return true;
      }
      request.assign(message.sub->data.begin() + 2, message.sub->data.end());

      reflet::Bytes body;
      if (refuse) {
        const std::string text =
            "HTTP/1.1 403 Forbidden\r\nRP-Application-Reason: 80108bff\r\n\r\n";
        body.assign(text.begin(), text.end());
      } else {
        if (crypt == nullptr) {
          error = "console has no registration crypt";
          return true;
        }
        std::string inner = "RP-Regist-Key: 00112233445566778899aabbccddeeff\r\n";
        inner += "RP-Key: ffeeddccbbaa99887766554433221100\r\n";
        inner += "Server-Mac: 001122334455\r\n";
        inner += "Server-Nickname: PS5-RUDP\r\n";
        reflet::Bytes plain(inner.begin(), inner.end());
        reflet::Bytes encrypted = crypt->encrypt(0, plain);
        const std::string head = "HTTP/1.1 200 OK\r\nContent-Length: " +
                                 std::to_string(encrypted.size()) + "\r\n\r\n";
        body.assign(head.begin(), head.end());
        body.insert(body.end(), encrypted.begin(), encrypted.end());
      }

      const std::uint16_t reply_counter = counter++;
      ctrl_remote_counter = static_cast<std::uint16_t>(reply_counter + 1);
      reflet::RudpMessage ctrl;
      ctrl.type = reflet::RudpPacketType::CtrlMessage;
      reflet::put_u16(ctrl.data, reply_counter);
      ctrl.data.insert(ctrl.data.end(), body.begin(), body.end());

      reflet::RudpMessage outer;
      outer.type = reflet::RudpPacketType::SessionMessage;
      reflet::put_u16(outer.data, 0x0001);
      reflet::put_u16(outer.data, 0x0000);
      outer.sub = std::make_unique<reflet::RudpMessage>(std::move(ctrl));
      push(std::move(outer));
      return true;
    }
    case reflet::RudpPacketType::Ack: {
      ++ack_attempts;
      if (message.data.size() != 6) {
        error = "ACK data size";
      } else {
        const std::uint16_t remote = static_cast<std::uint16_t>(
            (message.data[2] << 8) | message.data[3]);
        if (remote != ctrl_remote_counter) error = "ACK remote counter mismatch";
      }
      if (drop_ack) return true;

      reflet::RudpMessage reply;
      reply.type = reflet::RudpPacketType::Finish;
      reflet::put_u16(reply.data, counter++);
      sent_finish = true;
      push(std::move(reply));
      return true;
    }
    default:
      return true;
  }
}

struct RegistrationRunReport {
  bool succeeded{false};
  bool console_clean{false};
  bool request_matches{false};
  bool handshake_complete{false};
  bool finish_sent{false};
  int init_attempts{0};
  int ack_attempts{0};
  reflet::Bytes regist_key;
  std::string nickname;
  std::string error;
};

RegistrationRunReport run_registration(bool drop_first_init, bool drop_ack = false) {
  RegistrationRunReport report;

  reflet::RegistrationInput input;
  input.host = "10.0.2.15";
  input.account_id_base64 = "dQNx8NR30XE=";
  input.psn = true;
  for (int i = 0; i < 16; ++i) {
    input.psn_custom_data1[i] = static_cast<std::uint8_t>(i);
    input.psn_data1[i] = static_cast<std::uint8_t>(0x10 + i);
    input.psn_data2[i] = static_cast<std::uint8_t>(0x20 + i);
  }
  std::array<std::uint8_t, 16> ambassador{};
  for (int i = 0; i < 16; ++i) ambassador[i] = static_cast<std::uint8_t>(0x40 + i);

  auto prepared = reflet::prepare_registration(
      input, reflet::RegistrationMode::AccountId, ambassador, "remoteplay Windows");
  if (!prepared) {
    report.error = prepared.error().message;
    return report;
  }

  FakeRudpTransport transport;
  FakeRudpConsole console;
  console.transport = &transport;
  console.crypt = &prepared.value().crypt;
  console.drop_first_init = drop_first_init;
  console.drop_ack = drop_ack;
  transport.console = &console;

  reflet::Rudp rudp(transport);
  auto host = reflet::registration_over_rudp(rudp, prepared.value());
  report.succeeded = static_cast<bool>(host);
  if (host) {
    report.regist_key = host.value().rp_regist_key;
    report.nickname = host.value().server_nickname;
  } else {
    report.error = host.error().message;
  }
  report.console_clean = console.error.empty();
  if (!report.console_clean) report.error += " console: " + console.error;
  report.request_matches = console.request == prepared.value().request;
  report.handshake_complete = console.got_init && console.got_cookie && console.got_session;
  report.finish_sent = console.sent_finish;
  report.init_attempts = console.init_attempts;
  report.ack_attempts = console.ack_attempts;
  return report;
}

void test_sha256() {
  reflet::Bytes digest = reflet::sha256(bytes_of("abc"));
  CHECK(reflet::hex_encode(digest) ==
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
}

void test_hmac() {
  reflet::Bytes mac = reflet::hmac_sha256(bytes_of("Jefe"), bytes_of("what do ya want for nothing?"));
  CHECK(reflet::hex_encode(mac) ==
        "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843");
}

void test_aes_ecb() {
  reflet::Block key{};
  for (int i = 0; i < 16; ++i) key[i] = static_cast<std::uint8_t>(i);
  reflet::Block input{0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77,
                      0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff};
  reflet::Block out = reflet::aes_ecb_block(key, input);
  CHECK(reflet::hex_encode(out) == "69c4e0d86a7b0430d8cdb78070b4c55a");
}

void test_feedback() {
  reflet::ControllerState state;
  state.left_x = 1000;
  state.left_y = -1000;
  state.right_x = 1234;
  state.right_y = -1234;
  reflet::Bytes encoded = reflet::encode_feedback_state(state);
  CHECK(encoded.size() == 0x1c);
  CHECK(encoded[0] == 0xa0);
  CHECK(encoded[0x19] == 0 && encoded[0x1a] == 0 && encoded[0x1b] == 1);
  CHECK(encoded[0x11] == 0x03 && encoded[0x12] == 0xe8);
  CHECK(encoded[0x13] == 0xfc && encoded[0x14] == 0x18);

  reflet::ControllerState previous;
  reflet::ControllerState current;
  current.buttons = reflet::kCross;
  auto events = reflet::diff_buttons(previous, current);
  CHECK(events.size() == 1);
  CHECK(events[0].len == 3);
  CHECK(events[0].buf[0] == 0x80 && events[0].buf[1] == 0x88 && events[0].buf[2] == 0xff);

  auto release = reflet::diff_buttons(current, reflet::ControllerState{});
  CHECK(release.size() == 1);
  CHECK(release[0].len == 3 && release[0].buf[1] == 0x88 && release[0].buf[2] == 0x00);

  // Releases go before presses in the same state change.
  reflet::ControllerState cross;
  cross.buttons = reflet::kCross;
  reflet::ControllerState moon;
  moon.buttons = reflet::kMoon;
  auto swapped = reflet::diff_buttons(cross, moon);
  CHECK(swapped.size() == 2);
  CHECK(swapped[0].buf[1] == 0x88 && swapped[0].buf[2] == 0x00);
  CHECK(swapped[1].buf[1] == 0x89 && swapped[1].buf[2] == 0xff);

  // Stateful buttons encode the state in the code and stay 2 bytes.
  reflet::ControllerState options;
  options.buttons = reflet::kOptions;
  auto stateful = reflet::diff_buttons(reflet::ControllerState{}, options);
  CHECK(stateful.size() == 1);
  CHECK(stateful[0].len == 2 && stateful[0].buf[1] == 0xac);

  current.l2 = 128;
  auto trigger = reflet::diff_buttons(previous, current);
  CHECK(trigger.size() == 2);
  CHECK(trigger.back().len == 3 && trigger.back().buf[1] == 0x86 && trigger.back().buf[2] == 128);
}

void test_av_audio_parse() {
  // v12 audio: [type 0x03][0x13-byte header][Opus payload]
  std::vector<std::uint8_t> datagram(1 + 0x13 + 4, 0);
  datagram[0] = 0x03;
  std::uint8_t* av = datagram.data() + 1;
  av[0] = 0;
  av[1] = 7;   // packet_index
  av[2] = 0;
  av[3] = 42;  // frame_index
  // unit_index 0, total-1 0, fec: unit size 4 (0x04 high byte), 1 source, 0 fec
  av[4] = 0x00;
  av[5] = 0x00;
  av[6] = 0x04;
  av[7] = 0x01;
  av[8] = 5;  // Opus
  av[0x0d] = 0;
  av[0x0e] = 0;
  av[0x0f] = 0;
  av[0x10] = 0;  // key_pos low
  av[0x11] = 0;  // unknown
  av[0x12] = 0x00;  // not haptics
  av[0x13] = 0xaa;
  av[0x14] = 0xbb;
  av[0x15] = 0xcc;
  av[0x16] = 0xdd;

  reflet::AvPacket packet;
  CHECK(reflet::parse_av_packet(datagram, true, packet));
  CHECK(!packet.is_video);
  CHECK(!packet.is_haptics);
  CHECK(packet.payload.size() == 4);
  CHECK(packet.payload[0] == 0xaa && packet.payload[3] == 0xdd);

  av[0x12] = 0x02;  // haptics flag
  CHECK(reflet::parse_av_packet(datagram, true, packet));
  CHECK(packet.is_haptics);

  av[8] = 4;  // not Opus
  CHECK(!reflet::parse_av_packet(datagram, true, packet));
}

void test_registration_exchange() {
  reflet::RegistrationInput input;
  input.host = "192.0.2.10";
  input.account_id_base64 = reflet::account_id_for_pseudo("Tester");
  input.pin = 12345678;

  std::array<std::uint8_t, 16> ambassador{};
  for (int i = 0; i < 16; ++i) ambassador[i] = static_cast<std::uint8_t>(i + 1);

  auto prepared =
      reflet::prepare_registration(input, reflet::RegistrationMode::AccountId, ambassador);
  CHECK(static_cast<bool>(prepared));
  const reflet::Bytes& request = prepared.value().request;
  std::string text(request.begin(), request.end());
  CHECK(text.rfind("POST /sie/ps5/rp/sess/rgst HTTP/1.1", 0) == 0);
  CHECK(text.find("RP-Version: 1.0") != std::string::npos);
  CHECK(text.find("User-Agent: remoteplay PS5") != std::string::npos);
  CHECK(text.find("\r\n HTTP/1.1") == std::string::npos);
  CHECK(text.find("Content-Length: " + std::to_string(prepared.value().body.size())) !=
        std::string::npos);
  CHECK(prepared.value().body.size() > 0x1e0);

  std::string response = "RP-Regist-Key: 00112233445566778899aabbccddeeff\r\n";
  response += "RP-Key: ffeeddccbbaa99887766554433221100\r\n";
  response += "Server-Nickname: PS5-TEST\r\n";
  reflet::Bytes plain(response.begin(), response.end());
  reflet::Bytes encrypted = prepared.value().crypt.encrypt(0, plain);

  std::string head = "HTTP/1.1 200 OK\r\n\r\n";
  reflet::Bytes full(head.begin(), head.end());
  full.insert(full.end(), encrypted.begin(), encrypted.end());

  auto host = reflet::parse_registration_exchange(full, prepared.value().crypt);
  CHECK(static_cast<bool>(host));
  if (host) {
    CHECK(host.value().server_nickname == "PS5-TEST");
    CHECK(reflet::hex_encode(host.value().rp_regist_key) ==
          "00112233445566778899aabbccddeeff");
  }

  std::string refusal_text = "HTTP/1.1 403 Forbidden\r\nRP-Application-Reason: 80108bff\r\n\r\n";
  reflet::Bytes refusal(refusal_text.begin(), refusal_text.end());
  auto refused = reflet::parse_registration_exchange(refusal, prepared.value().crypt);
  CHECK(!refused);
  CHECK(refused.error().message.find("80108bff") != std::string::npos);
  CHECK(refused.error().message.find("PIN") != std::string::npos);
}

void test_registration_psn_response() {
  reflet::RegisteredHost host;
  std::string error;
  const std::string response =
      "PS5-RegistKey: 0011223344556677\r\n"
      "RP-Key: ffeeddccbbaa99887766554433221100\r\n"
      "RP-KeyType: 0\r\n"
      "PS5-Mac: 001122334455\r\n"
      "PS5-Nickname: PS5-RUDP\r\n";
  CHECK(reflet::parse_registration_response(response, host, error));
  CHECK(host.rp_regist_key.size() == 16);
  CHECK(reflet::hex_encode(host.rp_regist_key) ==
        "00112233445566770000000000000000");
  CHECK(reflet::hex_encode(host.rp_key) ==
        "ffeeddccbbaa99887766554433221100");
  CHECK(host.server_nickname == "PS5-RUDP");
  CHECK(host.server_mac[0] == 0x00 && host.server_mac[5] == 0x55);
}

void test_punch_packets() {
  reflet::PunchPacket packet;
  for (int i = 0; i < 20; ++i) {
    packet.hashed_local[i] = static_cast<std::uint8_t>(i);
    packet.hashed_console[i] = static_cast<std::uint8_t>(0x40 + i);
  }
  packet.sid_local = 0x1234;
  packet.sid_console = 0x5678;
  packet.request_id = {1, 2, 3, 4, 5};

  reflet::Bytes request = reflet::build_punch_request(packet);
  CHECK(request.size() == reflet::kPunchPacketSize);
  CHECK(request[0] == 0x06 && request[1] == 0x00 && request[2] == 0x00 &&
        request[3] == 0x00);
  CHECK(request[4] == 0 && request[0x24] == 0x40);
  CHECK(request[0x44] == 0x12 && request[0x45] == 0x34);
  CHECK(request[0x46] == 0x56 && request[0x47] == 0x78);
  CHECK(request[0x4b] == 1 && request[0x4f] == 5);
  CHECK(reflet::is_punch_request(request));

  const std::array<std::uint8_t, 4> console_ip = {203, 0, 113, 7};
  reflet::Bytes confirmation =
      reflet::build_punch_confirmation(packet, request, console_ip, 0x1234);
  CHECK(confirmation.size() == reflet::kPunchPacketSize);
  CHECK(confirmation[0] == 0x07 && confirmation[1] == 0x00 &&
        confirmation[2] == 0x00 && confirmation[3] == 0x00);
  CHECK(confirmation[0x4b] == 1 && confirmation[0x4f] == 5);
  CHECK(confirmation[0x50] == static_cast<std::uint8_t>(0x12 ^ 203));
  CHECK(confirmation[0x51] == static_cast<std::uint8_t>(0x34 ^ 0));
  CHECK(confirmation[0x52] == static_cast<std::uint8_t>(0x56 ^ 113));
  CHECK(confirmation[0x53] == static_cast<std::uint8_t>(0x78 ^ 7));
  CHECK(confirmation[0x54] == static_cast<std::uint8_t>(0x12 ^ 0x12));
  CHECK(confirmation[0x55] == static_cast<std::uint8_t>(0x34 ^ 0x34));
  CHECK(!reflet::is_punch_request(confirmation));

  CHECK(reflet::parse_punch_response(confirmation, packet.request_id));
  std::array<std::uint8_t, 5> wrong = {9, 9, 9, 9, 9};
  CHECK(!reflet::parse_punch_response(confirmation, wrong));
  CHECK(!reflet::parse_punch_response(request, packet.request_id));
  CHECK(!reflet::parse_punch_response(
      std::span<const std::uint8_t>(confirmation.data(), confirmation.size() - 1),
      packet.request_id));

  CHECK(reflet::is_private_ipv4("10.0.0.1"));
  CHECK(reflet::is_private_ipv4("192.168.1.10"));
  CHECK(reflet::is_private_ipv4("172.20.1.1"));
  CHECK(!reflet::is_private_ipv4("172.32.0.1"));
  CHECK(!reflet::is_private_ipv4("203.0.113.7"));
}

void test_psn_session_repair() {
  const std::string missing = "{\"localPeerAddr\":,\"x\":1}";
  CHECK(reflet::repair_psn_session_body(missing) ==
        "{\"localPeerAddr\":{},\"x\":1}");

  const std::string spaced = "{\"localPeerAddr\": , \"x\":1}";
  const std::string fixed_spaced = reflet::repair_psn_session_body(spaced);
  CHECK(fixed_spaced.find("\"localPeerAddr\": {}") != std::string::npos);
  CHECK(fixed_spaced != spaced);

  const std::string valid = "{\"localPeerAddr\":{\"accountId\":\"1\"}}";
  CHECK(reflet::repair_psn_session_body(valid) == valid);
}

void test_psn_auth() {
  const std::string duid = "0000000700410080aabbccddeeff0011";
  const std::string url = reflet::psn_authorize_url(duid);
  CHECK(url.rfind(
            "https://auth.api.sonyentertainmentnetwork.com/2.0/oauth/authorize?", 0) ==
        0);
  CHECK(url.find("client_id=ba495a24-818c-472b-b12d-ff231c1b5745") !=
        std::string::npos);
  CHECK(url.find("duid=" + duid) != std::string::npos);
  CHECK(url.find("response_type=code") != std::string::npos);
  CHECK(url.find("psn%3Aclientapp") != std::string::npos);
  CHECK(url.find("referenceDataService%3AcountryConfig.read") != std::string::npos);
  CHECK(url.find("pushNotification%3AwebSocket.desktop.connect") !=
        std::string::npos);
  CHECK(url.find("sessionManager%3AremotePlaySession.system.update") !=
        std::string::npos);
  CHECK(url.find("redirect_uri=https%3A%2F%2Fremoteplay.dl.playstation.net%2F"
                 "remoteplay%2Fredirect") != std::string::npos);

  const std::string rp_scope =
      "psn:clientapp referenceDataService:countryConfig.read "
      "pushNotification:webSocket.desktop.connect "
      "sessionManager:remotePlaySession.system.update";
  const std::string rp_token =
      make_jwt("{\"scope\":\"" + rp_scope + "\",\"sub\":\"1\"}");
  CHECK(reflet::psn_token_scope(rp_token) == rp_scope);
  CHECK(reflet::psn_token_has_holepunch_scopes(rp_token));

  const std::string mobile_token =
      make_jwt("{\"scope\":\"psn:mobile.v2.core psn:clientapp\"}");
  CHECK(!reflet::psn_token_has_holepunch_scopes(mobile_token));
  CHECK(!reflet::psn_token_has_holepunch_scopes(make_jwt("{\"sub\":\"1\"}")));
  CHECK(reflet::psn_token_has_holepunch_scopes("opaque-token"));
  CHECK(reflet::psn_token_scope("opaque-token").empty());
}

void test_punch_loopback() {
#if defined(_WIN32)
  return;
#else
  reflet::UdpSocket server;
  reflet::UdpSocket client;
  CHECK(static_cast<bool>(server.open_local(0)));
  CHECK(static_cast<bool>(client.open_local(0)));
  const std::uint16_t server_port = server.local_port();
  CHECK(server_port != 0);
  CHECK(client.local_port() != 0);

  reflet::PunchPacket identity;
  for (int i = 0; i < 20; ++i) {
    identity.hashed_local[i] = static_cast<std::uint8_t>(i);
    identity.hashed_console[i] = static_cast<std::uint8_t>(0x40 + i);
  }
  identity.sid_local = 0x1234;
  identity.sid_console = 0x5678;
  identity.request_id = {9, 8, 7, 6, 5};

  std::string server_error;
  bool saw_confirmation = false;
  std::thread console([&] {
    reflet::UdpPeer client_peer;
    reflet::Bytes client_request;
    for (int attempt = 0; attempt < 10 && client_request.empty(); ++attempt) {
      auto received =
          server.recv_from(std::chrono::milliseconds(500), client_peer, 1500);
      if (received) client_request = received.value();
    }
    if (!reflet::is_punch_request(client_request)) {
      server_error = "no client punch request";
      return;
    }

    reflet::Bytes console_request = reflet::build_punch_request(identity);
    auto sent = server.send_to(console_request, client_peer.address, client_peer.port);
    if (!sent) {
      server_error = "console request send failed";
      return;
    }

    reflet::Bytes confirmation;
    for (int attempt = 0; attempt < 10 && confirmation.empty(); ++attempt) {
      reflet::UdpPeer from;
      auto received = server.recv_from(std::chrono::milliseconds(500), from, 1500);
      if (received && reflet::parse_punch_response(received.value(), identity.request_id)) {
        confirmation = received.value();
      }
    }
    if (confirmation.empty()) {
      server_error = "no confirmation";
      return;
    }
    if (confirmation[0x50] !=
            static_cast<std::uint8_t>((identity.sid_local >> 8) ^ 127) ||
        confirmation[0x51] !=
            static_cast<std::uint8_t>((identity.sid_local & 0xFF) ^ 0) ||
        confirmation[0x52] !=
            static_cast<std::uint8_t>((identity.sid_console >> 8) ^ 0) ||
        confirmation[0x53] !=
            static_cast<std::uint8_t>((identity.sid_console & 0xFF) ^ 1) ||
        confirmation[0x54] != static_cast<std::uint8_t>(
                                 (identity.sid_local >> 8) ^ (server_port >> 8)) ||
        confirmation[0x55] != static_cast<std::uint8_t>(
                                 (identity.sid_local & 0xFF) ^ (server_port & 0xFF))) {
      server_error = "confirmation XOR mismatch";
      return;
    }
    saw_confirmation = true;

    const std::array<std::uint8_t, 4> server_ip = {127, 0, 0, 1};
    reflet::Bytes response =
        reflet::build_punch_confirmation(identity, client_request, server_ip, server_port);
    auto sent_response =
        server.send_to(response, client_peer.address, client_peer.port);
    if (!sent_response) server_error = "console response send failed";
  });

  auto outcome = reflet::punch_candidates(
      client, identity, {{"LOCAL", "127.0.0.1", "", server_port, 0}},
      std::chrono::milliseconds(5000));
  console.join();

  CHECK(server_error.empty());
  CHECK(saw_confirmation);
  CHECK(static_cast<bool>(outcome));
  if (outcome) {
    CHECK(outcome.value().candidate.address == "127.0.0.1");
    CHECK(outcome.value().candidate.port == server_port);
    CHECK(outcome.value().local);
  }

  reflet::UdpSocket moved = std::move(client);
  CHECK(moved.is_open());
  CHECK(!client.is_open());
#endif
}

void test_websocket_frames() {
  reflet::Bytes payload = {'h', 'i'};
  reflet::Bytes frame = reflet::ws_build_frame(0x1, payload);
  reflet::WsFrame parsed;
  std::size_t consumed = 0;
  CHECK(reflet::ws_parse_frame(frame, parsed, consumed));
  CHECK(consumed == frame.size());
  CHECK(parsed.opcode == 0x1);
  CHECK(parsed.payload == payload);

  reflet::Bytes big(300, 0x41);
  reflet::Bytes ping = reflet::ws_build_frame(0x9, big);
  CHECK(reflet::ws_parse_frame(ping, parsed, consumed));
  CHECK(parsed.opcode == 0x9);
  CHECK(parsed.payload == big);
  CHECK(consumed == ping.size());

  CHECK(!reflet::ws_parse_frame(
      std::span<const std::uint8_t>(ping.data(), ping.size() - 1), parsed, consumed));

  const std::string abc = "abc";
  auto digest = reflet::sha1(std::span<const std::uint8_t>(
      reinterpret_cast<const std::uint8_t*>(abc.data()), abc.size()));
  CHECK(reflet::hex_encode(digest) == "a9993e364706816aba3e25717850c26c9cd0d89d");
}

void test_client_duid() {
  std::string duid = reflet::make_client_duid();
  CHECK(duid.size() == 48);
  CHECK(duid.rfind("0000000700410080", 0) == 0);
  for (char c : duid) {
    bool hex = (c >= '0' && c <= '9') || (c >= 'a' && c <= 'f');
    CHECK(hex);
  }
  CHECK(reflet::make_client_duid() != duid);
}

void test_onboarding_flow() {
  reflet::OnboardingState state;
  CHECK(state.step == reflet::OnboardingStep::welcome);
  CHECK(static_cast<bool>(reflet::onboarding_can_advance(state)));
  state.step = reflet::onboarding_next(state);
  CHECK(state.step == reflet::OnboardingStep::console);
  CHECK(!reflet::onboarding_can_advance(state));
  state.console_selected = true;
  CHECK(static_cast<bool>(reflet::onboarding_can_advance(state)));
  state.step = reflet::onboarding_next(state);
  CHECK(state.step == reflet::OnboardingStep::psn);
  CHECK(!reflet::onboarding_can_advance(state));
  state.psn_connected = true;
  state.step = reflet::onboarding_next(state);
  CHECK(state.step == reflet::OnboardingStep::quality);
  CHECK(static_cast<bool>(reflet::onboarding_can_advance(state)));
  state.step = reflet::onboarding_next(state);
  CHECK(state.step == reflet::OnboardingStep::done);
  CHECK(state.step == reflet::onboarding_previous(state) == false);
  CHECK(reflet::onboarding_previous(state) == reflet::OnboardingStep::quality);
}

void test_quality_presets() {
  reflet::QualityPreset balanced = reflet::quality_preset(0);
  CHECK(balanced.width == 1920 && balanced.height == 1080);
  CHECK(balanced.fps == 60 && balanced.bitrate_kbps == 25000);
  reflet::QualityPreset performance = reflet::quality_preset(1);
  CHECK(performance.bitrate_kbps == 50000);
  reflet::QualityPreset economy = reflet::quality_preset(2);
  CHECK(economy.width == 1280 && economy.height == 720);
  CHECK(reflet::quality_preset(9).width == 1920);
}

void test_registration_psn() {
  reflet::RegistrationInput input;
  input.host = "192.0.2.10";
  input.account_id_base64 = "dQNx8NR30XE=";
  input.psn = true;
  for (int i = 0; i < 16; ++i) {
    input.psn_custom_data1[i] = static_cast<std::uint8_t>(i);
    input.psn_data1[i] = static_cast<std::uint8_t>(0x10 + i);
    input.psn_data2[i] = static_cast<std::uint8_t>(0x20 + i);
  }
  std::array<std::uint8_t, 16> ambassador{};
  for (int i = 0; i < 16; ++i) ambassador[i] = static_cast<std::uint8_t>(0x40 + i);
  auto psn = reflet::prepare_registration(input, reflet::RegistrationMode::AccountId,
                                          ambassador, "remoteplay Windows");
  CHECK(static_cast<bool>(psn));
  if (psn) CHECK(psn.value().body.size() == 0x1e0 + 107);

  input.psn = false;
  input.pin = 12345678;
  auto pin = reflet::prepare_registration(input, reflet::RegistrationMode::AccountId,
                                          ambassador, "remoteplay Windows");
  CHECK(static_cast<bool>(pin));
  if (psn && pin) {
    CHECK(psn.value().body != pin.value().body);
    CHECK(psn.value().crypt.bright() != pin.value().crypt.bright());
  }
}

void test_registration_without_pin() {
  reflet::RegistrationInput input;
  input.host = "192.0.2.10";
  input.pin = 0;
  input.account_id_base64 = "cdF31PBxA3U=";
  std::array<std::uint8_t, 16> ambassador{};
  auto prepared = reflet::prepare_registration(
      input, reflet::RegistrationMode::AccountId, ambassador, "remoteplay Windows");
  CHECK(static_cast<bool>(prepared));
}

void test_local_account_conversion() {
  reflet::RegistrationInput input;
  input.host = "192.0.2.10";
  input.pin = 12345678;
  input.account_id_base64 = "local_8201468152869094261";
  CHECK(reflet::normalize_account_id("local_8201468152869094261") == "dQNx8NR30XE=");
  CHECK(reflet::account_id_base64_from_uint64(8201468152869094261ULL) == "dQNx8NR30XE=");

  std::array<std::uint8_t, 16> ambassador{};
  auto prepared =
      reflet::prepare_registration(input, reflet::RegistrationMode::AccountId, ambassador);
  CHECK(static_cast<bool>(prepared));
  if (prepared) {
    CHECK(prepared.value().body.size() == 0x1e0 + 107);
  }
}

void test_local_account() {
  std::string first = reflet::account_id_for_pseudo("SygaStream");
  std::string second = reflet::account_id_for_pseudo("SygaStream");
  CHECK(first == second);
  CHECK(reflet::base64_decode(first).size() == 8);
  CHECK(reflet::account_id_for_pseudo("AutrePseudo") != first);
  CHECK(std::string(reflet::registration_mode_name(reflet::RegistrationMode::AccountId)) ==
        "account-id");
  CHECK(std::string(reflet::registration_mode_name(reflet::RegistrationMode::OnlineId)) ==
        "online-id");
  CHECK(std::string(reflet::registration_mode_name(reflet::RegistrationMode::AccountIdE4)) ==
        "account-id-e4");
  CHECK(std::string(reflet::registration_mode_name(reflet::RegistrationMode::AccountId40)) ==
        "account-id-40");
  CHECK(std::string(reflet::registration_mode_name(reflet::RegistrationMode::LocalIdE4)) ==
        "local-id-e4");
  CHECK(std::string(reflet::registration_mode_name(reflet::RegistrationMode::LocalId40)) ==
        "local-id-40");
  CHECK(std::string(reflet::registration_mode_name(reflet::RegistrationMode::LocalId)) ==
        "local-id");
}

void test_registration_body() {
  std::array<std::uint8_t, 16> ambassador{};
  for (int i = 0; i < 16; ++i) ambassador[i] = static_cast<std::uint8_t>(i + 1);
  bool ok = false;
  reflet::RpCrypt crypt =
      reflet::RpCrypt::registration(1000100, ambassador, 5, 12345678, ok);
  CHECK(ok);

  std::array<std::uint8_t, 16> aeropause{};
  for (int i = 0; i < 16; ++i) aeropause[i] = static_cast<std::uint8_t>(0x80 + i);

  std::string inner = "Client-Type: test\r\nNp-AccountId: AAAA\r\n";
  reflet::Bytes body = reflet::build_registration_body(crypt, inner, aeropause);
  CHECK(body.size() == 0x1e0 + inner.size());
  CHECK(body[0xc7] == 0x88);
  CHECK(body[0x191] == 0x80);

  reflet::Bytes encrypted(body.begin() + 0x1e0, body.end());
  reflet::Bytes plain = crypt.decrypt(0, encrypted);
  CHECK(std::string(plain.begin(), plain.end()) == inner);
}

void test_registration_iv_is_hmac() {
  std::array<std::uint8_t, 16> ambassador{};
  for (int i = 0; i < 16; ++i) ambassador[i] = static_cast<std::uint8_t>(i);
  bool ok = false;
  reflet::RpCrypt crypt =
      reflet::RpCrypt::registration(1000100, ambassador, 5, 40118335, ok);
  CHECK(ok);

  std::array<std::uint8_t, 16> message{};
  for (int i = 0; i < 16; ++i) message[i] = static_cast<std::uint8_t>(0x40 + i);
  reflet::Bytes got = crypt.encrypt(0, message);

  reflet::Block key{};
  reflet::Bytes bright = crypt.bright();
  std::memcpy(key.data(), bright.data(), key.size());
  const std::array<std::uint8_t, 16> ps5_hmac_key = {
      0x46, 0x46, 0x87, 0xb3, 0x49, 0xca, 0x8c, 0xe8,
      0x59, 0xc5, 0x27, 0x0f, 0x5d, 0x7a, 0x69, 0xd6};
  reflet::Bytes buffer(24, 0);
  std::memcpy(buffer.data(), ambassador.data(), 16);
  reflet::Bytes hmac = reflet::hmac_sha256(ps5_hmac_key, buffer);
  reflet::Block iv{};
  std::memcpy(iv.data(), hmac.data(), iv.size());
  reflet::Bytes expected = reflet::aes_cfb128(key, iv, message, true);
  CHECK(got == expected);

  reflet::Bytes zero_iv = reflet::aes_cfb128(key, reflet::Block{}, message, true);
  CHECK(got != zero_iv);
}

void test_fec() {
  const unsigned k = 4;
  const unsigned m = 2;
  const std::size_t unit = 16;
  const std::size_t stride = 16;
  reflet::Bytes buffer(stride * (k + m), 0);
  for (unsigned i = 0; i < k; ++i) {
    for (std::size_t j = 0; j < unit; ++j) {
      buffer[i * stride + j] = static_cast<std::uint8_t>(i * 16 + j);
    }
  }
  CHECK(static_cast<bool>(reflet::fec_encode(buffer, unit, stride, k, m)));
  reflet::Bytes original = buffer;

  std::fill(buffer.begin() + 1 * stride, buffer.begin() + 2 * stride, 0);
  std::fill(buffer.begin() + 3 * stride, buffer.begin() + 4 * stride, 0);
  std::vector<unsigned> erasures{1, 3};
  CHECK(static_cast<bool>(reflet::fec_decode(buffer, unit, stride, k, m, erasures)));
  for (std::size_t i = 0; i < k * unit; ++i) {
    CHECK(buffer[i] == original[i]);
  }
}

void test_video() {
  reflet::Bytes data{0, 0, 0, 1, 0xaa, 0xbb, 0, 0, 1, 0xcc};
  auto nals = reflet::split_annex_b(data);
  CHECK(nals.size() == 2);
  CHECK(nals[0].size() == 2 && nals[0][0] == 0xaa);

  reflet::Bytes avcc = reflet::annex_b_to_avcc(data);
  CHECK(avcc.size() == 4 + 2 + 4 + 1);
  CHECK(avcc[3] == 2);
  CHECK(avcc[9] == 1);
  CHECK(avcc[10] == 0xcc);

  reflet::FrameAssembler assembler;
  reflet::AvPacket packet;
  packet.is_video = true;
  packet.frame_index = 7;
  packet.units_in_frame_total = 3;
  packet.units_in_frame_fec = 0;
  reflet::Bytes a{0, 0, 'a'};
  reflet::Bytes b{0, 0, 'b'};
  reflet::Bytes c{0, 0, 'c'};
  packet.unit_index = 1;
  CHECK(!assembler.push(packet, b).has_value());
  packet.unit_index = 0;
  CHECK(!assembler.push(packet, a).has_value());
  packet.unit_index = 2;
  auto frame = assembler.push(packet, c);
  CHECK(frame.has_value());
  CHECK(frame->data == reflet::Bytes({'a', 'b', 'c'}));

  reflet::VideoDecoder decoder;
  CHECK(decoder.available());
  reflet::Bytes garbage{0, 0, 0, 1, 0x40};
  CHECK(!decoder.configure(garbage, 1920, 1080));
}

void test_av_roundtrip() {
  reflet::Bytes handshake(32, 1);
  reflet::Bytes secret(32, 2);
  reflet::GkCrypt crypt(3, handshake, secret);

  reflet::Bytes packet(1 + 0x14 + 5, 0);
  packet[0] = static_cast<std::uint8_t>(reflet::PacketType::Video);
  packet[9] = 1;
  packet[0x0e] = 0;
  packet[0x0f] = 0;
  packet[0x10] = 0;
  packet[0x11] = 32;

  reflet::Bytes plain{'h', 'e', 'l', 'l', 'o'};
  reflet::Bytes encrypted = plain;
  crypt.crypt(32 + reflet::kGkBlockSize, encrypted.data(), encrypted.size());
  std::copy(encrypted.begin(), encrypted.end(), packet.begin() + 0x15);

  reflet::AvPacket parsed;
  CHECK(reflet::parse_av_packet(packet, true, parsed));
  CHECK(parsed.key_pos_low == 32);
  reflet::Bytes decrypted(parsed.payload.begin(), parsed.payload.end());
  crypt.crypt(parsed.key_pos_low + reflet::kGkBlockSize, decrypted.data(), decrypted.size());
  CHECK(decrypted == plain);
}

void test_ctrl() {
  reflet::CtrlHeader header;
  header.payload_size = 0x11223344;
  header.type = 0x0033;
  reflet::Bytes encoded = reflet::encode_ctrl_header(header);
  CHECK(encoded.size() == 8);

  reflet::CtrlHeader decoded;
  CHECK(reflet::decode_ctrl_header(encoded, decoded));
  CHECK(decoded.payload_size == 0x11223344);
  CHECK(decoded.type == 0x0033);

  reflet::Bytes payload;
  payload.push_back(0x4a);
  std::string id = "abcdefghijklmnopqrstuvwx";
  payload.insert(payload.end(), id.begin(), id.end());
  std::string parsed;
  CHECK(reflet::parse_session_id(payload, parsed));
  CHECK(parsed == id);

  reflet::Bytes bad = payload;
  bad[0] = 0x00;
  CHECK(!reflet::parse_session_id(bad, parsed));
}

void test_rpcrypt() {
  reflet::Bytes nonce(16, 0x11);
  reflet::Bytes morning(16, 0x22);
  auto a = reflet::RpCrypt::auth(1000, nonce, morning);
  auto b = reflet::RpCrypt::auth(1000, nonce, morning);
  CHECK(a.bright() == b.bright());
  CHECK(a.ambassador() == b.ambassador());
  CHECK(a.bright() != a.ambassador());

  reflet::Bytes plain(32, 0x42);
  auto cipher = a.encrypt(0, plain);
  CHECK(cipher != plain);
  CHECK(a.decrypt(0, cipher) == plain);

  CHECK(a.aeropause(3).size() == 16);

  bool ok = false;
  auto reg = reflet::RpCrypt::registration(1000, a.ambassador(), 3, 12345678, ok);
  CHECK(ok);
  CHECK(reg.bright() != a.bright());
}

void test_ecdh() {
  reflet::Ecdh a;
  reflet::Ecdh b;
  CHECK(a.ok());
  CHECK(b.ok());
  CHECK(a.public_key().size() == reflet::kEcdhPublicKeySize);
  CHECK(a.public_key()[0] == 0x04);

  reflet::Bytes handshake(reflet::kHandshakeKeySize, 0x5a);
  reflet::Bytes sig_b = b.sign(handshake);
  CHECK(sig_b.size() == 32);

  auto secret_a = a.derive_secret(b.public_key(), handshake, sig_b);
  CHECK(static_cast<bool>(secret_a));
  reflet::Bytes sig_a = a.sign(handshake);
  auto secret_b = b.derive_secret(a.public_key(), handshake, sig_a);
  CHECK(static_cast<bool>(secret_b));
  CHECK(secret_a.value() == secret_b.value());

  reflet::Bytes tampered = sig_b;
  tampered[0] ^= 1;
  CHECK(!a.derive_secret(b.public_key(), handshake, tampered));
}

void test_cfb128() {
  // NIST SP 800-38A, AES-128-CFB128, first block.
  reflet::Block key{};
  reflet::Block iv{};
  reflet::Bytes key_bytes = reflet::hex_decode("2b7e151628aed2a6abf7158809cf4f3c");
  reflet::Bytes iv_bytes = reflet::hex_decode("000102030405060708090a0b0c0d0e0f");
  std::copy(key_bytes.begin(), key_bytes.end(), key.begin());
  std::copy(iv_bytes.begin(), iv_bytes.end(), iv.begin());
  reflet::Bytes plain =
      reflet::hex_decode("6bc1bee22e409f96e93d7e117393172a");
  reflet::Bytes cipher = reflet::aes_cfb128(key, iv, plain, true);
  CHECK(reflet::hex_encode(cipher) == "3b3fd92eb72dad20333449f8e83cfb4a");
  reflet::Bytes back = reflet::aes_cfb128(key, iv, cipher, false);
  CHECK(back == plain);
}

void test_gcm() {
  reflet::Block key{};
  reflet::Bytes iv(12, 0);
  reflet::Bytes tag = reflet::aes_gcm_tag4(key, iv, {});
  CHECK(reflet::hex_encode(tag) == "58e2fcce");

  // Takion uses a 16-byte IV. Reference: OpenSSL EVP AES-128-GCM.
  reflet::Bytes iv16(16, 0);
  reflet::Bytes aad{1, 2, 3, 4, 5};
  tag = reflet::aes_gcm_tag4(key, iv16, aad);
  CHECK(reflet::hex_encode(tag) == "6f2afd96");
}

void test_counter_add() {
  reflet::Block base{};
  base[0] = 0xff;
  base[1] = 0x01;
  reflet::Block out{};
  reflet::counter_add(out, base, 2);
  CHECK(out[0] == 0x01);
  CHECK(out[1] == 0x02);
  CHECK(out[15] == 0x00);
}

void test_base64() {
  reflet::Bytes raw{0x01, 0x02, 0x03, 0x04, 0xff};
  std::string encoded = reflet::base64_encode(raw);
  reflet::Bytes decoded = reflet::base64_decode(encoded);
  CHECK(decoded == raw);
  CHECK(reflet::base64_decode("") == reflet::Bytes{});
}

void test_hex() {
  reflet::Bytes raw{0xde, 0xad, 0xbe, 0xef};
  CHECK(reflet::hex_encode(raw) == "deadbeef");
  CHECK(reflet::hex_decode("DEADBEEF") == raw);
}

void test_protobuf() {
  reflet::ProtoWriter writer;
  writer.varint(1, 300);
  writer.string(2, "hi");
  reflet::ProtoReader reader(writer.data());
  reflet::ProtoField field;
  CHECK(reader.next(field));
  CHECK(field.number == 1 && field.varint == 300);
  CHECK(reader.next(field));
  CHECK(field.number == 2 && field.bytes.size() == 2);
  CHECK(!reader.next(field));
}

void test_message_header() {
  reflet::MessageHeader header;
  header.tag = 0x11223344;
  header.key_pos_low = 0x55667788;
  header.chunk_type = reflet::ChunkType::Data;
  header.chunk_flags = 0;
  header.payload_size = 8;
  reflet::Bytes encoded = reflet::encode_message_header(header);
  CHECK(encoded.size() == reflet::kMessageHeaderSize);
  CHECK(encoded[0] == 0x11 && encoded[3] == 0x44);
  CHECK(encoded[0x0e] == 0x00 && encoded[0x0f] == 12);

  reflet::Bytes datagram = encoded;
  datagram.resize(reflet::kMessageHeaderSize + 8, 0);
  reflet::MessageHeader decoded;
  CHECK(reflet::decode_message_header(datagram, decoded));
  CHECK(decoded.tag == 0x11223344);
  CHECK(decoded.payload_size == 8);
}

void test_av_packet() {
  reflet::Bytes packet(1 + 0x14 + 4, 0);
  packet[0] = static_cast<std::uint8_t>(reflet::PacketType::Video);
  packet[1] = 0x12;
  packet[2] = 0x34;
  packet[3] = 0x56;
  packet[4] = 0x78;
  std::uint32_t packed = (0x005u << 0x15) | (0x002u << 0x0a) | 0x001u;
  packet[5] = static_cast<std::uint8_t>(packed >> 24);
  packet[6] = static_cast<std::uint8_t>(packed >> 16);
  packet[7] = static_cast<std::uint8_t>(packed >> 8);
  packet[8] = static_cast<std::uint8_t>(packed);
  packet[9] = 1;
  packet[0x0e] = 0x00;
  packet[0x0f] = 0x01;
  packet[0x10] = 0x00;
  packet[0x11] = 0x02;
  packet[0x12] = 0xaa;
  packet[0x13] = 0xbb;
  packet[0x14] = 0x20;
  packet[0x15] = 0x00;
  packet[0x16] = 0x00;
  packet[0x17] = 0x00;
  packet[0x18] = 0x7f;

  reflet::AvPacket parsed;
  CHECK(reflet::parse_av_packet(packet, true, parsed));
  CHECK(parsed.is_video);
  CHECK(parsed.packet_index == 0x1234);
  CHECK(parsed.frame_index == 0x5678);
  CHECK(parsed.unit_index == 5);
  CHECK(parsed.units_in_frame_total == 3);
  CHECK(parsed.codec == 1);
  CHECK(parsed.key_pos_low == 0x00010002);
  CHECK(parsed.word_at_0x18 == 0xaabb);
  CHECK(parsed.adaptive_stream_index == 1);
}

void test_gkcrypt() {
  reflet::Bytes handshake_key(32, 0x11);
  reflet::Bytes secret(32, 0x22);
  reflet::GkCrypt crypt(0, handshake_key, secret);
  CHECK(crypt.iv() != reflet::Block{});

  reflet::Bytes plain = bytes_of("takion test payload");
  reflet::Bytes data = plain;
  crypt.crypt(32, data.data(), data.size());
  CHECK(data != plain);
  crypt.crypt(32, data.data(), data.size());
  CHECK(data == plain);

  reflet::Bytes key = crypt.keystream(0, 16);
  CHECK(key.size() == 16);

  reflet::Bytes mac = crypt.gmac(16, plain);
  CHECK(mac.size() == reflet::kGmacSize);
  reflet::Bytes mac2 = crypt.gmac(16, plain);
  CHECK(mac == mac2);
}

void test_http() {
  std::string head =
      "HTTP/1.1 200 OK\r\n"
      "RP-Nonce: AAECAwQFBgcICQoLDA0ODw==\r\n"
      "Content-Length: 0\r\n\r\n";
  reflet::HttpResponseHead parsed;
  CHECK(reflet::parse_http_response_head(head, parsed));
  CHECK(parsed.status == 200);
  const std::string* nonce = reflet::http_header_value(parsed.headers, "rp-nonce");
  CHECK(nonce != nullptr && nonce->size() > 10);
}

void test_rudp_codec() {
  reflet::RudpMessage sub;
  sub.type = reflet::RudpPacketType::CtrlMessage;
  sub.data = {0x12, 0x34, 'h', 'i'};

  reflet::RudpMessage outer;
  outer.type = reflet::RudpPacketType::SessionMessage;
  outer.data = {0xab, 0xcd, 0x00, 0x01};
  outer.sub = std::make_unique<reflet::RudpMessage>(std::move(sub));

  auto encoded = reflet::encode_rudp_message(outer);
  CHECK(static_cast<bool>(encoded));
  if (!encoded) return;
  CHECK(reflet::hex_encode(encoded.value()) ==
        "c00c244f244f2030abcd0001c00c244f244f023012346869");

  reflet::RudpMessage decoded;
  CHECK(reflet::decode_rudp_message(encoded.value(), decoded));
  CHECK(decoded.type == reflet::RudpPacketType::SessionMessage);
  CHECK(decoded.subtype == 0x20);
  CHECK(decoded.remote_counter == 0xabce);
  CHECK(decoded.data == reflet::Bytes({0xab, 0xcd, 0x00, 0x01}));
  CHECK(decoded.sub != nullptr);
  if (decoded.sub) {
    CHECK(decoded.sub->type == reflet::RudpPacketType::CtrlMessage);
    CHECK(decoded.sub->subtype == 0x02);
    CHECK(decoded.sub->remote_counter == 0x1235);
    CHECK(decoded.sub->data == reflet::Bytes({0x12, 0x34, 'h', 'i'}));
  }

  reflet::Bytes truncated = encoded.value();
  truncated.pop_back();
  CHECK(!reflet::decode_rudp_message(truncated, decoded));

  reflet::Bytes bad_magic = encoded.value();
  bad_magic[2] ^= 0xff;
  CHECK(!reflet::decode_rudp_message(bad_magic, decoded));

  const std::array<std::uint8_t, 4> short_header = {0xc0, 0x0c, 0x24, 0x4f};
  CHECK(!reflet::decode_rudp_message(short_header, decoded));

  reflet::RudpMessage oversized;
  oversized.type = reflet::RudpPacketType::CtrlMessage;
  oversized.data.assign(0x0ff8, 0);
  CHECK(!reflet::encode_rudp_message(oversized));
}

void test_rudp_wire() {
  FakeRudpTransport transport;
  reflet::Rudp rudp(transport);

  auto init_sent = rudp.send_init();
  CHECK(static_cast<bool>(init_sent));
  CHECK(transport.sent.size() == 1);

  reflet::RudpMessage init;
  CHECK(reflet::decode_rudp_message(transport.sent.back(), init));
  CHECK(init.type == reflet::RudpPacketType::InitRequest);
  CHECK(init.data.size() == 14);
  if (init.data.size() == 14) {
    const std::uint8_t fixed[6] = {0x0B, 0x01, 0x01, 0x00, 0x01, 0x00};
    CHECK(std::equal(fixed, fixed + 6, init.data.begin() + 2));
    const std::uint32_t header = (static_cast<std::uint32_t>(init.data[8]) << 24) |
                                 (static_cast<std::uint32_t>(init.data[9]) << 16) |
                                 (static_cast<std::uint32_t>(init.data[10]) << 8) |
                                 init.data[11];
    CHECK(header == rudp.header());
    CHECK(init.data[12] == 0x05 && init.data[13] == 0x82);
  }

  const reflet::Bytes cookie = {0xde, 0xad, 0xbe, 0xef};
  auto cookie_sent = rudp.send_cookie(cookie);
  CHECK(static_cast<bool>(cookie_sent));
  reflet::RudpMessage cookie_request;
  CHECK(reflet::decode_rudp_message(transport.sent.back(), cookie_request));
  CHECK(cookie_request.type == reflet::RudpPacketType::CookieRequest);
  CHECK(cookie_request.data.size() == 18);
  if (cookie_request.data.size() == 18) {
    CHECK(std::equal(cookie.begin(), cookie.end(), cookie_request.data.begin() + 14));
  }

  const reflet::Bytes payload = {'h', 'i'};
  auto session_sent = rudp.send_session_message(0x4321, payload);
  CHECK(static_cast<bool>(session_sent));
  reflet::RudpMessage session;
  CHECK(reflet::decode_rudp_message(transport.sent.back(), session));
  CHECK(session.type == reflet::RudpPacketType::SessionMessage);
  CHECK(session.data.size() == 4);
  if (session.data.size() == 4) {
    CHECK(session.data[2] == 0x43 && session.data[3] == 0x21);
  }
  CHECK(session.sub != nullptr);
  if (session.sub) {
    CHECK(session.sub->type == reflet::RudpPacketType::CtrlMessage);
    CHECK(session.sub->data.size() == 4);
    if (session.sub->data.size() == 4 && session.data.size() == 4) {
      CHECK(session.sub->data[0] == session.data[0]);
      CHECK(session.sub->data[1] == session.data[1]);
      CHECK(std::equal(payload.begin(), payload.end(), session.sub->data.begin() + 2));
    }
  }

  auto ack_sent = rudp.send_ack(0x1234);
  CHECK(static_cast<bool>(ack_sent));
  reflet::RudpMessage ack;
  CHECK(reflet::decode_rudp_message(transport.sent.back(), ack));
  CHECK(ack.type == reflet::RudpPacketType::Ack);
  CHECK(ack.data.size() == 6);
  if (ack.data.size() == 6) {
    CHECK(ack.data[2] == 0x12 && ack.data[3] == 0x34);
    CHECK(ack.data[4] == 0x00 && ack.data[5] == 0x92);
    CHECK(ack.data[0] == (rudp.local_counter() >> 8));
    CHECK(ack.data[1] == (rudp.local_counter() & 0xff));
  }
}

void test_rudp_registration() {
  RegistrationRunReport report = run_registration(false);
  if (!report.error.empty()) std::cerr << "rudp registration: " << report.error << "\n";
  CHECK(report.succeeded);
  CHECK(report.console_clean);
  CHECK(report.request_matches);
  CHECK(report.handshake_complete);
  CHECK(report.finish_sent);
  CHECK(report.init_attempts == 1);
  CHECK(reflet::hex_encode(report.regist_key) == "00112233445566778899aabbccddeeff");
  CHECK(report.nickname == "PS5-RUDP");
}

void test_rudp_registration_retry() {
  RegistrationRunReport report = run_registration(true);
  CHECK(report.succeeded);
  CHECK(report.console_clean);
  CHECK(report.request_matches);
  CHECK(report.handshake_complete);
  CHECK(report.finish_sent);
  CHECK(report.init_attempts == 2);
}

void test_rudp_registration_without_finish() {
  // The console may drop FINISH; registration still succeeds after the ACK retries.
  RegistrationRunReport report = run_registration(false, true);
  CHECK(report.succeeded);
  CHECK(report.console_clean);
  CHECK(report.request_matches);
  CHECK(report.handshake_complete);
  CHECK(!report.finish_sent);
  CHECK(report.ack_attempts == 3);
  CHECK(reflet::hex_encode(report.regist_key) == "00112233445566778899aabbccddeeff");
}

void test_psn_registration_over_rudp() {
  FakeRudpTransport transport;
  FakeRudpConsole console;
  console.transport = &transport;
  console.refuse = true;
  transport.console = &console;
  reflet::Rudp rudp(transport);

  reflet::RegistrationInput input;
  input.host = "10.0.2.15";
  input.account_id_base64 = "dQNx8NR30XE=";
  input.psn = true;
  for (int i = 0; i < 16; ++i) {
    input.psn_custom_data1[i] = static_cast<std::uint8_t>(i);
    input.psn_data1[i] = static_cast<std::uint8_t>(0x10 + i);
    input.psn_data2[i] = static_cast<std::uint8_t>(0x20 + i);
  }

  auto host = reflet::register_console_psn(
      input, reflet::RegistrationMode::AccountId, rudp, "remoteplay Windows");
  CHECK(!host);
  if (!host) {
    CHECK(host.error().message.find("80108bff") != std::string::npos);
    CHECK(host.error().message.find("PIN") != std::string::npos);
  }
  CHECK(console.error.empty());
  CHECK(console.got_init && console.got_cookie && console.got_session);
  CHECK(console.sent_finish);

  const std::string request(console.request.begin(), console.request.end());
  CHECK(request.rfind("POST /sie/ps5/rp/sess/rgst HTTP/1.1", 0) == 0);
  CHECK(request.find("HOST: 10.0.2.15") != std::string::npos);
  CHECK(request.find("User-Agent: remoteplay Windows") != std::string::npos);

  input.psn = false;
  auto rejected = reflet::register_console_psn(
      input, reflet::RegistrationMode::AccountId, rudp, "remoteplay Windows");
  CHECK(!rejected);
  CHECK(rejected.error().code == reflet::ErrorCode::invalid_argument);
}

void test_messages() {
  reflet::StreamInfo info;
  reflet::Resolution resolution;
  resolution.width = 1920;
  resolution.height = 1080;
  info.resolutions.push_back(resolution);
  info.congestion_control_interval = 100;
  reflet::Bytes encoded = reflet::encode_stream_info(info);

  reflet::StreamInfo decoded;
  CHECK(reflet::decode_stream_info(encoded, decoded));
  CHECK(decoded.resolutions.size() == 1);
  CHECK(decoded.resolutions[0].width == 1920);
  CHECK(decoded.resolutions[0].height == 1080);
  CHECK(decoded.congestion_control_interval == 100);

  reflet::BigMessage big;
  big.client_version = 12;
  big.session_key = "session";
  big.launch_spec_base64 = "bGF1bmNo";
  reflet::Bytes big_bytes = reflet::encode_big(big);
  CHECK(!big_bytes.empty());
  CHECK(big_bytes[0] == 0x08);
}

}  // namespace

#if defined(__APPLE__)
namespace {

struct PacketFeed {
  const void* data{nullptr};
  UInt32 bytes{0};
  UInt32 frames{0};
  int channels{2};
  bool consumed{false};
};

OSStatus test_feed(AudioConverterRef, UInt32* packets, AudioBufferList* io,
                   AudioStreamPacketDescription** description, void* user) {
  auto* feed = static_cast<PacketFeed*>(user);
  if (feed->consumed) {
    *packets = 0;
    return noErr;
  }
  io->mNumberBuffers = 1;
  io->mBuffers[0].mNumberChannels = static_cast<UInt32>(feed->channels);
  io->mBuffers[0].mDataByteSize = feed->bytes;
  io->mBuffers[0].mData = const_cast<void*>(feed->data);
  if (description != nullptr) {
    static AudioStreamPacketDescription packet_description;
    packet_description.mStartOffset = 0;
    packet_description.mDataByteSize = feed->bytes;
    packet_description.mVariableFramesInPacket = feed->frames;
    *description = &packet_description;
  }
  *packets = 1;
  feed->consumed = true;
  return noErr;
}

}  // namespace

void test_opus_decode() {
  // OpusHead: magic, version 1, 2 channels, pre-skip 0, 48 kHz, gain 0, mapping 0.
  const std::uint8_t head[] = {'O', 'p', 'u', 's', 'H', 'e', 'a', 'd', 1, 2, 0, 0,
                               0x80, 0xbb, 0, 0, 0, 0, 0};
  const auto info =
      reflet::parse_opus_header(std::span<const std::uint8_t>(head, sizeof head));
  CHECK(info.channels == 2);
  CHECK(info.sample_rate == 48000);
  const auto too_short =
      reflet::parse_opus_header(std::span<const std::uint8_t>(head, 4));
  CHECK(too_short.channels == 2);

  AudioStreamBasicDescription pcm{};
  pcm.mSampleRate = 48000;
  pcm.mFormatID = kAudioFormatLinearPCM;
  pcm.mFormatFlags = kAudioFormatFlagIsSignedInteger | kAudioFormatFlagIsPacked;
  pcm.mFramesPerPacket = 1;
  pcm.mChannelsPerFrame = 2;
  pcm.mBitsPerChannel = 16;
  pcm.mBytesPerFrame = 4;
  pcm.mBytesPerPacket = 4;

  AudioStreamBasicDescription opus{};
  opus.mSampleRate = 48000;
  opus.mFormatID = kAudioFormatOpus;
  opus.mFramesPerPacket = 960;
  opus.mChannelsPerFrame = 2;

  AudioConverterRef encoder = nullptr;
  if (AudioConverterNew(&pcm, &opus, &encoder) != noErr) {
    CHECK(false);
    return;
  }
  AudioConverterSetProperty(encoder, kAudioConverterCompressionMagicCookie, sizeof head,
                            head);

  std::vector<std::int16_t> samples(960 * 2);
  for (int i = 0; i < 960; ++i) {
    const auto value =
        static_cast<std::int16_t>(std::sin(2.0 * M_PI * 440.0 * i / 48000.0) * 12000.0);
    samples[static_cast<std::size_t>(i) * 2] = value;
    samples[static_cast<std::size_t>(i) * 2 + 1] = value;
  }

  std::uint8_t packet[2048] = {};
  AudioBufferList encoded{};
  encoded.mNumberBuffers = 1;
  encoded.mBuffers[0].mNumberChannels = 2;
  encoded.mBuffers[0].mDataByteSize = sizeof packet;
  encoded.mBuffers[0].mData = packet;
  AudioStreamPacketDescription encoded_description{};
  PacketFeed pcm_feed{samples.data(), static_cast<UInt32>(samples.size() * sizeof(std::int16_t)),
                      960, 2, false};
  UInt32 encoded_packets = 1;
  const OSStatus encode_status = AudioConverterFillComplexBuffer(
      encoder, test_feed, &pcm_feed, &encoded_packets, &encoded,
      &encoded_description);
  AudioConverterDispose(encoder);
  CHECK(encode_status == noErr);
  CHECK(encoded_packets == 1);
  CHECK(encoded_description.mDataByteSize > 0);

  AudioConverterRef decoder = nullptr;
  if (AudioConverterNew(&opus, &pcm, &decoder) != noErr) {
    CHECK(false);
    return;
  }
  AudioConverterSetProperty(decoder, kAudioConverterDecompressionMagicCookie, sizeof head,
                            head);

  std::vector<std::int16_t> decoded_pcm(5760 * 2);
  AudioBufferList decoded{};
  decoded.mNumberBuffers = 1;
  decoded.mBuffers[0].mNumberChannels = 2;
  decoded.mBuffers[0].mDataByteSize =
      static_cast<UInt32>(decoded_pcm.size() * sizeof(std::int16_t));
  decoded.mBuffers[0].mData = decoded_pcm.data();
  PacketFeed opus_feed{packet, encoded_description.mDataByteSize, 0, 2, false};
  UInt32 decoded_frames = 5760;
  const OSStatus decode_status = AudioConverterFillComplexBuffer(
      decoder, test_feed, &opus_feed, &decoded_frames, &decoded, nullptr);
  AudioConverterDispose(decoder);
  CHECK(decode_status == noErr);
  CHECK(decoded_frames > 0);

  bool audible = false;
  for (std::size_t i = 0; i < decoded_pcm.size(); ++i) {
    if (decoded_pcm[i] != 0) {
      audible = true;
      break;
    }
  }
  CHECK(audible);

  // A truncated packet must fail cleanly instead of crashing.
  AudioConverterRef broken = nullptr;
  if (AudioConverterNew(&opus, &pcm, &broken) == noErr) {
    AudioConverterSetProperty(broken, kAudioConverterDecompressionMagicCookie,
                              sizeof head, head);
    AudioBufferList short_out{};
    short_out.mNumberBuffers = 1;
    short_out.mBuffers[0].mNumberChannels = 2;
    short_out.mBuffers[0].mDataByteSize = sizeof(std::int16_t) * 8;
    short_out.mBuffers[0].mData = decoded_pcm.data();
    PacketFeed short_feed{packet, 3, 0, 2, false};
    UInt32 short_frames = 2;
    (void)AudioConverterFillComplexBuffer(broken, test_feed, &short_feed, &short_frames,
                                          &short_out, nullptr);
    AudioConverterDispose(broken);
  }
}
#endif

void test_input_mapping() {
  using namespace reflet;
  CHECK(axis_to_int16(0.0) == 0);
  CHECK(axis_to_int16(1.0) == 32767);
  CHECK(axis_to_int16(-1.0) == -32767);
  CHECK(axis_to_int16(2.0) == 32767);
  CHECK(axis_to_int16(-2.0) == -32767);

  double x = 0.05;
  double y = 0.02;
  apply_deadzone(x, y);
  CHECK(x == 0.0 && y == 0.0);

  x = 0.0;
  y = 1.0;
  apply_deadzone(x, y);
  CHECK(y > 0.99 && x == 0.0);

  x = 0.54;
  y = 0.0;
  apply_deadzone(x, y);
  CHECK(x > 0.49 && x < 0.51);

  ControllerState first;
  first.buttons = kCross;
  first.left_x = 1000;
  first.l2 = 10;
  ControllerState second;
  second.buttons = kMoon;
  second.left_x = -1000;
  second.left_y = 500;
  second.r2 = 200;
  merge_state(first, second);
  CHECK((first.buttons & kCross) != 0);
  CHECK((first.buttons & kMoon) != 0);
  CHECK(first.left_x == 1000);
  CHECK(first.left_y == 0);  // the first pad owns the stick vector, no mixing
  CHECK(first.l2 == 10 && first.r2 == 200);
  CHECK((first.buttons & kL2) != 0 && (first.buttons & kR2) != 0);

  // A pad that provides no stick at all still contributes its vector.
  ControllerState idle;
  ControllerState active;
  active.left_x = -2000;
  active.left_y = 1500;
  merge_state(idle, active);
  CHECK(idle.left_x == -2000 && idle.left_y == 1500);
}

int main() {
  test_sha256();
  test_input_mapping();
#if defined(__APPLE__)
  test_opus_decode();
#endif
  test_feedback();
  test_av_audio_parse();
  test_registration_exchange();
  test_registration_psn_response();
  test_punch_packets();
  test_psn_session_repair();
  test_psn_auth();
  test_punch_loopback();
  test_websocket_frames();
  test_client_duid();
  test_onboarding_flow();
  test_quality_presets();
  test_registration_psn();
  test_registration_without_pin();
  test_local_account_conversion();
  test_local_account();
  test_registration_body();
  test_registration_iv_is_hmac();
  test_fec();
  test_video();
  test_av_roundtrip();
  test_ctrl();
  test_rpcrypt();
  test_ecdh();
  test_cfb128();
  test_gcm();
  test_counter_add();
  test_base64();
  test_hex();
  test_protobuf();
  test_message_header();
  test_av_packet();
  test_gkcrypt();
  test_http();
  test_rudp_codec();
  test_rudp_wire();
  test_rudp_registration();
  test_rudp_registration_retry();
  test_rudp_registration_without_finish();
  test_psn_registration_over_rudp();
  test_messages();

  if (failures == 0) {
    std::cout << "all tests passed\n";
    return 0;
  }
  std::cerr << failures << " test(s) failed\n";
  return 1;
}
