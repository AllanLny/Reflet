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
pub(crate) struct YuvTables {
    pub(crate) bit_depth: u8,
    y: Vec<i32>,
    r_v: Vec<i32>,
    g_u: Vec<i32>,
    g_v: Vec<i32>,
    b_u: Vec<i32>,
}

impl YuvTables {
    pub(crate) fn new(bit_depth: u8) -> Result<Self, DecodeError> {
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
    pub(crate) fn rgb(&self, y: u32, u: u32, v: u32) -> (u8, u8, u8) {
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

/// Converts an 8-bit NV12 frame (Y plane followed by interleaved UV) to RGBA8.
///
/// `stride` is the luma row pitch in bytes; a negative stride selects a
/// bottom-up image, as Media Foundation decoders may report.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn nv12_to_rgba(
    data: &[u8],
    width: usize,
    height: usize,
    stride: i32,
    tables: &YuvTables,
) -> Result<Vec<u8>, DecodeError> {
    if width == 0 || height == 0 || stride == 0 {
        return Err(DecodeError::Backend("NV12 frame has empty geometry".into()));
    }
    let pitch = stride.unsigned_abs() as usize;
    let chroma_width = width.div_ceil(2) * 2;
    if pitch < chroma_width {
        return Err(DecodeError::Backend(
            "NV12 stride is smaller than the frame width".into(),
        ));
    }
    let minimum_rows = height + height.div_ceil(2);
    if data.len() < pitch * minimum_rows {
        return Err(DecodeError::Backend(
            "NV12 buffer is shorter than the frame".into(),
        ));
    }
    // Decoders may pad the luma plane height (for example 1088 for 1080p);
    // the UV plane starts after that padded plane, not after the visible rows.
    let offered_rows = data.len() / pitch;
    let mut plane_height = (offered_rows * 2 / 3).max(height);
    let mut chroma_height = plane_height.div_ceil(2);
    if pitch * (plane_height + chroma_height) > data.len() {
        plane_height = height;
        chroma_height = height.div_ceil(2);
    }
    let chroma_offset = pitch * plane_height;
    let mut rgba = vec![0_u8; width * height * 4];
    let bottom_up = stride < 0;
    for row in 0..height {
        let y_row = if bottom_up { height - 1 - row } else { row };
        let y_offset = y_row * pitch;
        let luma = &data[y_offset..y_offset + width];
        let chroma_row = if bottom_up {
            chroma_height - 1 - row / 2
        } else {
            row / 2
        };
        let uv_offset = chroma_offset + chroma_row * pitch;
        let uv_row = &data[uv_offset..uv_offset + chroma_width];
        let out_row = &mut rgba[row * width * 4..(row + 1) * width * 4];
        let pairs = width / 2;
        for pair in 0..pairs {
            let x = pair * 2;
            let chroma = pair * 2;
            let u = u32::from(uv_row[chroma]);
            let v = u32::from(uv_row[chroma + 1]);
            let (r0, g0, b0) = tables.rgb(u32::from(luma[x]), u, v);
            let (r1, g1, b1) = tables.rgb(u32::from(luma[x + 1]), u, v);
            let out = pair * 8;
            out_row[out] = r0;
            out_row[out + 1] = g0;
            out_row[out + 2] = b0;
            out_row[out + 3] = 255;
            out_row[out + 4] = r1;
            out_row[out + 5] = g1;
            out_row[out + 6] = b1;
            out_row[out + 7] = 255;
        }
        if width % 2 == 1 {
            let x = width - 1;
            let chroma = (pairs * 2).min(chroma_width.saturating_sub(2));
            let (r, g, b) = tables.rgb(
                u32::from(luma[x]),
                u32::from(uv_row[chroma]),
                u32::from(uv_row[chroma + 1]),
            );
            let out = x * 4;
            out_row[out] = r;
            out_row[out + 1] = g;
            out_row[out + 2] = b;
            out_row[out + 3] = 255;
        }
    }
    Ok(rgba)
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

    #[test]
    fn nv12_converts_neutral_and_chroma_pairs() {
        let tables = YuvTables::new(8).expect("tables");
        let data = [16, 235, 16, 235, 128, 128];
        let rgba = nv12_to_rgba(&data, 2, 2, 2, &tables).expect("convert");
        assert_eq!(&rgba[0..4], &[0, 0, 0, 255]);
        assert_eq!(&rgba[4..8], &[255, 255, 255, 255]);
        assert_eq!(&rgba[8..12], &[0, 0, 0, 255]);
        assert_eq!(&rgba[12..16], &[255, 255, 255, 255]);

        let data = [100, 100, 100, 100, 90, 240];
        let rgba = nv12_to_rgba(&data, 2, 2, 2, &tables).expect("convert");
        let expected = tables.rgb(100, 90, 240);
        assert_eq!(
            (rgba[0], rgba[1], rgba[2], rgba[3]),
            (expected.0, expected.1, expected.2, 255)
        );
        assert_eq!((rgba[4], rgba[5], rgba[6]), expected);
        assert_eq!((rgba[8], rgba[9], rgba[10]), expected);
    }

    #[test]
    fn nv12_uses_padded_stride_and_plane_height() {
        let tables = YuvTables::new(8).expect("tables");
        // Visible 4x2 frame in a pitch-8 surface whose luma plane is padded to
        // 4 rows, like a hardware decoder surface.
        let mut data = vec![0_u8; 48];
        data[0..4].copy_from_slice(&[16, 16, 235, 235]);
        data[8..12].copy_from_slice(&[235, 235, 16, 16]);
        data[32..36].copy_from_slice(&[128, 128, 90, 240]);
        let rgba = nv12_to_rgba(&data, 4, 2, 8, &tables).expect("convert");
        let check = |offset: usize, y: u32, u: u32, v: u32| {
            let expected = tables.rgb(y, u, v);
            assert_eq!(
                (rgba[offset], rgba[offset + 1], rgba[offset + 2]),
                expected,
                "pixel at byte {offset}"
            );
        };
        check(0, 16, 128, 128);
        check(4, 16, 128, 128);
        check(8, 235, 90, 240);
        check(12, 235, 90, 240);
        check(16, 235, 128, 128);
        check(20, 235, 128, 128);
        check(24, 16, 90, 240);
        check(28, 16, 90, 240);
    }

    #[test]
    fn nv12_handles_bottom_up_negative_stride() {
        let tables = YuvTables::new(8).expect("tables");
        let data = [16, 16, 235, 235, 128, 128];
        let rgba = nv12_to_rgba(&data, 2, 2, -2, &tables).expect("convert");
        assert_eq!(&rgba[0..4], &[255, 255, 255, 255]);
        assert_eq!(&rgba[8..12], &[0, 0, 0, 255]);
    }

    #[test]
    fn nv12_handles_odd_widths() {
        let tables = YuvTables::new(8).expect("tables");
        let mut data = vec![0_u8; 12];
        data[0..3].copy_from_slice(&[16, 235, 128]);
        data[4..7].copy_from_slice(&[128, 16, 235]);
        data[8..12].copy_from_slice(&[128, 128, 90, 240]);
        let rgba = nv12_to_rgba(&data, 3, 2, 4, &tables).expect("convert");
        assert_eq!(&rgba[0..4], &[0, 0, 0, 255]);
        assert_eq!(&rgba[4..8], &[255, 255, 255, 255]);
        let expected = tables.rgb(128, 90, 240);
        assert_eq!((rgba[8], rgba[9], rgba[10]), expected);
    }

    #[test]
    fn nv12_rejects_invalid_geometry() {
        let tables = YuvTables::new(8).expect("tables");
        assert!(nv12_to_rgba(&[], 2, 2, 2, &tables).is_err());
        assert!(nv12_to_rgba(&[0; 6], 2, 2, 0, &tables).is_err());
        assert!(nv12_to_rgba(&[0; 6], 2, 2, 1, &tables).is_err());
        assert!(nv12_to_rgba(&[0; 5], 2, 2, 2, &tables).is_err());
    }
}
