#include "reflet/renderer.hpp"

#if defined(__APPLE__)
#include "reflet/stream_settings.hpp"
#endif

#if defined(__APPLE__)
#import <AppKit/AppKit.h>
#import <Metal/Metal.h>
#import <QuartzCore/CAMetalLayer.h>
#include <CoreVideo/CoreVideo.h>
#endif

#if defined(__APPLE__)
namespace {
void (*g_stream_shortcut_handler)(int shortcut) = nullptr;
void (*g_stream_volume_handler)(int volume) = nullptr;
void (*g_stream_mute_handler)(int unused) = nullptr;
}  // namespace

@class StreamHud;

// Overlay controls for the live session: volume, mute, fullscreen, settings.
// It sits above the Metal layer, appears on mouse movement and hides itself so
// it never covers the picture during play.
@interface StreamHud : NSView
@property(nonatomic, assign) NSSlider* volumeSlider;
@property(nonatomic, assign) NSButton* muteButton;
@property(nonatomic, assign) NSButton* fullscreenButton;
@property(nonatomic, assign) NSTextField* statusLabel;
@property(nonatomic, assign) NSTimer* hideTimer;
@end

@interface StreamView : NSView
@property(nonatomic, assign) CAMetalLayer* metalLayer;
@property(nonatomic, assign) StreamHud* hud;
@property(nonatomic, assign) NSTrackingArea* mouseTracking;
@property(nonatomic, assign) NSTimeInterval hudHideAt;
@end

@implementation StreamHud
- (instancetype)initWithFrame:(NSRect)frame {
  self = [super initWithFrame:frame];
  if (self == nil) return nil;
  [self setWantsLayer:YES];
  self.layer.cornerRadius = 12.0;
  self.layer.backgroundColor =
      [[NSColor colorWithCalibratedWhite:0.06 alpha:0.78] CGColor];

  NSButton* mute = [NSButton buttonWithTitle:@"" target:self action:@selector(toggleMute:)];
  mute.bordered = NO;
  mute.image = [NSImage imageWithSystemSymbolName:@"speaker.wave.2.fill"
                         accessibilityDescription:@"Mute"];
  mute.imageScaling = NSImageScaleProportionallyDown;
  mute.contentTintColor = [NSColor whiteColor];
  mute.frame = NSMakeRect(10, 8, 28, 28);
  [self addSubview:mute];
  self.muteButton = mute;

  NSSlider* slider = [NSSlider sliderWithValue:80
                                      minValue:0
                                      maxValue:100
                                        target:self
                                        action:@selector(volumeChanged:)];
  slider.continuous = YES;
  slider.frame = NSMakeRect(44, 10, 180, 24);
  [self addSubview:slider];
  self.volumeSlider = slider;

  NSTextField* status = [NSTextField labelWithString:@""];
  status.font = [NSFont systemFontOfSize:10 weight:NSFontWeightRegular];
  status.textColor = [NSColor colorWithWhite:1.0 alpha:0.62];
  status.lineBreakMode = NSLineBreakByTruncatingTail;
  status.frame = NSMakeRect(232, 13, 96, 16);
  [self addSubview:status];
  self.statusLabel = status;

  NSButton* fullscreen =
      [NSButton buttonWithTitle:@"" target:self action:@selector(toggleFullscreen:)];
  fullscreen.bordered = NO;
  fullscreen.image = [NSImage imageWithSystemSymbolName:@"arrow.up.left.and.arrow.down.right"
                                accessibilityDescription:@"Fullscreen"];
  fullscreen.imageScaling = NSImageScaleProportionallyDown;
  fullscreen.contentTintColor = [NSColor whiteColor];
  fullscreen.frame = NSMakeRect(334, 8, 28, 28);
  [self addSubview:fullscreen];
  self.fullscreenButton = fullscreen;

  NSButton* settings =
      [NSButton buttonWithTitle:@"" target:self action:@selector(openSettings:)];
  settings.bordered = NO;
  settings.image = [NSImage imageWithSystemSymbolName:@"gearshape.fill"
                              accessibilityDescription:@"Stream settings"];
  settings.imageScaling = NSImageScaleProportionallyDown;
  settings.contentTintColor = [NSColor whiteColor];
  settings.frame = NSMakeRect(370, 8, 28, 28);
  [self addSubview:settings];

  return self;
}

