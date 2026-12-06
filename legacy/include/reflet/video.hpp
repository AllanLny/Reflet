#pragma once

#include <cstdint>
#include <optional>
#include <span>
#include <vector>

#include "reflet/bytes.hpp"
#include "reflet/result.hpp"
#include "reflet/takion.hpp"

namespace reflet {

// Rebuilds one access unit from ordered AV packets, recovering missing units
// with the frame's Cauchy Reed-Solomon parity when possible.
class FrameAssembler {
 public:
  struct Frame {
    std::uint16_t frame_index{0};
    std::uint8_t codec{0};
    bool fec_recovered{false};
    Bytes data;
  };

  std::optional<Frame> push(const AvPacket& packet, std::span<const std::uint8_t> decrypted);
  void reset();

 private:
  std::optional<Frame> try_flush();
  std::optional<Frame> assemble(bool recovered);

  std::uint16_t frame_index_{0};
  std::uint8_t codec_{0};
  unsigned k_{0};
  unsigned m_{0};
  std::size_t buf_size_per_unit_{0};
  std::size_t stride_{0};
  Bytes buffer_;
  std::vector<std::size_t> unit_sizes_;
  bool active_{false};
};

struct DecodedFrame {
  std::uint16_t width{0};
  std::uint16_t height{0};
  std::uint32_t pixel_format{0};
  std::int64_t pts_us{0};
};

// Hardware decoder. On macOS this is VideoToolbox; elsewhere configure() reports
// ErrorCode::unavailable.
class VideoDecoder {
 public:
  VideoDecoder();
  ~VideoDecoder();
  VideoDecoder(const VideoDecoder&) = delete;
  VideoDecoder& operator=(const VideoDecoder&) = delete;

  bool available() const;
  Result<bool> configure(std::span<const std::uint8_t> header, std::uint16_t width,
                         std::uint16_t height);
  Result<DecodedFrame> decode(std::span<const std::uint8_t> annex_b_access_unit,
                              std::int64_t pts_us);
  std::uint32_t decoded_count() const;
  // Borrowed CVPixelBufferRef of the last decoded frame (nullptr if none).
  void* last_frame() const;

 private:
  void* state_{nullptr};
  std::uint16_t width_{0};
  std::uint16_t height_{0};
};

std::vector<std::span<const std::uint8_t>> split_annex_b(std::span<const std::uint8_t> data);
Bytes annex_b_to_avcc(std::span<const std::uint8_t> data);

}  // namespace reflet
