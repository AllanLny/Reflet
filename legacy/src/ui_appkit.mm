#include "reflet/config.hpp"

#if defined(__APPLE__)
#import <AppKit/AppKit.h>
#include <mach-o/dyld.h>

#include <chrono>
#include <cmath>
#include <string>
#include <thread>
#include <vector>

#include "reflet/crypto.hpp"
#include "reflet/discovery.hpp"
#include "reflet/onboarding.hpp"
#include "reflet/psn.hpp"
#include "reflet/psn_auth.hpp"
#include "reflet/regist.hpp"

// Layer-backed view that re-resolves its fill and border from the effective
// appearance, so custom surfaces follow the system light/dark mode.
@interface SurfaceView : NSView
@property(nonatomic, copy) NSColor* (^fill)(NSAppearance*);
@property(nonatomic, copy) NSColor* (^edge)(NSAppearance*);
@property(nonatomic) CGFloat corner;
@property(nonatomic) CGFloat edgeWidth;
@end

@implementation SurfaceView
- (BOOL)wantsUpdateLayer {
  return YES;
}

- (void)updateLayer {
  NSAppearance* appearance = self.effectiveAppearance;
  self.layer.cornerRadius = self.corner;
  self.layer.backgroundColor = self.fill ? self.fill(appearance).CGColor : NULL;
  if (self.edge) {
    self.layer.borderWidth = self.edgeWidth > 0 ? self.edgeWidth : 1;
    self.layer.borderColor = self.edge(appearance).CGColor;
  } else {
    self.layer.borderWidth = 0;
  }
}

- (void)viewDidChangeEffectiveAppearance {
  [super viewDidChangeEffectiveAppearance];
  [self setNeedsDisplay:YES];
}
@end

// Rebuilds the current screen when the system flips between light and dark, so
// text and badges resolved at render time never keep the previous mode's ink.
void reflet_appearance_changed();

@interface RootView : NSView
@end

@implementation RootView
- (void)viewDidChangeEffectiveAppearance {
  [super viewDidChangeEffectiveAppearance];
  reflet_appearance_changed();
}
@end

namespace {

constexpr CGFloat kWindowWidth = 900;
constexpr CGFloat kWindowHeight = 640;
constexpr CGFloat kSidebarWidth = 250;
constexpr CGFloat kMargin = 36;
constexpr CGFloat kContentWidth = kWindowWidth - kSidebarWidth - 2 * kMargin;

NSWindow* gWindow = nil;
NSView* gSidebar = nil;
NSView* gContent = nil;
NSView* gNav = nil;
id gDelegate = nil;
NSTask* gSessionTask = nil;

reflet::OnboardingState gState;

struct Entry {
  std::string label;
  std::string name;
  std::string address;
  std::string duid;
  bool remote_play_enabled{true};
};

std::vector<Entry> gEntries;
std::string gSelectedAddress;
std::string gAccountId;
std::string gPsnLabel;
NSTextField* gStatusLine = nil;

NSTextField* gDiscoveryStatus = nil;
NSProgressIndicator* gDiscoverySpinner = nil;
NSView* gConsoleList = nil;

NSTextField* gNpssoField = nil;
NSTextField* gPsnStatus = nil;
NSProgressIndicator* gPsnSpinner = nil;

NSView* gPresetList = nil;
NSSlider* gBitrate = nil;
NSTextField* gBitrateLabel = nil;
NSTextField* gQualitySummary = nil;
NSButton* gHdrSwitch = nil;

std::string gAccessToken;
std::string gAccountDecimal;
bool gHomeScreen = false;
bool gHomeSettings = false;
// "auto" | "light" | "dark": forced appearance, persisted in the config.
std::string gAppearanceMode{"auto"};

NSButton* gContinueButton = nil;
NSButton* gBackButton = nil;
NSButton* gHomePlay = nil;
NSButton* gHomePair = nil;
NSButton* gHomeNew = nil;
NSButton* gHomeSettingsButton = nil;
bool gHomePaired = false;

BOOL gSearching = NO;
double gCustomBitrate = -1.0;
std::string gDiscoveryMessage = "Searching the local network…";
bool gDiscoverySpinning = false;

NSColor* cardBackground() { return [NSColor controlBackgroundColor]; }
NSColor* separatorColor() { return [NSColor separatorColor]; }

// Console panel tokens: one surface, one hairline, one state ink per mode.
inline BOOL prefersDark(NSAppearance* appearance) {
  return [appearance bestMatchFromAppearancesWithNames:
             @[ NSAppearanceNameDarkAqua, NSAppearanceNameAqua ]] ==
         NSAppearanceNameDarkAqua;
}

NSAppearance* currentAppearance() {
  return gWindow ? gWindow.effectiveAppearance : NSApp.effectiveAppearance;
}

void apply_appearance_mode(const std::string& mode) {
  if (mode == "dark") {
    NSApp.appearance = [NSAppearance appearanceNamed:NSAppearanceNameDarkAqua];
  } else if (mode == "light") {
    NSApp.appearance = [NSAppearance appearanceNamed:NSAppearanceNameAqua];
  } else {
    NSApp.appearance = nil;  // follow macOS
  }
}

// The two artwork variants the user supplied: white for dark mode, black for
// light mode. Bundled in the .app; dev runs read ../assets next to build/.
NSString* mark_path(NSString* name) {
  NSString* bundle = [[NSBundle mainBundle] bundlePath];
  if ([bundle hasSuffix:@".app"]) {
    return [[NSBundle mainBundle] pathForResource:name ofType:@"png"];
  }
  NSString* assets = [bundle stringByDeletingLastPathComponent];
  assets = [assets stringByAppendingPathComponent:@"assets"];
  return [assets stringByAppendingPathComponent:[name stringByAppendingPathExtension:@"png"]];
}

NSImage* brand_mark_image() {
  static NSImage* white_mark = nil;
  static NSImage* black_mark = nil;
  if (prefersDark(currentAppearance())) {
    if (white_mark == nil) white_mark = [[NSImage alloc] initWithContentsOfFile:mark_path(@"mark")];
    return white_mark;
  }
  if (black_mark == nil) {
    black_mark = [[NSImage alloc] initWithContentsOfFile:mark_path(@"mark-dark")];
  }
  return black_mark;
}

NSColor* heroSurfaceColor(NSAppearance* appearance) {
  return prefersDark(appearance)
             ? [NSColor colorWithCalibratedRed:0.055 green:0.065 blue:0.11 alpha:1.0]
             : [NSColor colorWithCalibratedRed:0.925 green:0.945 blue:0.975 alpha:1.0];
}

NSColor* heroHairlineColor(NSAppearance* appearance) {
  return prefersDark(appearance)
             ? [NSColor colorWithWhite:1.0 alpha:0.08]
             : [NSColor colorWithCalibratedRed:0.30 green:0.42 blue:0.58 alpha:0.20];
}

NSColor* heroBadgeColor(NSColor* base) {
  return [base colorWithAlphaComponent:0.16];
}

// State inks are darkened in light mode: the system bright green/orange fail
// AA contrast as 12 pt text on a tinted light surface.
NSColor* stateGreenColor(NSAppearance* appearance) {
  return prefersDark(appearance) ? [NSColor systemGreenColor]
                                 : [NSColor colorWithCalibratedRed:0.05 green:0.42
                                                            blue:0.22 alpha:1.0];
}

NSColor* stateAmberColor(NSAppearance* appearance) {
  return prefersDark(appearance) ? [NSColor systemOrangeColor]
                                 : [NSColor colorWithCalibratedRed:0.52 green:0.30
                                                            blue:0.02 alpha:1.0];
}

SurfaceView* surface(NSRect frame, NSColor* (^fill)(NSAppearance*),
                     NSColor* (^edge)(NSAppearance*), CGFloat corner) {
  SurfaceView* view = [[SurfaceView alloc] initWithFrame:frame];
  view.fill = fill;
  view.edge = edge;
  view.corner = corner;
  view.wantsLayer = YES;
  return view;
}

NSFont* font(CGFloat size, NSFontWeight weight) {
  return [NSFont systemFontOfSize:size weight:weight];
}

NSTextField* label(NSString* text, CGFloat size, NSFontWeight weight, NSColor* color) {
  NSTextField* field = [NSTextField labelWithString:text];
  field.font = font(size, weight);
  field.textColor = color;
  return field;
}

NSTextField* wrappedLabel(NSString* text, CGFloat size, NSColor* color) {
  NSTextField* field = [NSTextField wrappingLabelWithString:text];
  field.font = font(size, NSFontWeightRegular);
  field.textColor = color;
  field.preferredMaxLayoutWidth = kContentWidth;
  return field;
}

NSView* card(CGFloat x, CGFloat y, CGFloat width, CGFloat height) {
  return surface(NSMakeRect(x, y, width, height), ^NSColor*(NSAppearance*) {
    return cardBackground();
  }, ^NSColor*(NSAppearance*) {
    return separatorColor();
  }, 12);
}

void clearView(NSView* view) {
  if (!view) return;
  for (NSView* subview in [view.subviews copy]) [subview removeFromSuperview];
}

NSImage* symbol(NSString* name, CGFloat size, NSColor* color) {
  NSImage* image = [NSImage imageWithSystemSymbolName:name accessibilityDescription:nil];
  [image setTemplate:YES];
  NSImage* sized = [image copy];
  sized.size = NSMakeSize(size, size);
  (void)color;
  return sized;
}

// Icons sitting on the accent-filled primary button: the white must be baked
// into the image, otherwise NSButton re-tints the template with the label color
// and the glyph renders black on the blue bezel.
NSImage* whiteSymbol(NSString* name, CGFloat size) {
  NSImage* base = [NSImage imageWithSystemSymbolName:name accessibilityDescription:nil];
  NSImage* tinted = [base imageWithSymbolConfiguration:
                              [NSImageSymbolConfiguration
                                  configurationWithHierarchicalColor:[NSColor whiteColor]]];
  [tinted setTemplate:NO];
  tinted.size = NSMakeSize(size, size);
  return tinted;
}

void setPrimaryTitle(NSButton* button, NSString* title) {
  button.attributedTitle = [[NSAttributedString alloc]
      initWithString:title
          attributes:@{
            NSFontAttributeName : font(14, NSFontWeightSemibold),
            NSForegroundColorAttributeName : [NSColor whiteColor]
          }];
}

NSButton* primaryButton(NSString* title) {
  NSButton* button = [NSButton buttonWithTitle:title target:nil action:nil];
  button.bezelStyle = NSBezelStyleRounded;
  button.controlSize = NSControlSizeLarge;
  setPrimaryTitle(button, title);
  button.keyEquivalent = @"\r";
  return button;
}

NSButton* secondaryButton(NSString* title) {
  NSButton* button = [NSButton buttonWithTitle:title target:nil action:nil];
  button.bezelStyle = NSBezelStyleRounded;
  button.controlSize = NSControlSizeLarge;
  button.font = font(13, NSFontWeightRegular);
  return button;
}

void styleCardSelected(NSView* view, BOOL selected) {
  if ([view isKindOfClass:[SurfaceView class]]) {
    SurfaceView* surfaceView = (SurfaceView*)view;
    surfaceView.edge = ^NSColor*(NSAppearance*) {
      return selected ? [NSColor controlAccentColor] : separatorColor();
    };
    surfaceView.edgeWidth = selected ? 2 : 1;
    [surfaceView setNeedsDisplay:YES];
    return;
  }
  view.layer.borderWidth = selected ? 2 : 1;
  view.layer.borderColor = selected ? [NSColor controlAccentColor].CGColor
                                    : separatorColor().CGColor;
}

NSButton* radioCard(NSString* title, NSString* subtitle, BOOL selected, id target,
                    SEL action, NSInteger tag, CGFloat width) {
  NSView* container = card(0, 0, width, 68);
  NSTextField* titleField = label(title, 15, NSFontWeightSemibold, [NSColor labelColor]);
  titleField.frame = NSMakeRect(18, 36, width - 60, 20);
  [container addSubview:titleField];

  NSTextField* subtitleField = label(subtitle, 12, NSFontWeightRegular,
                                     [NSColor secondaryLabelColor]);
  subtitleField.frame = NSMakeRect(18, 16, width - 60, 18);
  [container addSubview:subtitleField];

  NSImageView* check = [[NSImageView alloc] initWithFrame:NSMakeRect(width - 38, 24, 20, 20)];
  check.image = selected ? symbol(@"checkmark.circle.fill", 20, [NSColor controlAccentColor])
                         : symbol(@"circle", 20, [NSColor tertiaryLabelColor]);
  check.contentTintColor = selected ? [NSColor controlAccentColor]
                                    : [NSColor tertiaryLabelColor];
  [container addSubview:check];

  NSButton* button = [NSButton buttonWithTitle:@"" target:target action:action];
  button.frame = NSMakeRect(0, 0, width, 68);
  button.bordered = NO;
  button.tag = tag;
  button.title = @"";
  [container addSubview:button];

  styleCardSelected(container, selected);
  return button;
}

NSView* cardAt(NSView* parent, CGFloat x, CGFloat y, CGFloat width, CGFloat height) {
  NSView* view = card(x, y, width, height);
  [parent addSubview:view];
  return view;
}

void setStep(reflet::OnboardingStep step);

void render();

int gSelfTestFailures = 0;

void stCheck(BOOL condition, NSString* message) {
  if (!condition) {
    ++gSelfTestFailures;
    NSLog(@"SELFTEST FAIL %@", message);
  } else {
    NSLog(@"SELFTEST OK   %@", message);
  }
}

}  // namespace

