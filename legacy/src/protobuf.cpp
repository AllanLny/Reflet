#include "reflet/protobuf.hpp"

namespace reflet {

namespace {
constexpr std::uint32_t kVarint = 0;
constexpr std::uint32_t kLengthDelimited = 2;
}  // namespace

void ProtoWriter::raw_varint(Bytes& out, std::uint64_t value) {
  while (value >= 0x80) {
    out.push_back(static_cast<std::uint8_t>((value & 0x7f) | 0x80));
    value >>= 7;
  }
  out.push_back(static_cast<std::uint8_t>(value));
}

void ProtoWriter::tag(Bytes& out, std::uint32_t field, std::uint32_t wire) {
  raw_varint(out, (static_cast<std::uint64_t>(field) << 3) | wire);
}

void ProtoWriter::varint(std::uint32_t field, std::uint64_t value) {
  tag(buffer_, field, kVarint);
  raw_varint(buffer_, value);
}

void ProtoWriter::bytes(std::uint32_t field, std::span<const std::uint8_t> value) {
  tag(buffer_, field, kLengthDelimited);
  raw_varint(buffer_, value.size());
  buffer_.insert(buffer_.end(), value.begin(), value.end());
}

void ProtoWriter::string(std::uint32_t field, std::string_view value) {
  bytes(field, std::span<const std::uint8_t>(
                    reinterpret_cast<const std::uint8_t*>(value.data()), value.size()));
}

void ProtoWriter::message(std::uint32_t field, const ProtoWriter& nested) {
  bytes(field, nested.data());
}

bool ProtoReader::read_varint(std::uint64_t& value) {
  value = 0;
  int shift = 0;
  while (pos_ < data_.size() && shift < 64) {
    std::uint8_t byte = data_[pos_++];
    value |= static_cast<std::uint64_t>(byte & 0x7f) << shift;
    if ((byte & 0x80) == 0) return true;
    shift += 7;
  }
  return false;
}

bool ProtoReader::next(ProtoField& field) {
  if (pos_ >= data_.size()) return false;
  std::uint64_t key = 0;
  if (!read_varint(key)) return false;
  field = ProtoField{};
  field.number = static_cast<std::uint32_t>(key >> 3);
  field.wire = static_cast<std::uint32_t>(key & 0x7);
  if (field.wire == kVarint) {
    return read_varint(field.varint);
  }
  if (field.wire == kLengthDelimited) {
    std::uint64_t length = 0;
    if (!read_varint(length) || pos_ + length > data_.size()) return false;
    field.bytes = data_.subspan(pos_, static_cast<std::size_t>(length));
    pos_ += static_cast<std::size_t>(length);
    return true;
  }
  if (field.wire == 1) return skip_bytes(8);
  if (field.wire == 5) return skip_bytes(4);
  return false;
}

bool ProtoReader::skip_bytes(std::size_t count) {
  if (pos_ + count > data_.size()) return false;
  pos_ += count;
  return true;
}

}  // namespace reflet
