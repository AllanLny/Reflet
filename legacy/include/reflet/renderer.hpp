#pragma once

#include <cstdint>
#include <string_view>

#include "reflet/result.hpp"

namespace reflet {

// Keyboard shortcuts handled by the stream window. The stream loop owns what
// they mean (volume needs the audio sink), so the window reports the intent.
enum StreamShortcut : int {
  kShortcutToggleFullscreen = 1,
  kShortcutToggleMute = 2,
  kShortcutVolumeUp = 3,
  kShortcutVolumeDown = 4,
  kShortcutCloseWindow = 5,
};

using StreamShortcutHandler = void (*)(int shortcut);
// Installed by the stream loop before the window opens.
void set_stream_shortcut_handler(StreamShortcutHandler handler);
// HUD controls report volume/mute through these, so the sink stays the owner
// of the audio state.
void set_stream_volume_handler(StreamShortcutHandler handler);
void set_stream_mute_handler(StreamShortcutHandler handler);

// Opens a window and draws decoded CVPixelBuffer frames (NV12) with Metal.
class Renderer {
 public:
  Renderer();
  ~Renderer();
  Renderer(const Renderer&) = delete;
  Renderer& operator=(const Renderer&) = delete;

  bool available() const;
  Result<bool> open(std::uint16_t width, std::uint16_t height, std::string_view title);
  Result<bool> present(void* pixel_buffer);
  // Pumps the application event loop; returns false once the window is closed.
  bool poll_events();
  void toggle_fullscreen();
  bool is_fullscreen() const;
  // Asks the window to close without tearing Metal down; poll_events() then
  // returns false and the stream loop performs the clean disconnect.
  void request_close();
  // Live state shown in the HUD.
  void set_hud_volume(int volume_0_100, bool muted);
  void set_hud_status(std::string_view text);
  void close();

 private:
  void* state_{nullptr};
};

// Synthetic NV12 test frame (used by --demo). Returns a retained CVPixelBuffer.
void* make_test_pixel_buffer(std::uint16_t width, std::uint16_t height, int phase);
void release_test_pixel_buffer(void* buffer);

}  // namespace reflet