@interface WizardDelegate : NSObject
- (void)back:(id)sender;
- (void)next:(id)sender;
- (void)search:(id)sender;
- (void)selectConsole:(id)sender;
- (void)openSony:(id)sender;
- (void)verifyPsn:(id)sender;
- (void)selectPreset:(id)sender;
- (void)bitrateChanged:(id)sender;
- (void)hdrChanged:(id)sender;
- (void)finish:(id)sender;
- (void)retryPairing:(id)sender;
- (void)stopPlay:(id)sender;
- (void)settings:(id)sender;
- (void)appearanceChanged:(id)sender;
- (void)reconfigure:(id)sender;
- (void)play:(id)sender;
@end

namespace {

// Light / Auto / Dark: a three-position switch, persisted in the config.
void addAppearanceControl(CGFloat y) {
  NSSegmentedControl* control = [NSSegmentedControl
      segmentedControlWithLabels:@[ @"Light", @"Auto", @"Dark" ]
                    trackingMode:NSSegmentSwitchTrackingSelectOne
                          target:gDelegate
                          action:@selector(appearanceChanged:)];
  control.frame = NSMakeRect(24, y, kSidebarWidth - 48, 24);
  control.segmentStyle = NSSegmentStyleRounded;
  control.selectedSegment = gAppearanceMode == "dark" ? 2
                             : gAppearanceMode == "light" ? 0
                                                          : 1;
  [gSidebar addSubview:control];
}

void renderSidebar() {
  clearView(gSidebar);
  NSImageView* logo =
      [[NSImageView alloc] initWithFrame:NSMakeRect(22, kWindowHeight - 84, 38, 38)];
  logo.image = brand_mark_image();
  logo.imageScaling = NSImageScaleProportionallyUpOrDown;
  [gSidebar addSubview:logo];

  NSTextField* name = label(@"Reflet", 18, NSFontWeightSemibold, [NSColor labelColor]);
  name.frame = NSMakeRect(66, kWindowHeight - 76, 150, 24);
  [gSidebar addSubview:name];

  const int steps = 4;
  CGFloat y = kWindowHeight - 160;
  for (int i = 0; i < steps; ++i) {
    reflet::OnboardingStep step = static_cast<reflet::OnboardingStep>(i);
    BOOL current = gState.step == step;
    BOOL completed = static_cast<int>(gState.step) > i;

    NSView* row = [[NSView alloc] initWithFrame:NSMakeRect(20, y, kSidebarWidth - 40, 40)];
    [gSidebar addSubview:row];

    const BOOL badgeActive = current || completed;
    NSView* badge = surface(NSMakeRect(8, 8, 24, 24), ^NSColor*(NSAppearance*) {
      return badgeActive ? [NSColor controlAccentColor] : [NSColor quaternaryLabelColor];
    }, nil, 12);
    [row addSubview:badge];

    NSTextField* number = label(completed ? @"✓" : [NSString stringWithFormat:@"%d", i + 1], 12,
                                NSFontWeightSemibold,
                                (current || completed) ? [NSColor whiteColor]
                                                       : [NSColor secondaryLabelColor]);
    number.alignment = NSTextAlignmentCenter;
    number.frame = NSMakeRect(0, 4, 24, 16);
    [badge addSubview:number];

    NSTextField* title = label(
        [NSString stringWithUTF8String:reflet::onboarding_step_title(step)], 13,
        current ? NSFontWeightSemibold : NSFontWeightRegular,
        current ? [NSColor labelColor] : [NSColor secondaryLabelColor]);
    title.frame = NSMakeRect(44, 11, kSidebarWidth - 80, 18);
    [row addSubview:title];

    y -= 46;
  }

  addAppearanceControl(14);
}

void renderNav(reflet::OnboardingStep step) {
  clearView(gNav);
  if (step == reflet::OnboardingStep::done) return;

  gBackButton = secondaryButton(@"Back");
  gBackButton.target = gDelegate;
  gBackButton.action = @selector(back:);
  gBackButton.frame = NSMakeRect(kMargin, 18, 110, 32);
  gBackButton.hidden = step == reflet::OnboardingStep::welcome;
  [gNav addSubview:gBackButton];

  NSString* title = step == reflet::OnboardingStep::quality ? @"Finish" : @"Continue";
  if (step == reflet::OnboardingStep::welcome) title = @"Start";
  if (gHomeSettings) title = @"Save";
  gContinueButton = primaryButton(title);
  gContinueButton.target = gDelegate;
  gContinueButton.action = gHomeSettings ? @selector(finish:) : @selector(next:);
  gContinueButton.frame = NSMakeRect(kWindowWidth - kSidebarWidth - kMargin - 150, 16, 150, 36);
  [gNav addSubview:gContinueButton];

  auto can = reflet::onboarding_can_advance(gState);
  gContinueButton.enabled = static_cast<bool>(can);
}

void addHeader(NSString* title, NSString* caption) {
  NSTextField* titleField = label(title, 26, NSFontWeightBold, [NSColor labelColor]);
  titleField.frame = NSMakeRect(kMargin, kWindowHeight - 118, kContentWidth, 34);
  [gContent addSubview:titleField];

  NSTextField* captionField = label(caption, 13, NSFontWeightRegular,
                                    [NSColor secondaryLabelColor]);
  captionField.frame = NSMakeRect(kMargin, kWindowHeight - 144, kContentWidth, 20);
  [gContent addSubview:captionField];
}

void renderWelcome() {
  addHeader(@"Welcome to Reflet",
            @"Local PS5 streaming, without a third-party service.");

  NSView* hero = cardAt(gContent, kMargin, 300, kContentWidth, 170);

  NSImageView* icon = [[NSImageView alloc] initWithFrame:NSMakeRect(32, 96, 54, 54)];
  icon.image = symbol(@"sparkles", 44, [NSColor controlAccentColor]);
  icon.contentTintColor = [NSColor controlAccentColor];
  [hero addSubview:icon];

  NSTextField* headline = label(@"Your PS5, on your Mac.", 22, NSFontWeightSemibold,
                                [NSColor labelColor]);
  headline.frame = NSMakeRect(32, 62, kContentWidth - 64, 28);
  [hero addSubview:headline];

  NSTextField* body = wrappedLabel(
      @"Automatic console discovery, pairing authorized by your PSN account, "
      @"then 1080p 60 fps streaming with HDR and adjustable bitrate.",
      13, [NSColor secondaryLabelColor]);
  body.frame = NSMakeRect(32, 16, kContentWidth - 64, 44);
  [hero addSubview:body];

  CGFloat listY = 250;
  NSArray<NSString*>* bullets = @[
    @"Finds your PS5 on the local network, no IP address to type.",
    @"One-time PSN sign-in: your password is never requested.",
    @"PS Portal-style presets: 1080p, 60 fps, HDR, up to 50 Mbit/s."
  ];
  for (NSString* bullet in bullets) {
    NSImageView* check = [[NSImageView alloc] initWithFrame:NSMakeRect(kMargin, listY + 2, 16, 16)];
    check.image = symbol(@"checkmark.circle.fill", 16, [NSColor controlAccentColor]);
    check.contentTintColor = [NSColor controlAccentColor];
    [gContent addSubview:check];

    NSTextField* text = label(bullet, 12, NSFontWeightRegular, [NSColor secondaryLabelColor]);
    text.frame = NSMakeRect(kMargin + 26, listY, kContentWidth - 26, 18);
    [gContent addSubview:text];
    listY -= 26;
  }
}

void rebuildConsoleCards();

void renderConsole() {
  addHeader(@"Choose your console",
            [NSString stringWithUTF8String:reflet::onboarding_step_caption(gState.step)]);

  CGFloat top = kWindowHeight - 196;
  NSView* panel = cardAt(gContent, kMargin, top - 300, kContentWidth, 300);

  NSTextField* searchTitle = label(@"Detected consoles", 13, NSFontWeightSemibold,
                                   [NSColor labelColor]);
  searchTitle.frame = NSMakeRect(20, 262, kContentWidth - 160, 18);
  [panel addSubview:searchTitle];

  NSButton* refresh = secondaryButton(@"Search");
  refresh.target = gDelegate;
  refresh.action = @selector(search:);
  refresh.frame = NSMakeRect(kContentWidth - 140, 254, 120, 30);
  [panel addSubview:refresh];

  gDiscoverySpinner = [[NSProgressIndicator alloc] initWithFrame:NSMakeRect(20, 220, 18, 18)];
  gDiscoverySpinner.style = NSProgressIndicatorStyleSpinning;
  gDiscoverySpinner.displayedWhenStopped = NO;
  if (gDiscoverySpinning) [gDiscoverySpinner startAnimation:nil];
  [panel addSubview:gDiscoverySpinner];

  gDiscoveryStatus = label([NSString stringWithUTF8String:gDiscoveryMessage.c_str()], 11,
                           NSFontWeightRegular, [NSColor secondaryLabelColor]);
  gDiscoveryStatus.frame = NSMakeRect(44, 220, kContentWidth - 64, 16);
  [panel addSubview:gDiscoveryStatus];

  gConsoleList = [[NSView alloc] initWithFrame:NSMakeRect(20, 16, kContentWidth - 40, 190)];
  [panel addSubview:gConsoleList];

  rebuildConsoleCards();
}

void renderPsn() {
  addHeader(@"Connect your PSN account",
            [NSString stringWithUTF8String:reflet::onboarding_step_caption(gState.step)]);

  CGFloat top = kWindowHeight - 196;
  NSView* why = cardAt(gContent, kMargin, top - 120, kContentWidth, 120);
  NSTextField* whyTitle = label(@"Why a PSN account?", 14, NSFontWeightSemibold,
                                [NSColor labelColor]);
  whyTitle.frame = NSMakeRect(20, 84, kContentWidth - 40, 20);
  [why addSubview:whyTitle];
  NSTextField* whyBody = wrappedLabel(
      @"Sony only allows pairing a new device with a PSN account. "
      @"Sign in on the Sony page in your browser, then copy the code from "
      @"the redirect URL. Your password stays with Sony.",
      12, [NSColor secondaryLabelColor]);
  whyBody.frame = NSMakeRect(20, 26, kContentWidth - 40, 56);
  [why addSubview:whyBody];

  NSButton* open = secondaryButton(@"Open the sign-in page");
  open.target = gDelegate;
  open.action = @selector(openSony:);
  open.frame = NSMakeRect(kMargin, top - 168, 180, 32);
  [gContent addSubview:open];

  NSTextField* fieldLabel = label(@"Sign-in code", 12, NSFontWeightSemibold,
                                  [NSColor labelColor]);
  fieldLabel.frame = NSMakeRect(kMargin, top - 206, 140, 18);
  [gContent addSubview:fieldLabel];

  gNpssoField = [[NSTextField alloc] initWithFrame:NSMakeRect(kMargin, top - 240, kContentWidth - 150, 28)];
  gNpssoField.placeholderString = @"Redirect URL (contains code=…)";
  [gContent addSubview:gNpssoField];

  NSButton* verify = secondaryButton(@"Verify");
  verify.target = gDelegate;
  verify.action = @selector(verifyPsn:);
  verify.frame = NSMakeRect(kMargin + kContentWidth - 140, top - 242, 140, 32);
  [gContent addSubview:verify];

  gPsnSpinner = [[NSProgressIndicator alloc] initWithFrame:NSMakeRect(kMargin, top - 278, 18, 18)];
  gPsnSpinner.style = NSProgressIndicatorStyleSpinning;
  gPsnSpinner.displayedWhenStopped = NO;
  [gContent addSubview:gPsnSpinner];

  gPsnStatus = label(gState.psn_connected ? @"Account connected." : @"No account connected.",
                     12, NSFontWeightMedium,
                     gState.psn_connected ? [NSColor systemGreenColor]
                                          : [NSColor secondaryLabelColor]);
  gPsnStatus.frame = NSMakeRect(kMargin + 26, top - 278, kContentWidth - 26, 18);
  [gContent addSubview:gPsnStatus];

  NSTextField* help = wrappedLabel(
      @"Required method: “Open the sign-in page” → sign in → paste "
      @"the redirect URL (it contains code=…). NPSSO does not authorize the "
      @"Remote Play session used for PSN pairing.",
      11, [NSColor tertiaryLabelColor]);
  help.frame = NSMakeRect(kMargin, top - 340, kContentWidth, 40);
  [gContent addSubview:help];
}

void renderQuality() {
  addHeader(gHomeSettings ? @"Stream settings" : @"Set the quality",
            gHomeSettings
                ? @"Adjust the quality of the paired console without pairing it again."
                : @"The presets mirror the PS Portal settings, adjustable afterwards.");

  CGFloat top = kWindowHeight - 186;
  reflet::QualityPreset preset = reflet::quality_preset(gState.preset);
  gPresetList = [[NSView alloc] initWithFrame:NSMakeRect(kMargin, top - 240, kContentWidth, 240)];
  [gContent addSubview:gPresetList];

  for (int i = 0; i < 3; ++i) {
    reflet::QualityPreset preset = reflet::quality_preset(i);
    NSString* subtitle = [NSString stringWithUTF8String:preset.summary];
    NSButton* button = radioCard([NSString stringWithUTF8String:preset.name], subtitle,
                                 gState.preset == i, gDelegate, @selector(selectPreset:), i,
                                 kContentWidth);
    NSView* container = button.superview;
    container.frame = NSMakeRect(0, 164 - i * 78, kContentWidth, 68);
    [gPresetList addSubview:container];
  }

  CGFloat y = top - 270;
  NSView* options = cardAt(gContent, kMargin, y - 100, kContentWidth, 100);
  NSTextField* bitrateTitle = label(@"Max bitrate", 12, NSFontWeightSemibold,
                                    [NSColor labelColor]);
  bitrateTitle.frame = NSMakeRect(20, 76, 140, 18);
  [options addSubview:bitrateTitle];

  const double bitrateValue =
      gCustomBitrate > 0 ? gCustomBitrate : preset.bitrate_kbps / 1000.0;
  gBitrate = [NSSlider sliderWithValue:bitrateValue minValue:2 maxValue:50 target:gDelegate
                                action:@selector(bitrateChanged:)];
  gBitrate.frame = NSMakeRect(20, 44, kContentWidth - 200, 24);
  gBitrate.continuous = YES;
  [options addSubview:gBitrate];

  gBitrateLabel = label([NSString stringWithFormat:@"%.0f Mbit/s", gBitrate.doubleValue], 12,
                         NSFontWeightMedium, [NSColor labelColor]);
  gBitrateLabel.frame = NSMakeRect(kContentWidth - 160, 46, 140, 18);
  [options addSubview:gBitrateLabel];

  gHdrSwitch = [NSButton checkboxWithTitle:@"HDR (if the console and display support it)"
                                    target:gDelegate
                                    action:@selector(hdrChanged:)];
  gHdrSwitch.font = font(12, NSFontWeightRegular);
  gHdrSwitch.state = gState.hdr ? NSControlStateValueOn : NSControlStateValueOff;
  gHdrSwitch.frame = NSMakeRect(20, 12, kContentWidth - 40, 20);
  [options addSubview:gHdrSwitch];

  gQualitySummary = label(
      [NSString stringWithFormat:@"%u × %u · %u fps · %.0f Mbit/s%@", preset.width,
                                 preset.height, preset.fps, gBitrate.doubleValue,
                                 gState.hdr ? @" · HDR" : @""],
      11, NSFontWeightRegular, [NSColor secondaryLabelColor]);
  gQualitySummary.frame = NSMakeRect(kMargin, y - 128, kContentWidth, 18);
  [gContent addSubview:gQualitySummary];
}

void renderDone() {
  addHeader(@"All set",
            @"Check your setup, then start the session.");

  reflet::QualityPreset preset = reflet::quality_preset(gState.preset);
  CGFloat top = kWindowHeight - 196;

  NSView* recap = cardAt(gContent, kMargin, top - 210, kContentWidth, 210);
  NSTextField* consoleTitle = label(@"Console", 12, NSFontWeightSemibold,
                                    [NSColor secondaryLabelColor]);
  consoleTitle.frame = NSMakeRect(22, 170, 200, 16);
  [recap addSubview:consoleTitle];
  NSTextField* consoleValue = label(
      gSelectedAddress.empty() ? @"No console selected"
                               : [NSString stringWithFormat:@"%s",
                                    gSelectedAddress.c_str()],
      15, NSFontWeightSemibold, [NSColor labelColor]);
  consoleValue.frame = NSMakeRect(22, 144, kContentWidth - 44, 20);
  [recap addSubview:consoleValue];

  NSTextField* accountTitle = label(@"Compte PSN", 12, NSFontWeightSemibold,
                                    [NSColor secondaryLabelColor]);
  accountTitle.frame = NSMakeRect(22, 108, 200, 16);
  [recap addSubview:accountTitle];
  NSTextField* accountValue = label(
      gPsnLabel.empty() ? @"Not connected" : [NSString stringWithUTF8String:gPsnLabel.c_str()],
      13, NSFontWeightMedium, [NSColor labelColor]);
  accountValue.frame = NSMakeRect(22, 84, kContentWidth - 44, 18);
  [recap addSubview:accountValue];

  NSTextField* qualityTitle = label(@"Quality", 12, NSFontWeightSemibold,
                                    [NSColor secondaryLabelColor]);
  qualityTitle.frame = NSMakeRect(22, 50, 200, 16);
  [recap addSubview:qualityTitle];
  NSTextField* qualityValue = label(
      [NSString stringWithFormat:@"%@ · %u × %u · %u fps · %.0f Mbit/s%@",
                                 [NSString stringWithUTF8String:preset.name], preset.width,
                                 preset.height, preset.fps,
                                 gBitrate ? gBitrate.doubleValue : preset.bitrate_kbps / 1000.0,
                                 gState.hdr ? @" · HDR" : @""],
      13, NSFontWeightMedium, [NSColor labelColor]);
  qualityValue.frame = NSMakeRect(22, 26, kContentWidth - 44, 18);
  [recap addSubview:qualityValue];

  NSButton* back = secondaryButton(@"Back");
  back.target = gDelegate;
  back.action = @selector(back:);
  back.frame = NSMakeRect(kMargin, top - 266, 110, 32);
  [gContent addSubview:back];

  NSButton* finish = primaryButton(@"Save and close");
  finish.target = gDelegate;
  finish.action = @selector(finish:);
  finish.frame = NSMakeRect(kMargin + 122, top - 268, 220, 36);
  [gContent addSubview:finish];

  gStatusLine = label(@"", 11, NSFontWeightRegular, [NSColor secondaryLabelColor]);
  gStatusLine.frame = NSMakeRect(kMargin + 358, top - 260, kContentWidth - 358, 18);
  [gContent addSubview:gStatusLine];
}

void renderHomeSidebar() {
  clearView(gSidebar);

  NSImageView* logo =
      [[NSImageView alloc] initWithFrame:NSMakeRect(22, kWindowHeight - 84, 38, 38)];
  logo.image = brand_mark_image();
  logo.imageScaling = NSImageScaleProportionallyUpOrDown;
  [gSidebar addSubview:logo];

  NSTextField* name = label(@"Reflet", 18, NSFontWeightSemibold, [NSColor labelColor]);
  name.frame = NSMakeRect(66, kWindowHeight - 76, 150, 24);
  [gSidebar addSubview:name];

  NSTextField* section = label(@"Consoles", 11, NSFontWeightSemibold,
                               [NSColor tertiaryLabelColor]);
  section.frame = NSMakeRect(28, kWindowHeight - 138, 160, 16);
  [gSidebar addSubview:section];

  CGFloat rowY = kWindowHeight - 190;
  for (size_t i = 0; i < gEntries.size(); ++i) {
    const Entry& entry = gEntries[i];
    const BOOL selected = !gSelectedAddress.empty() &&
                          (gSelectedAddress == entry.address || gSelectedAddress == entry.duid);
    const BOOL isSelected = selected;
    NSView* row = surface(NSMakeRect(16, rowY, kSidebarWidth - 32, 50), ^NSColor*(NSAppearance*) {
      return isSelected ? [[NSColor controlAccentColor] colorWithAlphaComponent:0.12]
                        : [NSColor clearColor];
    }, ^NSColor*(NSAppearance*) {
      return isSelected ? [[NSColor controlAccentColor] colorWithAlphaComponent:0.55]
                        : [NSColor clearColor];
    }, 10);
    [gSidebar addSubview:row];

    NSImageView* icon = [[NSImageView alloc] initWithFrame:NSMakeRect(10, 15, 20, 20)];
    icon.image = symbol(@"tv.fill", 18, [NSColor secondaryLabelColor]);
    icon.contentTintColor = selected ? [NSColor controlAccentColor]
                                     : [NSColor secondaryLabelColor];
    [row addSubview:icon];

    NSString* title = entry.name.empty() ? @"PlayStation 5"
                                         : [NSString stringWithUTF8String:entry.name.c_str()];
    NSTextField* titleField = label(title, 13, NSFontWeightMedium, [NSColor labelColor]);
    titleField.frame = NSMakeRect(38, 26, kSidebarWidth - 62, 18);
    titleField.lineBreakMode = NSLineBreakByTruncatingTail;
    [row addSubview:titleField];

    NSString* meta = entry.address.empty()
                         ? @"via PSN"
                         : [NSString stringWithUTF8String:entry.address.c_str()];
    NSTextField* metaField = label(meta, 11, NSFontWeightRegular,
                                   [NSColor secondaryLabelColor]);
    metaField.frame = NSMakeRect(38, 8, kSidebarWidth - 62, 16);
    metaField.lineBreakMode = NSLineBreakByTruncatingTail;
    [row addSubview:metaField];

    NSButton* hit = [NSButton buttonWithTitle:@"" target:gDelegate action:@selector(selectConsole:)];
    hit.frame = row.bounds;
    hit.bordered = NO;
    hit.tag = static_cast<NSInteger>(i);
    hit.title = @"";
    [row addSubview:hit];

    rowY -= 58;
  }

  if (gEntries.empty()) {
    NSTextField* empty = label(@"No console saved.", 12, NSFontWeightRegular,
                               [NSColor secondaryLabelColor]);
    empty.frame = NSMakeRect(28, rowY + 30, kSidebarWidth - 56, 18);
    [gSidebar addSubview:empty];
  }

  NSButton* add = [NSButton buttonWithTitle:@"Add a console"
                                     target:gDelegate
                                     action:@selector(reconfigure:)];
  add.bordered = NO;
  add.bezelStyle = NSBezelStyleInline;
  add.font = font(12, NSFontWeightMedium);
  add.contentTintColor = [NSColor controlAccentColor];
  add.frame = NSMakeRect(24, 52, kSidebarWidth - 48, 24);
  [gSidebar addSubview:add];
  addAppearanceControl(14);
}

void updateHomeChrome() {
  const BOOL running = gSessionTask != nil && gSessionTask.isRunning;
  if (gHomePlay != nil) {
    setPrimaryTitle(gHomePlay, running ? @"Stop" : @"Play");
    gHomePlay.image = whiteSymbol(running ? @"stop.fill" : @"play.fill", 13);
    gHomePlay.target = gDelegate;
    gHomePlay.action = running ? @selector(stopPlay:) : @selector(play:);
    gHomePlay.enabled = gHomePaired;
  }
  if (gHomePair != nil) gHomePair.enabled = !running && gHomePaired;
  if (gHomeNew != nil) gHomeNew.enabled = !running;
  if (gHomeSettingsButton != nil) gHomeSettingsButton.enabled = !running;
}

void renderHome() {
  gHomeScreen = true;
  clearView(gContent);
  clearView(gNav);
  renderHomeSidebar();

  reflet::AppConfig config = reflet::load_config();
  const bool psn_paired =
      !config.psn_refresh_token.empty() && !config.console_duid.empty();
  const bool local_paired =
      !config.regist_key_hex.empty() && !config.rp_key_hex.empty();
  const BOOL paired = psn_paired || local_paired;
  gHomePaired = paired;

  NSTextField* title = label(@"Your PS5", 26, NSFontWeightBold, [NSColor labelColor]);
  title.frame = NSMakeRect(kMargin, kWindowHeight - 104, kContentWidth, 34);
  [gContent addSubview:title];

  NSTextField* subtitle = label(
      paired ? @"Ready to stream on this Mac" : @"No console paired on this Mac",
      13, NSFontWeightRegular, [NSColor secondaryLabelColor]);
  subtitle.frame = NSMakeRect(kMargin, kWindowHeight - 132, kContentWidth, 20);
  [gContent addSubview:subtitle];

  NSView* hero = surface(NSMakeRect(kMargin, 170, kContentWidth, 310), ^NSColor*(NSAppearance* a) {
    return heroSurfaceColor(a);
  }, ^NSColor*(NSAppearance* a) {
    return heroHairlineColor(a);
  }, 16);
  [gContent addSubview:hero];

  NSView* iconBg = surface(NSMakeRect(24, 234, 52, 52), ^NSColor*(NSAppearance*) {
    return [[NSColor controlAccentColor] colorWithAlphaComponent:0.16];
  }, nil, 13);
  [hero addSubview:iconBg];
  NSImageView* icon = [[NSImageView alloc] initWithFrame:NSMakeRect(13, 13, 26, 26)];
  icon.image = symbol(@"gamecontroller.fill", 26, [NSColor labelColor]);
  icon.contentTintColor = [NSColor labelColor];
  [iconBg addSubview:icon];

  NSString* consoleTitle = @"PlayStation 5";
  for (const Entry& entry : gEntries) {
    const std::string key = entry.address.empty() ? entry.duid : entry.address;
    if (!gSelectedAddress.empty() && gSelectedAddress == key && !entry.name.empty()) {
      consoleTitle = [NSString stringWithUTF8String:entry.name.c_str()];
      break;
    }
  }
  NSTextField* consoleName = label(consoleTitle, 19, NSFontWeightSemibold,
                                   [NSColor labelColor]);
  consoleName.frame = NSMakeRect(90, 254, 300, 24);
  [hero addSubview:consoleName];

  NSString* hostText = config.host.empty()
                           ? (psn_paired ? @"Address managed by PSN" : @"Unknown address")
                           : [NSString stringWithUTF8String:config.host.c_str()];
  NSTextField* hostField = label(hostText, 12, NSFontWeightRegular,
                                 [NSColor secondaryLabelColor]);
  hostField.frame = NSMakeRect(90, 232, 300, 18);
  [hero addSubview:hostField];

  NSView* pill = surface(NSMakeRect(kContentWidth - 24 - 128, 252, 128, 26),
                         ^NSColor*(NSAppearance* a) {
    return heroBadgeColor(paired ? stateGreenColor(a) : stateAmberColor(a));
  }, nil, 13);
  [hero addSubview:pill];
  NSImageView* dot = [[NSImageView alloc] initWithFrame:NSMakeRect(11, 8, 10, 10)];
  dot.image = symbol(@"circle.fill", 10, [NSColor whiteColor]);
  dot.contentTintColor = paired ? stateGreenColor(currentAppearance())
                                : stateAmberColor(currentAppearance());
  [pill addSubview:dot];
  NSTextField* pillText = label(paired ? @"Paired" : @"Not set up", 12,
                                NSFontWeightMedium,
                                paired ? stateGreenColor(currentAppearance())
                                       : stateAmberColor(currentAppearance()));
  pillText.frame = NSMakeRect(27, 4, 94, 18);
  [pill addSubview:pillText];

  NSBox* rule = [[NSBox alloc] initWithFrame:NSMakeRect(24, 206, kContentWidth - 48, 1)];
  rule.boxType = NSBoxCustom;
  rule.borderWidth = 0;
  rule.fillColor = heroHairlineColor(currentAppearance());
  [hero addSubview:rule];

  struct Column { const char* label; NSString* value; };
  const Column columns[] = {
      {"RESOLUTION",
       [NSString stringWithFormat:@"%u × %u", config.width, config.height]},
      {"FRAME RATE", [NSString stringWithFormat:@"%u fps", config.fps]},
      {"BITRATE", [NSString stringWithFormat:@"%.0f Mbit/s",
                                             config.bitrate_kbps / 1000.0]},
      {"Dynamic range", config.hdr ? @"HDR" : @"SDR"},
  };
  const CGFloat columnWidth = (kContentWidth - 48) / 4.0;
  for (int i = 0; i < 4; ++i) {
    NSTextField* columnLabel =
        label([NSString stringWithUTF8String:columns[i].label], 10, NSFontWeightSemibold,
              [NSColor secondaryLabelColor]);
    columnLabel.frame = NSMakeRect(24 + i * columnWidth, 168, columnWidth - 12, 14);
    [hero addSubview:columnLabel];

    NSTextField* columnValue = label(columns[i].value, 14, NSFontWeightMedium,
                                     [NSColor labelColor]);
    columnValue.frame = NSMakeRect(24 + i * columnWidth, 144, columnWidth - 12, 20);
    [hero addSubview:columnValue];
  }

  NSBox* rule2 = [[NSBox alloc] initWithFrame:NSMakeRect(24, 116, kContentWidth - 48, 1)];
  rule2.boxType = NSBoxCustom;
  rule2.borderWidth = 0;
  rule2.fillColor = heroHairlineColor(currentAppearance());
  [hero addSubview:rule2];

  NSString* source = psn_paired
                         ? @"Session controlled remotely over PSN"
                         : (local_paired ? @"Session on the local network"
                                         : @"Pair a PS5 to get started");
  NSTextField* sourceField = label(source, 12, NSFontWeightRegular,
                                   [NSColor secondaryLabelColor]);
  sourceField.frame = NSMakeRect(24, 60, kContentWidth - 48, 18);
  [hero addSubview:sourceField];

  NSButton* play = primaryButton(paired ? @"Play" : @"Connect a PS5");
  play.target = gDelegate;
  play.action = paired ? @selector(play:) : @selector(reconfigure:);
  play.frame = NSMakeRect(kMargin, 108, 170, 40);
  play.image = whiteSymbol(paired ? @"play.fill" : @"plus", 13);
  play.imagePosition = NSImageLeading;
  [gContent addSubview:play];
  gHomePlay = play;

  NSButton* settings = secondaryButton(@"Settings");
  settings.target = gDelegate;
  settings.action = @selector(settings:);
  settings.frame = NSMakeRect(kMargin + 178, 111, 116, 34);
  [gContent addSubview:settings];
  gHomeSettingsButton = settings;

  NSButton* pair = secondaryButton(@"Re-pair");
  pair.target = gDelegate;
  pair.action = @selector(retryPairing:);
  pair.frame = NSMakeRect(kMargin + 302, 111, 124, 34);
  pair.enabled = paired;
  [gContent addSubview:pair];
  gHomePair = pair;

  NSButton* newConsole = secondaryButton(@"New PS5");
  newConsole.target = gDelegate;
  newConsole.action = @selector(reconfigure:);
  newConsole.frame = NSMakeRect(kMargin + 434, 111, 136, 34);
  [gContent addSubview:newConsole];
  gHomeNew = newConsole;

  gStatusLine = label(@"", 12, NSFontWeightRegular, [NSColor secondaryLabelColor]);
  gStatusLine.frame = NSMakeRect(kMargin, 72, kContentWidth, 20);
  [gContent addSubview:gStatusLine];

  updateHomeChrome();
}

void render() {
  gHomeScreen = false;
  clearView(gContent);
  clearView(gNav);
  if (gHomeSettings) {
    renderHomeSidebar();
  } else {
    renderSidebar();
  }

  switch (gState.step) {
    case reflet::OnboardingStep::welcome:
      renderWelcome();
      break;
    case reflet::OnboardingStep::console:
      renderConsole();
      break;
    case reflet::OnboardingStep::psn:
      renderPsn();
      break;
    case reflet::OnboardingStep::quality:
      renderQuality();
      break;
    case reflet::OnboardingStep::done:
      renderDone();
      break;
  }
  renderNav(gState.step);
}

void setStep(reflet::OnboardingStep step) {
  gState.step = step;
  render();
}

void updateDiscoveryStatus(NSString* text, BOOL spinning) {
  gDiscoveryMessage = text.UTF8String;
  gDiscoverySpinning = spinning == YES;
  if (gDiscoveryStatus) gDiscoveryStatus.stringValue = text;
  if (gDiscoverySpinner) {
    if (spinning) {
      [gDiscoverySpinner startAnimation:nil];
    } else {
      [gDiscoverySpinner stopAnimation:nil];
    }
  }
}

void rebuildConsoleCards() {
  if (!gConsoleList) return;
  clearView(gConsoleList);
  if (gEntries.empty()) {
    NSTextField* empty = wrappedLabel(
        @"No console detected yet. Check that the PS5 is on, "
        @"on the same Wi-Fi, and that Remote Play is enabled in its settings.",
        12, [NSColor secondaryLabelColor]);
    empty.frame = NSMakeRect(0, gConsoleList.bounds.size.height - 50,
                             gConsoleList.bounds.size.width, 50);
    [gConsoleList addSubview:empty];
    return;
  }
  for (std::size_t i = 0; i < gEntries.size(); ++i) {
    const Entry& entry = gEntries[i];
    BOOL selected = !gSelectedAddress.empty() &&
                    (gSelectedAddress == entry.address ||
                     (!entry.duid.empty() && gSelectedAddress == entry.duid));
    NSString* title = [NSString stringWithUTF8String:entry.name.c_str()];
    NSString* subtitle = entry.address.empty()
                             ? @"Listed via PSN — turn it on, on the same network"
                             : [NSString stringWithFormat:@"%s", entry.address.c_str()];
    NSButton* button = radioCard(title, subtitle, selected, gDelegate,
                                 @selector(selectConsole:), static_cast<NSInteger>(i),
                                 gConsoleList.bounds.size.width);
    NSView* container = button.superview;
    container.frame = NSMakeRect(0, gConsoleList.bounds.size.height - 68 - i * 78,
                                 gConsoleList.bounds.size.width, 68);
    [gConsoleList addSubview:container];
  }
}

}  // namespace

