#include "reflet/input.hpp"

#if defined(__APPLE__)
#import <GameController/GameController.h>
#import <IOKit/hid/IOHIDKeys.h>
#import <IOKit/hid/IOHIDManager.h>
#import <IOKit/hid/IOHIDUsageTables.h>

#include <string>
#include <vector>

#include "reflet/input_mapping.hpp"
#endif

namespace reflet {

namespace {

struct InputState {
  bool started{false};
};

#if defined(__APPLE__)
// GameController reports no devices for some USB/Bluetooth DualSense setups on
// macOS, so the pad is read straight from HID. Report callbacks and poll() both
// run on the main run loop, so the state needs no locking.
struct HidState {
  IOHIDManagerRef manager{nullptr};
  ControllerState state;
  std::string name;
  bool present{false};
};

void hid_report(void* context, IOReturn, void*, IOHIDReportType, std::uint32_t report_id,
                std::uint8_t* report, CFIndex length) {
  auto* hid = static_cast<HidState*>(context);
  if (hid == nullptr || report == nullptr || length < 12) return;

  const std::uint32_t id = report[0] != 0 ? report[0] : report_id;
  // USB reports (0x01) put the sticks right after the id, Bluetooth (0x31)
  // inserts one extra byte.
  const std::size_t base = id == 0x31 ? 2 : 1;
  if (static_cast<std::size_t>(length) < base + 10) return;
  const std::uint8_t* p = report + base;

  ControllerState state;
  double lx = (static_cast<int>(p[0]) - 128) / 128.0;
  double ly = (static_cast<int>(p[1]) - 128) / 128.0;
  double rx = (static_cast<int>(p[2]) - 128) / 128.0;
  double ry = (static_cast<int>(p[3]) - 128) / 128.0;
  apply_deadzone(lx, ly);
  apply_deadzone(rx, ry);
  state.left_x = axis_to_int16(lx);
  state.left_y = axis_to_int16(ly);
  state.right_x = axis_to_int16(rx);
  state.right_y = axis_to_int16(ry);
  state.l2 = p[4];
  state.r2 = p[5];

  const std::uint8_t b0 = p[7];
  const std::uint8_t b1 = p[8];
  const std::uint8_t b2 = p[9];

  switch (b0 & 0x0f) {
    case 0: state.buttons |= kDpadUp; break;
    case 1: state.buttons |= kDpadUp | kDpadRight; break;
    case 2: state.buttons |= kDpadRight; break;
    case 3: state.buttons |= kDpadDown | kDpadRight; break;
    case 4: state.buttons |= kDpadDown; break;
    case 5: state.buttons |= kDpadDown | kDpadLeft; break;
    case 6: state.buttons |= kDpadLeft; break;
    case 7: state.buttons |= kDpadUp | kDpadLeft; break;
    default: break;
  }
  if (b0 & 0x10) state.buttons |= kBox;
  if (b0 & 0x20) state.buttons |= kCross;
  if (b0 & 0x40) state.buttons |= kMoon;
  if (b0 & 0x80) state.buttons |= kPyramid;

  if (b1 & 0x01) state.buttons |= kL1;
  if (b1 & 0x02) state.buttons |= kR1;
  if (b1 & 0x04) state.buttons |= kL2;
  if (b1 & 0x08) state.buttons |= kR2;
  if (b1 & 0x10) state.buttons |= kShare;
  if (b1 & 0x20) state.buttons |= kOptions;
  if (b1 & 0x40) state.buttons |= kL3;
  if (b1 & 0x80) state.buttons |= kR3;

  if (b2 & 0x01) state.buttons |= kPs;
  if (b2 & 0x02) state.buttons |= kTouchpad;

  if (state.l2 > 0) state.buttons |= kL2;
  if (state.r2 > 0) state.buttons |= kR2;

  hid->state = state;
  hid->present = true;
}

void hid_device_added(void* context, IOReturn, void*, IOHIDDeviceRef device) {
  auto* hid = static_cast<HidState*>(context);
  if (hid == nullptr || device == nullptr || !hid->name.empty()) return;
  CFTypeRef product = IOHIDDeviceGetProperty(device, CFSTR(kIOHIDProductKey));
  if (product != nullptr && CFGetTypeID(product) == CFStringGetTypeID()) {
    char buffer[128] = {};
    if (CFStringGetCString(static_cast<CFStringRef>(product), buffer, sizeof(buffer),
                           kCFStringEncodingUTF8)) {
      hid->name = buffer;
    }
  }
}

bool pressed(GCControllerButtonInput* button) {
  return button != nil && button.isPressed;
}

bool read_extended(GCExtendedGamepad* pad, ControllerState& state) {
  if (pad == nil) return false;

  if (pressed(pad.buttonA)) state.buttons |= kCross;
  if (pressed(pad.buttonB)) state.buttons |= kMoon;
  if (pressed(pad.buttonX)) state.buttons |= kBox;
  if (pressed(pad.buttonY)) state.buttons |= kPyramid;
  if (pressed(pad.dpad.left)) state.buttons |= kDpadLeft;
  if (pressed(pad.dpad.right)) state.buttons |= kDpadRight;
  if (pressed(pad.dpad.up)) state.buttons |= kDpadUp;
  if (pressed(pad.dpad.down)) state.buttons |= kDpadDown;
  if (pressed(pad.leftShoulder)) state.buttons |= kL1;
  if (pressed(pad.rightShoulder)) state.buttons |= kR1;
  if (pressed(pad.leftThumbstickButton)) state.buttons |= kL3;
  if (pressed(pad.rightThumbstickButton)) state.buttons |= kR3;
  if (pressed(pad.buttonMenu)) state.buttons |= kOptions;
  if (pressed(pad.buttonOptions)) state.buttons |= kShare;
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
  if ([pad respondsToSelector:@selector(buttonHome)] && pressed(pad.buttonHome)) {
    state.buttons |= kPs;
  }
#pragma clang diagnostic pop

  if (pad.leftThumbstick != nil) {
    double x = pad.leftThumbstick.xAxis.value;
    double y = pad.leftThumbstick.yAxis.value;
    apply_deadzone(x, y);
    state.left_x = axis_to_int16(x);
    state.left_y = axis_to_int16(y);
  }
  if (pad.rightThumbstick != nil) {
    double x = pad.rightThumbstick.xAxis.value;
    double y = pad.rightThumbstick.yAxis.value;
    apply_deadzone(x, y);
    state.right_x = axis_to_int16(x);
    state.right_y = axis_to_int16(y);
  }
  if (pad.leftTrigger != nil) {
    state.l2 = static_cast<std::uint8_t>(pad.leftTrigger.value * 255.0f);
  }
  if (pad.rightTrigger != nil) {
    state.r2 = static_cast<std::uint8_t>(pad.rightTrigger.value * 255.0f);
  }
  if (state.l2 > 0) state.buttons |= kL2;
  if (state.r2 > 0) state.buttons |= kR2;
  return true;
}

// Basic pads expose the diamond, shoulders and d-pad but no sticks/triggers.
bool read_basic(GCGamepad* pad, ControllerState& state) {
  if (pad == nil) return false;
  if (pressed(pad.buttonA)) state.buttons |= kCross;
  if (pressed(pad.buttonB)) state.buttons |= kMoon;
  if (pressed(pad.buttonX)) state.buttons |= kBox;
  if (pressed(pad.buttonY)) state.buttons |= kPyramid;
  if (pressed(pad.dpad.left)) state.buttons |= kDpadLeft;
  if (pressed(pad.dpad.right)) state.buttons |= kDpadRight;
  if (pressed(pad.dpad.up)) state.buttons |= kDpadUp;
  if (pressed(pad.dpad.down)) state.buttons |= kDpadDown;
  if (pressed(pad.leftShoulder)) state.buttons |= kL1;
  if (pressed(pad.rightShoulder)) state.buttons |= kR1;
  return true;
}

// Siri Remote style pads: diamond + d-pad only.
bool read_micro(GCMicroGamepad* pad, ControllerState& state) {
  if (pad == nil) return false;
  if (pressed(pad.buttonA)) state.buttons |= kCross;
  if (pressed(pad.buttonX)) state.buttons |= kBox;
  if (pressed(pad.dpad.left)) state.buttons |= kDpadLeft;
  if (pressed(pad.dpad.right)) state.buttons |= kDpadRight;
  if (pressed(pad.dpad.up)) state.buttons |= kDpadUp;
  if (pressed(pad.dpad.down)) state.buttons |= kDpadDown;
  return true;
}

bool read_controller(GCController* controller, ControllerState& state) {
  if (read_extended(controller.extendedGamepad, state)) return true;
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
  if (read_basic(controller.gamepad, state)) return true;
#pragma clang diagnostic pop
  return read_micro(controller.microGamepad, state);
}
#endif

HidState* g_hid = nullptr;

}  // namespace

InputSource::InputSource() { state_ = new InputState(); }

InputSource::~InputSource() {
  stop();
  delete static_cast<InputState*>(state_);
  state_ = nullptr;
}

bool InputSource::available() const {
#if defined(__APPLE__)
  return true;
#else
  return false;
#endif
}

Result<bool> InputSource::start() {
#if !defined(__APPLE__)
  return Error{ErrorCode::unavailable, "no input backend on this platform"};
#else
  auto* state = static_cast<InputState*>(state_);
  if (state->started) return true;

  g_hid = new HidState();
  g_hid->manager = IOHIDManagerCreate(kCFAllocatorDefault, kIOHIDOptionsTypeNone);
  if (g_hid->manager != nullptr) {
    NSArray* matches = @[
      @{@kIOHIDDeviceUsagePageKey : @(kHIDPage_GenericDesktop),
        @kIOHIDDeviceUsageKey : @(kHIDUsage_GD_GamePad)},
      @{@kIOHIDDeviceUsagePageKey : @(kHIDPage_GenericDesktop),
        @kIOHIDDeviceUsageKey : @(kHIDUsage_GD_Joystick)},
      @{@kIOHIDDeviceUsagePageKey : @(kHIDPage_GenericDesktop),
        @kIOHIDDeviceUsageKey : @(kHIDUsage_GD_MultiAxisController)},
    ];
    IOHIDManagerSetDeviceMatchingMultiple(g_hid->manager, (__bridge CFArrayRef)matches);
    IOHIDManagerRegisterInputReportCallback(g_hid->manager, hid_report, g_hid);
    IOHIDManagerRegisterDeviceMatchingCallback(g_hid->manager, hid_device_added, g_hid);
    IOHIDManagerScheduleWithRunLoop(g_hid->manager, CFRunLoopGetMain(),
                                    kCFRunLoopDefaultMode);
    IOHIDManagerOpen(g_hid->manager, kIOHIDOptionsTypeNone);

    CFSetRef devices = IOHIDManagerCopyDevices(g_hid->manager);
    if (devices != nullptr) {
      const CFIndex count = CFSetGetCount(devices);
      std::vector<const void*> values(static_cast<std::size_t>(count));
      CFSetGetValues(devices, values.data());
      for (CFIndex i = 0; i < count && g_hid->name.empty(); ++i) {
        CFTypeRef product = IOHIDDeviceGetProperty(
            static_cast<IOHIDDeviceRef>(const_cast<void*>(values[i])),
            CFSTR(kIOHIDProductKey));
        if (product != nullptr && CFGetTypeID(product) == CFStringGetTypeID()) {
          char buffer[128] = {};
          if (CFStringGetCString(static_cast<CFStringRef>(product), buffer, sizeof(buffer),
                                 kCFStringEncodingUTF8)) {
            g_hid->name = buffer;
          }
        }
      }
      CFRelease(devices);
    }
  }

  [GCController startWirelessControllerDiscoveryWithCompletionHandler:nil];
  state->started = true;
  return true;
#endif
}

void InputSource::stop() {
#if defined(__APPLE__)
  auto* state = static_cast<InputState*>(state_);
  if (state != nullptr && state->started) {
    [GCController stopWirelessControllerDiscovery];
    state->started = false;
  }
  if (g_hid != nullptr) {
    if (g_hid->manager != nullptr) {
      IOHIDManagerUnscheduleFromRunLoop(g_hid->manager, CFRunLoopGetMain(),
                                        kCFRunLoopDefaultMode);
      IOHIDManagerClose(g_hid->manager, kIOHIDOptionsTypeNone);
      CFRelease(g_hid->manager);
      g_hid->manager = nullptr;
    }
    delete g_hid;
    g_hid = nullptr;
  }
#endif
}

ControllerState InputSource::poll() {
  ControllerState merged;
#if defined(__APPLE__)
  if (g_hid != nullptr && g_hid->present) merge_state(merged, g_hid->state);
  // `controllers` is live: a pad plugged in mid-session appears on the next
  // poll, and unplugging removes it. Merging every pad means whichever one the
  // player reaches for drives the session.
  for (GCController* controller in [GCController controllers]) {
    ControllerState state;
    if (!read_controller(controller, state)) continue;
    merge_state(merged, state);
  }
#endif
  return merged;
}

std::string InputSource::controller_name() const {
#if !defined(__APPLE__)
  return {};
#else
  if (g_hid != nullptr && !g_hid->name.empty()) return g_hid->name;
  for (GCController* controller in [GCController controllers]) {
    if (controller.extendedGamepad == nil) {
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
      if (controller.gamepad == nil && controller.microGamepad == nil) continue;
#pragma clang diagnostic pop
    }
    NSString* vendor = controller.vendorName;
    if (vendor.length == 0) return "Controller";
    return std::string(vendor.UTF8String);
  }
  return {};
#endif
}

}  // namespace reflet
