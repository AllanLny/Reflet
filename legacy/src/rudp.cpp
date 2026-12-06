// SPDX-License-Identifier: AGPL-3.0-only
// Ported from chiaki-ng lib/src/remote/rudp.c (v1.10.1, commit 43728af).

#include "reflet/rudp.hpp"

#include <random>
#include <utility>

namespace reflet {

namespace {

std::uint16_t be16(std::span<const std::uint8_t> data) {
  return static_cast<std::uint16_t>((static_cast<std::uint16_t>(data[0]) << 8) | data[1]);
}

std::uint32_t be32(std::span<const std::uint8_t> data) {
  return (static_cast<std::uint32_t>(data[0]) << 24) |
         (static_cast<std::uint32_t>(data[1]) << 16) |
         (static_cast<std::uint32_t>(data[2]) << 8) | data[3];
}

bool matches_response(const RudpMessage& message, RudpPacketType type) {
  switch (type) {
    case RudpPacketType::InitResponse:
      return message.subtype == 0xD0;
    case RudpPacketType::CookieResponse:
      return message.subtype == 0xA0;
    case RudpPacketType::CtrlMessage:
      return (message.subtype & 0x0F) == 0x02 || (message.subtype & 0x0F) == 0x06;
    case RudpPacketType::Finish:
      return message.subtype == 0xC0;
    default:
      return false;
  }
}

bool is_supported_response(RudpPacketType type) {
  switch (type) {
    case RudpPacketType::InitResponse:
    case RudpPacketType::CookieResponse:
    case RudpPacketType::CtrlMessage:
    case RudpPacketType::Finish:
      return true;
    default:
      return false;
  }
}

}  // namespace

Result<Bytes> encode_rudp_message(const RudpMessage& message) {
  if (message.data.size() > 0x0FFF - kRudpHeaderSize) {
    return Error{ErrorCode::invalid_argument, "RUDP message exceeds its 12-bit length"};
  }

  Bytes out;
  out.reserve(kRudpHeaderSize + message.data.size());
  put_u16(out, static_cast<std::uint16_t>(0xC000u |
                                          (kRudpHeaderSize + message.data.size())));
  put_u32(out, kRudpConstant);
  put_u16(out, static_cast<std::uint16_t>(message.type));
  out.insert(out.end(), message.data.begin(), message.data.end());

  if (message.sub) {
    auto encoded = encode_rudp_message(*message.sub);
    if (!encoded) return encoded.error();
    out.insert(out.end(), encoded.value().begin(), encoded.value().end());
  }
  return out;
}

bool decode_rudp_message(std::span<const std::uint8_t> datagram, RudpMessage& message) {
  if (datagram.size() < kRudpHeaderSize) return false;

  const std::uint16_t field = be16(datagram);
  const std::uint16_t declared = static_cast<std::uint16_t>(field & 0x0FFF);
  if (declared < kRudpHeaderSize) return false;
  if (be32(datagram.subspan(2)) != kRudpConstant) return false;
  if (declared > datagram.size()) return false;

  const auto type = static_cast<RudpPacketType>(be16(datagram.subspan(6)));
  message.type = type;
  message.subtype = static_cast<std::uint8_t>(static_cast<std::uint16_t>(type) >> 8);

  message.data.assign(datagram.begin() + kRudpHeaderSize, datagram.begin() + declared);
  message.remote_counter = 0;
  if (message.data.size() >= 2) {
    message.remote_counter = static_cast<std::uint16_t>(be16(message.data) + 1);
  }

  message.sub.reset();
  const std::size_t remaining = datagram.size() - declared;
  if (remaining == 0) return true;
  if (remaining < kRudpHeaderSize) return false;

  auto nested = std::make_unique<RudpMessage>();
  if (!decode_rudp_message(datagram.subspan(declared), *nested)) return false;
  message.sub = std::move(nested);
  return true;
}

Result<bool> UdpSocketTransport::send(std::span<const std::uint8_t> data) {
  return socket_.send(data);
}

Result<Bytes> UdpSocketTransport::recv(std::chrono::milliseconds timeout) {
  return socket_.recv(timeout, kRudpDatagramSize);
}

Rudp::Rudp(RudpTransport& transport) : transport_(transport) {
  reset_counter_header();
}

void Rudp::reset_counter_header() {
  std::random_device device;
  counter_ = static_cast<std::uint16_t>(device() % 0x5E00u + 0x1FFu);
  header_ = device() + 0x8000u;
}

std::uint16_t Rudp::next_counter() {
  const std::uint16_t current = counter_;
  counter_ = counter_ >= 0xFFFF ? 0 : static_cast<std::uint16_t>(counter_ + 1);
  return current;
}

Result<bool> Rudp::send_init() {
  const std::uint16_t counter = next_counter();

  RudpMessage message;
  message.type = RudpPacketType::InitRequest;
  message.data.reserve(14);
  put_u16(message.data, counter);
  const std::uint8_t after_counter[6] = {0x0B, 0x01, 0x01, 0x00, 0x01, 0x00};
  message.data.insert(message.data.end(), after_counter, after_counter + 6);
  put_u32(message.data, header_);
  message.data.push_back(0x05);
  message.data.push_back(0x82);

  auto encoded = encode_rudp_message(message);
  if (!encoded) return encoded.error();
  return transport_.send(encoded.value());
}

Result<bool> Rudp::send_cookie(std::span<const std::uint8_t> response) {
  const std::uint16_t counter = next_counter();

  RudpMessage message;
  message.type = RudpPacketType::CookieRequest;
  message.data.reserve(14 + response.size());
  put_u16(message.data, counter);
  const std::uint8_t after_counter[6] = {0x0B, 0x01, 0x01, 0x00, 0x01, 0x00};
  message.data.insert(message.data.end(), after_counter, after_counter + 6);
  put_u32(message.data, header_);
  message.data.push_back(0x05);
  message.data.push_back(0x82);
  message.data.insert(message.data.end(), response.begin(), response.end());

  auto encoded = encode_rudp_message(message);
  if (!encoded) return encoded.error();
  return transport_.send(encoded.value());
}

Result<bool> Rudp::send_session_message(std::uint16_t remote_counter,
                                        std::span<const std::uint8_t> payload) {
  const std::uint16_t counter = next_counter();

  auto sub = std::make_unique<RudpMessage>();
  sub->type = RudpPacketType::CtrlMessage;
  put_u16(sub->data, counter);
  sub->data.insert(sub->data.end(), payload.begin(), payload.end());

  RudpMessage message;
  message.type = RudpPacketType::SessionMessage;
  put_u16(message.data, counter);
  put_u16(message.data, remote_counter);
  message.sub = std::move(sub);

  auto encoded = encode_rudp_message(message);
  if (!encoded) return encoded.error();
  return transport_.send(encoded.value());
}

Result<bool> Rudp::send_ctrl_message(std::span<const std::uint8_t> message) {
  const std::uint16_t counter = next_counter();

  RudpMessage rudp_message;
  rudp_message.type = RudpPacketType::CtrlMessage;
  put_u16(rudp_message.data, counter);
  rudp_message.data.insert(rudp_message.data.end(), message.begin(), message.end());

  auto encoded = encode_rudp_message(rudp_message);
  if (!encoded) return encoded.error();
  return transport_.send(encoded.value());
}

Result<bool> Rudp::send_switch_to_stream() {
  // CTRL frame with payload size 16, type 0x0D and 16 random bytes, as chiaki's
  // chiaki_rudp_send_switch_to_stream_connection_message.
  Bytes frame;
  put_u32(frame, 16);
  put_u16(frame, 0x0d);
  put_u16(frame, 0);
  std::random_device device;
  for (int i = 0; i < 16; i += 4) {
    std::uint32_t value = device();
    for (int j = 0; j < 4; ++j) {
      frame.push_back(static_cast<std::uint8_t>(value >> (8 * j)));
    }
  }
  return send_ctrl_message(frame);
}

Result<bool> Rudp::send_ack(std::uint16_t remote_counter) {
  RudpMessage message;
  message.type = RudpPacketType::Ack;
  put_u16(message.data, counter_);
  put_u16(message.data, remote_counter);
  message.data.push_back(0x00);
  message.data.push_back(0x92);

  auto encoded = encode_rudp_message(message);
  if (!encoded) return encoded.error();
  return transport_.send(encoded.value());
}

Result<bool> Rudp::send_raw(std::span<const std::uint8_t> message) {
  return transport_.send(message);
}

Result<RudpMessage> Rudp::recv(std::chrono::milliseconds timeout) {
  auto datagram = transport_.recv(timeout);
  if (!datagram) return datagram.error();

  RudpMessage message;
  if (!decode_rudp_message(datagram.value(), message)) {
    return Error{ErrorCode::protocol, "malformed RUDP message"};
  }
  return message;
}

Result<RudpMessage> Rudp::send_recv(std::span<const std::uint8_t> data,
                                    std::uint16_t remote_counter,
                                    RudpPacketType send_type, RudpPacketType recv_type,
                                    std::size_t min_data_size, std::size_t tries,
                                    std::chrono::milliseconds timeout) {
  if (!is_supported_response(recv_type)) {
    return Error{ErrorCode::invalid_argument, "unsupported RUDP response type"};
  }
  if (tries == 0) tries = 1;

  Error last{ErrorCode::io, "no RUDP response"};
  for (std::size_t attempt = 0; attempt < tries; ++attempt) {
    switch (send_type) {
      case RudpPacketType::InitRequest: {
        auto sent = send_init();
        if (!sent) return sent.error();
        break;
      }
      case RudpPacketType::CookieRequest: {
        auto sent = send_cookie(data);
        if (!sent) return sent.error();
        break;
      }
      case RudpPacketType::SessionMessage: {
        auto sent = send_session_message(remote_counter, data);
        if (!sent) return sent.error();
        break;
      }
      case RudpPacketType::Ack: {
        auto sent = send_ack(remote_counter);
        if (!sent) return sent.error();
        break;
      }
      default:
        return Error{ErrorCode::invalid_argument, "unsupported RUDP request type"};
    }

    auto received = recv(timeout);
    if (!received) {
      last = received.error();
      if (last.code == ErrorCode::io) continue;
      return last;
    }

    RudpMessage message = std::move(received.value());
    bool matched = false;
    while (true) {
      if (matches_response(message, recv_type)) {
        matched = true;
        break;
      }
      if (!message.sub) break;
      RudpMessage nested = std::move(*message.sub);
      message = std::move(nested);
    }

    if (!matched) {
      last = Error{ErrorCode::protocol, "unexpected RUDP message type"};
      continue;
    }
    if (message.data.size() < min_data_size) {
      last = Error{ErrorCode::protocol, "RUDP message payload too short"};
      continue;
    }
    return message;
  }
  return last;
}

}  // namespace reflet
