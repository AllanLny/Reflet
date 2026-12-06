#include "reflet/messages.hpp"

#include "reflet/protobuf.hpp"

namespace reflet {

namespace {

ProtoWriter encode_bang_payload(const BangMessage& message) {
  ProtoWriter inner;
  inner.uint32(1, message.server_version);
  inner.uint32(2, message.token);
  inner.boolean(3, message.encrypted_key_accepted);
  inner.boolean(4, message.version_accepted);
  inner.string(5, message.session_key);
  if (!message.ecdh_pub_key.empty()) inner.bytes(8, message.ecdh_pub_key);
  if (!message.ecdh_sig.empty()) inner.bytes(9, message.ecdh_sig);
  return inner;
}

bool payload_of(std::span<const std::uint8_t> takion_message, std::uint32_t wanted_type,
                std::uint32_t wanted_field, std::span<const std::uint8_t>& payload) {
  ProtoReader reader(takion_message);
  ProtoField field;
  std::uint32_t type = 0xffffffffu;
  bool have_type = false;
  while (reader.next(field)) {
    if (field.number == 1 && field.wire == 0) {
      type = static_cast<std::uint32_t>(field.varint);
      have_type = true;
    } else if (field.number == wanted_field && field.wire == 2) {
      payload = field.bytes;
    }
  }
  return have_type && type == wanted_type && !payload.empty();
}

}  // namespace

Bytes encode_big(const BigMessage& message) {
  ProtoWriter inner;
  inner.uint32(1, message.client_version);
  inner.string(2, message.session_key);
  inner.string(3, message.launch_spec_base64);
  if (!message.encrypted_key.empty()) inner.bytes(4, message.encrypted_key);
  if (!message.ecdh_pub_key.empty()) inner.bytes(5, message.ecdh_pub_key);
  if (!message.ecdh_sig.empty()) inner.bytes(6, message.ecdh_sig);

  ProtoWriter outer;
  outer.uint32(1, kPayloadBig);
  outer.message(2, inner);
  return outer.data();
}

bool decode_bang(std::span<const std::uint8_t> takion_message, BangMessage& message) {
  std::span<const std::uint8_t> payload;
  if (!payload_of(takion_message, kPayloadBang, 3, payload)) return false;

  ProtoReader reader(payload);
  ProtoField field;
  while (reader.next(field)) {
    switch (field.number) {
      case 1:
        message.server_version = static_cast<std::uint32_t>(field.varint);
        break;
      case 2:
        message.token = static_cast<std::uint32_t>(field.varint);
        break;
      case 3:
        message.encrypted_key_accepted = field.varint != 0;
        break;
      case 4:
        message.version_accepted = field.varint != 0;
        break;
      case 5:
        message.session_key.assign(reinterpret_cast<const char*>(field.bytes.data()),
                                   field.bytes.size());
        break;
      case 8:
        message.ecdh_pub_key.assign(field.bytes.begin(), field.bytes.end());
        break;
      case 9:
        message.ecdh_sig.assign(field.bytes.begin(), field.bytes.end());
        break;
      default:
        break;
    }
  }
  return message.version_accepted;
}

Bytes encode_takion_protocol_request(std::span<const std::uint32_t> versions) {
  ProtoWriter inner;
  for (std::uint32_t version : versions) inner.uint32(1, version);

  ProtoWriter outer;
  outer.uint32(1, kPayloadTakionProtocolRequest);
  outer.message(31, inner);
  return outer.data();
}

bool decode_takion_protocol_ack(std::span<const std::uint8_t> takion_message,
                                std::uint32_t& version) {
  std::span<const std::uint8_t> payload;
  if (!payload_of(takion_message, kPayloadTakionProtocolRequestAck, 32, payload)) {
    return false;
  }
  ProtoReader reader(payload);
  ProtoField field;
  while (reader.next(field)) {
    if (field.number == 1 && field.wire == 0) {
      version = static_cast<std::uint32_t>(field.varint);
      return true;
    }
  }
  return false;
}

Bytes encode_disconnect(const std::string& reason) {
  ProtoWriter inner;
  inner.string(1, reason);

  ProtoWriter outer;
  outer.uint32(1, kPayloadDisconnect);
  outer.message(10, inner);
  return outer.data();
}

Bytes encode_stream_info(const StreamInfo& info) {
  ProtoWriter inner;
  for (const Resolution& resolution : info.resolutions) {
    ProtoWriter entry;
    entry.uint32(1, resolution.width);
    entry.uint32(2, resolution.height);
    if (!resolution.video_header.empty()) entry.bytes(3, resolution.video_header);
    inner.message(1, entry);
  }
  if (!info.audio_header.empty()) inner.bytes(2, info.audio_header);
  if (info.congestion_control_interval) {
    inner.uint32(6, info.congestion_control_interval);
  }

  ProtoWriter outer;
  outer.uint32(1, kPayloadStreamInfo);
  outer.message(15, inner);
  return outer.data();
}

bool decode_stream_info(std::span<const std::uint8_t> takion_message, StreamInfo& info) {
  std::span<const std::uint8_t> payload;
  if (!payload_of(takion_message, kPayloadStreamInfo, 15, payload)) return false;

  ProtoReader reader(payload);
  ProtoField field;
  while (reader.next(field)) {
    if (field.number == 1 && field.wire == 2) {
      Resolution resolution;
      ProtoReader entry(field.bytes);
      ProtoField inner;
      while (entry.next(inner)) {
        if (inner.number == 1) resolution.width = static_cast<std::uint32_t>(inner.varint);
        if (inner.number == 2) resolution.height = static_cast<std::uint32_t>(inner.varint);
        if (inner.number == 3) {
          resolution.video_header.assign(inner.bytes.begin(), inner.bytes.end());
        }
      }
      info.resolutions.push_back(std::move(resolution));
    } else if (field.number == 2 && field.wire == 2) {
      info.audio_header.assign(field.bytes.begin(), field.bytes.end());
    } else if (field.number == 6 && field.wire == 0) {
      info.congestion_control_interval = static_cast<std::uint32_t>(field.varint);
    }
  }
  return !info.resolutions.empty();
}

Bytes encode_fps_change(std::uint32_t fps) {
  ProtoWriter inner;
  inner.uint32(1, fps);
  ProtoWriter outer;
  outer.uint32(1, kPayloadFpsChange);
  outer.message(21, inner);
  return outer.data();
}

Bytes encode_controller_connection(std::uint32_t controller_id, bool connected,
                                   std::uint32_t controller_type) {
  ProtoWriter inner;
  // chiaki omits controller_id entirely (has_controller_id = false); an
  // explicit 0 can make the console ignore the pad.
  if (controller_id != 0) inner.uint32(1, controller_id);
  inner.boolean(2, connected);
  inner.uint32(3, controller_type);

  ProtoWriter outer;
  outer.uint32(1, 21);
  outer.message(22, inner);
  return outer.data();
}

Bytes encode_type_only(std::uint32_t message_type) {
  ProtoWriter outer;
  outer.uint32(1, message_type);
  return outer.data();
}

}  // namespace reflet
