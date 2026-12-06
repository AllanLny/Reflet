#pragma once

#include <cstdint>
#include <span>
#include <string_view>

#include "reflet/bytes.hpp"

namespace reflet {

// Minimal proto2 writer/reader: varints and length-delimited fields only.
class ProtoWriter {
 public:
  void varint(std::uint32_t field, std::uint64_t value);
  void uint32(std::uint32_t field, std::uint32_t value) { varint(field, value); }
  void boolean(std::uint32_t field, bool value) { varint(field, value ? 1 : 0); }
  void bytes(std::uint32_t field, std::span<const std::uint8_t> value);
  void string(std::uint32_t field, std::string_view value);
  void message(std::uint32_t field, const ProtoWriter& nested);

  const Bytes& data() const { return buffer_; }

 private:
  static void raw_varint(Bytes& out, std::uint64_t value);
  static void tag(Bytes& out, std::uint32_t field, std::uint32_t wire);

  Bytes buffer_;
};

struct ProtoField {
  std::uint32_t number{0};
  std::uint32_t wire{0};
  std::uint64_t varint{0};
  std::span<const std::uint8_t> bytes{};
};

class ProtoReader {
 public:
  explicit ProtoReader(std::span<const std::uint8_t> data) : data_(data) {}

  bool next(ProtoField& field);
  bool read_varint(std::uint64_t& value);
  bool skip_bytes(std::size_t count);

  std::size_t remaining() const { return data_.size() - pos_; }

 private:
  std::span<const std::uint8_t> data_;
  std::size_t pos_{0};
};

}  // namespace reflet