void reflet_appearance_changed() {
  if (gWindow == nil) return;
  if (gHomeScreen) {
    renderHome();
  } else {
    render();
  }
}

@implementation WizardDelegate

- (void)start:(id)sender {
  (void)sender;
  setStep(reflet::OnboardingStep::console);
  [self search:nil];
}

- (void)next:(id)sender {
  (void)sender;
  auto can = reflet::onboarding_can_advance(gState);
  if (!can) {
    if (gStatusLine) gStatusLine.stringValue = [NSString stringWithUTF8String:
        can.error().message.c_str()];
    else NSBeep();
    return;
  }
  setStep(reflet::onboarding_next(gState));
  if (gState.step == reflet::OnboardingStep::console && gEntries.empty()) {
    [self search:nil];
  }
}

- (void)back:(id)sender {
  (void)sender;
  if (gHomeSettings) {
    gHomeSettings = false;
    renderHome();
    return;
  }
  setStep(reflet::onboarding_previous(gState));
}

- (void)search:(id)sender {
  (void)sender;
  if (gSearching) return;
  gSearching = YES;
  updateDiscoveryStatus(@"Searching the local network…", YES);
  dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{
    auto hosts = reflet::discover_consoles(std::chrono::milliseconds(2500));
    dispatch_async(dispatch_get_main_queue(), ^{
      gSearching = NO;
      for (const auto& host : hosts) {
        bool known = false;
        for (const auto& entry : gEntries) {
          if (!entry.address.empty() && entry.address == host.address) known = true;
        }
        if (known) continue;
        Entry entry;
        entry.address = host.address;
        entry.name = host.name.empty() ? host.address : host.name;
        entry.label = entry.name + " — " + host.address;
        gEntries.push_back(entry);
      }
      if (!gEntries.empty() && gSelectedAddress.empty()) {
        gSelectedAddress = gEntries.front().address;
        gState.console_selected = true;
      }
      rebuildConsoleCards();
      if (gEntries.empty()) {
        std::string networks;
        for (const auto& address : reflet::local_ipv4_addresses()) {
          if (!networks.empty()) networks += ", ";
          networks += address;
        }
        updateDiscoveryStatus([NSString stringWithFormat:
            @"No console found (network: %s).", networks.c_str()], NO);
      } else {
        updateDiscoveryStatus([NSString stringWithFormat:@"%zu console(s) detected.",
                                                         gEntries.size()], NO);
      }
      render();
    });
  });
}

