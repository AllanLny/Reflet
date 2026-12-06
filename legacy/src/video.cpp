#include "reflet/video.hpp"

#include <algorithm>

#include "reflet/fec.hpp"

namespace reflet {

std::vector<std::span<const std::uint8_t>> split_annex_b(
    std::span<const std::uint8_t> data) {
  std::vector<std::size_t> starts;
  std::vector<std::size_t> prefixes;
  std::size_t i = 0;
  while (i + 3 <= data.size()) {
    if (data[i] == 0 && data[i + 1] == 0) {
      if (i + 4 <= data.size() && data[i + 2] == 0 && data[i + 3] == 1) {
        starts.push_back(i);
        prefixes.push_back(4);
        i += 4;
        continue;
      }
      if (data[i + 2] == 1) {
        starts.push_back(i);
        prefixes.push_back(3);
        i += 3;
        continue;
      }
    }
    ++i;
  }

  std::vector<std::span<const std::uint8_t>> out;
  for (std::size_t k = 0; k < starts.size(); ++k) {
    std::size_t begin = starts[k] + prefixes[k];
    std::size_t end = (k + 1 < starts.size()) ? starts[k + 1] : data.size();
    if (end > begin) out.push_back(data.subspan(begin, end - begin));
  }
  return out;
}

Bytes annex_b_to_avcc(std::span<const std::uint8_t> data) {
  Bytes out;
  for (std::span<const std::uint8_t> nal : split_annex_b(data)) {
    std::uint32_t length = static_cast<std::uint32_t>(nal.size());
    out.push_back(static_cast<std::uint8_t>(length >> 24));
    out.push_back(static_cast<std::uint8_t>(length >> 16));
    out.push_back(static_cast<std::uint8_t>(length >> 8));
    out.push_back(static_cast<std::uint8_t>(length));
    out.insert(out.end(), nal.begin(), nal.end());
  }
  return out;
}

void FrameAssembler::reset() {
  buffer_.clear();
  unit_sizes_.clear();
  active_ = false;
  k_ = 0;
  m_ = 0;
}

std::optional<FrameAssembler::Frame> FrameAssembler::assemble(bool recovered) {
  Frame frame;
  frame.frame_index = frame_index_;
  frame.codec = codec_;
  frame.fec_recovered = recovered;
  for (unsigned index = 0; index < k_; ++index) {
    std::size_t size = unit_sizes_[index];
    if (size == 0) return std::nullopt;
    if (size < 2) return std::nullopt;
    // Each unit starts with a 2-byte padding/length prefix that is not part of
    // the elementary stream (chiaki strips it when flushing the frame).
    const std::uint8_t* begin = buffer_.data() + stride_ * index + 2;
    frame.data.insert(frame.data.end(), begin, begin + (size - 2));
  }
  reset();
  return frame;
}

std::optional<FrameAssembler::Frame> FrameAssembler::try_flush() {
  bool missing_source = false;
  for (unsigned index = 0; index < k_; ++index) {
    if (unit_sizes_[index] == 0) missing_source = true;
  }
  if (!missing_source) return assemble(false);

  std::vector<unsigned> erasures;
  for (unsigned index = 0; index < k_ + m_; ++index) {
    if (unit_sizes_[index] == 0) erasures.push_back(index);
  }

  auto decoded = fec_decode(buffer_, buf_size_per_unit_, stride_, k_, m_, erasures);
  if (!decoded) {
    reset();
    return std::nullopt;
  }

  for (unsigned index = 0; index < k_; ++index) {
    if (unit_sizes_[index] != 0) continue;
    std::size_t offset = stride_ * index;
    std::uint16_t padding =
        static_cast<std::uint16_t>((buffer_[offset] << 8) | buffer_[offset + 1]);
    if (padding >= buf_size_per_unit_) {
      reset();
      return std::nullopt;
    }
    unit_sizes_[index] = buf_size_per_unit_ - padding;
  }
  return assemble(true);
}

std::optional<FrameAssembler::Frame> FrameAssembler::push(
    const AvPacket& packet, std::span<const std::uint8_t> decrypted) {
  if (!active_ || packet.frame_index != frame_index_) {
    reset();
    frame_index_ = packet.frame_index;
    codec_ = packet.codec;
    if (packet.units_in_frame_total < packet.units_in_frame_fec) return std::nullopt;
    k_ = packet.units_in_frame_total - packet.units_in_frame_fec;
    m_ = packet.units_in_frame_fec > 0 ? packet.units_in_frame_fec : 1;
    if (k_ == 0) return std::nullopt;

    std::size_t size = decrypted.size();
    if (packet.is_video && packet.unit_index < k_ && decrypted.size() >= 2) {
      size += static_cast<std::size_t>((decrypted[0] << 8) | decrypted[1]);
    }
    buf_size_per_unit_ = size;
    stride_ = ((size + 15) / 16) * 16;
    buffer_.assign(stride_ * (k_ + m_), 0);
    unit_sizes_.assign(k_ + m_, 0);
    active_ = true;
  }

  if (packet.unit_index >= k_ + m_) return std::nullopt;
  if (unit_sizes_[packet.unit_index] != 0) return std::nullopt;

  std::copy(decrypted.begin(), decrypted.end(),
            buffer_.begin() + static_cast<std::ptrdiff_t>(stride_ * packet.unit_index));
  unit_sizes_[packet.unit_index] = decrypted.size();

  bool all_sources = true;
  for (unsigned index = 0; index < k_; ++index) {
    if (unit_sizes_[index] == 0) all_sources = false;
  }
  bool last = packet.unit_index == k_ + m_ - 1;
  if (!all_sources && !last) return std::nullopt;

  return try_flush();
}

}  // namespace reflet