- (void)volumeChanged:(id)sender {
  (void)sender;
  if (g_stream_volume_handler != nullptr) {
    g_stream_volume_handler(static_cast<int>(self.volumeSlider.doubleValue + 0.5));
  }
}

- (void)toggleMute:(id)sender {
  (void)sender;
  if (g_stream_mute_handler != nullptr) g_stream_mute_handler(0);
}

- (void)toggleFullscreen:(id)sender {
  (void)sender;
  if (self.window != nil) [self.window toggleFullScreen:nil];
}

- (void)openSettings:(id)sender {
  (void)sender;
  reflet::show_stream_settings_window();
}
@end

@implementation StreamView

- (void)updateTrackingAreas {
  [super updateTrackingAreas];
  if (self.mouseTracking != nil) {
    [self removeTrackingArea:self.mouseTracking];
    self.mouseTracking = nil;
  }
  NSTrackingArea* area = [[NSTrackingArea alloc]
      initWithRect:self.bounds
           options:(NSTrackingMouseMoved | NSTrackingActiveInKeyWindow |
                    NSTrackingInVisibleRect)
             owner:self
          userInfo:nil];
  [self addTrackingArea:area];
  self.mouseTracking = area;
}

- (void)showHud {
  if (self.hud == nil) return;
  self.hud.hidden = NO;
  self.hudHideAt = [NSDate timeIntervalSinceReferenceDate] + 2.5;
}

- (void)mouseMoved:(NSEvent*)event {
  [super mouseMoved:event];
  [self showHud];
}

- (void)flashHud {
  [self showHud];
}
- (BOOL)acceptsFirstResponder {
  return YES;
}

- (BOOL)becomeFirstResponder {
  return YES;
}

- (void)updateDrawableSize {
  if (self.metalLayer == nil) return;
  const CGFloat scale = self.window != nil ? self.window.backingScaleFactor : 2.0;
  const CGSize size = self.bounds.size;
  self.metalLayer.contentsScale = scale;
  self.metalLayer.drawableSize =
      CGSizeMake(MAX(size.width * scale, 1.0), MAX(size.height * scale, 1.0));
}

- (void)setFrameSize:(NSSize)newSize {
  [super setFrameSize:newSize];
  [self updateDrawableSize];
  if (self.hud != nil) {
    const CGFloat width = 410;
    self.hud.frame = NSMakeRect((newSize.width - width) / 2.0, 16, width, 44);
  }
}

- (void)viewDidChangeBackingProperties {
  [super viewDidChangeBackingProperties];
  [self updateDrawableSize];
}

- (void)viewDidMoveToWindow {
  [super viewDidMoveToWindow];
  if (self.window != nil) [self.window makeFirstResponder:self];
}

- (void)keyDown:(NSEvent*)event {
  [self showHud];
  NSString* characters = event.charactersIgnoringModifiers.lowercaseString;
  const NSEventModifierFlags modifiers =
      event.modifierFlags & NSEventModifierFlagDeviceIndependentFlagsMask;
  int shortcut = 0;
  if ([characters isEqualToString:@"f"]) {
    shortcut = reflet::kShortcutToggleFullscreen;
  } else if ([characters isEqualToString:@"m"]) {
    shortcut = reflet::kShortcutToggleMute;
  } else if (event.keyCode == 126) {  // up arrow
    shortcut = reflet::kShortcutVolumeUp;
  } else if (event.keyCode == 125) {  // down arrow
    shortcut = reflet::kShortcutVolumeDown;
  } else if (event.keyCode == 53) {  // escape
    if ((self.window.styleMask & NSWindowStyleMaskFullScreen) != 0) {
      [self.window toggleFullScreen:nil];
      return;
    }
    shortcut = reflet::kShortcutCloseWindow;
  } else if (event.keyCode == 13 && (modifiers & NSEventModifierFlagCommand)) {  // Cmd+W
    shortcut = reflet::kShortcutCloseWindow;
  }
  if (shortcut != 0 && g_stream_shortcut_handler != nullptr) {
    g_stream_shortcut_handler(shortcut);
    return;
  }
  [super keyDown:event];
}