- (void)selectConsole:(id)sender {
  NSInteger index = [sender tag];
  if (index < 0 || index >= static_cast<NSInteger>(gEntries.size())) return;
  const Entry& entry = gEntries[index];
  gSelectedAddress = entry.address.empty() ? entry.duid : entry.address;
  gState.console_selected = true;
  reflet::AppConfig config = reflet::load_config();
  if (!entry.address.empty()) config.host = entry.address;
  if (!entry.duid.empty()) config.console_duid = entry.duid;
  reflet::save_config(config);
  rebuildConsoleCards();
  if (gHomeScreen) {
    renderHome();
  } else {
    render();
  }
}

- (void)openSony:(id)sender {
  (void)sender;
  reflet::AppConfig config = reflet::load_config();
  if (config.client_duid.empty() || config.client_duid.rfind("0000000a", 0) == 0) {
    config.client_duid = reflet::make_client_duid();
    reflet::save_config(config);
  }
  const std::string url = reflet::psn_authorize_url(config.client_duid);
  [[NSWorkspace sharedWorkspace]
      openURL:[NSURL URLWithString:[NSString stringWithUTF8String:url.c_str()]]];
}

- (void)verifyPsn:(id)sender {
  (void)sender;
  std::string input = gNpssoField.stringValue.UTF8String;
  auto trim = [](std::string value) {
    while (!value.empty() && (value.back() == ' ' || value.back() == '\n' ||
                              value.back() == '\r' || value.back() == '\t')) {
      value.pop_back();
    }
    std::size_t start = 0;
    while (start < value.size() && (value[start] == ' ' || value[start] == '\n' ||
                                    value[start] == '\r' || value[start] == '\t')) {
      ++start;
    }
    return value.substr(start);
  };
  input = trim(input);
  std::size_t codePos = input.find("code=");
  if (codePos != std::string::npos) {
    input = input.substr(codePos + 5);
    std::size_t amp = input.find('&');
    if (amp != std::string::npos) input = input.substr(0, amp);
  } else if (input.size() >= 50) {
    gPsnStatus.stringValue =
        @"Paste the redirect URL (code=…), not an NPSSO: NPSSO does not authorize "
         "the Remote Play session.";
    gPsnStatus.textColor = [NSColor systemOrangeColor];
    return;
  }
  if (input.empty()) {
    gPsnStatus.stringValue = @"Paste the redirect URL from the Sony button.";
    gPsnStatus.textColor = [NSColor systemOrangeColor];
    return;
  }
  reflet::AppConfig currentConfig = reflet::load_config();
  if (currentConfig.client_duid.empty() ||
      currentConfig.client_duid.rfind("0000000a", 0) == 0) {
    currentConfig.client_duid = reflet::make_client_duid();
    reflet::save_config(currentConfig);
  }
  [gPsnSpinner startAnimation:nil];
  gPsnStatus.stringValue = @"Connecting to PSN…";
  gPsnStatus.textColor = [NSColor secondaryLabelColor];
  const std::string code = input;
  const std::string duid = currentConfig.client_duid;
  dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{
    auto session = reflet::psn_login_code(code, duid);
    dispatch_async(dispatch_get_main_queue(), ^{
      [gPsnSpinner stopAnimation:nil];
      if (!session) {
        gPsnStatus.stringValue = [NSString stringWithFormat:@"Failed: %s",
                                                            session.error().message.c_str()];
        gPsnStatus.textColor = [NSColor systemRedColor];
        return;
      }
      gAccountId = session.value().account_id_base64;
      gAccountDecimal = session.value().account_id_decimal;
      gAccessToken = session.value().access_token;
      gPsnLabel = gAccountId.empty() ? "PSN account connected" : ("Compte PSN · " + gAccountId);
      reflet::AppConfig config = reflet::load_config();
      if (config.console_duid.empty() && session.value().consoles.size() == 1) {
        config.console_duid = session.value().consoles.front().duid;
      }
      for (const auto& console : session.value().consoles) {
        bool known = false;
        for (const auto& entry : gEntries) {
          if (!entry.duid.empty() && entry.duid == console.duid) known = true;
        }
        if (known) continue;
        Entry entry;
        entry.duid = console.duid;
        entry.name = console.name;
        entry.label = console.name + " (PSN)";
        entry.remote_play_enabled = console.remote_play_enabled;
        gEntries.push_back(entry);
      }
      if (!gAccountId.empty()) config.account_id = gAccountId;
      if (!session.value().refresh_token.empty()) {
        config.psn_refresh_token = session.value().refresh_token;
      }
      reflet::save_config(config);
      gState.psn_connected = true;
      if (!gAccessToken.empty()) {
        gPsnStatus.stringValue = [NSString stringWithFormat:@"Connected · %s",
                                                           gPsnLabel.c_str()];
      } else {
        gPsnStatus.stringValue = [NSString stringWithFormat:
            @"Account identified · %s. Use the Remote Play sign-in page to "
            @"authorize the session, then paste the code.",
            gPsnLabel.c_str()];
      }
      gPsnStatus.textColor = [NSColor systemGreenColor];
      render();
    });
  });
}

