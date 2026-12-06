#include "reflet/stream_settings.hpp"

#if defined(__APPLE__)
#import <AppKit/AppKit.h>

#include <algorithm>

#include "reflet/config.hpp"
#include "reflet/onboarding.hpp"

@interface StreamSettingsController : NSObject
@property(nonatomic, assign) NSWindow* window;
@property(nonatomic, assign) NSSlider* bitrate;
@property(nonatomic, assign) NSButton* hdrSwitch;
@property(nonatomic, assign) NSTextField* summary;
@property(nonatomic, assign) NSButton* preset0;
@property(nonatomic, assign) NSButton* preset1;
@property(nonatomic, assign) NSButton* preset2;
@property(nonatomic) int selectedPreset;
@end

@implementation StreamSettingsController
- (NSButton*)presetButton:(int)index frame:(NSRect)frame {
  const reflet::QualityPreset preset = reflet::quality_preset(index);
  NSButton* button = [NSButton buttonWithTitle:@(preset.name) target:self
                                        action:@selector(selectPreset:)];
  button.buttonType = NSButtonTypeRadio;
  button.tag = index;
  button.frame = frame;
  return button;
}

- (void)buildWindow {
  NSWindow* window = [[NSWindow alloc]
      initWithContentRect:NSMakeRect(0, 0, 400, 312)
                styleMask:(NSWindowStyleMaskTitled | NSWindowStyleMaskClosable)
                  backing:NSBackingStoreBuffered
                    defer:NO];
  window.title = @"Stream settings";
  window.releasedWhenClosed = NO;
  self.window = window;

  NSView* content = window.contentView;

  NSTextField* title = [NSTextField labelWithString:@"Stream quality"];
  title.font = [NSFont systemFontOfSize:15 weight:NSFontWeightSemibold];
  title.frame = NSMakeRect(20, 276, 360, 20);
  [content addSubview:title];

  NSTextField* note = [NSTextField labelWithString:
      @"Applied to the next session: resolution, fps and HDR "
      @"are negotiated at launch."];
  note.font = [NSFont systemFontOfSize:11];
  note.textColor = [NSColor secondaryLabelColor];
  note.lineBreakMode = NSLineBreakByWordWrapping;
  note.frame = NSMakeRect(20, 232, 360, 36);
  [content addSubview:note];

  self.preset0 = [self presetButton:0 frame:NSMakeRect(20, 206, 360, 20)];
  self.preset1 = [self presetButton:1 frame:NSMakeRect(20, 182, 360, 20)];
  self.preset2 = [self presetButton:2 frame:NSMakeRect(20, 158, 360, 20)];
  [content addSubview:self.preset0];
  [content addSubview:self.preset1];
  [content addSubview:self.preset2];

  NSTextField* bitrateTitle = [NSTextField labelWithString:@"Max bitrate"];
  bitrateTitle.font = [NSFont systemFontOfSize:12 weight:NSFontWeightMedium];
  bitrateTitle.frame = NSMakeRect(20, 134, 160, 18);
  [content addSubview:bitrateTitle];

  self.bitrate = [NSSlider sliderWithValue:25 minValue:2 maxValue:50 target:self
                                    action:@selector(bitrateChanged:)];
  self.bitrate.continuous = YES;
  self.bitrate.frame = NSMakeRect(20, 104, 300, 24);
  [content addSubview:self.bitrate];

  self.summary = [NSTextField labelWithString:@""];
  self.summary.font = [NSFont systemFontOfSize:11];
  self.summary.textColor = [NSColor secondaryLabelColor];
  self.summary.frame = NSMakeRect(20, 80, 360, 18);
  [content addSubview:self.summary];

  self.hdrSwitch = [NSButton checkboxWithTitle:@"HDR (if the console and display support it)"
                                        target:self
                                        action:@selector(bitrateChanged:)];
  self.hdrSwitch.font = [NSFont systemFontOfSize:11];
  self.hdrSwitch.frame = NSMakeRect(20, 54, 360, 18);
  [content addSubview:self.hdrSwitch];

  NSButton* cancel = [NSButton buttonWithTitle:@"Cancel" target:self action:@selector(cancel:)];
  cancel.frame = NSMakeRect(196, 12, 90, 28);
  [content addSubview:cancel];

  NSButton* save = [NSButton buttonWithTitle:@"Save" target:self action:@selector(save:)];
  save.bezelStyle = NSBezelStyleRounded;
  save.keyEquivalent = @"\r";
  save.frame = NSMakeRect(294, 12, 90, 28);
  [content addSubview:save];

  [window center];
}