- (void)mouseDown:(NSEvent*)event {
  if (event.clickCount == 2) {
    if (g_stream_shortcut_handler != nullptr) {
      g_stream_shortcut_handler(reflet::kShortcutToggleFullscreen);
    }
    return;
  }
  [super mouseDown:event];
}
@end
#endif

namespace reflet {

#if defined(__APPLE__)
namespace {

const char* kShaderSource = R"MSL(
#include <metal_stdlib>
using namespace metal;

struct VertexOut {
  float4 position [[position]];
  float2 uv;
};

vertex VertexOut vertex_main(uint vid [[vertex_id]],
                            constant float2& scale [[buffer(0)]]) {
  float2 positions[4] = { float2(-1.0, -1.0), float2(1.0, -1.0),
                          float2(-1.0, 1.0), float2(1.0, 1.0) };
  float2 uvs[4] = { float2(0.0, 1.0), float2(1.0, 1.0), float2(0.0, 0.0), float2(1.0, 0.0) };
  VertexOut out;
  out.position = float4(positions[vid] * scale, 0.0, 1.0);
  out.uv = uvs[vid];
  return out;
}

fragment float4 fragment_main(VertexOut in [[stage_in]],
                              texture2d<float> luma [[texture(0)]],
                              texture2d<float> chroma [[texture(1)]]) {
  constexpr sampler s(filter::linear);
  float y = luma.sample(s, in.uv).r;
  float2 c = chroma.sample(s, in.uv).rg - float2(0.5);
  float yy = (y - 16.0 / 255.0) * (255.0 / 219.0);
  float r = yy + 1.5748 * c.y;
  float g = yy - 0.1873 * c.x - 0.4681 * c.y;
  float b = yy + 1.8556 * c.x;
  return float4(r, g, b, 1.0);
}
)MSL";

struct MetalState {
  NSWindow* window{nullptr};
  NSView* view{nullptr};
  CAMetalLayer* layer{nullptr};
  id<MTLDevice> device{nil};
  id<MTLCommandQueue> queue{nil};
  id<MTLRenderPipelineState> pipeline{nil};
  CVMetalTextureCacheRef cache{nullptr};
  std::uint16_t width{0};
  std::uint16_t height{0};
};

}  // namespace
#endif

Renderer::Renderer() {
#if defined(__APPLE__)
  state_ = new MetalState();
#endif
}

Renderer::~Renderer() { close(); }

bool Renderer::available() const {
#if defined(__APPLE__)
  return true;
#else
  return false;
#endif
}