- (void)selectPreset:(id)sender {
  gState.preset = static_cast<int>([sender tag]);
  reflet::QualityPreset preset = reflet::quality_preset(gState.preset);
  gState.hdr = preset.hdr;
  gCustomBitrate = preset.bitrate_kbps / 1000.0;
  render();
}

- (void)bitrateChanged:(id)sender {
  (void)sender;
  gCustomBitrate = gBitrate.doubleValue;
  if (gBitrateLabel) {
    gBitrateLabel.stringValue = [NSString stringWithFormat:@"%.0f Mbit/s", gBitrate.doubleValue];
  }
  if (gQualitySummary) {
    reflet::QualityPreset preset = reflet::quality_preset(gState.preset);
    gQualitySummary.stringValue = [NSString stringWithFormat:
        @"%u × %u · %u fps · %.0f Mbit/s%@", preset.width, preset.height, preset.fps,
        gBitrate.doubleValue, gState.hdr ? @" · HDR" : @""];
  }
}

- (void)hdrChanged:(id)sender {
  (void)sender;
  gState.hdr = gHdrSwitch.state == NSControlStateValueOn;
  if (gQualitySummary) {
    reflet::QualityPreset preset = reflet::quality_preset(gState.preset);
    gQualitySummary.stringValue = [NSString stringWithFormat:
        @"%u × %u · %u fps · %.0f Mbit/s%@", preset.width, preset.height, preset.fps,
        gBitrate ? gBitrate.doubleValue : preset.bitrate_kbps / 1000.0,
        gState.hdr ? @" · HDR" : @""];
  }
}

