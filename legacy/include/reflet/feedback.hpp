#pragma once

#include <cstdint>
#include <span>
#include <vector>

#include "reflet/bytes.hpp"

namespace reflet {

enum ControllerButton : std::uint32_t {
  kCross = 1u << 0,
  kMoon = 1u << 1,
  kBox = 1u << 2,
  kPyramid = 1u << 3,
  kDpadLeft = 1u << 4,
  kDpadRight = 1u << 5,
  kDpadUp = 1u << 6,
  kDpadDown = 1u << 7,
  kL1 = 1u << 8,
  kR1 = 1u << 9,
  kL3 = 1u << 10,
  kR3 = 1u << 11,
  kOptions = 1u << 12,
  kShare = 1u << 13,
  kTouchpad = 1u << 14,
  kPs = 1u << 15,
  kL2 = 1u << 16,
  kR2 = 1u << 17,
};

struct ControllerState {
  std::uint32_t buttons{0};
  std::int16_t left_x{0};
  std::int16_t left_y{0};
  std::int16_t right_x{0};
  std::int16_t right_y{0};
  std::uint8_t l2{0};
  std::uint8_t r2{0};
};

// v12 layout: 0x1c bytes, gyro/accel at rest, identity quaternion, sticks BE.
Bytes encode_feedback_state(const ControllerState& state);

struct HistoryEvent {
  std::uint8_t buf[5]{};
  std::size_t len{0};
};

std::vector<HistoryEvent> diff_buttons(const ControllerState& previous,
                                       const ControllerState& current);

}  // namespace reflet
