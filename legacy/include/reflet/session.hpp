#pragma once

#include <cstdint>
#include <deque>
#include <map>
#include <memory>
#include <string>
#include <vector>

#include "reflet/audio.hpp"
#include "reflet/bytes.hpp"
#include "reflet/ctrl.hpp"
#include "reflet/ecdh.hpp"
#include "reflet/feedback.hpp"
#include "reflet/gkcrypt.hpp"
#include "reflet/messages.hpp"
#include "reflet/rpcrypt.hpp"
#include "reflet/result.hpp"
#include "reflet/takion.hpp"
#include "reflet/video.hpp"
#include "reflet/transport.hpp"

namespace reflet {

class PsnStreamingSession;

// Video mode requested by the client. The console may negotiate lower values.
// Observed on Asobi (free tier): 1920x1080, 30 fps, SDR (NV12 '420v').
// Target for this client: 1920x1080, 60 fps, HDR (10-bit).
struct VideoMode {
  std::uint16_t width{1920};
  std::uint16_t height{1080};
  std::uint8_t fps{60};
  bool hdr{false};
  std::uint32_t max_bitrate_kbps{15000};
};

struct SessionConfig {
  std::string console_host;
  std::uint16_t control_port{9295};
  std::uint16_t media_port{9296};
  VideoMode mode;
  Bytes regist_key;              // 16 bytes from registration (RP-Regist-Key)
  Bytes morning;                 // 16 bytes from registration (RP-Key)
  Bytes did;                     // 32-byte client device id for the CTRL request
  std::string ostype{"Win10.0.0"}; // encrypted RP-OSType value
  std::string pin;               // console PIN, required when the console asks
  std::string rp_version{"1.0"}; // PS5 uses 1.0; PS4 10.0, 9.0/8.0 for older
  std::uint32_t mtu{1454};
  std::uint32_t rtt_ms{1};
  bool ps5{true};
  bool audio_enabled{true};
  int audio_volume{80};
  bool audio_muted{false};
  PsnStreamingSession* psn{nullptr};  // non-null: use the PSN CTRL/DATA channels
};

const char* error_name(ErrorCode code);

class Session {
 public:
  explicit Session(SessionConfig config);

  // Runs: HTTP session init -> ctrl SESSION_ID -> Takion handshake -> BIG/BANG.
  Result<bool> connect();
  void disconnect();

  const SessionConfig& config() const { return config_; }
  bool connected() const { return connected_; }

  const Bytes& nonce() const { return nonce_; }
  const std::vector<Resolution>& resolutions() const { return resolutions_; }
  std::uint32_t remote_tag() const { return tag_remote_; }
  const std::string& session_id() const { return session_id_; }
  const BangMessage& bang() const { return bang_; }
  const Bytes& audio_header() const { return audio_header_; }

  struct AvData {
    bool video{false};
    std::uint16_t frame_index{0};
    std::uint8_t codec{0};
    Bytes payload;
  };
  // Receives, decrypts and assembles up to `limit` datagrams.
  // With the default budget the call drains whatever is already queued and
  // returns promptly, which is what the live view loop needs to keep latency
  // bounded. A positive `budget` keeps waiting for more datagrams instead, for
  // callers that want a fixed sample (the --stream CLI path).
  Result<std::vector<AvData>> run_stream(
      std::size_t limit, std::chrono::milliseconds budget = std::chrono::milliseconds(0));
  std::uint32_t decoded_frames() const;
  void* last_decoded_frame() const;
  void set_audio_volume(int volume_0_100);
  void set_audio_muted(bool muted);
  int audio_volume() const;
  bool audio_muted() const;
  std::uint32_t audio_underruns() const;
  Result<bool> send_feedback_state(const ControllerState& state);
  Result<bool> send_feedback_history(std::span<const HistoryEvent> events);
  // Repeats the last history packet while a release could still be in flight.
  void poll_feedback();
  // Seconds since the last datagram from the console (0 before the first one).
  double seconds_since_packet() const;
  bool remote_disconnected() const { return remote_disconnected_; }