- (void)finish:(id)sender {
  (void)sender;
  reflet::AppConfig config = reflet::load_config();
  reflet::QualityPreset preset = reflet::quality_preset(gState.preset);
  config.width = preset.width;
  config.height = preset.height;
  config.fps = preset.fps;
  config.bitrate_kbps = gCustomBitrate > 0
                            ? static_cast<std::uint32_t>(gCustomBitrate * 1000)
                            : preset.bitrate_kbps;
  config.hdr = gState.hdr;
  if (!gAccountId.empty()) config.account_id = gAccountId;
  if (!gSelectedAddress.empty()) config.host = gSelectedAddress;
  reflet::save_config(config);
  gHomeSettings = false;
  renderHome();
}

- (void)settings:(id)sender {
  (void)sender;
  reflet::AppConfig config = reflet::load_config();
  int preset = 0;
  bool exact = false;
  for (int i = 0; i < 3; ++i) {
    const auto candidate = reflet::quality_preset(i);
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
      const auto candidate = reflet::quality_preset(i);
      if (candidate.width == config.width && candidate.height == config.height &&
          candidate.fps == config.fps) {
        preset = i;
        break;
      }
    }
  }
  gState.preset = preset;
  gState.hdr = config.hdr;
  gCustomBitrate = config.bitrate_kbps > 0 ? config.bitrate_kbps / 1000.0
                                           : reflet::quality_preset(preset).bitrate_kbps / 1000.0;
  gHomeSettings = true;
  gState.step = reflet::OnboardingStep::quality;
  render();
}

- (void)appearanceChanged:(id)sender {
  NSSegmentedControl* control = (NSSegmentedControl*)sender;
  const NSInteger index = control.selectedSegment;
  static const char* modes[] = {"light", "auto", "dark"};
  if (index < 0 || index > 2) return;
  gAppearanceMode = modes[index];
  reflet::AppConfig config = reflet::load_config();
  config.appearance = gAppearanceMode;
  reflet::save_config(config);
  apply_appearance_mode(gAppearanceMode);
  if (gHomeScreen) {
    renderHome();
  } else {
    render();
  }
}

