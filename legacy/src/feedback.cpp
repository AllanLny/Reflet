#include "reflet/feedback.hpp"

#include <cmath>

namespace reflet {

namespace {

constexpr float kGyroMin = -30.0f;
constexpr float kGyroMax = 30.0f;
constexpr float kAccelMin = -5.0f;
constexpr float kAccelMax = 5.0f;

std::uint16_t gyro_u16(float value) {
  float clamped = value < kGyroMin ? kGyroMin : (value > kGyroMax ? kGyroMax : value);
  return static_cast<std::uint16_t>(0xffffu * (clamped - kGyroMin) / (kGyroMax - kGyroMin));
}

std::uint16_t accel_u16(float value) {
  float clamped = value < kAccelMin ? kAccelMin : (value > kAccelMax ? kAccelMax : value);
  return static_cast<std::uint16_t>(0xffffu * (clamped - kAccelMin) / (kAccelMax - kAccelMin));
}

std::uint32_t compress_quat(const float q[4]) {
  std::size_t largest = 0;
  for (std::size_t i = 1; i < 4; ++i) {
    if (std::fabs(q[i]) > std::fabs(q[largest])) largest = i;
  }
  std::uint32_t result = (q[largest] < 0.0f ? 1u : 0u) | (static_cast<std::uint32_t>(largest) << 1);
  const float k = 0.70710678f;
  for (std::size_t i = 0; i < 3; ++i) {
    std::size_t index = i < largest ? i : i + 1;
    float value = q[index];
    if (value < -k) value = -k;
    if (value > k) value = k;
    value += k;
    value *= static_cast<float>(0x1ff) / (2.0f * k);
    result |= static_cast<std::uint32_t>(value) << (3 + i * 9);
  }
  return result;
}

std::uint8_t digital_button_code(std::uint32_t button) {
  switch (button) {
    case kCross: return 0x88;
    case kMoon: return 0x89;
    case kBox: return 0x8a;
    case kPyramid: return 0x8b;
    case kDpadLeft: return 0x82;
    case kDpadRight: return 0x83;
    case kDpadUp: return 0x80;
    case kDpadDown: return 0x81;
    case kL1: return 0x84;
    case kR1: return 0x85;
    default: return 0;
  }
}

std::uint8_t stateful_code(std::uint32_t button, bool pressed) {
  switch (button) {
    case kL3: return pressed ? 0xaf : 0x8f;
    case kR3: return pressed ? 0xb0 : 0x90;
    case kOptions: return pressed ? 0xac : 0x8c;
    case kShare: return pressed ? 0xad : 0x8d;
    case kTouchpad: return pressed ? 0xb1 : 0x91;
    case kPs: return pressed ? 0xae : 0x8e;
    default: return 0;
  }
}

HistoryEvent make_event(std::uint8_t code, std::uint8_t state, bool with_state) {
  HistoryEvent event;
  event.buf[0] = 0x80;
  event.buf[1] = code;
  event.len = 2;
  if (with_state) {
    event.buf[2] = state;
    event.len = 3;
  }
  return event;
}

}  // namespace

Bytes encode_feedback_state(const ControllerState& state) {
  Bytes out(0x1c, 0);
  out[0] = 0xa0;

  auto put_gyro = [&](std::size_t offset, float value) {
    std::uint16_t encoded = gyro_u16(value);
    out[offset] = static_cast<std::uint8_t>(encoded);
    out[offset + 1] = static_cast<std::uint8_t>(encoded >> 8);
  };
  auto put_accel = [&](std::size_t offset, float value) {
    std::uint16_t encoded = accel_u16(value);
    out[offset] = static_cast<std::uint8_t>(encoded);
    out[offset + 1] = static_cast<std::uint8_t>(encoded >> 8);
  };

  put_gyro(0x1, 0.0f);
  put_gyro(0x3, 0.0f);
  put_gyro(0x5, 0.0f);
  put_accel(0x7, 0.0f);
  put_accel(0x9, 0.0f);
  put_accel(0xb, 0.0f);

  const float identity[4] = {0.0f, 0.0f, 0.0f, 1.0f};
  std::uint32_t quat = compress_quat(identity);
  out[0x0d] = static_cast<std::uint8_t>(quat);
  out[0x0e] = static_cast<std::uint8_t>(quat >> 8);
  out[0x0f] = static_cast<std::uint8_t>(quat >> 16);
  out[0x10] = static_cast<std::uint8_t>(quat >> 24);

  auto put_stick = [&](std::size_t offset, std::int16_t value) {
    out[offset] = static_cast<std::uint8_t>(static_cast<std::uint16_t>(value) >> 8);
    out[offset + 1] = static_cast<std::uint8_t>(value);
  };
  put_stick(0x11, state.left_x);
  put_stick(0x13, state.left_y);
  put_stick(0x15, state.right_x);
  put_stick(0x17, state.right_y);

  out[0x19] = 0;
  out[0x1a] = 0;
  out[0x1b] = 1;
  return out;
}

std::vector<HistoryEvent> diff_buttons(const ControllerState& previous,
                                       const ControllerState& current) {
  std::vector<HistoryEvent> events;
  const std::uint32_t buttons =
      kCross | kMoon | kBox | kPyramid | kDpadLeft | kDpadRight | kDpadUp | kDpadDown | kL1 |
      kR1 | kL3 | kR3 | kOptions | kShare | kTouchpad | kPs;

  // chiaki's order: every release first, then every press. A button that is
  // released and another pressed in the same frame must never stay stuck.
  for (int pass = 0; pass < 2; ++pass) {
    const bool pressed_pass = pass == 1;
    for (std::uint32_t bit = 1; bit != 0; bit <<= 1) {
      if ((buttons & bit) == 0) continue;
      const bool was = (previous.buttons & bit) != 0;
      const bool now = (current.buttons & bit) != 0;
      if (was == now || now != pressed_pass) continue;

      const std::uint8_t digital = digital_button_code(bit);
      if (digital != 0) {
        // 3 bytes: 0x80, code, state (0xff press / 0x00 release).
        events.push_back(make_event(digital, now ? 0xff : 0x00, true));
        continue;
      }
      const std::uint8_t stateful = stateful_code(bit, now);
      if (stateful != 0) events.push_back(make_event(stateful, 0, false));
    }
  }

  if (previous.l2 != current.l2) {
    events.push_back(make_event(0x86, current.l2, true));
  }
  if (previous.r2 != current.r2) {
    events.push_back(make_event(0x87, current.r2, true));
  }
  return events;
}

}  // namespace reflet
