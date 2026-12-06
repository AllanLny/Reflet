#include <cstdio>
#include <cstdlib>
#include <iostream>
#include <algorithm>
#include <chrono>
#include <memory>
#include <optional>
#include <thread>
#include <string>

#include <CoreFoundation/CoreFoundation.h>

#include "reflet/crypto.hpp"
#include "reflet/config.hpp"
#include "reflet/discovery.hpp"
#include "reflet/input.hpp"
#include "reflet/psn.hpp"
#include "reflet/psn_stream.hpp"
#include "reflet/regist.hpp"
#include "reflet/renderer.hpp"
#include "reflet/session.hpp"
#include "reflet/stream_settings.hpp"

namespace {

std::optional<std::string> arg_value(int argc, char** argv, const std::string& flag) {
  for (int i = 1; i + 1 < argc; ++i) {
    if (flag == argv[i]) return std::string{argv[i + 1]};
  }
  return std::nullopt;
}

bool has_flag(int argc, char** argv, const std::string& flag) {
  for (int i = 1; i < argc; ++i) {
    if (flag == argv[i]) return true;
  }
  return false;
}

reflet::Session* g_stream_session = nullptr;
reflet::Renderer* g_stream_renderer = nullptr;

void persist_audio_settings() {
  if (g_stream_session == nullptr) return;
  reflet::AppConfig config = reflet::load_config();
  config.audio_volume = g_stream_session->audio_volume();
  config.audio_muted = g_stream_session->audio_muted();
  reflet::save_config(config);
}

void stream_shortcut_handler(int shortcut) {
  if (g_stream_session == nullptr || g_stream_renderer == nullptr) return;
  switch (shortcut) {
    case reflet::kShortcutToggleFullscreen:
      g_stream_renderer->toggle_fullscreen();
      break;
    case reflet::kShortcutToggleMute:
      g_stream_session->set_audio_muted(!g_stream_session->audio_muted());
      persist_audio_settings();
      g_stream_renderer->set_hud_volume(g_stream_session->audio_volume(),
                                        g_stream_session->audio_muted());
      break;
    case reflet::kShortcutVolumeUp:
      g_stream_session->set_audio_volume(g_stream_session->audio_volume() + 5);
      persist_audio_settings();
      g_stream_renderer->set_hud_volume(g_stream_session->audio_volume(),
                                        g_stream_session->audio_muted());
      break;
    case reflet::kShortcutVolumeDown:
      g_stream_session->set_audio_volume(g_stream_session->audio_volume() - 5);
      persist_audio_settings();
      g_stream_renderer->set_hud_volume(g_stream_session->audio_volume(),
                                        g_stream_session->audio_muted());
      break;
    case reflet::kShortcutCloseWindow:
      g_stream_renderer->request_close();
      break;
    default:
      break;
  }
}

// HUD volume slider: same path as the arrow keys. Dragging fires continuously,
// so the config write is rate-limited while the audio gain updates live.
void stream_volume_handler(int volume) {
  if (g_stream_session == nullptr) return;
  g_stream_session->set_audio_volume(volume);
  static auto last_persist = std::chrono::steady_clock::time_point{};
  const auto now = std::chrono::steady_clock::now();
  if (now - last_persist >= std::chrono::milliseconds(500)) {
    persist_audio_settings();
    last_persist = now;
  }
  if (g_stream_renderer != nullptr) {
    g_stream_renderer->set_hud_volume(g_stream_session->audio_volume(),
                                      g_stream_session->audio_muted());
  }
}

void stream_mute_handler(int) {
  stream_shortcut_handler(reflet::kShortcutToggleMute);
}

}  // namespace