- (void)reconfigure:(id)sender {
  (void)sender;
  gState.step = reflet::OnboardingStep::welcome;
  render();
}

- (void)retryPairing:(id)sender {
  (void)sender;
  reflet::AppConfig config = reflet::load_config();
  if (config.console_duid.empty()) {
    gStatusLine.stringValue = @"Unknown console PSN ID: reconnect your PSN account.";
    gStatusLine.textColor = [NSColor systemOrangeColor];
    return;
  }
  if (gAccessToken.empty() || gAccountDecimal.empty()) {
    gStatusLine.stringValue = @"Reconnect your PSN account: the token stays in memory for pairing.";
    gStatusLine.textColor = [NSColor systemOrangeColor];
    return;
  }

  gStatusLine.stringValue = @"Preparing the PSN session…";
  gStatusLine.textColor = [NSColor secondaryLabelColor];
  if (config.client_duid.empty() || config.client_duid.rfind("0000000a", 0) == 0) {
    config.client_duid = reflet::make_client_duid();
    reflet::save_config(config);
  }
  const std::string token = gAccessToken;
  const std::string account = gAccountDecimal;
  const std::string duid = config.console_duid;
  const std::string clientDuid = config.client_duid;
  const std::string accountBase64 = config.account_id;
  dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{
    std::string lastError;
    for (int attempt = 1; attempt <= 3; ++attempt) {
      const int attemptNumber = attempt;
      dispatch_async(dispatch_get_main_queue(), ^{
        gStatusLine.stringValue =
            [NSString stringWithFormat:@"PSN attempt %d/3…", attemptNumber];
        gStatusLine.textColor = [NSColor secondaryLabelColor];
      });

      auto data = reflet::psn_remote_play_data(token, account, duid, clientDuid);
      if (!data) {
        lastError = data.error().message;
        if (attempt < 3) {
          std::this_thread::sleep_for(std::chrono::seconds(5));
          continue;
        }
        break;
      }
      dispatch_async(dispatch_get_main_queue(), ^{
        gStatusLine.stringValue = @"PSN session established, registering RUDP…";
      });

      reflet::RegistrationInput input;
      input.host = data.value().local_ip;
      input.account_id_base64 = accountBase64;
      input.psn = true;
      input.psn_custom_data1 = data.value().custom_data1;
      input.psn_data1 = data.value().data1;
      input.psn_data2 = data.value().data2;
      auto paired = reflet::register_console_psn(
          input, reflet::RegistrationMode::AccountId, data.value().ctrl_socket,
          "remoteplay Windows");
      const std::string consoleHost = data.value().console_ip;
      reflet::psn_delete_session(token, data.value().session_id);
      if (!paired) {
        lastError = paired.error().message;
        if (attempt < 3) {
          std::this_thread::sleep_for(std::chrono::seconds(5));
          continue;
        }
        break;
      }
      const std::string registHex = reflet::hex_encode(paired.value().rp_regist_key);
      const std::string rpHex = reflet::hex_encode(paired.value().rp_key);
      dispatch_async(dispatch_get_main_queue(), ^{
        reflet::AppConfig saved = reflet::load_config();
        saved.host = consoleHost;
        saved.stream_mode = "psn";
        saved.regist_key_hex = registHex;
        saved.rp_key_hex = rpHex;
        reflet::save_config(saved);
        gStatusLine.stringValue = @"Console paired.";
        gStatusLine.textColor = [NSColor systemGreenColor];
        renderHome();
      });
      return;
    }
    const std::string finalError = lastError;
    dispatch_async(dispatch_get_main_queue(), ^{
      gStatusLine.stringValue =
          [NSString stringWithFormat:@"PSN : %s", finalError.c_str()];
      gStatusLine.textColor = [NSColor systemRedColor];
    });
  });
}

- (void)stopPlay:(id)sender {
  (void)sender;
  if (gSessionTask != nil && gSessionTask.isRunning) {
    [gSessionTask terminate];
    gStatusLine.stringValue = @"Stopping the session…";
    gStatusLine.textColor = [NSColor secondaryLabelColor];
    updateHomeChrome();
  }
}

- (void)play:(id)sender {
  (void)sender;
  reflet::AppConfig config = reflet::load_config();
  const bool psn =
      config.stream_mode == "psn" ||
      (config.stream_mode.empty() && !config.psn_refresh_token.empty() &&
       !config.console_duid.empty());
  if (psn) {
    if (config.psn_refresh_token.empty() || config.console_duid.empty()) {
      gStatusLine.stringValue = @"PSN account or console not paired.";
      return;
    }
  } else if (config.host.empty() || config.regist_key_hex.empty() ||
             config.rp_key_hex.empty()) {
    gStatusLine.stringValue = @"Console not paired.";
    return;
  }
  config.bitrate_kbps = gBitrate ? static_cast<std::uint32_t>(gBitrate.doubleValue * 1000)
                                 : config.bitrate_kbps;
  config.hdr = gState.hdr;
  reflet::save_config(config);

  char executable[4096];
  uint32_t executable_size = sizeof(executable);
  if (_NSGetExecutablePath(executable, &executable_size) != 0) {
    gStatusLine.stringValue = @"Could not locate the executable.";
    return;
  }

  NSMutableArray<NSString*>* arguments = [NSMutableArray array];
  if (psn) {
    [arguments addObject:@"--psn-play"];
  } else {
    [arguments addObjectsFromArray:@[
      @"--host", [NSString stringWithUTF8String:config.host.c_str()],
      @"--regist-key", [NSString stringWithUTF8String:config.regist_key_hex.c_str()],
      @"--rp-key", [NSString stringWithUTF8String:config.rp_key_hex.c_str()]
    ]];
  }
  [arguments addObjectsFromArray:@[
    @"--fps", [NSString stringWithFormat:@"%u", config.fps],
    @"--bitrate-kbps", [NSString stringWithFormat:@"%u", config.bitrate_kbps],
    @"--width", [NSString stringWithFormat:@"%u", config.width],
    @"--height", [NSString stringWithFormat:@"%u", config.height],
    (config.hdr ? @"--hdr" : @"--no-hdr"),
    @"--view"
  ]];

  if (gSessionTask != nil && gSessionTask.isRunning) {
    gStatusLine.stringValue = @"A session is already running.";
    return;
  }

  NSTask* task = [[NSTask alloc] init];
  task.executableURL = [NSURL fileURLWithPath:[NSString stringWithUTF8String:executable]];
  task.arguments = arguments;

  NSString* logPath = [NSTemporaryDirectory() stringByAppendingPathComponent:@"reflet-session.log"];
  [@"" writeToFile:logPath atomically:YES encoding:NSUTF8StringEncoding error:nil];
  NSFileHandle* logHandle = [NSFileHandle fileHandleForWritingAtPath:logPath];
  if (logHandle != nil) {
    task.standardOutput = logHandle;
    task.standardError = logHandle;
  }

  task.terminationHandler = ^(NSTask* finished) {
    dispatch_async(dispatch_get_main_queue(), ^{
      gSessionTask = nil;
      NSString* detail = @"";
      NSString* text = [NSString stringWithContentsOfFile:logPath
                                                 encoding:NSUTF8StringEncoding
                                                    error:nil];
      NSArray<NSString*>* lines = [text componentsSeparatedByCharactersInSet:
          [NSCharacterSet newlineCharacterSet]];
      for (NSInteger i = (NSInteger)lines.count - 1; i >= 0; --i) {
        NSString* line = [lines[i] stringByTrimmingCharactersInSet:
            [NSCharacterSet whitespaceAndNewlineCharacterSet]];
        if (line.length == 0) continue;
        if ([line containsString:@"psn: session deleted"] ||
            [line containsString:@"psn: session restored"] ||
            [line containsString:@"psn: ws "] ||
            [line containsString:@"psn: waiting "]) {
          continue;
        }
        detail = line;
        break;
      }
      [gWindow makeKeyAndOrderFront:nil];
      [NSApp activateIgnoringOtherApps:YES];
      // The stream HUD can change the quality settings; refresh the card so the
      // new values are visible without reopening the app.
      if (gHomeScreen) renderHome();
      if (finished.terminationStatus == 0) {
        gStatusLine.stringValue = detail.length > 0
                                      ? [NSString stringWithFormat:@"Session ended: %@", detail]
                                      : @"Session ended.";
        gStatusLine.textColor = [NSColor secondaryLabelColor];
      } else {
        gStatusLine.stringValue = detail.length > 0
                                      ? [NSString stringWithFormat:@"Session failed: %@", detail]
                                      : @"The session failed (see the logs).";
        gStatusLine.textColor = [NSColor systemRedColor];
      }
      updateHomeChrome();
    });
  };

  NSError* error = nil;
  if (![task launchAndReturnError:&error]) {
    gStatusLine.stringValue = [NSString stringWithFormat:@"Could not launch: %@",
                                                         error.localizedDescription];
    gStatusLine.textColor = [NSColor systemRedColor];
    return;
  }
  [logHandle closeFile];
  gSessionTask = task;
  gStatusLine.stringValue = @"Session running…";
  gStatusLine.textColor = [NSColor secondaryLabelColor];
  updateHomeChrome();
}

@end

