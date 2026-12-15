#include <CoreFoundation/CoreFoundation.h>
#include <CoreMedia/CoreMedia.h>
#include <CoreVideo/CoreVideo.h>
#include <Foundation/Foundation.h>
#include <VideoToolbox/VideoToolbox.h>

#include <dispatch/dispatch.h>

#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <utility>
#include <vector>

struct RfVtDecoder {
  VTDecompressionSessionRef session = nullptr;
  CMVideoFormatDescriptionRef format = nullptr;
  uint32_t width = 0;
  uint32_t height = 0;
  dispatch_semaphore_t semaphore = nullptr;
  CVImageBufferRef pending = nullptr;
  int64_t pending_pts = 0;
  char error[512] = {};
};

namespace {

int hevc_nal_type(const uint8_t* nal, size_t size) {
  if (size == 0) return -1;
  return (nal[0] >> 1) & 0x3f;
}

std::vector<std::pair<const uint8_t*, size_t>> split_annex_b(const uint8_t* data, size_t size) {
  std::vector<std::pair<const uint8_t*, size_t>> nals;
  size_t i = 0;
  while (i + 3 <= size) {
    size_t start = 0;
    size_t prefix = 0;
    if (i + 4 <= size && data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 0 &&
        data[i + 3] == 1) {
      start = i + 4;
      prefix = 4;
    } else if (data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1) {
      start = i + 3;
      prefix = 3;
    }
    if (prefix == 0) {
      ++i;
      continue;
    }
    size_t end = start;
    while (end + 3 <= size) {
      if ((end + 4 <= size && data[end] == 0 && data[end + 1] == 0 && data[end + 2] == 0 &&
           data[end + 3] == 1) ||
          (data[end] == 0 && data[end + 1] == 0 && data[end + 2] == 1)) {
        break;
      }
      ++end;
    }
    if (end + 3 > size) end = size;
    while (end > start && data[end - 1] == 0) --end;
    if (end > start) nals.emplace_back(data + start, end - start);
    i = end;
  }
  return nals;
}

bool annex_b_to_avcc(const uint8_t* data, size_t size, std::vector<uint8_t>& out) {
  auto nals = split_annex_b(data, size);
  if (nals.empty()) return false;
  size_t total = 0;
  for (const auto& nal : nals) total += 4 + nal.second;
  out.reserve(total);
  for (const auto& nal : nals) {
    uint32_t length = static_cast<uint32_t>(nal.second);
    out.push_back(static_cast<uint8_t>(length >> 24));
    out.push_back(static_cast<uint8_t>(length >> 16));
    out.push_back(static_cast<uint8_t>(length >> 8));
    out.push_back(static_cast<uint8_t>(length));
    out.insert(out.end(), nal.first, nal.first + nal.second);
  }
  return true;
}

void output_callback(void* refcon, void*, OSStatus status, VTDecodeInfoFlags, CVImageBufferRef image,
                     CMTime pts, CMTime) {
  auto* decoder = static_cast<RfVtDecoder*>(refcon);
  if (decoder == nullptr) return;
  if (status == noErr && image != nullptr) {
    CVBufferRetain(image);
    if (decoder->pending != nullptr) CVBufferRelease(decoder->pending);
    decoder->pending = image;
    decoder->pending_pts = CMTimeGetSeconds(pts) * 1000000.0;
  }
  dispatch_semaphore_signal(decoder->semaphore);
}

void set_error(RfVtDecoder* decoder, const char* message) {
  if (decoder == nullptr) return;
  std::snprintf(decoder->error, sizeof(decoder->error), "%s", message);
}

}  // namespace

