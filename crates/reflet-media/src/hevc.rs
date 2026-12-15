//! HEVC decoding and YUV to RGBA conversion.
//!
//! The decoder is pure Rust (`rust_h265`), so the same backend runs on macOS,
//! Windows and Linux without native libraries. Frames are converted from
//! limited-range BT.709 to RGBA8 with integer lookup tables before they reach
//! the native surface.

use std::thread::available_parallelism;

use reflet_core::video_frame::VideoFrame;
use rust_h265::{parse_annex_b, Decoder, Frame, PixelData};

use crate::video::{DecodeError, VideoConfig, VideoDecoder};

/// BT.709 limited-range conversion tables for one bit depth.
struct YuvTables {
    bit_depth: u8,
    y: Vec<i32>,
    r_v: Vec<i32>,
    g_u: Vec<i32>,
    g_v: Vec<i32>,
    b_u: Vec<i32>,
}

impl YuvTables {
    fn new(bit_depth: u8) -> Result<Self, DecodeError> {
        if !(8..=12).contains(&bit_depth) {
            return Err(DecodeError::Backend(format!(
                "unsupported HEVC bit depth {bit_depth}"
            )));
        }
        let size = 1_usize << bit_depth;
        let scale = f32::from(1_u16 << (bit_depth - 8));
        let mut y = Vec::with_capacity(size);
        let mut r_v = Vec::with_capacity(size);
        let mut g_u = Vec::with_capacity(size);
        let mut g_v = Vec::with_capacity(size);
        let mut b_u = Vec::with_capacity(size);
        for index in 0..size {
            let value = index as f32;
            let luma = value - 16.0 * scale;
            let chroma = value - 128.0 * scale;
            y.push((1.164_383 * luma * 256.0).round() as i32);
            r_v.push((1.792_741 * chroma * 256.0).round() as i32);
            g_u.push((-0.213_249 * chroma * 256.0).round() as i32);
            g_v.push((-0.532_909 * chroma * 256.0).round() as i32);
            b_u.push((2.112_402 * chroma * 256.0).round() as i32);
        }
        Ok(Self {
            bit_depth,
            y,
            r_v,
            g_u,
            g_v,
            b_u,
        })
    }

    #[inline]
    fn rgb(&self, y: u32, u: u32, v: u32) -> (u8, u8, u8) {
        let luma = self.y[y as usize];
        let r = clamp8((luma + self.r_v[v as usize] + 128) >> 8);
        let g = clamp8((luma + self.g_u[u as usize] + self.g_v[v as usize] + 128) >> 8);
        let b = clamp8((luma + self.b_u[u as usize] + 128) >> 8);
        (r, g, b)
    }
}

#[inline]
fn clamp8(value: i32) -> u8 {
    value.clamp(0, 255) as u8
}

trait Sample: Copy {
    fn value(self) -> u32;
}

impl Sample for u8 {
    #[inline]
    fn value(self) -> u32 {
        u32::from(self)
    }
}

impl Sample for u16 {
    #[inline]
    fn value(self) -> u32 {
        u32::from(self)
    }
}

fn convert_planes<S: Sample>(
    y: &[S],
    u: &[S],
    v: &[S],
    width: usize,
    height: usize,
    subsampled: bool,
    tables: &YuvTables,
) -> Vec<u8> {
    let chroma_width = if subsampled { width.div_ceil(2) } else { width };
    let mut rgba = vec![0_u8; width * height * 4];
    let mut out = 0;
    for row in 0..height {
        let chroma_row = if subsampled { row / 2 } else { row };
        for col in 0..width {
            let chroma_col = if subsampled { col / 2 } else { col };
            let chroma_index = chroma_row * chroma_width + chroma_col;
            let (r, g, b) = tables.rgb(
                y[row * width + col].value(),
                u[chroma_index].value(),
                v[chroma_index].value(),
            );
            rgba[out] = r;
            rgba[out + 1] = g;
            rgba[out + 2] = b;
            rgba[out + 3] = 255;
            out += 4;
        }
    }
    rgba
}

fn convert_frame(frame: &Frame, tables: &YuvTables) -> Result<VideoFrame, DecodeError> {
    let width = frame.width as usize;
    let height = frame.height as usize;
    let subsampled = match frame.chroma_format_idc {
        1 => true,
        3 => false,
        other => {
            return Err(DecodeError::Backend(format!(
                "unsupported HEVC chroma format {other}"
            )))
        }
    };
    let chroma_width = if subsampled { width.div_ceil(2) } else { width };
    let chroma_height = if subsampled {
        height.div_ceil(2)
    } else {
        height
    };
    let luma_len = width * height;
    let chroma_len = chroma_width * chroma_height;

    let rgba = match (&frame.y, &frame.u, &frame.v) {
        (PixelData::U8(y), PixelData::U8(u), PixelData::U8(v)) => {
            check_planes(y.len(), u.len(), v.len(), luma_len, chroma_len)?;
            convert_planes(y, u, v, width, height, subsampled, tables)
        }
        (PixelData::U16(y), PixelData::U16(u), PixelData::U16(v)) => {
            check_planes(y.len(), u.len(), v.len(), luma_len, chroma_len)?;
            convert_planes(y, u, v, width, height, subsampled, tables)
        }
        _ => return Err(DecodeError::Backend("mixed HEVC sample depths".into())),
    };
    VideoFrame::new(frame.width, frame.height, rgba)
        .ok_or_else(|| DecodeError::Backend("frame size mismatch".into()))
}

