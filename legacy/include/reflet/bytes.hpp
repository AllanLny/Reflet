#pragma once

#include <cstdint>
#include <cstddef>
#include <span>
#include <vector>

namespace reflet {

using Bytes = std::vector<std::uint8_t>;

inline void put_u16(Bytes& b, std::uint16_t v) {
  b.push_back(static_cast<std::uint8_t>(v >> 8));
  b.push_back(static_cast<std::uint8_t>(v));
}

inline void put_u32(Bytes& b, std::uint32_t v) {
  for (int shift = 24; shift >= 0; shift -= 8) {
    b.push_back(static_cast<std::uint8_t>(v >> shift));
  }
}

inline void put_u64(Bytes& b, std::uint64_t v) {
  for (int shift = 56; shift >= 0; shift -= 8) {
    b.push_back(static_cast<std::uint8_t>(v >> shift));
  }
}

class Reader {
 public:
  explicit Reader(std::span<const std::uint8_t> data) : data_(data) {}

  bool u8(std::uint8_t& out) {
    if (pos_ + 1 > data_.size()) return false;
    out = data_[pos_++];
    return true;
  }

  bool u16(std::uint16_t& out) {
    if (pos_ + 2 > data_.size()) return false;
    out = static_cast<std::uint16_t>((data_[pos_] << 8) | data_[pos_ + 1]);
    pos_ += 2;
    return true;
  }

  bool u32(std::uint32_t& out) {
    if (pos_ + 4 > data_.size()) return false;
    out = 0;
    for (int i = 0; i < 4; ++i) out = (out << 8) | data_[pos_ + i];
    pos_ += 4;
    return true;
  }

  bool u64(std::uint64_t& out) {
    if (pos_ + 8 > data_.size()) return false;
    out = 0;
    for (int i = 0; i < 8; ++i) out = (out << 8) | data_[pos_ + i];
    pos_ += 8;
    return true;
  }

  bool skip(std::size_t count) {
    if (pos_ + count > data_.size()) return false;
    pos_ += count;
    return true;
  }

  bool take(std::size_t count, std::span<const std::uint8_t>& out) {
    if (pos_ + count > data_.size()) return false;
    out = data_.subspan(pos_, count);
    pos_ += count;
    return true;
  }

  std::size_t offset() const { return pos_; }
  std::size_t remaining() const { return data_.size() - pos_; }

 private:
  std::span<const std::uint8_t> data_;
  std::size_t pos_{0};
};

}  // namespace reflet