extern "C" {

RfVtDecoder* rf_vt_create(const uint8_t* extradata, size_t extradata_len, uint32_t width,
                          uint32_t height) {
  if (extradata == nullptr || extradata_len == 0) return nullptr;
  auto* decoder = new RfVtDecoder();
  decoder->width = width;
  decoder->height = height;
  decoder->semaphore = dispatch_semaphore_create(0);

  auto nals = split_annex_b(extradata, extradata_len);
  std::vector<const uint8_t*> sets;
  std::vector<size_t> sizes;
  for (const auto& nal : nals) {
    int type = hevc_nal_type(nal.first, nal.second);
    if (type == 32 || type == 33 || type == 34) {
      sets.push_back(nal.first);
      sizes.push_back(nal.second);
    }
  }
  if (sets.size() < 3) {
    set_error(decoder, "video header lacks VPS/SPS/PPS");
    return decoder;
  }

  OSStatus status = CMVideoFormatDescriptionCreateFromHEVCParameterSets(
      kCFAllocatorDefault, sets.size(), sets.data(), sizes.data(), 4, nullptr, &decoder->format);
  if (status != noErr || decoder->format == nullptr) {
    set_error(decoder, "CMVideoFormatDescriptionCreateFromHEVCParameterSets failed");
    return decoder;
  }

  SInt32 pixel_format = kCVPixelFormatType_32BGRA;
  CFNumberRef pixel_format_number =
      CFNumberCreate(kCFAllocatorDefault, kCFNumberSInt32Type, &pixel_format);
  CFDictionaryRef empty = CFDictionaryCreate(kCFAllocatorDefault, nullptr, nullptr, 0,
                                             &kCFTypeDictionaryKeyCallBacks,
                                             &kCFTypeDictionaryValueCallBacks);
  const void* destination_keys[] = {kCVPixelBufferPixelFormatTypeKey,
                                    kCVPixelBufferIOSurfacePropertiesKey};
  const void* destination_values[] = {pixel_format_number, empty};
  CFDictionaryRef destination = CFDictionaryCreate(
      kCFAllocatorDefault, destination_keys, destination_values, 2,
      &kCFTypeDictionaryKeyCallBacks, &kCFTypeDictionaryValueCallBacks);

  const void* property_keys[] = {kVTDecompressionPropertyKey_RealTime};
  const void* property_values[] = {kCFBooleanTrue};
  CFDictionaryRef properties = CFDictionaryCreate(
      kCFAllocatorDefault, property_keys, property_values, 1, &kCFTypeDictionaryKeyCallBacks,
      &kCFTypeDictionaryValueCallBacks);

  VTDecompressionOutputCallbackRecord record{};
  record.decompressionOutputCallback = output_callback;
  record.decompressionOutputRefCon = decoder;
  status = VTDecompressionSessionCreate(kCFAllocatorDefault, decoder->format, properties,
                                        destination, &record, &decoder->session);

  CFRelease(properties);
  CFRelease(destination);
  CFRelease(empty);
  CFRelease(pixel_format_number);
  if (status != noErr || decoder->session == nullptr) {
    set_error(decoder, "VTDecompressionSessionCreate failed");
  }
  return decoder;
}

int rf_vt_decode(RfVtDecoder* decoder, const uint8_t* data, size_t len, int64_t pts_us,
                 uint8_t* out_rgba, size_t out_size, uint32_t* out_width, uint32_t* out_height,
                 int64_t* out_pts_us) {
  if (decoder == nullptr || data == nullptr || out_rgba == nullptr) return -1;
  if (decoder->session == nullptr || decoder->format == nullptr) {
    set_error(decoder, decoder->error[0] != 0 ? decoder->error : "decoder not configured");
    return -1;
  }

  std::vector<uint8_t> avcc;
  if (!annex_b_to_avcc(data, len, avcc)) {
    set_error(decoder, "empty access unit");
    return -1;
  }

  CMBlockBufferRef block = nullptr;
  OSStatus status = CMBlockBufferCreateWithMemoryBlock(
      kCFAllocatorDefault, nullptr, avcc.size(), kCFAllocatorDefault, nullptr, 0, avcc.size(),
      kCMBlockBufferAssureMemoryNowFlag, &block);
  if (status != noErr || block == nullptr) {
    set_error(decoder, "CMBlockBufferCreateWithMemoryBlock failed");
    return -1;
  }
  CMBlockBufferReplaceDataBytes(avcc.data(), block, 0, avcc.size());

  CMSampleTimingInfo timing{};
  timing.duration = kCMTimeInvalid;
  timing.presentationTimeStamp = CMTimeMake(pts_us, 1000000);
  timing.decodeTimeStamp = kCMTimeInvalid;
  CMSampleBufferRef sample = nullptr;
  status = CMSampleBufferCreateReady(kCFAllocatorDefault, block, decoder->format, 1, 1, &timing, 0,
                                     nullptr, &sample);
  CFRelease(block);
  if (status != noErr || sample == nullptr) {
    set_error(decoder, "CMSampleBufferCreateReady failed");
    return -1;
  }

  if (decoder->pending != nullptr) {
    CVBufferRelease(decoder->pending);
    decoder->pending = nullptr;
  }
  VTDecodeInfoFlags info = 0;
  status = VTDecompressionSessionDecodeFrame(decoder->session, sample, 0, nullptr, &info);
  CFRelease(sample);
  if (status != noErr) {
    set_error(decoder, "VTDecompressionSessionDecodeFrame failed");
    return -1;
  }

  dispatch_semaphore_wait(
      decoder->semaphore,
      dispatch_time(DISPATCH_TIME_NOW, static_cast<int64_t>(100 * NSEC_PER_MSEC)));

  CVImageBufferRef image = decoder->pending;
  if (image == nullptr) return 0;
  decoder->pending = nullptr;

  CVPixelBufferLockBaseAddress(image, kCVPixelBufferLock_ReadOnly);
  const uint8_t* base = static_cast<const uint8_t*>(CVPixelBufferGetBaseAddress(image));
  size_t bytes_per_row = CVPixelBufferGetBytesPerRow(image);
  uint32_t frame_width = static_cast<uint32_t>(CVPixelBufferGetWidth(image));
  uint32_t frame_height = static_cast<uint32_t>(CVPixelBufferGetHeight(image));
  if (base == nullptr ||
      static_cast<size_t>(frame_width) * frame_height * 4 != out_size) {
    CVPixelBufferUnlockBaseAddress(image, kCVPixelBufferLock_ReadOnly);
    CVBufferRelease(image);
    set_error(decoder, "pixel buffer size mismatch");
    return -1;
  }
  for (uint32_t y = 0; y < frame_height; ++y) {
    const uint8_t* row = base + y * bytes_per_row;
    uint8_t* dest = out_rgba + static_cast<size_t>(y) * frame_width * 4;
    std::memcpy(dest, row, static_cast<size_t>(frame_width) * 4);
  }
  CVPixelBufferUnlockBaseAddress(image, kCVPixelBufferLock_ReadOnly);
  CVBufferRelease(image);

  if (out_width != nullptr) *out_width = frame_width;
  if (out_height != nullptr) *out_height = frame_height;
  if (out_pts_us != nullptr) {
    *out_pts_us = decoder->pending_pts != 0 ? decoder->pending_pts : pts_us;
  }
  return 1;
}

const char* rf_vt_last_error(const RfVtDecoder* decoder) {
  return decoder != nullptr ? decoder->error : "null decoder";
}

int rf_vt_ready(const RfVtDecoder* decoder) {
  return decoder != nullptr && decoder->session != nullptr && decoder->format != nullptr;
}

void rf_vt_destroy(RfVtDecoder* decoder) {
  if (decoder == nullptr) return;
  if (decoder->session != nullptr) {
    VTDecompressionSessionInvalidate(decoder->session);
    CFRelease(decoder->session);
    decoder->session = nullptr;
  }
  if (decoder->format != nullptr) {
    CFRelease(decoder->format);
    decoder->format = nullptr;
  }
  if (decoder->pending != nullptr) {
    CVBufferRelease(decoder->pending);
    decoder->pending = nullptr;
  }
  delete decoder;
}

}  // extern "C"