int main(int argc, char** argv) {
  if (argc == 1) {
    return reflet::run_ui();
  }

  reflet::SessionConfig config;
  std::unique_ptr<reflet::PsnStreamingSession> psn_stream;
  if (auto host = arg_value(argc, argv, "--host")) config.console_host = *host;
  if (auto fps = arg_value(argc, argv, "--fps")) {
    config.mode.fps = static_cast<std::uint8_t>(std::stoi(*fps));
  }
  if (auto kbps = arg_value(argc, argv, "--bitrate-kbps")) {
    config.mode.max_bitrate_kbps = static_cast<std::uint32_t>(std::stoul(*kbps));
  }
  if (auto key = arg_value(argc, argv, "--regist-key")) {
    config.regist_key = reflet::hex_decode(*key);
  }
  if (auto key = arg_value(argc, argv, "--rp-key")) {
    config.morning = reflet::hex_decode(*key);
  }
  if (auto pin = arg_value(argc, argv, "--pin")) config.pin = *pin;
  std::optional<std::string> stream_packets = arg_value(argc, argv, "--stream");
  const bool view = has_flag(argc, argv, "--view");
  if (auto version = arg_value(argc, argv, "--rp-version")) config.rp_version = *version;
  config.mode.hdr = has_flag(argc, argv, "--hdr") && !has_flag(argc, argv, "--no-hdr");
  if (auto width = arg_value(argc, argv, "--width")) {
    config.mode.width = static_cast<std::uint16_t>(std::stoul(*width));
  }
  if (auto height = arg_value(argc, argv, "--height")) {
    config.mode.height = static_cast<std::uint16_t>(std::stoul(*height));
  }
  config.ps5 = !has_flag(argc, argv, "--ps4");
  if (has_flag(argc, argv, "--no-audio")) config.audio_enabled = false;
  {
    const reflet::AppConfig persisted = reflet::load_config();
    config.audio_volume = persisted.audio_volume;
    config.audio_muted = persisted.audio_muted;
  }
  if (auto volume = arg_value(argc, argv, "--volume")) {
    config.audio_volume = std::clamp(std::stoi(*volume), 0, 100);
    config.audio_enabled = true;
  }

  std::optional<std::string> account_id = arg_value(argc, argv, "--account-id");
  reflet::RegistrationMode registration_mode = reflet::RegistrationMode::AccountId;
  if (auto mode = arg_value(argc, argv, "--mode")) {
    const reflet::RegistrationMode candidates[] = {
        reflet::RegistrationMode::AccountId,  reflet::RegistrationMode::AccountIdE4,
        reflet::RegistrationMode::AccountId40, reflet::RegistrationMode::LocalId,
        reflet::RegistrationMode::LocalIdE4,   reflet::RegistrationMode::LocalId40};
    for (auto candidate : candidates) {
      if (*mode == reflet::registration_mode_name(candidate)) registration_mode = candidate;
    }
  }
  const bool reg = has_flag(argc, argv, "--register");

  if (has_flag(argc, argv, "--discover")) {
    auto hosts = reflet::discover_consoles(std::chrono::milliseconds(3000));
    for (const auto& host : hosts) {
      std::cout << host.address << "  " << host.name << "  type=" << host.type
                << "  id=" << host.id << (host.standby ? "  (veille)" : "") << "\n";
    }
    std::cout << hosts.size() << " console(s)\n";
    return hosts.empty() ? 1 : 0;
  }

  if (auto npsso = arg_value(argc, argv, "--psn-check")) {
    auto session = reflet::psn_login(*npsso);
    if (!session) {
      std::cerr << "PSN : " << session.error().message << "\n";
      return 1;
    }
    std::cout << "account_id=" << session.value().account_id_base64 << "\n";
    for (const auto& console : session.value().consoles) {
      std::cout << "console " << console.name << "  duid=" << console.duid
                << "  remote_play=" << (console.remote_play_enabled ? "on" : "off") << "\n";
    }
    std::cout << session.value().consoles.size() << " console(s) PSN\n";
    return 0;
  }

  if (auto payload = arg_value(argc, argv, "--psn-parse-test")) {
    std::cout << reflet::psn_session_message_summary(*payload) << "\n";
    return 0;
  }

  if (auto refresh = arg_value(argc, argv, "--psn-refresh")) {
    auto session = reflet::psn_refresh(*refresh);
    if (!session) {
      std::cerr << "PSN : " << session.error().message << "\n";
      return 1;
    }
    std::cout << "account_id=" << session.value().account_id_base64
              << " decimal=" << session.value().account_id_decimal << "\n";
    std::cout << session.value().consoles.size() << " console(s)\n";
    return 0;
  }

  if (auto code = arg_value(argc, argv, "--psn-code")) {
    auto session = reflet::psn_login_code(*code, "");
    if (!session) {
      std::cerr << "PSN : " << session.error().message << "\n";
      return 1;
    }
    std::cout << "account_id=" << session.value().account_id_base64
              << " decimal=" << session.value().account_id_decimal << "\n";
    for (const auto& console : session.value().consoles) {
      std::cout << "console " << console.name << "  duid=" << console.duid << "\n";
    }
    return 0;
  }

  if (has_flag(argc, argv, "--psn-register")) {
    auto token = arg_value(argc, argv, "--psn-token");
    auto account = arg_value(argc, argv, "--account-decimal");
    auto duid = arg_value(argc, argv, "--duid");
    auto client = arg_value(argc, argv, "--client-duid");
    auto accountBase64 = arg_value(argc, argv, "--account-id");
    if (!token || !account || !duid || !client || !accountBase64) {
      std::cerr << "--psn-register requires --psn-token, --account-decimal, --duid, "
                   "--client-duid and --account-id\n";
      return 2;
    }
    auto data = reflet::psn_remote_play_data(*token, *account, *duid, *client);
    if (!data) {
      std::cerr << "PSN remote play : " << data.error().message << "\n";
      return 1;
    }
    std::cout << "holepunch " << data.value().console_ip << ":"
              << data.value().ctrl_port << " (local " << data.value().local_ip
              << ")\n";

    reflet::RegistrationInput input;
    input.host = data.value().local_ip;
    input.account_id_base64 = *accountBase64;
    input.psn = true;
    input.psn_custom_data1 = data.value().custom_data1;
    input.psn_data1 = data.value().data1;
    input.psn_data2 = data.value().data2;
    auto host = reflet::register_console_psn(
        input, reflet::RegistrationMode::AccountId, data.value().ctrl_socket,
        "remoteplay Windows");
    reflet::psn_delete_session(*token, data.value().session_id);
    if (!host) {
      std::cerr << "register  " << reflet::error_name(host.error().code) << ": "
                << host.error().message << "\n";
      return 1;
    }
    std::cout << "regist    " << reflet::hex_encode(host.value().rp_regist_key) << "\n";
    std::cout << "rp-key    " << reflet::hex_encode(host.value().rp_key) << "\n";
    std::cout << "nickname  " << host.value().server_nickname << "\n";
    return 0;
  }

  if (auto token = arg_value(argc, argv, "--psn-rp")) {
    auto account = arg_value(argc, argv, "--account-decimal");
    auto duid = arg_value(argc, argv, "--duid");
    if (!account || !duid) {
      std::cerr << "--psn-rp requires --account-decimal and --duid\n";
      return 2;
    }
    auto client = arg_value(argc, argv, "--client-duid");
    auto data = reflet::psn_remote_play_data(*token, *account, *duid,
                                             client ? *client : "");
    if (!data) {
      std::cerr << "PSN remote play : " << data.error().message << "\n";
      return 1;
    }
    std::cout << "holepunch " << data.value().console_ip << ":"
              << data.value().ctrl_port << " (local " << data.value().local_ip
              << ")\n";
    std::cout << "customData1=";
    for (std::uint8_t byte : data.value().custom_data1) {
      std::printf("%02x", byte);
    }
    std::cout << "\n";
    reflet::psn_delete_session(*token, data.value().session_id);
    return 0;
  }

  if (has_flag(argc, argv, "--psn-loop")) {
    int attempts = 3;
    if (auto count = arg_value(argc, argv, "--psn-loop")) {
      try {
        attempts = std::stoi(*count);
      } catch (...) {
        attempts = 3;
      }
    }
    if (attempts < 1) attempts = 1;

    reflet::AppConfig stored = reflet::load_config();
    if (stored.psn_refresh_token.empty()) {
      std::cerr << "psn-loop: no PSN refresh token in the config\n";
      return 1;
    }
    auto session = reflet::psn_refresh(stored.psn_refresh_token);
    if (!session) {
      std::cerr << "psn-loop refresh: " << session.error().message << "\n";
      return 1;
    }
    if (!session.value().refresh_token.empty()) {
      stored.psn_refresh_token = session.value().refresh_token;
    }
    if (stored.account_id.empty()) stored.account_id = session.value().account_id_base64;
    if (stored.console_duid.empty() && !session.value().consoles.empty()) {
      stored.console_duid = session.value().consoles.front().duid;
    }
    reflet::save_config(stored);
    std::string consoleDuid = stored.console_duid;
    if (consoleDuid.empty() && !session.value().consoles.empty()) {
      consoleDuid = session.value().consoles.front().duid;
    }
    if (consoleDuid.empty()) {
      std::cerr << "psn-loop: no console duid in the config\n";
      return 1;
    }
    std::string clientDuid = stored.client_duid;
    if (clientDuid.empty() || clientDuid.rfind("0000000a", 0) == 0) {
      clientDuid = reflet::make_client_duid();
      stored.client_duid = clientDuid;
      reflet::save_config(stored);
    }

    for (int attempt = 1; attempt <= attempts; ++attempt) {
      std::cerr << "psn-loop: attempt " << attempt << "/" << attempts << "\n";
      auto data = reflet::psn_remote_play_data(session.value().access_token,
                                               session.value().account_id_decimal,
                                               consoleDuid, clientDuid);
      if (!data) {
        std::cerr << "psn-loop: failed: " << data.error().message << "\n";
        std::this_thread::sleep_for(std::chrono::seconds(3));
        continue;
      }
      std::cout << "psn-loop: holepunch " << data.value().console_ip << ":"
                << data.value().ctrl_port << " local " << data.value().local_ip << "\n";
      if (stored.account_id.empty()) {
        reflet::psn_delete_session(session.value().access_token, data.value().session_id);
        std::cout << "psn-loop: holepunch OK (empty account_id, registration skipped)\n";
        return 0;
      }
      reflet::RegistrationInput input;
      input.host = data.value().local_ip;
      input.account_id_base64 = stored.account_id;
      input.psn = true;
      input.psn_custom_data1 = data.value().custom_data1;
      input.psn_data1 = data.value().data1;
      input.psn_data2 = data.value().data2;
      auto host = reflet::register_console_psn(
          input, reflet::RegistrationMode::AccountId, data.value().ctrl_socket,
          "remoteplay Windows");
      reflet::psn_delete_session(session.value().access_token, data.value().session_id);
      if (!host) {
        std::cerr << "psn-loop: registration failed: " << host.error().message << "\n";
        return 1;
      }
      reflet::AppConfig saved = reflet::load_config();
      saved.host = data.value().console_ip;
      saved.regist_key_hex = reflet::hex_encode(host.value().rp_regist_key);
      saved.rp_key_hex = reflet::hex_encode(host.value().rp_key);
      reflet::save_config(saved);
      std::cout << "psn-loop: OK regist=" << reflet::hex_encode(host.value().rp_regist_key)
                << " rp-key=" << reflet::hex_encode(host.value().rp_key) << "\n";
      return 0;
    }
    std::cerr << "psn-loop: no success after " << attempts << " attempt(s)\n";
    return 1;
  }

  if (has_flag(argc, argv, "--psn-play")) {
    reflet::AppConfig stored = reflet::load_config();
    if (stored.psn_refresh_token.empty()) {
      std::cerr << "psn-play: no PSN refresh token; pair a console first.\n";
      return 1;
    }
    auto session = reflet::psn_refresh(stored.psn_refresh_token);
    if (!session) {
      std::cerr << "psn-play refresh: " << session.error().message << "\n";
      return 1;
    }
    if (!session.value().refresh_token.empty()) {
      stored.psn_refresh_token = session.value().refresh_token;
    }
    if (stored.account_id.empty()) stored.account_id = session.value().account_id_base64;
    if (stored.console_duid.empty() && !session.value().consoles.empty()) {
      stored.console_duid = session.value().consoles.front().duid;
    }
    if (stored.client_duid.empty() || stored.client_duid.rfind("0000000a", 0) == 0) {
      stored.client_duid = reflet::make_client_duid();
    }
    reflet::save_config(stored);
    if (stored.console_duid.empty()) {
      std::cerr << "psn-play: no console duid; pair a console first.\n";
      return 1;
    }

    reflet::PsnStreamStart start;
    start.access_token = session.value().access_token;
    start.account_id_decimal = session.value().account_id_decimal;
    start.account_id_base64 = session.value().account_id_base64;
    start.console_duid = stored.console_duid;
    start.client_duid = stored.client_duid;
    auto created_result = reflet::psn_remote_play_stream(start);
    std::unique_ptr<reflet::PsnStreamingSession> created;
    if (created_result) {
      created = std::move(created_result.value());
    } else {
      std::string last_error = created_result.error().message;
      if (last_error.find("did not join") != std::string::npos) {
        std::cerr << "psn-play: " << last_error
                  << " ; retrying in 30 s...\n";
        std::this_thread::sleep_for(std::chrono::seconds(30));
        auto retry = reflet::psn_remote_play_stream(start);
        if (retry) {
          created = std::move(retry.value());
        } else {
          last_error = retry.error().message;
        }
      }
      if (!created) {
        std::cerr << "PSN stream : " << last_error << "\n";
        return 1;
      }
    }
    psn_stream = std::move(created);

    reflet::RegistrationInput input;
    input.account_id_base64 = session.value().account_id_base64;
    input.psn = true;
    auto registered = psn_stream->register_console(input);
    if (!registered) {
      std::cerr << "PSN registration : " << registered.error().message << "\n";
      return 1;
    }
    config.regist_key = registered.value().rp_regist_key;
    config.morning = registered.value().rp_key;
    config.psn = psn_stream.get();
    config.console_host = psn_stream->console_ip();
    config.control_port = psn_stream->ctrl_port();
    config.ps5 = true;
  }

  if (has_flag(argc, argv, "--gui")) {
    return reflet::run_ui();
  }

  if (config.console_host.empty() && !has_flag(argc, argv, "--demo") &&
      !arg_value(argc, argv, "--demo") && !has_flag(argc, argv, "--input-probe")) {
    std::cerr << "usage: reflet --host <console-ip> --regist-key <hex> --rp-key <hex> "
                 "[--pin 12345678] [--fps 60] [--hdr] [--bitrate-kbps 15000] "
                 "[--rp-version 1.0] [--ps4] [--stream N] [--view] [--width W] [--height H]\n"
                 "       reflet --discover | --gui | --psn-check <npsso>\n"
                 "       reflet --demo [seconds]    (rendering + input, without a console)\n"
                 "       reflet --host <ip> --register --pin <code> --account-id <base64>\n"
                 "       reflet --psn-register --psn-token <token> --account-decimal <id> "
                 "--duid <console> --client-duid <client> --account-id <base64>\n";
    return 2;
  }
  if (!reflet::crypto_available()) {
    std::cerr << "crypto backend unavailable (macOS CommonCrypto expected)\n";
    return 2;
  }

  if (has_flag(argc, argv, "--input-probe")) {
    reflet::InputSource input;
    input.start();
    const std::string name = input.controller_name();
    std::fprintf(stderr, "input: %s\n", name.empty() ? "(none)" : name.c_str());
    const auto start = std::chrono::steady_clock::now();
    reflet::ControllerState previous;
    int changes = 0;
    while (std::chrono::steady_clock::now() - start < std::chrono::seconds(6)) {
      auto now = input.poll();
      if (now.buttons != previous.buttons || now.left_x != previous.left_x ||
          now.left_y != previous.left_y || now.right_x != previous.right_x ||
          now.right_y != previous.right_y || now.l2 != previous.l2 || now.r2 != previous.r2) {
        std::fprintf(stderr,
                     "input: buttons=0x%x lx=%d ly=%d rx=%d ry=%d l2=%u r2=%u\n",
                     now.buttons, now.left_x, now.left_y, now.right_x, now.right_y,
                     static_cast<unsigned>(now.l2), static_cast<unsigned>(now.r2));
        previous = now;
        ++changes;
      }
      CFRunLoopRunInMode(kCFRunLoopDefaultMode, 0.016, false);
    }
    input.stop();
    std::fprintf(stderr, "input: probe done (%d state change(s))\n", changes);
    return 0;
  }

  if (has_flag(argc, argv, "--demo") || arg_value(argc, argv, "--demo")) {
    const double seconds = arg_value(argc, argv, "--demo")
                               ? std::stod(*arg_value(argc, argv, "--demo"))
                               : 4.0;
    reflet::Renderer renderer;
    auto opened = renderer.open(1280, 720, "Reflet — demo");
    if (!opened) {
      std::cerr << "demo      " << reflet::error_name(opened.error().code) << ": "
                << opened.error().message << "\n";
      return 1;
    }
    reflet::InputSource input;
    input.start();
    if (std::getenv("REFLET_HUD_SETTINGS") != nullptr) {
      reflet::show_stream_settings_window();
    }
    const auto start = std::chrono::steady_clock::now();
    int phase = 0;
    while (renderer.poll_events()) {
      const auto elapsed = std::chrono::duration<double>(std::chrono::steady_clock::now() - start).count();
      if (elapsed > seconds) break;
      void* frame = reflet::make_test_pixel_buffer(1280, 720, phase++);
      if (frame != nullptr) {
        renderer.present(frame);
        reflet::release_test_pixel_buffer(frame);
      }
      reflet::ControllerState state = input.poll();
      if (phase % 30 == 0) {
        std::cout << "demo      frame " << phase << ", buttons 0x" << std::hex << state.buttons
                  << std::dec << ", l2 " << static_cast<int>(state.l2) << "\n";
      }
      std::this_thread::sleep_for(std::chrono::milliseconds(33));
    }
    renderer.close();
    input.stop();
    std::cout << "demo      done (" << phase << " frames)\n";
    return 0;
  }

  if (reg) {
    reflet::RegistrationInput input;
    input.host = config.console_host;
    input.port = config.control_port;
    input.rp_version = config.rp_version;
    if (account_id) input.account_id_base64 = *account_id;
    input.pin = static_cast<std::uint32_t>(std::stoul(config.pin.empty() ? "0" : config.pin));
    auto host = reflet::register_console(input, reflet::RegistrationMode::AccountId,
                                         "remoteplay Windows");
    if (!host) {
      std::cerr << "register  " << reflet::error_name(host.error().code) << ": "
                << host.error().message << "\n";
      return 1;
    }
    std::cout << "regist    " << reflet::hex_encode(host.value().rp_regist_key) << "\n";
    std::cout << "rp-key    " << reflet::hex_encode(host.value().rp_key) << "\n";
    std::cout << "nickname  " << host.value().server_nickname << "\n";
    return 0;
  }

  reflet::Session session{config};
  const auto& mode = session.config().mode;
  std::cout << "console   " << session.config().console_host << " (tcp "
            << session.config().control_port << ", udp " << session.config().media_port
            << ")\n";
  std::cout << "mode      " << mode.width << "x" << mode.height << " @ "
            << static_cast<int>(mode.fps) << " fps, " << (mode.hdr ? "HDR" : "SDR")
            << ", max " << mode.max_bitrate_kbps << " kbps\n";

  auto result = session.connect();
  if (!result) {
    std::cerr << "connect   " << reflet::error_name(result.error().code) << ": "
              << result.error().message << "\n";
    session.disconnect();
    return 1;
  }

  std::cout << "connected, nonce " << reflet::hex_encode(session.nonce()) << "\n";
  std::cout << "session   " << session.session_id() << "\n";
  std::cout << "server    version " << session.bang().server_version << ", token "
            << session.bang().token << "\n";
  std::cout << "profiles  " << session.resolutions().size() << "\n";

  if (view) {
    reflet::Renderer renderer;
    auto opened = renderer.open(mode.width, mode.height, "Reflet");
    if (!opened) {
      std::cerr << "view      " << reflet::error_name(opened.error().code) << ": "
                << opened.error().message << "\n";
      session.disconnect();
      return 1;
    }
    reflet::InputSource input;
    input.start();
    const bool input_trace = std::getenv("REFLET_INPUT_TRACE") != nullptr;
    {
      // Always logged: tells whether macOS exposes a pad to the client at all.
      const std::string controller = input.controller_name();
      std::fprintf(stderr, "input: %s\n",
                   controller.empty() ? "(none)" : controller.c_str());
    }
    reflet::ControllerState previous;
    std::uint32_t presented = 0;
    g_stream_session = &session;
    g_stream_renderer = &renderer;
    reflet::set_stream_shortcut_handler(stream_shortcut_handler);
    reflet::set_stream_volume_handler(stream_volume_handler);
    reflet::set_stream_mute_handler(stream_mute_handler);
    renderer.set_hud_volume(session.audio_volume(), session.audio_muted());
    auto last_state = std::chrono::steady_clock::now();
    auto last_hud = std::chrono::steady_clock::now();
    // Debug switch: isolate the feedback path when the console reports a
    // heartbeat failure.
    const bool feedback_enabled = std::getenv("REFLET_NO_FEEDBACK") == nullptr;
    // Debug hook: press a d-pad button for a fixed window so press/release can
    // be verified end to end without touching the pad (ms, "press:release").
    int fake_press_ms = -1;
    int fake_release_ms = -1;
    if (const char* fake = std::getenv("REFLET_FAKE_INPUT")) {
      std::sscanf(fake, "%d:%d", &fake_press_ms, &fake_release_ms);
    }
    const auto stream_started = std::chrono::steady_clock::now();
    while (renderer.poll_events()) {
      // Drain the socket in one pass (capped) instead of sampling a few
      // datagrams per tick: sampling let the kernel backlog grow without bound.
      auto packets = session.run_stream(512);
      if (!packets) break;
      // Watchdog: a silent console is what a dropped session looks like, so it
      // must be visible in the log instead of a frozen window.
      {
        static bool idle_logged = false;
        const double idle = session.seconds_since_packet();
        if (idle > 5.0) {
          if (!idle_logged) {
            std::fprintf(stderr, "stream: no data for %.0f s\n", idle);
            idle_logged = true;
          }
        } else {
          idle_logged = false;
        }
      }
      // Latest-wins presentation: re-presenting an unchanged frame blocks on
      // vsync and starves the receive path.
      const std::uint32_t decoded = session.decoded_frames();
      if (decoded != presented) {
        presented = decoded;
        if (void* frame = session.last_decoded_frame()) renderer.present(frame);
      }
      reflet::ControllerState now = input.poll();
      if (fake_press_ms >= 0) {
        const auto elapsed = std::chrono::duration_cast<std::chrono::milliseconds>(
                                 std::chrono::steady_clock::now() - stream_started)
                                 .count();
        if (elapsed >= fake_press_ms &&
            (fake_release_ms < 0 || elapsed < fake_release_ms)) {
          now.buttons |= reflet::kDpadDown;
        }
      }
      if (feedback_enabled && (now.buttons != previous.buttons || now.l2 != previous.l2 || now.r2 != previous.r2)) {
        auto events = reflet::diff_buttons(previous, now);
        if (!events.empty()) {
          auto sent = session.send_feedback_history(events);
          if (!sent) {
            static bool history_error_logged = false;
            if (!history_error_logged) {
              std::fprintf(stderr, "feedback: history send failed: %s\n",
                           sent.error().message.c_str());
              history_error_logged = true;
            }
          }
        }
        previous = now;
      }
      if (input_trace) {
        static reflet::ControllerState traced{};
        if (now.buttons != traced.buttons || now.left_x != traced.left_x ||
            now.left_y != traced.left_y || now.right_x != traced.right_x ||
            now.right_y != traced.right_y || now.l2 != traced.l2 || now.r2 != traced.r2) {
          std::fprintf(stderr,
                       "input: buttons=0x%x lx=%d ly=%d rx=%d ry=%d l2=%u r2=%u\n",
                       now.buttons, now.left_x, now.left_y, now.right_x, now.right_y,
                       static_cast<unsigned>(now.l2), static_cast<unsigned>(now.r2));
          traced = now;
        }
      }
      // Repeat the last history packet a few times so a lost release cannot
      // leave a button stuck on the console.
      if (feedback_enabled) session.poll_feedback();
      const auto state_now = std::chrono::steady_clock::now();
      // chiaki sends the state only when it changed, otherwise every 200 ms
      // (never more often than every 8 ms). Flooding at 125 Hz made the console
      // stop answering heartbeats and drop the stream.
      static reflet::ControllerState sent_state{};
      const bool state_changed =
          now.buttons != sent_state.buttons || now.l2 != sent_state.l2 ||
          now.r2 != sent_state.r2 || now.left_x != sent_state.left_x ||
          now.left_y != sent_state.left_y || now.right_x != sent_state.right_x ||
          now.right_y != sent_state.right_y;
      if (feedback_enabled &&
          ((state_changed && state_now - last_state >= std::chrono::milliseconds(8)) ||
           state_now - last_state >= std::chrono::milliseconds(200))) {
        auto sent = session.send_feedback_state(now);
        if (!sent) {
          static bool state_error_logged = false;
          if (!state_error_logged) {
            std::fprintf(stderr, "feedback: state send failed: %s\n",
                         sent.error().message.c_str());
            state_error_logged = true;
          }
        }
        sent_state = now;
        last_state = state_now;
      }
      if (state_now - last_hud >= std::chrono::milliseconds(500)) {
        const std::string controller = input.controller_name();
        renderer.set_hud_status(controller.empty() ? "No controller" : controller);
        last_hud = state_now;
      }
    }
    reflet::set_stream_shortcut_handler(nullptr);
    reflet::set_stream_volume_handler(nullptr);
    reflet::set_stream_mute_handler(nullptr);
    g_stream_session = nullptr;
    g_stream_renderer = nullptr;
    session.disconnect();
    return 0;
  }

  if (stream_packets) {
    auto frames = session.run_stream(static_cast<std::size_t>(std::stoul(*stream_packets)),
                                     std::chrono::milliseconds(30000));
    if (!frames) {
      std::cerr << "stream    " << reflet::error_name(frames.error().code) << ": "
                << frames.error().message << "\n";
      session.disconnect();
      return 1;
    }
    std::size_t video = 0;
    for (const auto& frame : frames.value()) {
      if (frame.video) ++video;
    }
    std::cout << "stream    " << frames.value().size() << " packets, " << video
              << " video, decoded " << session.decoded_frames() << " frames\n";
  }
  session.disconnect();
  return 0;
}
