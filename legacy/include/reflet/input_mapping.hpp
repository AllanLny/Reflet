#pragma once

#include <cstdint>

#include "reflet/feedback.hpp"

namespace reflet {

// Radial deadzone applied to both sticks. GameController axes are -1..1.
constexpr double kStickDeadzone = 0.08;

// Maps a -1..1 axis to the protocol's int16 range, rounding and clamping.
std::int16_t axis_to_int16(double value);

// Applies a radial deadzone to a stick pair, preserving direction and
// rescaling so the remaining travel still reaches the endpoints.
void apply_deadzone(double& x, double& y, double deadzone = kStickDeadzone);

// Merges `source` into `target`: buttons are OR-ed, triggers keep the stronger
// value, sticks keep the first contributor so two pads do not cancel out.
void merge_state(ControllerState& target, const ControllerState& source);

}  // namespace reflet
