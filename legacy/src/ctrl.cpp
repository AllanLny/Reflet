#include "reflet/ctrl.hpp"

#include <algorithm>
#include <cctype>
#include <cstdlib>

namespace reflet {

Bytes encode_ctrl_header(const CtrlHeader& header) {
  Bytes out;
  put_u32(out, header.payload_size);
  put_u16(out, header.type);
  put_u16(out, header.reserved);
  return out;
}

bool decode_ctrl_header(std::span<const std::uint8_t> data, CtrlHeader& header) {
  if (data.size() < 8) return false;
  header.payload_size = (static_cast<std::uint32_t>(data[0]) << 24) |
                        (static_cast<std::uint32_t>(data[1]) << 16) |
                        (static_cast<std::uint32_t>(data[2]) << 8) | data[3];
  header.type = static_cast<std::uint16_t>((data[4] << 8) | data[5]);
  header.reserved = static_cast<std::uint16_t>((data[6] << 8) | data[7]);
  return true;
}

CtrlChannel::CtrlChannel(RpCrypt crypt) : crypt_(std::move(crypt)) {}

RudpCtrlLink::RudpCtrlLink(Rudp& rudp, RpCrypt crypt, std::uint64_t send_counter)
    : rudp_(rudp), crypt_(std::move(crypt)), send_counter_(send_counter), recv_counter_(1) {
  if (const char* offset = std::getenv("REFLET_CTRL_RECV_COUNTER")) {
    recv_counter_ = std::strtoull(offset, nullptr, 0);
  }
}

Result<bool> RudpCtrlLink::send(std::uint16_t type,
                                std::span<const std::uint8_t> payload) {
  Bytes encrypted;
  if (!payload.empty()) encrypted = crypt_.encrypt(send_counter_++, payload);
  CtrlHeader header;
  header.payload_size = static_cast<std::uint32_t>(encrypted.size());
  header.type = type;
  Bytes frame = encode_ctrl_header(header);
  frame.insert(frame.end(), encrypted.begin(), encrypted.end());
  return rudp_.send_ctrl_message(frame);
}

Result<CtrlLink::Message> RudpCtrlLink::recv(std::chrono::milliseconds timeout) {
  // Hot path of a live session: logging here costs a file write per message,
  // so it stays behind the same env gate as the other traces.
  static const bool trace = std::getenv("REFLET_CTRL_TRACE") != nullptr;
  const auto deadline = std::chrono::steady_clock::now() + timeout;
  bool probed = false;
  while (true) {
    // Like chiaki, accumulate CTRL frame bytes and dispatch every complete frame
    // (a datagram may carry more than one, and frames may span datagrams).
    while (recv_buf_.size() >= 8) {
      CtrlHeader header;
      if (!decode_ctrl_header(
              std::span<const std::uint8_t>(recv_buf_).subspan(0, 8), header)) {
        recv_buf_.clear();
        break;
      }
      const std::size_t frame_size = 8 + header.payload_size;
      if (recv_buf_.size() < frame_size) break;

      Message result;
      result.type = header.type;
      if (header.payload_size > 0) {
        result.payload =
            crypt_.decrypt(recv_counter_++,
                           std::span<const std::uint8_t>(recv_buf_)
                               .subspan(8, header.payload_size));
      }
      recv_buf_.erase(recv_buf_.begin(),
                      recv_buf_.begin() + static_cast<std::ptrdiff_t>(frame_size));

      if (trace) {
        std::fprintf(stderr, "ctrl RUDP: type=0x%x payload=%u", header.type,
                     header.payload_size);
        if (!result.payload.empty()) {
          std::fprintf(stderr, " first=%u", static_cast<unsigned>(result.payload[0]));
        }
        std::fprintf(stderr, "\n");
      }
      return result;
    }

    const auto left = std::chrono::duration_cast<std::chrono::milliseconds>(
        deadline - std::chrono::steady_clock::now());
    if (left.count() <= 0) {
      // A 0 ms caller must still see frames that are already buffered, then get
      // exactly one non-blocking probe before reporting "nothing pending".
      if (probed) break;
      probed = true;
    }

    auto received = rudp_.recv(left.count() > 0 ? left : std::chrono::milliseconds(0));
    if (!received) {
      if (probed) break;
      return received.error();
    }
    const RudpMessage& message = received.value();

    bool finished = false;
    for (const RudpMessage* raw = &message; raw != nullptr; raw = raw->sub.get()) {
      if (trace) {
        std::fprintf(stderr,
                     "ctrl RUDP raw type=0x%04x subtype=0x%02x data=%lu sub=%d\n",
                     static_cast<unsigned>(raw->type),
                     static_cast<unsigned>(raw->subtype),
                     (unsigned long)raw->data.size(), raw->sub ? 1 : 0);
      }
      if (raw->type == RudpPacketType::Finish ||
          (raw->subtype == 0xc0 && raw->type == RudpPacketType::Finish)) {
        finished = true;
        continue;
      }
      // chiaki also accepts CTRL frames carried by 0x12/0x26/0x36 packets.
      if (raw->type != RudpPacketType::CtrlMessage && raw->subtype != 0x12 &&
          raw->subtype != 0x26 && raw->subtype != 0x36) {
        continue;
      }

      auto acked = rudp_.send_ack(raw->remote_counter);
      if (!acked) return acked.error();

      // subtype 0x02: 2-byte counter before the frame; 0x12: 8; 0x26: 6.
      std::size_t offset = 2;
      if (raw->subtype == 0x12) {
        offset = 8;
      } else if (raw->subtype == 0x26) {
        offset = 6;
      }
      if (raw->data.size() <= offset) continue;
      recv_buf_.insert(recv_buf_.end(), raw->data.begin() + offset, raw->data.end());
    }
    if (finished) {
      return Error{ErrorCode::io, "the console closed the PSN CTRL channel (FINISH)"};
    }
  }
  return Error{ErrorCode::io, "ctrl RUDP receive timed out"};
}

Result<bool> CtrlChannel::connect(std::string_view host, std::uint16_t port,
                                  std::chrono::milliseconds timeout) {
  return tcp_.connect(host, port, timeout);
}

Result<bool> CtrlChannel::send_raw(std::span<const std::uint8_t> data) {
  return tcp_.send_all(data);
}

Result<Bytes> CtrlChannel::recv_http_head(std::chrono::milliseconds timeout) {
  auto head = tcp_.recv_head(timeout);
  if (!head) return head.error();
  Bytes data = std::move(head.value());
  const std::string_view view(reinterpret_cast<const char*>(data.data()), data.size());
  const std::size_t end = view.find("\r\n\r\n");
  if (end == std::string_view::npos) {
    return Error{ErrorCode::protocol, "ctrl HTTP header incomplete"};
  }
  const std::size_t header_size = end + 4;
  if (header_size < data.size()) {
    pending_.assign(data.begin() + static_cast<std::ptrdiff_t>(header_size), data.end());
  }
  data.resize(header_size);
  return data;
}

Result<Bytes> CtrlChannel::read_exact(std::size_t count,
                                      std::chrono::milliseconds timeout) {
  Bytes out;
  if (!pending_.empty()) {
    const std::size_t take = std::min(count, pending_.size());
    out.insert(out.end(), pending_.begin(), pending_.begin() + static_cast<std::ptrdiff_t>(take));
    pending_.erase(pending_.begin(), pending_.begin() + static_cast<std::ptrdiff_t>(take));
  }
  if (out.size() < count) {
    auto rest = tcp_.recv_exact(count - out.size(), timeout);
    if (!rest) return rest.error();
    out.insert(out.end(), rest.value().begin(), rest.value().end());
  }
  return out;
}

Result<bool> CtrlChannel::send(std::uint16_t type, std::span<const std::uint8_t> payload) {
  Bytes encrypted;
  if (!payload.empty()) encrypted = crypt_.encrypt(send_counter_++, payload);
  CtrlHeader header;
  header.payload_size = static_cast<std::uint32_t>(encrypted.size());
  header.type = type;
  Bytes frame = encode_ctrl_header(header);
  frame.insert(frame.end(), encrypted.begin(), encrypted.end());
  return tcp_.send_all(frame);
}

Result<CtrlChannel::Message> CtrlChannel::recv(std::chrono::milliseconds timeout) {
  auto head = read_exact(8, timeout);
  if (!head) return head.error();

  CtrlHeader header;
  if (!decode_ctrl_header(head.value(), header)) {
    return Error{ErrorCode::protocol, "malformed ctrl header"};
  }
  if (header.payload_size > 64 * 1024) {
    return Error{ErrorCode::protocol, "ctrl payload too large"};
  }

  Message message;
  message.type = header.type;
  if (header.payload_size > 0) {
    auto body = read_exact(header.payload_size, timeout);
    if (!body) return body.error();
    message.payload = crypt_.decrypt(recv_counter_++, body.value());
  }
  return message;
}

bool parse_session_id(std::span<const std::uint8_t> payload, std::string& session_id) {
  if (payload.size() < 2) return false;
  if (payload[0] != 0x4a) return false;
  std::span<const std::uint8_t> id = payload.subspan(1);
  if (id.size() < 24) return false;
  for (std::uint8_t byte : id) {
    if (!std::isalnum(static_cast<unsigned char>(byte))) return false;
  }
  session_id.assign(reinterpret_cast<const char*>(id.data()), id.size());
  return true;
}

}  // namespace reflet