Result<bool> Renderer::open(std::uint16_t width, std::uint16_t height,
                            std::string_view title) {
#if !defined(__APPLE__)
  (void)width;
  (void)height;
  (void)title;
  return Error{ErrorCode::unavailable, "no renderer backend on this platform"};
#else
  auto* state = static_cast<MetalState*>(state_);
  if (state == nullptr) return Error{ErrorCode::unavailable, "renderer state missing"};
  if (state->window != nil) return true;

  state->device = MTLCreateSystemDefaultDevice();
  if (state->device == nil) return Error{ErrorCode::unavailable, "no Metal device"};

  state->queue = [state->device newCommandQueue];

  NSError* error = nil;
  id<MTLLibrary> library = [state->device newLibraryWithSource:@(kShaderSource)
                                                       options:nil
                                                         error:&error];
  if (library == nil) return Error{ErrorCode::unavailable, "shader compilation failed"};

  MTLRenderPipelineDescriptor* descriptor = [[MTLRenderPipelineDescriptor alloc] init];
  descriptor.vertexFunction = [library newFunctionWithName:@"vertex_main"];
  descriptor.fragmentFunction = [library newFunctionWithName:@"fragment_main"];
  descriptor.colorAttachments[0].pixelFormat = MTLPixelFormatBGRA8Unorm;

  state->pipeline = [state->device newRenderPipelineStateWithDescriptor:descriptor
                                                                  error:&error];
  if (state->pipeline == nil) return Error{ErrorCode::unavailable, "pipeline creation failed"};

  CVMetalTextureCacheCreate(kCFAllocatorDefault, nullptr, state->device, nullptr, &state->cache);

  [NSApplication sharedApplication];
  [NSApp setActivationPolicy:NSApplicationActivationPolicyRegular];
  // Without this, AppKit never draws window contents: windows appear as empty
  // transparent frames when the app drives events manually instead of NSApp.run.
  [NSApp finishLaunching];

  NSRect frame = NSMakeRect(0, 0, width, height);
  state->window = [[NSWindow alloc] initWithContentRect:frame
                                              styleMask:(NSWindowStyleMaskTitled |
                                                         NSWindowStyleMaskClosable |
                                                         NSWindowStyleMaskResizable)
                                                backing:NSBackingStoreBuffered
                                                  defer:NO];
  [state->window setTitle:@(std::string(title).c_str())];
  [state->window setCollectionBehavior:NSWindowCollectionBehaviorFullScreenPrimary];
  [state->window center];

  StreamView* streamView = [[StreamView alloc] initWithFrame:frame];
  state->view = streamView;
  [state->view setWantsLayer:YES];
  state->layer = [CAMetalLayer layer];
  state->layer.device = state->device;
  state->layer.pixelFormat = MTLPixelFormatBGRA8Unorm;
  state->layer.framebufferOnly = YES;
  state->layer.contentsScale = [state->window backingScaleFactor];
  state->layer.drawableSize = CGSizeMake(
      width * [state->window backingScaleFactor],
      height * [state->window backingScaleFactor]);
  [state->view setLayer:state->layer];
  streamView.metalLayer = state->layer;
  [state->window setContentView:state->view];
  [state->window makeKeyAndOrderFront:nil];
  [state->window makeFirstResponder:state->view];
  state->window.acceptsMouseMovedEvents = YES;

  StreamHud* hud = [[StreamHud alloc]
      initWithFrame:NSMakeRect((width - 410) / 2.0, 16, 410, 44)];
  hud.hidden = YES;
  [state->view addSubview:hud];
  streamView.hud = hud;
  if (std::getenv("REFLET_HUD") != nullptr) {
    hud.hidden = NO;
    streamView.hudHideAt = [NSDate timeIntervalSinceReferenceDate] + 3600.0;
  }
  [NSApp activateIgnoringOtherApps:YES];

  state->width = width;
  state->height = height;
  return true;
#endif
}

