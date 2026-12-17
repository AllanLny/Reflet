//! macOS hardware HEVC decoding through VideoToolbox.

#![allow(unsafe_code)]

use std::ffi::{c_char, c_void, CStr};
use std::ptr::null_mut;

use reflet_core::video_frame::{PixelFormat, VideoFrame};

use super::{DecodeError, VideoConfig, VideoDecoder};

extern "C" {
    fn rf_vt_create(
        extradata: *const u8,
        extradata_len: usize,
        width: u32,
        height: u32,
    ) -> *mut c_void;
    fn rf_vt_ready(decoder: *const c_void) -> i32;
    fn rf_vt_last_error(decoder: *const c_void) -> *const c_char;
    fn rf_vt_decode(
        decoder: *mut c_void,
        data: *const u8,
        len: usize,
        pts_us: i64,
        out_rgba: *mut u8,
        out_size: usize,
        out_width: *mut u32,
        out_height: *mut u32,
        out_pts_us: *mut i64,
    ) -> i32;
    fn rf_vt_destroy(decoder: *mut c_void);
}

/// Hardware HEVC decoder backed by `VTDecompressionSession`.
pub struct VideoToolboxDecoder {
    ptr: *mut c_void,
    width: u32,
    height: u32,
}

// The decoder is only used by the session thread that owns it; VideoToolbox
// callback objects are retained by the C shim for the decoder's lifetime.
unsafe impl Send for VideoToolboxDecoder {}

impl VideoToolboxDecoder {
    /// Creates an unconfigured decoder.
    pub fn new() -> Self {
        Self {
            ptr: null_mut(),
            width: 0,
            height: 0,
        }
    }

    fn destroy(&mut self) {
        if !self.ptr.is_null() {
            unsafe { rf_vt_destroy(self.ptr) };
            self.ptr = null_mut();
        }
    }
}

impl Default for VideoToolboxDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl VideoDecoder for VideoToolboxDecoder {
    fn name(&self) -> &'static str {
        "hevc-videotoolbox"
    }

    fn configure(&mut self, config: &VideoConfig) -> Result<(), DecodeError> {
        self.destroy();
        if config.extradata.is_empty() {
            return Err(DecodeError::Backend(
                "VideoToolbox needs VPS/SPS/PPS extradata".into(),
            ));
        }
        let ptr = unsafe {
            rf_vt_create(
                config.extradata.as_ptr(),
                config.extradata.len(),
                config.width,
                config.height,
            )
        };
        if ptr.is_null() {
            return Err(DecodeError::Backend("VideoToolbox create failed".into()));
        }
        if unsafe { rf_vt_ready(ptr) } == 0 {
            let message = unsafe {
                let error = rf_vt_last_error(ptr);
                if error.is_null() {
                    "VideoToolbox configuration failed".to_string()
                } else {
                    CStr::from_ptr(error).to_string_lossy().into_owned()
                }
            };
            unsafe { rf_vt_destroy(ptr) };
            return Err(DecodeError::Backend(message));
        }
        self.ptr = ptr;
        self.width = config.width;
        self.height = config.height;
        Ok(())
    }

    fn decode(&mut self, unit: &[u8]) -> Result<Vec<VideoFrame>, DecodeError> {
        self.decode_timed(unit, 0)
    }

    fn decode_timed(&mut self, unit: &[u8], pts_us: u64) -> Result<Vec<VideoFrame>, DecodeError> {
        if self.ptr.is_null() {
            return Err(DecodeError::NotConfigured);
        }
        if unit.is_empty() {
            return Err(DecodeError::InvalidData);
        }
        let capacity = self.width as usize * self.height as usize * 4;
        let mut pixels: Vec<u8> = Vec::with_capacity(capacity);
        let mut width = 0_u32;
        let mut height = 0_u32;
        let mut frame_pts_us = 0_i64;
        let status = unsafe {
            rf_vt_decode(
                self.ptr,
                unit.as_ptr(),
                unit.len(),
                pts_us.min(i64::MAX as u64) as i64,
                pixels.as_mut_ptr(),
                capacity,
                &mut width,
                &mut height,
                &mut frame_pts_us,
            )
        };
        if status < 0 {
            let message = unsafe {
                let error = rf_vt_last_error(self.ptr);
                if error.is_null() {
                    "VideoToolbox decode failed".to_string()
                } else {
                    CStr::from_ptr(error).to_string_lossy().into_owned()
                }
            };
            return Err(DecodeError::Backend(message));
        }
        if status == 0 || width == 0 || height == 0 {
            return Ok(Vec::new());
        }
        let len = width as usize * height as usize * 4;
        if len != capacity {
            return Err(DecodeError::Backend(
                "VideoToolbox frame size mismatch".into(),
            ));
        }
        // SAFETY: rf_vt_decode filled the whole buffer with RGBX pixels on 1.
        unsafe { pixels.set_len(len) };
        let pts_us = frame_pts_us.max(0) as u64;
        VideoFrame::new(width, height, pixels)
            .map(|frame| frame.with_format(PixelFormat::Bgra8))
            .map(|frame| frame.with_pts(pts_us))
            .map(|frame| vec![frame])
            .ok_or_else(|| DecodeError::Backend("VideoToolbox frame size mismatch".into()))
    }
}

