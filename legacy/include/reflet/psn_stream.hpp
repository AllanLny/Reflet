#pragma once

#include <cstdint>
#include <memory>
#include <string>
#include <string_view>

#include "reflet/bytes.hpp"
#include "reflet/ctrl.hpp"
#include "reflet/regist.hpp"
#include "reflet/result.hpp"
#include "reflet/rpcrypt.hpp"
#include "reflet/transport.hpp"

namespace reflet {

struct PsnStreamStart {
  std::string access_token;
  std::string account_id_decimal;
  std::string account_id_base64;
  std::string console_duid;
  std::string client_duid;
};

struct PsnDataChannel {
  UdpSocket socket;
  std::string peer_address;
  std::uint16_t peer_port{0};
};

// A live PSN remote-play session: the CTRL hole is punched, the console is
// registered over RUDP, and the websocket is kept open until the DATA hole is
// punched. The session is deleted by the destructor.
class PsnStreamingSession {
 public:
  virtual ~PsnStreamingSession() = default;

  virtual Result<RegisteredHost> register_console(const RegistrationInput& input) = 0;
  virtual Result<Bytes> http_request(std::string_view request) = 0;
  virtual std::unique_ptr<CtrlLink> make_ctrl_link(RpCrypt crypt,
                                                   std::uint64_t send_counter) = 0;
  virtual Result<PsnDataChannel> punch_data() = 0;
  virtual Result<bool> switch_to_stream() = 0;
  virtual std::string console_ip() const = 0;
  virtual std::uint16_t ctrl_port() const = 0;
};

Result<std::unique_ptr<PsnStreamingSession>> psn_remote_play_stream(
    const PsnStreamStart& start);

}  // namespace reflet
