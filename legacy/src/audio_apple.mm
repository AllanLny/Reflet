#include "reflet/audio.hpp"

#include "reflet/bytes.hpp"

#include <algorithm>
#include <atomic>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <deque>
#include <mutex>
#include <vector>

#if defined(__APPLE__)
#include <AudioToolbox/AudioToolbox.h>
#endif

namespace reflet {

AudioFormatInfo parse_opus_header(std::span<const std::uint8_t> header) {
  AudioFormatInfo info;
  if (header.size() >= 19 && std::memcmp(header.data(), "OpusHead", 8) == 0) {
    const int channels = header[9];
    if (channels >= 1 && channels <= 8) info.channels = channels;
    info.sample_rate = 48000;
    return info;
  }
  // STREAMINFO carries chiaki's ChiakiAudioHeader, not an OpusHead:
  // { channels, bits, rate (BE32), frame_size (BE32), unknown (BE32) }.
  if (header.size() >= 0xe) {
    const int channels = header[0];
    if (channels >= 1 && channels <= 2) info.channels = channels;
    const std::uint32_t rate = (static_cast<std::uint32_t>(header[2]) << 24) |
                               (static_cast<std::uint32_t>(header[3]) << 16) |
                               (static_cast<std::uint32_t>(header[4]) << 8) |
                               static_cast<std::uint32_t>(header[5]);
    if (rate >= 8000 && rate <= 48000) info.sample_rate = static_cast<int>(rate);
    const std::uint32_t frame_size = (static_cast<std::uint32_t>(header[6]) << 24) |
                                     (static_cast<std::uint32_t>(header[7]) << 16) |
                                     (static_cast<std::uint32_t>(header[8]) << 8) |
                                     static_cast<std::uint32_t>(header[9]);
    if (frame_size >= 120 && frame_size <= 5760) {
      info.frame_size = static_cast<int>(frame_size);
    }
  }
  return info;
}

namespace {

// AudioConverter needs a real OpusHead magic cookie. Build one from the
// ChiakiAudioHeader fields (stereo, mapping family 0, no pre-skip).
Bytes opus_magic_cookie(std::span<const std::uint8_t> header, int channels,
                        std::uint32_t rate) {
  if (header.size() >= 19 && std::memcmp(header.data(), "OpusHead", 8) == 0) {
    return Bytes(header.begin(), header.end());
  }
  Bytes cookie;
  const char magic[] = "OpusHead";
  cookie.insert(cookie.end(), magic, magic + 8);
  cookie.push_back(1);  // version
  cookie.push_back(static_cast<std::uint8_t>(channels));
  cookie.push_back(0);  // pre-skip
  cookie.push_back(0);
  cookie.push_back(static_cast<std::uint8_t>(rate & 0xff));
  cookie.push_back(static_cast<std::uint8_t>((rate >> 8) & 0xff));
  cookie.push_back(static_cast<std::uint8_t>((rate >> 16) & 0xff));
  cookie.push_back(static_cast<std::uint8_t>((rate >> 24) & 0xff));
  cookie.push_back(0);  // output gain
  cookie.push_back(0);
  cookie.push_back(0);  // mapping family 0 (mono/stereo)
  return cookie;
}

}  // namespace

#if !defined(__APPLE__)

namespace {
struct AudioState {};
}  // namespace

AudioSink::AudioSink() = default;
AudioSink::~AudioSink() = default;
Result<bool> AudioSink::start(std::span<const std::uint8_t>) {
  return Error{ErrorCode::unavailable, "no audio backend on this platform"};
}
Result<bool> AudioSink::submit(std::span<const std::uint8_t>) {
  return Error{ErrorCode::unavailable, "no audio backend on this platform"};
}
void AudioSink::set_volume(int) {}
void AudioSink::set_muted(bool) {}
int AudioSink::volume() const { return 0; }
bool AudioSink::muted() const { return true; }
std::uint32_t AudioSink::underruns() const { return 0; }
std::uint64_t AudioSink::packets() const { return 0; }
void AudioSink::stop() {}

#else

namespace {

constexpr int kOutChannels = 2;
constexpr std::size_t kQueueBufferCount = 3;
constexpr std::size_t kFramesPerBuffer = 1024;       // ~21 ms at 48 kHz
constexpr std::size_t kRingCapacityFrames = 48000;   // 1 s of headroom
constexpr std::size_t kMaxOpusFrames = 5760;         // 120 ms, Opus maximum

struct AudioState {
  AudioConverterRef converter{nullptr};
  AudioQueueRef queue{nullptr};
  int source_channels{2};
  int frame_size{480};
  // Opus packets waiting for the converter. AudioConverter pulls several
  // packets per FillComplexBuffer call, so it needs a real queue.
  std::deque<Bytes> pending;
  std::size_t served{0};