Result<bool> Renderer::present(void* pixel_buffer) {
#if !defined(__APPLE__)
  (void)pixel_buffer;
  return Error{ErrorCode::unavailable, "no renderer backend on this platform"};
#else
  auto* state = static_cast<MetalState*>(state_);
  if (state == nullptr || state->window == nil || pixel_buffer == nullptr) {
    return Error{ErrorCode::unavailable, "window not open"};
  }

  CVPixelBufferRef buffer = static_cast<CVPixelBufferRef>(pixel_buffer);
  const std::size_t luma_width = CVPixelBufferGetWidthOfPlane(buffer, 0);
  const std::size_t luma_height = CVPixelBufferGetHeightOfPlane(buffer, 0);
  const std::size_t chroma_width = CVPixelBufferGetWidthOfPlane(buffer, 1);
  const std::size_t chroma_height = CVPixelBufferGetHeightOfPlane(buffer, 1);

  CVMetalTextureRef luma_texture = nullptr;
  CVMetalTextureRef chroma_texture = nullptr;
  CVMetalTextureCacheCreateTextureFromImage(kCFAllocatorDefault, state->cache, buffer, nullptr,
                                            MTLPixelFormatR8Unorm, luma_width, luma_height, 0,
                                            &luma_texture);
  CVMetalTextureCacheCreateTextureFromImage(kCFAllocatorDefault, state->cache, buffer, nullptr,
                                            MTLPixelFormatRG8Unorm, chroma_width, chroma_height, 1,
                                            &chroma_texture);

  id<CAMetalDrawable> drawable = [state->layer nextDrawable];
  if (drawable == nil || luma_texture == nullptr || chroma_texture == nullptr) {
    if (luma_texture) CFRelease(luma_texture);
    if (chroma_texture) CFRelease(chroma_texture);
    return Error{ErrorCode::unavailable, "no drawable"};
  }

  MTLRenderPassDescriptor* pass = [MTLRenderPassDescriptor renderPassDescriptor];
  pass.colorAttachments[0].texture = drawable.texture;
  pass.colorAttachments[0].loadAction = MTLLoadActionClear;
  pass.colorAttachments[0].storeAction = MTLStoreActionStore;
  pass.colorAttachments[0].clearColor = MTLClearColorMake(0, 0, 0, 1);

  // Letterbox: keep the video's aspect ratio instead of stretching it to the
  // window (matters as soon as the window is resized or fullscreen).
  const float video_aspect =
      static_cast<float>(luma_width) / static_cast<float>(luma_height);
  const float drawable_aspect =
      static_cast<float>(state->layer.drawableSize.width) /
      static_cast<float>(MAX(state->layer.drawableSize.height, 1.0));
  float scale[2] = {1.0f, 1.0f};
  if (drawable_aspect > video_aspect) {
    scale[0] = video_aspect / drawable_aspect;
  } else {
    scale[1] = drawable_aspect / video_aspect;
  }

  id<MTLCommandBuffer> command = [state->queue commandBuffer];
  id<MTLRenderCommandEncoder> encoder = [command renderCommandEncoderWithDescriptor:pass];
  [encoder setRenderPipelineState:state->pipeline];
  [encoder setVertexBytes:scale length:sizeof(scale) atIndex:0];
  [encoder setFragmentTexture:CVMetalTextureGetTexture(luma_texture) atIndex:0];
  [encoder setFragmentTexture:CVMetalTextureGetTexture(chroma_texture) atIndex:1];
  [encoder drawPrimitives:MTLPrimitiveTypeTriangleStrip vertexStart:0 vertexCount:4];
  [encoder endEncoding];
  [command presentDrawable:drawable];
  [command commit];

  CFRelease(luma_texture);
  CFRelease(chroma_texture);
  return true;
#endif
}

bool Renderer::poll_events() {
#if !defined(__APPLE__)
  return false;
#else
  auto* state = static_cast<MetalState*>(state_);
  if (state == nullptr || state->window == nil) return false;

  NSEvent* event = nil;
  while ((event = [NSApp nextEventMatchingMask:NSEventMaskAny
                                     untilDate:[NSDate distantPast]
                                        inMode:NSDefaultRunLoopMode
                                       dequeue:YES]) != nil) {
    [NSApp sendEvent:event];
  }
  auto* view = static_cast<StreamView*>(state->view);
  if (view.hud != nil && !view.hud.hidden &&
      [NSDate timeIntervalSinceReferenceDate] > view.hudHideAt) {
    view.hud.hidden = YES;
  }
  return state->window.isVisible;
#endif
}

void Renderer::set_hud_volume(int volume_0_100, bool muted) {
#if defined(__APPLE__)
  auto* state = static_cast<MetalState*>(state_);
  if (state == nullptr || state->view == nil) return;
  StreamView* view = static_cast<StreamView*>(state->view);
  if (view.hud == nil) return;
  view.hud.volumeSlider.doubleValue = volume_0_100;
  view.hud.muteButton.image = [NSImage imageWithSystemSymbolName:
      (muted ? @"speaker.slash.fill" : @"speaker.wave.2.fill")
      accessibilityDescription:@"Mute"];
#endif
}

void Renderer::set_hud_status(std::string_view text) {
#if defined(__APPLE__)
  auto* state = static_cast<MetalState*>(state_);
  if (state == nullptr || state->view == nil) return;
  StreamView* view = static_cast<StreamView*>(state->view);
  if (view.hud == nil) return;
  view.hud.statusLabel.stringValue = @(std::string(text).c_str());
#endif
}