- (void)loadConfig {
  reflet::AppConfig config = reflet::load_config();
  int preset = 0;
  bool exact = false;
  for (int i = 0; i < 3; ++i) {
    const reflet::QualityPreset candidate = reflet::quality_preset(i);
    if (candidate.width == config.width && candidate.height == config.height &&
        candidate.fps == config.fps && candidate.bitrate_kbps == config.bitrate_kbps &&
        candidate.hdr == config.hdr) {
      preset = i;
      exact = true;
      break;
    }
  }
  if (!exact) {
    for (int i = 0; i < 3; ++i) {
      const reflet::QualityPreset candidate = reflet::quality_preset(i);
      if (candidate.width == config.width && candidate.height == config.height &&
          candidate.fps == config.fps) {
        preset = i;
        break;
      }
    }
  }
  [self applyPreset:preset];
  self.bitrate.doubleValue =
      static_cast<double>(config.bitrate_kbps) / 1000.0;
  self.hdrSwitch.state = config.hdr ? NSControlStateValueOn : NSControlStateValueOff;
  [self refreshSummary];
}

- (void)applyPreset:(int)index {
  self.selectedPreset = index;
  self.preset0.state = index == 0 ? NSControlStateValueOn : NSControlStateValueOff;
  self.preset1.state = index == 1 ? NSControlStateValueOn : NSControlStateValueOff;
  self.preset2.state = index == 2 ? NSControlStateValueOn : NSControlStateValueOff;
}

- (void)selectPreset:(id)sender {
  [self applyPreset:static_cast<int>([sender tag])];
  const reflet::QualityPreset preset = reflet::quality_preset(self.selectedPreset);
  self.bitrate.doubleValue = static_cast<double>(preset.bitrate_kbps) / 1000.0;
  self.hdrSwitch.state = preset.hdr ? NSControlStateValueOn : NSControlStateValueOff;
  [self refreshSummary];
}

- (void)bitrateChanged:(id)sender {
  (void)sender;
  [self refreshSummary];
}

- (void)refreshSummary {
  const reflet::QualityPreset preset = reflet::quality_preset(self.selectedPreset);
  const bool hdr = self.hdrSwitch.state == NSControlStateValueOn;
  self.summary.stringValue =
      [NSString stringWithFormat:@"%u × %u · %u fps · %.0f Mbit/s%@", preset.width,
                                 preset.height, preset.fps, self.bitrate.doubleValue,
                                 hdr ? @" · HDR" : @""];
}

- (void)save:(id)sender {
  (void)sender;
  reflet::AppConfig config = reflet::load_config();
  const reflet::QualityPreset preset = reflet::quality_preset(self.selectedPreset);
  config.width = static_cast<std::uint16_t>(preset.width);
  config.height = static_cast<std::uint16_t>(preset.height);
  config.fps = static_cast<std::uint8_t>(preset.fps);
  config.bitrate_kbps = static_cast<std::uint32_t>(self.bitrate.doubleValue * 1000.0);
  config.hdr = self.hdrSwitch.state == NSControlStateValueOn;
  reflet::save_config(config);
  [self.window close];
}

- (void)cancel:(id)sender {
  (void)sender;
  [self.window close];
}
@end

static StreamSettingsController* g_settings_controller = nil;

namespace reflet {

void show_stream_settings_window() {
  if (g_settings_controller == nil) {
    g_settings_controller = [[StreamSettingsController alloc] init];
    [g_settings_controller buildWindow];
  }
  [g_settings_controller loadConfig];
  [g_settings_controller.window makeKeyAndOrderFront:nil];
  [NSApp activateIgnoringOtherApps:YES];
}

}  // namespace reflet

#else

namespace reflet {
void show_stream_settings_window() {}
}  // namespace reflet

#endif
