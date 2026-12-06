#include "reflet/input_mapping.hpp"

#include <algorithm>
#include <cmath>

namespace reflet {

std::int16_t axis_to_int16(double value) {
  const double clamped = std::clamp(value, -1.0, 1.0);
  const double scaled = clamped * 32767.0;
  return static_cast<std::int16_t>(scaled >= 0.0 ? scaled + 0.5 : scaled - 0.5);
}

void apply_deadzone(double& x, double& y, double deadzone) {
  const double magnitude = std::sqrt(x * x + y * y);
  if (magnitude <= deadzone) {
    x = 0.0;
    y = 0.0;
    return;
  }
  const double rescaled = std::min(1.0, (magnitude - deadzone) / (1.0 - deadzone));
  const double factor = rescaled / magnitude;
  x *= factor;
  y *= factor;
}

void merge_state(ControllerState& target, const ControllerState& source) {
  target.buttons |= source.buttons;
  if (target.left_x == 0 && target.left_y == 0) {
    target.left_x = source.left_x;
    target.left_y = source.left_y;
  }
  if (target.right_x == 0 && target.right_y == 0) {
    target.right_x = source.right_x;
    target.right_y = source.right_y;
  }
  target.l2 = std::max(target.l2, source.l2);
  target.r2 = std::max(target.r2, source.r2);
  if (target.l2 > 0) target.buttons |= kL2;
  if (target.r2 > 0) target.buttons |= kR2;
}

}  // namespace reflet
