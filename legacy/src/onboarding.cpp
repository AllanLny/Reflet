#include "reflet/onboarding.hpp"

#include <array>

namespace reflet {

namespace {

constexpr std::array<QualityPreset, 3> kPresets = {{
    {"Balanced", "1080p · 60 fps · 25 Mbit/s · HDR", 1920, 1080, 60, 25000, true},
    {"Performance", "1080p · 60 fps · 50 Mbit/s · HDR", 1920, 1080, 60, 50000, true},
    {"Data saver", "720p · 60 fps · 15 Mbit/s", 1280, 720, 60, 15000, false},
}};

}  // namespace

QualityPreset quality_preset(int index) {
  if (index < 0 || index >= static_cast<int>(kPresets.size())) return kPresets[0];
  return kPresets[static_cast<std::size_t>(index)];
}

Result<void> onboarding_can_advance(const OnboardingState& state) {
  switch (state.step) {
    case OnboardingStep::welcome:
      return Result<void>{};
    case OnboardingStep::console:
      if (!state.console_selected) {
        return Error{ErrorCode::invalid_argument,
                     "Select a console to continue."};
      }
      return Result<void>{};
    case OnboardingStep::psn:
      if (!state.psn_connected) {
        return Error{ErrorCode::invalid_argument,
                     "Connect your PSN account to continue."};
      }
      return Result<void>{};
    case OnboardingStep::quality:
    case OnboardingStep::done:
      return Result<void>{};
  }
  return Result<void>{};
}

OnboardingStep onboarding_next(const OnboardingState& state) {
  switch (state.step) {
    case OnboardingStep::welcome:
      return OnboardingStep::console;
    case OnboardingStep::console:
      return OnboardingStep::psn;
    case OnboardingStep::psn:
      return OnboardingStep::quality;
    case OnboardingStep::quality:
    case OnboardingStep::done:
      return OnboardingStep::done;
  }
  return OnboardingStep::done;
}

OnboardingStep onboarding_previous(const OnboardingState& state) {
  switch (state.step) {
    case OnboardingStep::welcome:
      return OnboardingStep::welcome;
    case OnboardingStep::console:
      return OnboardingStep::welcome;
    case OnboardingStep::psn:
      return OnboardingStep::console;
    case OnboardingStep::quality:
      return OnboardingStep::psn;
    case OnboardingStep::done:
      return OnboardingStep::quality;
  }
  return OnboardingStep::welcome;
}

const char* onboarding_step_title(OnboardingStep step) {
  switch (step) {
    case OnboardingStep::welcome:
      return "Welcome";
    case OnboardingStep::console:
      return "Your console";
    case OnboardingStep::psn:
      return "PSN account";
    case OnboardingStep::quality:
      return "Stream quality";
    case OnboardingStep::done:
      return "Ready to play";
  }
  return "";
}

const char* onboarding_step_caption(OnboardingStep step) {
  switch (step) {
    case OnboardingStep::welcome:
      return "Three minutes to set up your PS5.";
    case OnboardingStep::console:
      return "Automatic discovery on your local network.";
    case OnboardingStep::psn:
      return "Sony requires a PSN account to allow pairing.";
    case OnboardingStep::quality:
      return "Pick the quality that fits your network.";
    case OnboardingStep::done:
      return "Everything is ready. Start your session.";
  }
  return "";
}

}  // namespace reflet
