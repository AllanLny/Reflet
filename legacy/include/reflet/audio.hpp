#pragma once

#include <cstdint>
#include <span>

#include "reflet/result.hpp"

namespace reflet {

struct AudioFormatInfo {
  int channels{2};
  int sample_rate{48000};
  // Opus frame duration in samples (the console sends 480 = 10 ms).
  int frame_size{960};
};

// Parses the OpusHead identification header carried by STREAMINFO.
AudioFormatInfo parse_opus_header(std::span<const std::uint8_t> header);

// Decodes Opus packets to PCM and plays them through the default output.
// submit() never blocks: it decodes into a ring buffer that the audio queue
// drains on its own thread, so the stream loop keeps its pacing.
class AudioSink {
 public:
  AudioSink();
  ~AudioSink();
  AudioSink(const AudioSink&) = delete;
  AudioSink& operator=(const AudioSink&) = delete;

  Result<bool> start(std::span<const std::uint8_t> opus_header);
  Result<bool> submit(std::span<const std::uint8_t> opus_packet);
  void set_volume(int volume_0_100);
  void set_muted(bool muted);
  int volume() const;
  bool muted() const;
  std::uint32_t underruns() const;
  std::uint64_t packets() const;
  void stop();

 private:
  void* state_{nullptr};
};

}  // namespace reflet