fn check_planes(
    y: usize,
    u: usize,
    v: usize,
    luma_len: usize,
    chroma_len: usize,
) -> Result<(), DecodeError> {
    if y < luma_len || u < chroma_len || v < chroma_len {
        return Err(DecodeError::Backend("HEVC plane size mismatch".into()));
    }
    Ok(())
}

fn new_decoder() -> Decoder {
    let threads = available_parallelism()
        .map(|count| count.get().clamp(1, 4))
        .unwrap_or(1);
    Decoder::new().with_display_order().with_threads(threads)
}

/// Pure-Rust HEVC decoder.
pub struct HevcDecoder {
    inner: Decoder,
    tables: Option<YuvTables>,
}

impl Default for HevcDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl HevcDecoder {
    /// Creates a decoder with display-order output and bounded threading.
    pub fn new() -> Self {
        Self {
            inner: new_decoder(),
            tables: None,
        }
    }

    fn convert(&mut self, frame: Frame) -> Result<VideoFrame, DecodeError> {
        let needs_tables = self
            .tables
            .as_ref()
            .map(|tables| tables.bit_depth != frame.bit_depth)
            .unwrap_or(true);
        if needs_tables {
            self.tables = Some(YuvTables::new(frame.bit_depth)?);
        }
        let tables = self
            .tables
            .as_ref()
            .ok_or_else(|| DecodeError::Backend("conversion tables missing".into()))?;
        convert_frame(&frame, tables)
    }
}

impl VideoDecoder for HevcDecoder {
    fn name(&self) -> &'static str {
        "hevc-rust"
    }

    fn configure(&mut self, config: &VideoConfig) -> Result<(), DecodeError> {
        self.inner = new_decoder();
        self.tables = None;
        for nal in parse_annex_b(&config.extradata) {
            self.inner
                .decode_nal(&nal)
                .map_err(|error| DecodeError::Backend(error.to_string()))?;
        }
        Ok(())
    }

    fn decode(&mut self, unit: &[u8]) -> Result<Vec<VideoFrame>, DecodeError> {
        let nals = parse_annex_b(unit);
        if nals.is_empty() {
            return Err(DecodeError::InvalidData);
        }
        let mut frames = Vec::new();
        for nal in nals {
            self.inner
                .decode_nal(&nal)
                .map_err(|error| DecodeError::Backend(error.to_string()))?;
            while let Some(frame) = self.inner.next_output() {
                frames.push(self.convert(frame)?);
            }
        }
        Ok(frames)
    }

    fn flush(&mut self) -> Result<Vec<VideoFrame>, DecodeError> {
        let mut frames = Vec::new();
        if let Some(frame) = self.inner.flush() {
            frames.push(self.convert(frame)?);
        }
        while let Some(frame) = self.inner.next_output() {
            frames.push(self.convert(frame)?);
        }
        Ok(frames)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &[u8] = include_bytes!("../tests/fixtures/hevc_64x64.h265");

    #[test]
    fn black_and_white_stay_neutral() {
        let tables = YuvTables::new(8).expect("tables");
        assert_eq!(tables.rgb(16, 128, 128), (0, 0, 0));
        assert_eq!(tables.rgb(235, 128, 128), (255, 255, 255));

        let tables = YuvTables::new(10).expect("tables");
        assert_eq!(tables.rgb(64, 512, 512), (0, 0, 0));
        assert_eq!(tables.rgb(940, 512, 512), (255, 255, 255));
    }

    #[test]
    fn decodes_the_fixture() {
        let mut decoder = HevcDecoder::new();
        let mut frames = decoder.decode(FIXTURE).expect("decode fixture");
        frames.extend(decoder.flush().expect("flush"));
        assert_eq!(frames.len(), 12);
        for frame in &frames {
            assert_eq!((frame.width, frame.height), (64, 64));
            assert_eq!(frame.pixels.len(), 64 * 64 * 4);
            assert!(frame
                .pixels
                .chunks(4)
                .any(|pixel| pixel[0] != 0 || pixel[1] != 0 || pixel[2] != 0));
        }
    }
}