void set_stream_volume_handler(StreamShortcutHandler handler) {
#if defined(__APPLE__)
  g_stream_volume_handler = handler;
#else
  (void)handler;
#endif
}

void set_stream_mute_handler(StreamShortcutHandler handler) {
#if defined(__APPLE__)
  g_stream_mute_handler = handler;
#else
  (void)handler;
#endif
}

void Renderer::toggle_fullscreen() {
#if defined(__APPLE__)
  auto* state = static_cast<MetalState*>(state_);
  if (state != nullptr && state->window != nil) {
    [state->window toggleFullScreen:nil];
  }
#endif
}

bool Renderer::is_fullscreen() const {
#if defined(__APPLE__)
  auto* state = static_cast<MetalState*>(state_);
  if (state == nullptr || state->window == nil) return false;
  return (state->window.styleMask & NSWindowStyleMaskFullScreen) != 0;
#else
  return false;
#endif
}

void Renderer::request_close() {
#if defined(__APPLE__)
  auto* state = static_cast<MetalState*>(state_);
  if (state != nullptr && state->window != nil) {
    [state->window orderOut:nil];
  }
#endif
}

void set_stream_shortcut_handler(StreamShortcutHandler handler) {
#if defined(__APPLE__)
  g_stream_shortcut_handler = handler;
#else
  (void)handler;
#endif
}

void Renderer::close() {
#if defined(__APPLE__)
  auto* state = static_cast<MetalState*>(state_);
  if (state == nullptr) return;
  if (state->cache != nullptr) CFRelease(state->cache);
  if (state->window != nil) [state->window close];
  [state->pipeline release];
  [state->queue release];
  [state->device release];
  [state->layer release];
  [state->view release];
  [state->window release];
  state->cache = nullptr;
  state->pipeline = nil;
  state->queue = nil;
  state->device = nil;
  state->layer = nil;
  state->view = nil;
  state->window = nil;
  delete state;
#endif
  state_ = nullptr;
}

void* make_test_pixel_buffer(std::uint16_t width, std::uint16_t height, int phase) {
#if !defined(__APPLE__)
  (void)width; (void)height; (void)phase;
  return nullptr;
#else
  CVPixelBufferRef buffer = nullptr;
  NSDictionary* attributes = @{(id)kCVPixelBufferIOSurfacePropertiesKey : @{}};
  if (CVPixelBufferCreate(kCFAllocatorDefault, width, height,
                          kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
                          (__bridge CFDictionaryRef)attributes, &buffer) != kCVReturnSuccess) {
    return nullptr;
  }

  CVPixelBufferLockBaseAddress(buffer, 0);
  auto* luma = static_cast<std::uint8_t*>(CVPixelBufferGetBaseAddressOfPlane(buffer, 0));
  auto* chroma = static_cast<std::uint8_t*>(CVPixelBufferGetBaseAddressOfPlane(buffer, 1));
  const std::size_t luma_stride = CVPixelBufferGetBytesPerRowOfPlane(buffer, 0);
  const std::size_t chroma_stride = CVPixelBufferGetBytesPerRowOfPlane(buffer, 1);

  for (std::size_t y = 0; y < height; ++y) {
    for (std::size_t x = 0; x < width; ++x) {
      int value = static_cast<int>((x * 255 / width + y * 3 + phase * 4) & 0xff);
      luma[y * luma_stride + x] = static_cast<std::uint8_t>(value);
    }
  }
  for (std::size_t y = 0; y < height / 2; ++y) {
    for (std::size_t x = 0; x < width / 2; ++x) {
      chroma[y * chroma_stride + x * 2] = static_cast<std::uint8_t>(128);
      chroma[y * chroma_stride + x * 2 + 1] = static_cast<std::uint8_t>(128);
    }
  }
  CVPixelBufferUnlockBaseAddress(buffer, 0);
  return buffer;
#endif
}

void release_test_pixel_buffer(void* buffer) {
#if defined(__APPLE__)
  if (buffer != nullptr) CFRelease(static_cast<CFTypeRef>(buffer));
#else
  (void)buffer;
#endif
}

}  // namespace reflet