  // Stereo interleaved PCM, written by the network thread, read by the queue.
  std::vector<std::int16_t> ring;
  std::size_t read_index{0};
  std::size_t write_index{0};
  std::size_t samples{0};
  std::mutex mutex;

  std::vector<std::int16_t> decoded;
  std::atomic<int> volume{80};
  std::atomic<bool> muted{false};
  std::atomic<bool> started{false};
  std::atomic<bool> primed{false};
  std::atomic<std::uint32_t> underruns{0};
  std::atomic<std::uint64_t> packets{0};
};

void push_sample_locked(AudioState* state, std::int16_t sample) {
  if (state->samples == state->ring.size()) {
    // Drop the oldest frame: keeping stale audio is worse than a small gap.
    state->read_index = (state->read_index + kOutChannels) % state->ring.size();
    state->samples -= kOutChannels;
  }
  state->ring[state->write_index] = sample;
  state->write_index = (state->write_index + 1) % state->ring.size();
  ++state->samples;
}

void audio_queue_callback(void* user, AudioQueueRef queue, AudioQueueBufferRef buffer) {
  auto* state = static_cast<AudioState*>(user);
  auto* out = static_cast<std::int16_t*>(buffer->mAudioData);
  std::size_t produced = 0;
  {
    std::lock_guard<std::mutex> lock(state->mutex);
    while (produced < kFramesPerBuffer &&
           state->samples >= static_cast<std::size_t>(kOutChannels)) {
      for (int channel = 0; channel < kOutChannels; ++channel) {
        out[produced * kOutChannels + channel] = state->ring[state->read_index];
        state->read_index = (state->read_index + 1) % state->ring.size();
      }
      state->samples -= kOutChannels;
      ++produced;
    }
  }
  if (produced < kFramesPerBuffer) {
    std::memset(out + produced * kOutChannels, 0,
                (kFramesPerBuffer - produced) * kOutChannels * sizeof(std::int16_t));
    if (state->primed.load(std::memory_order_relaxed)) {
      state->underruns.fetch_add(1, std::memory_order_relaxed);
    }
  } else {
    state->primed.store(true, std::memory_order_relaxed);
  }
  buffer->mAudioDataByteSize = kFramesPerBuffer * kOutChannels * sizeof(std::int16_t);
  AudioQueueEnqueueBuffer(queue, buffer, 0, nullptr);
}

OSStatus converter_input(AudioConverterRef, UInt32* io_number_packets,
                         AudioBufferList* io_data,
                         AudioStreamPacketDescription** out_descriptions, void* user) {
  auto* state = static_cast<AudioState*>(user);
  if (state->served >= state->pending.size()) {
    *io_number_packets = 0;
    return noErr;
  }
  const Bytes& packet = state->pending[state->served];
  io_data->mNumberBuffers = 1;
  io_data->mBuffers[0].mNumberChannels = static_cast<UInt32>(state->source_channels);
  io_data->mBuffers[0].mDataByteSize = static_cast<UInt32>(packet.size());
  io_data->mBuffers[0].mData = const_cast<std::uint8_t*>(packet.data());
  if (out_descriptions != nullptr) {
    static AudioStreamPacketDescription description;
    description.mStartOffset = 0;
    description.mDataByteSize = static_cast<UInt32>(packet.size());
    description.mVariableFramesInPacket = static_cast<UInt32>(state->frame_size);
    *out_descriptions = &description;
  }
  *io_number_packets = 1;
  ++state->served;
  return noErr;
}

std::int16_t clamp_sample(double value) {
  const double clamped = std::clamp(value, -32768.0, 32767.0);
  return static_cast<std::int16_t>(clamped >= 0.0 ? clamped + 0.5 : clamped - 0.5);
}

void write_pcm(AudioState* state, UInt32 frames) {
  const double gain =
      state->muted.load(std::memory_order_relaxed)
          ? 0.0
          : static_cast<double>(state->volume.load(std::memory_order_relaxed)) / 100.0;
  const std::int16_t* pcm = state->decoded.data();
  const int source = state->source_channels;

  std::lock_guard<std::mutex> lock(state->mutex);
  for (UInt32 frame = 0; frame < frames; ++frame) {
    double left = 0.0;
    double right = 0.0;
    if (source == 1) {
      left = right = pcm[frame];
    } else {
      left = pcm[frame * source];
      right = pcm[frame * source + 1];
    }
    push_sample_locked(state, clamp_sample(left * gain));
    push_sample_locked(state, clamp_sample(right * gain));
  }
  state->packets.fetch_add(1, std::memory_order_relaxed);
}

}  // namespace

AudioSink::AudioSink() = default;

AudioSink::~AudioSink() { stop(); }

Result<bool> AudioSink::start(std::span<const std::uint8_t> opus_header) {
  stop();
  const AudioFormatInfo format = parse_opus_header(opus_header);
  auto* state = new AudioState();
  // AudioConverter's Opus decoder handles standard mono/stereo streams.
  state->source_channels = std::clamp(format.channels, 1, 2);
  state->frame_size = std::max(format.frame_size, 120);

  AudioStreamBasicDescription input{};
  input.mSampleRate = 48000;
  input.mFormatID = kAudioFormatOpus;
  // Must match the console's Opus frame duration (480 = 10 ms); a mismatch
  // makes AudioConverter wait for several packets and emit zero frames.
  input.mFramesPerPacket = static_cast<UInt32>(std::max(format.frame_size, 120));
  input.mChannelsPerFrame = static_cast<UInt32>(state->source_channels);
  input.mBitsPerChannel = 0;
  input.mBytesPerFrame = 0;
  input.mBytesPerPacket = 0;

  AudioStreamBasicDescription output{};
  output.mSampleRate = 48000;
  output.mFormatID = kAudioFormatLinearPCM;
  output.mFormatFlags = kAudioFormatFlagIsSignedInteger | kAudioFormatFlagIsPacked;
  output.mFramesPerPacket = 1;
  output.mChannelsPerFrame = kOutChannels;
  output.mBitsPerChannel = 16;
  output.mBytesPerFrame = kOutChannels * sizeof(std::int16_t);
  output.mBytesPerPacket = output.mBytesPerFrame;

  OSStatus status = AudioConverterNew(&input, &output, &state->converter);
  if (status != noErr || state->converter == nullptr) {
    delete state;
    return Error{ErrorCode::unavailable, "Opus decoder unavailable"};
  }
  // AudioConverter needs a real OpusHead magic cookie. STREAMINFO carries
  // chiaki's audio header, so build the cookie from its channels/rate instead
  // of feeding the raw blob (which the decoder rejects for every packet).
  const Bytes cookie = opus_magic_cookie(opus_header, state->source_channels, 48000);
  AudioConverterSetProperty(state->converter, kAudioConverterDecompressionMagicCookie,
                            static_cast<UInt32>(cookie.size()), cookie.data());

  state->ring.assign(kRingCapacityFrames * kOutChannels, 0);
  state->decoded.assign(kMaxOpusFrames * static_cast<std::size_t>(state->source_channels), 0);

  status = AudioQueueNewOutput(&output, audio_queue_callback, state, nullptr, nullptr, 0,
                               &state->queue);
  if (status != noErr || state->queue == nullptr) {
    AudioConverterDispose(state->converter);
    delete state;
    return Error{ErrorCode::unavailable, "audio queue unavailable"};
  }

  for (std::size_t i = 0; i < kQueueBufferCount; ++i) {
    AudioQueueBufferRef buffer = nullptr;
    if (AudioQueueAllocateBuffer(state->queue,
                                 kFramesPerBuffer * kOutChannels * sizeof(std::int16_t),
                                 &buffer) != noErr) {
      break;
    }
    std::memset(buffer->mAudioData, 0, buffer->mAudioDataByteSize);
    AudioQueueEnqueueBuffer(state->queue, buffer, 0, nullptr);
  }
  AudioQueueStart(state->queue, nullptr);
  state->started.store(true);
  state_ = state;
  return true;
}

Result<bool> AudioSink::submit(std::span<const std::uint8_t> opus_packet) {
  auto* state = static_cast<AudioState*>(state_);
  if (state == nullptr || state->converter == nullptr || opus_packet.empty()) {
    return Error{ErrorCode::unavailable, "audio sink is not running"};
  }

  state->pending.emplace_back(opus_packet.begin(), opus_packet.end());
  while (state->pending.size() > 32) state->pending.pop_front();

  bool decoded_any = false;
  OSStatus last_status = noErr;
  for (int iteration = 0; iteration < 8; ++iteration) {
    state->served = 0;
    AudioBufferList decoded{};
    decoded.mNumberBuffers = 1;
    decoded.mBuffers[0].mNumberChannels = kOutChannels;
    decoded.mBuffers[0].mDataByteSize =
        static_cast<UInt32>(state->decoded.size() * sizeof(std::int16_t));
    decoded.mBuffers[0].mData = state->decoded.data();

    UInt32 frames = static_cast<UInt32>(kMaxOpusFrames);
    last_status = AudioConverterFillComplexBuffer(state->converter, converter_input, state,
                                                  &frames, &decoded, nullptr);
    const std::size_t consumed = state->served;
    state->served = 0;
    if (consumed > 0) {
      state->pending.erase(
          state->pending.begin(),
          state->pending.begin() + static_cast<std::ptrdiff_t>(consumed));
    }
    if (last_status != noErr) break;
    if (frames == 0) break;
    decoded_any = true;
    write_pcm(state, frames);
    if (state->pending.empty()) break;
  }

  if (std::getenv("REFLET_AUDIO_TRACE") != nullptr) {
    static int ok_logged = 0;
    static int error_logged = 0;
    if (decoded_any && ok_logged < 3) {
      std::fprintf(stderr, "audio: decoded packet=%zu queued=%zu\n", opus_packet.size(),
                   state->pending.size());
      ++ok_logged;
    }
    if (!decoded_any && last_status != noErr && error_logged < 8) {
      std::fprintf(stderr, "audio: decode error status=%d packet=%zu\n",
                   static_cast<int>(last_status), opus_packet.size());
      ++error_logged;
    }
  }

  if (last_status != noErr) {
    return Error{ErrorCode::protocol, "Opus packet decode failed"};
  }
  // Accepted by the converter, even when it buffers the packet for the next
  // call and produces no output yet.
  return true;
}

void AudioSink::set_volume(int volume_0_100) {
  auto* state = static_cast<AudioState*>(state_);
  if (state == nullptr) return;
  state->volume.store(std::clamp(volume_0_100, 0, 100));
}

void AudioSink::set_muted(bool muted) {
  auto* state = static_cast<AudioState*>(state_);
  if (state == nullptr) return;
  state->muted.store(muted);
}

int AudioSink::volume() const {
  auto* state = static_cast<AudioState*>(state_);
  return state == nullptr ? 0 : state->volume.load();
}

bool AudioSink::muted() const {
  auto* state = static_cast<AudioState*>(state_);
  return state == nullptr ? true : state->muted.load();
}

std::uint32_t AudioSink::underruns() const {
  auto* state = static_cast<AudioState*>(state_);
  return state == nullptr ? 0 : state->underruns.load();
}

std::uint64_t AudioSink::packets() const {
  auto* state = static_cast<AudioState*>(state_);
  return state == nullptr ? 0 : state->packets.load();
}

void AudioSink::stop() {
  auto* state = static_cast<AudioState*>(state_);
  if (state == nullptr) return;
  state_ = nullptr;
  state->started.store(false);
  if (state->queue != nullptr) {
    AudioQueueStop(state->queue, true);
    AudioQueueDispose(state->queue, true);
    state->queue = nullptr;
  }
  if (state->converter != nullptr) {
    AudioConverterDispose(state->converter);
    state->converter = nullptr;
  }
  delete state;
}

#endif

}  // namespace reflet