 private:
  Result<bool> request_nonce();
  Result<bool> request_nonce_psn();
  Result<bool> open_ctrl();
  Result<bool> open_ctrl(CtrlLink& ctrl, bool keep_open,
                         std::chrono::milliseconds timeout =
                             std::chrono::milliseconds(5000),
                         bool stop_after_login = false);
  Result<bool> wait_ctrl_session_id(CtrlLink& ctrl,
                                    std::chrono::milliseconds timeout =
                                        std::chrono::milliseconds(5000));
  Result<bool> apply_ctrl_session_id(CtrlLink& ctrl,
                                     std::span<const std::uint8_t> payload);
  Result<bool> connect_psn();
  // Draining the CTRL channel must never stall the video path: pass 0 ms to
  // service only what is already pending.
  Result<bool> poll_psn_ctrl(std::chrono::milliseconds timeout =
                                 std::chrono::milliseconds(10));
  Result<bool> takion_handshake();
  Result<bool> send_init();
  Result<bool> read_init_ack(std::uint8_t* cookie);
  Result<bool> send_cookie(const std::uint8_t* cookie);
  Result<bool> read_cookie_ack();
  Result<bool> send_packet(const Bytes& payload, ChunkType chunk, std::uint32_t tag);
  Result<bool> send_data(std::uint16_t channel, std::span<const std::uint8_t> data,
                         bool first, bool last);
  struct DataMessage {
    std::uint32_t seq{0};
    std::uint16_t channel{0};
    Bytes payload;
  };
  Result<DataMessage> recv_data_message(std::uint16_t channel, bool ack = true);
  Result<bool> send_big();
  Result<bool> send_senkusha_big();
  Result<bool> negotiate_takion_version();
  void start_takion_session();
  Result<bool> send_data_ack(std::uint32_t seq);
  Result<bool> send_controller_connection();
  Result<bool> send_microphone_enable();
  Result<bool> send_heartbeat();
  Result<bool> send_disconnect();
  Result<bool> read_stream_info();
  Result<bool> send_stream_info_ack();
  Result<bool> read_bang(bool establish_crypto = true);

  std::string build_launch_spec() const;

  SessionConfig config_;
  bool connected_{false};
  TcpClient tcp_;
  UdpSocket udp_;
  std::unique_ptr<CtrlLink> psn_ctrl_;
  Bytes nonce_;
  std::vector<Resolution> resolutions_;
  Bytes audio_header_;
  std::unique_ptr<AudioSink> audio_;
  // One Opus packet per audio unit, with a small reorder buffer so the decoder
  // always sees consecutive frame indices (chiaki: 8 slots, prefill 3).
  struct AudioSlot {
    std::uint16_t index{0};
    bool occupied{false};
    Bytes data;
  };
  static constexpr std::size_t kAudioSlots = 8;
  AudioSlot audio_slots_[kAudioSlots];
  std::uint8_t audio_slot_count_{0};
  bool audio_playback_started_{false};
  std::uint16_t audio_next_index_{0};
  std::uint8_t audio_stall_{0};
  std::uint64_t audio_units_decoded_{0};
  std::uint64_t audio_decode_failures_{0};
  std::uint64_t audio_haptics_dropped_{0};
  std::uint64_t rx_audio_packets_{0};
  bool audio_diag_done_{false};
  std::chrono::steady_clock::time_point audio_diag_since_{};
  void push_audio_unit(const AvPacket& packet, const Bytes& payload);
  bool store_audio_frame(std::uint16_t index, const std::uint8_t* data,
                         std::size_t size);
  void drain_audio_frames();
  RpCrypt rpcrypt_;
  std::string session_id_;
  Ecdh ecdh_;
  Bytes handshake_key_;
  std::unique_ptr<GkCrypt> local_crypt_;
  std::unique_ptr<GkCrypt> remote_crypt_;
  BangMessage bang_;
  FrameAssembler assembler_;
  std::unique_ptr<VideoDecoder> decoder_;
  std::map<std::uint32_t, Bytes> data_fragments_;
  std::uint64_t key_pos_local_{0};
  std::uint32_t tag_local_{0};
  std::chrono::steady_clock::time_point last_heartbeat_{};
  // REFLET_STREAM_STATS counters: throughput and backlog of the receive path.
  std::uint64_t rx_packets_ = 0;
  std::uint64_t rx_bytes_ = 0;
  std::uint64_t rx_units_ = 0;
  std::uint64_t rx_frames_ = 0;
  std::chrono::steady_clock::time_point stats_since_{};
  std::uint32_t takion_version_{12};
  std::uint32_t tag_remote_{0};
  std::uint32_t seq_local_{0};
  // State and history have separate 16-bit sequence spaces in chiaki. The
  // history sequence advances per *event*: a packet carries the number of its
  // newest event and the console applies only the delta, so each event is
  // applied exactly once even when packets are repeated.
  std::uint16_t state_seq_{0};
  std::uint16_t history_seq_{0};
  std::deque<HistoryEvent> history_events_;
  Bytes history_last_payload_;
  std::uint8_t history_last_count_{0};
  std::uint16_t history_last_seq_{0};
  std::chrono::steady_clock::time_point history_last_sent_{};
  std::uint8_t history_tail_index_{0};
  Result<bool> send_history_packet(std::uint16_t seq, std::uint8_t event_count,
                                   std::span<const std::uint8_t> payload);
  void handle_control_packet(std::span<const std::uint8_t> datagram);
  std::chrono::steady_clock::time_point last_packet_{};
  bool remote_disconnected_{false};
};

}  // namespace reflet
