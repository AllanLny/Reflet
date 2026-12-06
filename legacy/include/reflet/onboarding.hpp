#pragma once

#include <cstdint>
#include <string>

#include "reflet/result.hpp"

namespace reflet {

enum class OnboardingStep {
  welcome,
  console,
  psn,
  quality,
  done,
};

struct OnboardingState {
  OnboardingStep step{OnboardingStep::welcome};
  bool console_selected{false};
  bool psn_connected{false};
  int preset{0};
  bool hdr{true};
};

struct QualityPreset {
  const char* name;
  const char* summary;
  std::uint32_t width;
  std::uint32_t height;
  std::uint32_t fps;
  std::uint32_t bitrate_kbps;
  bool hdr;
};

QualityPreset quality_preset(int index);

Result<void> onboarding_can_advance(const OnboardingState& state);
OnboardingStep onboarding_next(const OnboardingState& state);
OnboardingStep onboarding_previous(const OnboardingState& state);
const char* onboarding_step_title(OnboardingStep step);
const char* onboarding_step_caption(OnboardingStep step);

}  // namespace reflet