namespace reflet {

int run_ui() {
  @autoreleasepool {
    [NSApplication sharedApplication];
    [NSApp setActivationPolicy:NSApplicationActivationPolicyRegular];
    const reflet::AppConfig startup = reflet::load_config();
    gAppearanceMode = startup.appearance;
    if (const char* forced = getenv("REFLET_APPEARANCE")) gAppearanceMode = forced;
    apply_appearance_mode(gAppearanceMode);

    NSMenu* menuBar = [[NSMenu alloc] init];
    NSMenuItem* appItem = [[NSMenuItem alloc] init];
    [menuBar addItem:appItem];
    NSMenu* appMenu = [[NSMenu alloc] init];
    [appMenu addItemWithTitle:@"About Reflet"
                      action:@selector(orderFrontStandardAboutPanel:)
               keyEquivalent:@""];
    [appMenu addItem:[NSMenuItem separatorItem]];
    [appMenu addItemWithTitle:@"Quit Reflet" action:@selector(terminate:) keyEquivalent:@"q"];
    [appItem setSubmenu:appMenu];
    [NSApp setMainMenu:menuBar];

    NSRect frame = NSMakeRect(0, 0, kWindowWidth, kWindowHeight);
    gWindow = [[NSWindow alloc] initWithContentRect:frame
                                          styleMask:(NSWindowStyleMaskTitled |
                                                     NSWindowStyleMaskClosable |
                                                     NSWindowStyleMaskMiniaturizable)
                                            backing:NSBackingStoreBuffered
                                              defer:NO];
    [gWindow setTitle:@"Reflet"];
    [gWindow setReleasedWhenClosed:NO];

    NSView* root = [[RootView alloc] initWithFrame:frame];

    NSVisualEffectView* sidebar = [[NSVisualEffectView alloc] initWithFrame:
        NSMakeRect(0, 0, kSidebarWidth, kWindowHeight)];
    sidebar.material = NSVisualEffectMaterialSidebar;
    sidebar.blendingMode = NSVisualEffectBlendingModeBehindWindow;
    sidebar.state = NSVisualEffectStateActive;
    [root addSubview:sidebar];
    gSidebar = sidebar;

    NSView* separator = surface(NSMakeRect(kSidebarWidth, 0, 1, kWindowHeight),
                                ^NSColor*(NSAppearance*) {
      return separatorColor();
    }, nil, 0);
    [root addSubview:separator];

    gContent = [[NSView alloc] initWithFrame:
        NSMakeRect(kSidebarWidth, 60, kWindowWidth - kSidebarWidth, kWindowHeight - 60)];
    [root addSubview:gContent];

    gNav = surface(NSMakeRect(kSidebarWidth, 0, kWindowWidth - kSidebarWidth, 60),
                   ^NSColor*(NSAppearance*) {
      return [NSColor windowBackgroundColor];
    }, nil, 0);
    [root addSubview:gNav];

    WizardDelegate* delegate = [[WizardDelegate alloc] init];
    gDelegate = delegate;

    gState = reflet::OnboardingState{};
    if (const char* preview = getenv("REFLET_STEP")) {
      int step = atoi(preview);
      if (step < 0) step = 0;
      if (step > 5) step = 5;
      gState.step = static_cast<reflet::OnboardingStep>(step);
      gState.console_selected = step >= 1;
      gState.psn_connected = step >= 2;
      if (step >= 1) gSelectedAddress = "192.168.1.171";
      if (step >= 2) {
        gAccountId = "dQNx8NR30XE=";
        gPsnLabel = "Compte PSN · dQNx8NR30XE=";
      }
    }
    reflet::AppConfig saved = reflet::load_config();
    if (!saved.account_id.empty()) {
      gAccountId = saved.account_id;
      gPsnLabel = "Compte PSN · " + saved.account_id;
    }
    // Show the known console right away, before (and even if) the PSN refresh
    // fails: the saved pairing is enough to render and select it.
    if (gEntries.empty() && !saved.console_duid.empty()) {
      Entry entry;
      entry.duid = saved.console_duid;
      entry.address = saved.host;
      entry.name = "PS5";
      entry.label = "PS5 (PSN)";
      entry.remote_play_enabled = true;
      gEntries.push_back(entry);
      if (gSelectedAddress.empty()) {
        gSelectedAddress = entry.address.empty() ? entry.duid : entry.address;
        gState.console_selected = true;
      }
    }

    const bool has_saved_console =
        (!saved.console_duid.empty() || !saved.host.empty() ||
         !saved.regist_key_hex.empty()) &&
        (!saved.psn_refresh_token.empty() ||
         (!saved.regist_key_hex.empty() && !saved.rp_key_hex.empty()));
    if (has_saved_console && getenv("REFLET_STEP") == nullptr) {
      gState.step = reflet::OnboardingStep::done;
      renderHome();
    } else {
      render();
    }
    if (!saved.psn_refresh_token.empty()) {
      const std::string refreshToken = saved.psn_refresh_token;
      dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{
        auto session = reflet::psn_refresh(refreshToken);
        if (!session) {
          const std::string refreshError = session.error().message;
          dispatch_async(dispatch_get_main_queue(), ^{
            NSLog(@"psn: refresh failed at startup: %s", refreshError.c_str());
          });
          return;
        }
        dispatch_async(dispatch_get_main_queue(), ^{
          gAccountId = session.value().account_id_base64;
          gAccountDecimal = session.value().account_id_decimal;
          gAccessToken = session.value().access_token;
          gPsnLabel = "Compte PSN · " + gAccountId;
          reflet::AppConfig config = reflet::load_config();
          config.account_id = gAccountId;
          if (!session.value().refresh_token.empty()) {
            config.psn_refresh_token = session.value().refresh_token;
          }
          if (config.console_duid.empty() && session.value().consoles.size() == 1) {
            config.console_duid = session.value().consoles.front().duid;
          }
          for (const auto& console : session.value().consoles) {
            bool known = false;
            for (const auto& entry : gEntries) {
              if (!entry.duid.empty() && entry.duid == console.duid) known = true;
            }
            if (known) continue;
            Entry entry;
            entry.duid = console.duid;
            entry.name = console.name;
            entry.label = console.name + " (PSN)";
            entry.remote_play_enabled = console.remote_play_enabled;
            gEntries.push_back(entry);
          }
          if (!gEntries.empty() && gSelectedAddress.empty()) {
            const Entry& first = gEntries.front();
            gSelectedAddress = first.address.empty() ? first.duid : first.address;
            gState.console_selected = true;
          }
          reflet::save_config(config);
          gState.psn_connected = true;
          rebuildConsoleCards();
          if (gHomeScreen) {
            renderHome();
          } else {
            render();
          }
          NSLog(@"psn: session restored at startup");
        });
      });
    }
    if (getenv("REFLET_STEP") && atoi(getenv("REFLET_STEP")) == 5) {
      renderHome();
    }
    if (getenv("REFLET_HOME_SETTINGS")) {
      [delegate settings:nil];
    }

    if (getenv("REFLET_SELFTEST")) {
      stCheck(gState.step == reflet::OnboardingStep::welcome, @"starts on Welcome");

      Entry fake;
      fake.name = "PS5 test";
      fake.address = "192.0.2.50";
      fake.label = "PS5 test — 192.0.2.50";
      gEntries.push_back(fake);

      [delegate next:nil];
      stCheck(gState.step == reflet::OnboardingStep::console, @"Welcome → Console");

      NSButton* consoleButton = [[NSButton alloc] init];
      consoleButton.tag = 0;
      [delegate selectConsole:consoleButton];
      stCheck(gState.console_selected, @"console selection remembered");

      [delegate next:nil];
      stCheck(gState.step == reflet::OnboardingStep::psn, @"Console → PSN account");

      [delegate next:nil];
      stCheck(gState.step == reflet::OnboardingStep::psn,
              @"PSN blocks advancing until the account is connected");

      gState.psn_connected = true;
      gAccountId = "dQNx8NR30XE=";
      render();
      [delegate next:nil];
      stCheck(gState.step == reflet::OnboardingStep::quality, @"PSN → Quality");

      NSButton* presetButton = [[NSButton alloc] init];
      presetButton.tag = 1;
      [delegate selectPreset:presetButton];
      stCheck(gState.preset == 1, @"Performance preset selected");
      stCheck(gState.hdr, @"HDR enabled by the Performance preset");

      [delegate next:nil];
      stCheck(gState.step == reflet::OnboardingStep::done, @"Quality → Ready");

      [delegate back:nil];
      stCheck(gState.step == reflet::OnboardingStep::quality, @"Back from Ready");

      [delegate next:nil];
      [delegate finish:nil];
      stCheck(gState.step == reflet::OnboardingStep::done, @"finish saves the configuration");

      [delegate retryPairing:nil];
      stCheck(!gStatusLine.stringValue.length == 0,
              @"PSN pairing without a token shows guidance");

      reflet::AppConfig saved = reflet::load_config();
      stCheck(saved.width == 1920 && saved.height == 1080, @"1080p resolution saved");
      stCheck(saved.bitrate_kbps == 50000, @"Performance bitrate saved");

      // Home settings: reopening quality from an already-paired console must
      // start from the saved config, save, and come back to the home card.
      [delegate settings:nil];
      stCheck(gHomeSettings && gState.step == reflet::OnboardingStep::quality,
              @"Settings opens quality from home");
      NSButton* economyButton = [[NSButton alloc] init];
      economyButton.tag = 2;
      [delegate selectPreset:economyButton];
      stCheck(gState.preset == 2, @"Settings: Data saver preset selected");
      [delegate finish:nil];
      stCheck(!gHomeSettings && gHomeScreen, @"Save closes settings");
      reflet::AppConfig tuned = reflet::load_config();
      stCheck(tuned.bitrate_kbps == 15000, @"Settings: Data saver bitrate saved");

      NSLog(@"SELFTEST DONE failures=%d", gSelfTestFailures);
      exit(gSelfTestFailures == 0 ? 0 : 1);
    }

    [gWindow setContentView:root];
    [gWindow center];
    [gWindow makeKeyAndOrderFront:nil];
    [NSApp activateIgnoringOtherApps:YES];

    [NSApp run];
  }
  return 0;
}

}  // namespace reflet

#else

namespace reflet {
int run_ui() { return 1; }
}  // namespace reflet

#endif
