#include "reflet/video.hpp"

#include <vector>

#if defined(__APPLE__)
#include <CoreFoundation/CoreFoundation.h>
#include <CoreMedia/CoreMedia.h>
#include <CoreVideo/CoreVideo.h>
#include <VideoToolbox/VideoToolbox.h>
#endif

namespace reflet {

#if defined(__APPLE__)
namespace {

struct VtState {
  VTDecompressionSessionRef session{nullptr};
  CMVideoFormatDescriptionRef format{nullptr};
  std::uint32_t frames{0};
  std::uint32_t pixel_format{0};
  CVImageBufferRef last{nullptr};
};

void output_callback(void* refcon, void* /*source*/, OSStatus status,
                     VTDecodeInfoFlags /*flags*/, CVImageBufferRef image,
                     CMTime /*pts*/, CMTime /*duration*/) {
  if (status != noErr || image == nullptr) return;
  auto* state = static_cast<VtState*>(refcon);
  state->frames += 1;
  state->pixel_format = CVPixelBufferGetPixelFormatType(image);
  CVBufferRetain(image);
  if (state->last != nullptr) CVBufferRelease(state->last);
  state->last = image;
}

int hevc_nal_type(std::span<const std::uint8_t> nal) {
  if (nal.empty()) return -1;
  return (nal[0] >> 1) & 0x3f;
}

}  // namespace
#endif

VideoDecoder::VideoDecoder() {
#if defined(__APPLE__)
  state_ = new VtState();
#endif
}

VideoDecoder::~VideoDecoder() {
#if defined(__APPLE__)
  auto* state = static_cast<VtState*>(state_);
  if (state != nullptr) {
    if (state->session != nullptr) {
      VTDecompressionSessionInvalidate(state->session);
      CFRelease(state->session);
    }
    if (state->format != nullptr) CFRelease(state->format);
    if (state->last != nullptr) CVBufferRelease(state->last);
    delete state;
  }
#endif
  state_ = nullptr;
}

bool VideoDecoder::available() const {
#if defined(__APPLE__)
  return true;
#else
  return false;
#endif
}

Result<bool> VideoDecoder::configure(std::span<const std::uint8_t> header, std::uint16_t width,
                                     std::uint16_t height) {
#if !defined(__APPLE__)
  (void)header;
  (void)width;
  (void)height;
  return Error{ErrorCode::unavailable, "no video decoder backend on this platform"};
#else
  auto* state = static_cast<VtState*>(state_);
  if (state == nullptr) return Error{ErrorCode::unavailable, "decoder state missing"};

  std::vector<const std::uint8_t*> sets;
  std::vector<std::size_t> sizes;
  for (std::span<const std::uint8_t> nal : split_annex_b(header)) {
    int type = hevc_nal_type(nal);
    if (type == 32 || type == 33 || type == 34) {
      sets.push_back(nal.data());
      sizes.push_back(nal.size());
    }
  }
  if (sets.size() < 3) {
    return Error{ErrorCode::protocol, "video header lacks VPS/SPS/PPS"};
  }

  CMVideoFormatDescriptionRef format = nullptr;
  OSStatus status = CMVideoFormatDescriptionCreateFromHEVCParameterSets(
      kCFAllocatorDefault, sets.size(), sets.data(), sizes.data(), 4, nullptr, &format);
  if (status != noErr || format == nullptr) {
    return Error{ErrorCode::protocol, "HEVC format description failed"};
  }

  if (state->format != nullptr) CFRelease(state->format);
  state->format = format;

  VTDecompressionOutputCallbackRecord record{};
  record.decompressionOutputCallback = output_callback;
  record.decompressionOutputRefCon = state;

  // The Metal renderer consumes 8-bit NV12 planes; ask VideoToolbox to convert
  // 10-bit HDR frames down to that format.
  SInt32 nv12 = kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange;
  CFNumberRef nv12_number =
      CFNumberCreate(kCFAllocatorDefault, kCFNumberSInt32Type, &nv12);
  CFDictionaryRef io_surface = CFDictionaryCreate(
      kCFAllocatorDefault, nullptr, nullptr, 0, &kCFTypeDictionaryKeyCallBacks,
      &kCFTypeDictionaryValueCallBacks);
  const void* destination_keys[] = {kCVPixelBufferPixelFormatTypeKey,
                                    kCVPixelBufferIOSurfacePropertiesKey};
  const void* destination_values[] = {nv12_number, io_surface};
  CFDictionaryRef destination = CFDictionaryCreate(
      kCFAllocatorDefault, destination_keys, destination_values, 2,
      &kCFTypeDictionaryKeyCallBacks, &kCFTypeDictionaryValueCallBacks);

  VTDecompressionSessionRef session = nullptr;
  // Interactive streaming: accept the lower-quality real-time decode path
  // instead of the higher-quality one, so decode cost never lands on the
  // receive thread longer than necessary.
  const void* property_keys[] = {kVTDecompressionPropertyKey_RealTime};
  const void* property_values[] = {kCFBooleanTrue};
  CFDictionaryRef properties = CFDictionaryCreate(
      kCFAllocatorDefault, property_keys, property_values, 1,
      &kCFTypeDictionaryKeyCallBacks, &kCFTypeDictionaryValueCallBacks);
  status = VTDecompressionSessionCreate(kCFAllocatorDefault, format, properties,
                                        destination, &record, &session);
  CFRelease(properties);
  CFRelease(destination);
  CFRelease(io_surface);
  CFRelease(nv12_number);
  if (status != noErr || session == nullptr) {
    return Error{ErrorCode::unavailable, "VTDecompressionSessionCreate failed"};
  }
  if (state->session != nullptr) {
    VTDecompressionSessionInvalidate(state->session);
    CFRelease(state->session);
  }
  state->session = session;
  width_ = width;
  height_ = height;
  return true;
#endif
}

Result<DecodedFrame> VideoDecoder::decode(std::span<const std::uint8_t> access_unit,
                                          std::int64_t pts_us) {
#if !defined(__APPLE__)
  (void)access_unit;
  (void)pts_us;
  return Error{ErrorCode::unavailable, "no video decoder backend on this platform"};
#else
  auto* state = static_cast<VtState*>(state_);
  if (state == nullptr || state->session == nullptr || state->format == nullptr) {
    return Error{ErrorCode::unavailable, "decoder not configured"};
  }

  Bytes avcc = annex_b_to_avcc(access_unit);
  if (avcc.empty()) return Error{ErrorCode::protocol, "empty access unit"};

  CMBlockBufferRef block = nullptr;
  OSStatus status = CMBlockBufferCreateWithMemoryBlock(
      kCFAllocatorDefault, nullptr, avcc.size(), kCFAllocatorDefault, nullptr, 0, avcc.size(),
      kCMBlockBufferAssureMemoryNowFlag, &block);
  if (status != noErr || block == nullptr) {
    return Error{ErrorCode::unavailable, "CMBlockBuffer creation failed"};
  }
  CMBlockBufferReplaceDataBytes(avcc.data(), block, 0, avcc.size());

  CMSampleTimingInfo timing{};
  timing.duration = kCMTimeInvalid;
  timing.presentationTimeStamp = CMTimeMake(pts_us, 1000000);
  timing.decodeTimeStamp = kCMTimeInvalid;

  CMSampleBufferRef sample = nullptr;
  status = CMSampleBufferCreateReady(kCFAllocatorDefault, block, state->format, 1, 1, &timing, 0,
                                     nullptr, &sample);
  CFRelease(block);
  if (status != noErr || sample == nullptr) {
    return Error{ErrorCode::protocol, "CMSampleBuffer creation failed"};
  }

  VTDecodeInfoFlags info = 0;
  status = VTDecompressionSessionDecodeFrame(state->session, sample, 0, nullptr, &info);
  CFRelease(sample);
  if (status != noErr) {
    return Error{ErrorCode::protocol, "VTDecompressionSessionDecodeFrame failed"};
  }

  DecodedFrame frame;
  frame.width = width_;
  frame.height = height_;
  frame.pixel_format = state->pixel_format;
  frame.pts_us = pts_us;
  return frame;
#endif
}

void* VideoDecoder::last_frame() const {
#if defined(__APPLE__)
  auto* state = static_cast<const VtState*>(state_);
  return state != nullptr ? state->last : nullptr;
#else
  return nullptr;
#endif
}

std::uint32_t VideoDecoder::decoded_count() const {
#if defined(__APPLE__)
  auto* state = static_cast<const VtState*>(state_);
  return state != nullptr ? state->frames : 0;
#else
  return 0;
#endif
}

}  // namespace reflet