impl Drop for VideoToolboxDecoder {
    fn drop(&mut self) {
        self.destroy();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::video::VideoConfig;

    const FIXTURE: &[u8] = include_bytes!("../../tests/fixtures/hevc_64x64.h265");

    fn split_annex_b(data: &[u8]) -> Vec<&[u8]> {
        let mut nals = Vec::new();
        let mut i = 0;
        let mut start = None;
        while i + 3 <= data.len() {
            let prefix = if i + 4 <= data.len()
                && data[i] == 0
                && data[i + 1] == 0
                && data[i + 2] == 0
                && data[i + 3] == 1
            {
                4
            } else if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
                3
            } else {
                0
            };
            if prefix != 0 {
                if let Some(begin) = start {
                    let mut end = i;
                    while end > begin && data[end - 1] == 0 {
                        end -= 1;
                    }
                    if end > begin {
                        nals.push(&data[begin..end]);
                    }
                }
                i += prefix;
                start = Some(i);
            } else {
                i += 1;
            }
        }
        if let Some(begin) = start {
            let mut end = data.len();
            while end > begin && data[end - 1] == 0 {
                end -= 1;
            }
            if end > begin {
                nals.push(&data[begin..end]);
            }
        }
        nals
    }

    #[test]
    fn decodes_first_fixture_frame_with_videotoolbox() {
        let mut extradata = Vec::new();
        let mut first_frame = None;
        for nal in split_annex_b(FIXTURE) {
            let nal_type = (nal[0] >> 1) & 0x3f;
            if matches!(nal_type, 32..=34) {
                extradata.extend_from_slice(&[0, 0, 0, 1]);
                extradata.extend_from_slice(nal);
            } else if first_frame.is_none() && nal_type < 32 {
                let mut unit = vec![0, 0, 0, 1];
                unit.extend_from_slice(nal);
                first_frame = Some(unit);
            }
        }
        let first_frame = first_frame.expect("fixture has a VCL NAL");
        let mut decoder = VideoToolboxDecoder::new();
        decoder
            .configure(&VideoConfig {
                width: 64,
                height: 64,
                extradata,
            })
            .expect("configure VideoToolbox");
        let frames = decoder.decode(&first_frame).expect("decode");
        assert!(!frames.is_empty(), "VideoToolbox returned no frame");
        assert_eq!(frames[0].width, 64);
        assert_eq!(frames[0].height, 64);
        assert_eq!(frames[0].pixels.len(), 64 * 64 * 4);
    }

    #[test]
    fn videotoolbox_first_frame_matches_software_reference() {
        let mut extradata = Vec::new();
        let mut first_frame = None;
        for nal in split_annex_b(FIXTURE) {
            let nal_type = (nal[0] >> 1) & 0x3f;
            if matches!(nal_type, 32..=34) {
                extradata.extend_from_slice(&[0, 0, 0, 1]);
                extradata.extend_from_slice(nal);
            } else if first_frame.is_none() && nal_type < 32 {
                let mut unit = vec![0, 0, 0, 1];
                unit.extend_from_slice(nal);
                first_frame = Some(unit);
            }
        }
        let first_frame = first_frame.expect("fixture has a VCL NAL");
        let config = VideoConfig {
            width: 64,
            height: 64,
            extradata,
        };
        let mut decoder = VideoToolboxDecoder::new();
        decoder.configure(&config).expect("configure VideoToolbox");
        let hardware = decoder.decode_timed(&first_frame, 0).expect("decode");
        assert!(!hardware.is_empty(), "VideoToolbox returned no frame");
        assert_eq!(hardware[0].format, PixelFormat::Bgra8);

        let mut software = crate::hevc::HevcDecoder::new();
        software.configure(&config).expect("configure software");
        let mut reference = software.decode(FIXTURE).expect("software decode");
        reference.extend(software.flush().expect("software flush"));
        let hardware = &hardware[0];
        let reference = &reference[0];
        assert_eq!(
            (hardware.width, hardware.height),
            (reference.width, reference.height)
        );
        let (actual, _) = hardware.pixels.as_chunks::<4>();
        let (wanted, _) = reference.pixels.as_chunks::<4>();
        let difference: u64 = actual
            .iter()
            .zip(wanted.iter())
            .map(|(actual, wanted)| {
                u64::from(actual[2].abs_diff(wanted[0]))
                    + u64::from(actual[1].abs_diff(wanted[1]))
                    + u64::from(actual[0].abs_diff(wanted[2]))
            })
            .sum();
        let mean_difference = difference as f64 / (hardware.pixels.len() / 4 * 3) as f64;
        assert!(
            mean_difference < 12.0,
            "VideoToolbox differs from software reference: {mean_difference}"
        );
    }
}
