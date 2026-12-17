//! Video decoding traits.
//!
//! macOS uses VideoToolbox and Windows uses Media Foundation for hardware
//! HEVC decoding; other platforms and unsupported streams fall back to the
//! portable `rust_h265` decoder. Decoded frames are RGBA and go to the native
//! stream surface through a frame sink.

use reflet_core::video_frame::VideoFrame;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod windows;

/// Decoder failures.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DecodeError {
    /// The decoder has not been configured yet.
    NotConfigured,
    /// The compressed unit is malformed.
    InvalidData,
    /// The backend failed.
    Backend(String),
}

/// Settings negotiated from STREAMINFO.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VideoConfig {
    /// Frame width.
    pub width: u32,
    /// Frame height.
    pub height: u32,
    /// Codec extradata (Annex-B VPS/SPS/PPS for HEVC).
    pub extradata: Vec<u8>,
}

/// A decoder backend.
pub trait VideoDecoder: Send {
    /// Backend name for diagnostics.
    fn name(&self) -> &'static str;

    /// Applies the negotiated stream configuration.
    fn configure(&mut self, config: &VideoConfig) -> Result<(), DecodeError>;

    /// Decodes one AV unit. Returns zero or more frames.
    fn decode(&mut self, unit: &[u8]) -> Result<Vec<VideoFrame>, DecodeError>;

    /// Decodes one AV unit with its presentation timestamp. Backends that
    /// support timestamps override this; the default keeps the frame PTS when
    /// the decoder produces one, otherwise it stamps the supplied value.
    fn decode_timed(&mut self, unit: &[u8], pts_us: u64) -> Result<Vec<VideoFrame>, DecodeError> {
        let mut frames = self.decode(unit)?;
        for frame in &mut frames {
            if frame.pts_us == 0 {
                frame.pts_us = pts_us;
            }
        }
        Ok(frames)
    }

    /// Emits frames still buffered by the decoder at end of stream.
    fn flush(&mut self) -> Result<Vec<VideoFrame>, DecodeError> {
        Ok(Vec::new())
    }
}

/// Builds the best decoder for this platform.
pub fn new_decoder() -> Box<dyn VideoDecoder> {
    #[cfg(target_os = "macos")]
    {
        Box::new(platform::MacVideoDecoder::new())
    }
    #[cfg(target_os = "windows")]
    {
        Box::new(win_platform::WindowsVideoDecoder::new())
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        Box::new(crate::hevc::HevcDecoder::new())
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use reflet_core::video_frame::VideoFrame;

    use crate::hevc::HevcDecoder;

    use super::macos::VideoToolboxDecoder;
    use super::{DecodeError, VideoConfig, VideoDecoder};

    enum Backend {
        VideoToolbox(VideoToolboxDecoder),
        Rust(Box<HevcDecoder>),
    }

    /// Prefers hardware VideoToolbox and falls back to the portable decoder.
    pub struct MacVideoDecoder {
        backend: Option<Backend>,
    }

    impl MacVideoDecoder {
        /// Creates an unconfigured hardware-first decoder.
        pub fn new() -> Self {
            Self { backend: None }
        }
    }

    impl Default for MacVideoDecoder {
        fn default() -> Self {
            Self::new()
        }
    }

    impl VideoDecoder for MacVideoDecoder {
        fn name(&self) -> &'static str {
            "hevc-macos"
        }

        fn configure(&mut self, config: &VideoConfig) -> Result<(), DecodeError> {
            let mut hardware = VideoToolboxDecoder::new();
            match hardware.configure(config) {
                Ok(()) => {
                    self.backend = Some(Backend::VideoToolbox(hardware));
                    Ok(())
                }
                Err(error) => {
                    eprintln!("video: VideoToolbox unavailable ({error:?}); using rust_h265");
                    let mut software = HevcDecoder::new();
                    software.configure(config)?;
                    self.backend = Some(Backend::Rust(Box::new(software)));
                    Ok(())
                }
            }
        }

        fn decode(&mut self, unit: &[u8]) -> Result<Vec<VideoFrame>, DecodeError> {
            match self.backend.as_mut() {
                Some(Backend::VideoToolbox(decoder)) => decoder.decode(unit),
                Some(Backend::Rust(decoder)) => decoder.decode(unit),
                None => Err(DecodeError::NotConfigured),
            }
        }

        fn decode_timed(
            &mut self,
            unit: &[u8],
            pts_us: u64,
        ) -> Result<Vec<VideoFrame>, DecodeError> {
            match self.backend.as_mut() {
                Some(Backend::VideoToolbox(decoder)) => decoder.decode_timed(unit, pts_us),
                Some(Backend::Rust(decoder)) => decoder.decode_timed(unit, pts_us),
                None => Err(DecodeError::NotConfigured),
            }
        }

        fn flush(&mut self) -> Result<Vec<VideoFrame>, DecodeError> {
            match self.backend.as_mut() {
                Some(Backend::VideoToolbox(decoder)) => decoder.flush(),
                Some(Backend::Rust(decoder)) => decoder.flush(),
                None => Err(DecodeError::NotConfigured),
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        const FIXTURE: &[u8] = include_bytes!("../tests/fixtures/hevc_64x64.h265");

        #[test]
        fn falls_back_to_rust_when_extradata_is_missing() {
            let mut decoder = MacVideoDecoder::new();
            decoder
                .configure(&VideoConfig {
                    width: 64,
                    height: 64,
                    extradata: Vec::new(),
                })
                .expect("configure fallback decoder");
            let mut frames = decoder.decode(FIXTURE).expect("decode fixture");
            frames.extend(decoder.flush().expect("flush"));
            assert_eq!(frames.len(), 12);
        }
    }
}

#[cfg(target_os = "macos")]
pub use platform::MacVideoDecoder;

#[cfg(target_os = "windows")]
mod win_platform {
    use reflet_core::video_frame::VideoFrame;

    use crate::hevc::HevcDecoder;

    use super::windows::MediaFoundationDecoder;
    use super::{DecodeError, VideoConfig, VideoDecoder};

    enum Backend {
        MediaFoundation(Box<MediaFoundationDecoder>),
        Rust(Box<HevcDecoder>),
    }

    /// Prefers Media Foundation hardware decoding and falls back to the
    /// portable decoder when no MFT is available.
    pub struct WindowsVideoDecoder {
        backend: Option<Backend>,
    }

    impl WindowsVideoDecoder {
        /// Creates an unconfigured Windows decoder.
        pub fn new() -> Self {
            Self { backend: None }
        }
    }

    impl Default for WindowsVideoDecoder {
        fn default() -> Self {
            Self::new()
        }
    }

    impl VideoDecoder for WindowsVideoDecoder {
        fn name(&self) -> &'static str {
            "hevc-windows"
        }

        fn configure(&mut self, config: &VideoConfig) -> Result<(), DecodeError> {
            match MediaFoundationDecoder::open(config) {
                Ok(decoder) => {
                    self.backend = Some(Backend::MediaFoundation(Box::new(decoder)));
                    Ok(())
                }
                Err(error) => {
                    eprintln!("video: Media Foundation unavailable ({error:?}); using rust_h265");
                    let mut software = HevcDecoder::new();
                    software.configure(config)?;
                    self.backend = Some(Backend::Rust(Box::new(software)));
                    Ok(())
                }
            }
        }

        fn decode(&mut self, unit: &[u8]) -> Result<Vec<VideoFrame>, DecodeError> {
            match self.backend.as_mut() {
                Some(Backend::MediaFoundation(decoder)) => decoder.decode(unit),
                Some(Backend::Rust(decoder)) => decoder.decode(unit),
                None => Err(DecodeError::NotConfigured),
            }
        }

        fn decode_timed(
            &mut self,
            unit: &[u8],
            pts_us: u64,
        ) -> Result<Vec<VideoFrame>, DecodeError> {
            match self.backend.as_mut() {
                Some(Backend::MediaFoundation(decoder)) => decoder.decode_timed(unit, pts_us),
                Some(Backend::Rust(decoder)) => decoder.decode_timed(unit, pts_us),
                None => Err(DecodeError::NotConfigured),
            }
        }

        fn flush(&mut self) -> Result<Vec<VideoFrame>, DecodeError> {
            match self.backend.as_mut() {
                Some(Backend::MediaFoundation(decoder)) => decoder.flush(),
                Some(Backend::Rust(decoder)) => decoder.flush(),
                None => Err(DecodeError::NotConfigured),
            }
        }
    }
}

/// Decoder used before a stream is negotiated.
pub struct NullDecoder;

impl VideoDecoder for NullDecoder {
    fn name(&self) -> &'static str {
        "null"
    }

    fn configure(&mut self, _config: &VideoConfig) -> Result<(), DecodeError> {
        Ok(())
    }

    fn decode(&mut self, _unit: &[u8]) -> Result<Vec<VideoFrame>, DecodeError> {
        Ok(Vec::new())
    }
}

#[cfg(test)]
mod tests {
    use reflet_core::video_frame::PixelFormat;

    use super::*;

    const FIXTURE: &[u8] = include_bytes!("../tests/fixtures/hevc_64x64.h265");

    fn mean_rgb_difference(frame: &VideoFrame, reference: &VideoFrame) -> f64 {
        let (actual_pixels, _) = frame.pixels.as_chunks::<4>();
        let (wanted_pixels, _) = reference.pixels.as_chunks::<4>();
        let difference: u64 = actual_pixels
            .iter()
            .zip(wanted_pixels.iter())
            .map(|(actual, wanted)| {
                let [red, green, blue] = match frame.format {
                    PixelFormat::Rgba8 => [actual[0], actual[1], actual[2]],
                    PixelFormat::Bgra8 => [actual[2], actual[1], actual[0]],
                };
                u64::from(red.abs_diff(wanted[0]))
                    + u64::from(green.abs_diff(wanted[1]))
                    + u64::from(blue.abs_diff(wanted[2]))
            })
            .sum();
        difference as f64 / (frame.pixels.len() / 4 * 3) as f64
    }

    #[test]
    fn mean_difference_respects_rgba_and_bgra_channel_order() {
        let rgba = [10_u8, 60, 200, 255, 255, 128, 0, 255];
        let bgra = [200_u8, 60, 10, 255, 0, 128, 255, 255];
        let reference = VideoFrame::new(2, 1, rgba.to_vec()).expect("reference");
        let same = VideoFrame::new(2, 1, rgba.to_vec()).expect("rgba");
        let swapped = VideoFrame::new(2, 1, bgra.to_vec())
            .expect("bgra")
            .with_format(PixelFormat::Bgra8);
        assert_eq!(mean_rgb_difference(&same, &reference), 0.0);
        assert_eq!(mean_rgb_difference(&swapped, &reference), 0.0);
    }

    fn split_annex_b(data: &[u8]) -> Vec<&[u8]> {
        let mut nals = Vec::new();
        let mut index = 0;
        let mut start = None;
        while index + 3 <= data.len() {
            let prefix = if index + 4 <= data.len() && data[index..index + 4] == [0, 0, 0, 1] {
                4
            } else if data[index..index + 3] == [0, 0, 1] {
                3
            } else {
                0
            };
            if prefix != 0 {
                if let Some(begin) = start {
                    let mut end = index;
                    while end > begin && data[end - 1] == 0 {
                        end -= 1;
                    }
                    if end > begin {
                        nals.push(&data[begin..end]);
                    }
                }
                index += prefix;
                start = Some(index);
            } else {
                index += 1;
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

    fn split_access_units(data: &[u8]) -> (Vec<u8>, Vec<Vec<u8>>) {
        let mut extradata = Vec::new();
        let mut units: Vec<Vec<u8>> = Vec::new();
        let mut current = Vec::new();
        for nal in split_annex_b(data) {
            let nal_type = (nal[0] >> 1) & 0x3f;
            if matches!(nal_type, 32..=34) {
                extradata.extend_from_slice(&[0, 0, 0, 1]);
                extradata.extend_from_slice(nal);
            } else if nal_type < 32 {
                current.extend_from_slice(&[0, 0, 0, 1]);
                current.extend_from_slice(nal);
                units.push(std::mem::take(&mut current));
            } else if !current.is_empty() {
                current.extend_from_slice(&[0, 0, 0, 1]);
                current.extend_from_slice(nal);
            }
        }
        (extradata, units)
    }

    fn decode_with(decoder: &mut dyn VideoDecoder, units: &[Vec<u8>]) -> Vec<VideoFrame> {
        let mut frames = Vec::new();
        for (index, unit) in units.iter().enumerate() {
            frames.extend(
                decoder
                    .decode_timed(unit, index as u64 * 16_666)
                    .expect("decode unit"),
            );
        }
        frames.extend(decoder.flush().expect("flush"));
        frames
    }

    #[test]
    fn null_decoder_accepts_units_without_frames() {
        let mut decoder = NullDecoder;
        decoder
            .configure(&VideoConfig::default())
            .expect("configure");
        assert!(decoder.decode(&[1, 2, 3]).expect("decode").is_empty());
        assert_eq!(decoder.name(), "null");
    }

    #[test]
    fn platform_decoder_decodes_the_fixture() {
        let (extradata, units) = split_access_units(FIXTURE);
        let config = VideoConfig {
            width: 64,
            height: 64,
            extradata,
        };
        let mut decoder = new_decoder();
        decoder.configure(&config).expect("configure decoder");
        let frames = decode_with(decoder.as_mut(), &units);
        assert_eq!(frames.len(), 12);
        let mut software = crate::hevc::HevcDecoder::new();
        software.configure(&config).expect("configure software");
        let reference = decode_with(&mut software, &units);
        assert_eq!(reference.len(), frames.len());
        for (frame, expected) in frames.iter().zip(reference.iter()) {
            assert_eq!((frame.width, frame.height), (64, 64));
            assert_eq!(frame.pixels.len(), 64 * 64 * 4);
            let mean_difference = mean_rgb_difference(frame, expected);
            assert!(
                mean_difference < 12.0,
                "platform decoder differs from software reference: {mean_difference}"
            );
        }
    }

    #[test]
    fn platform_decoder_decodes_on_a_worker_thread() {
        let (extradata, units) = split_access_units(FIXTURE);
        let mut decoder = new_decoder();
        decoder
            .configure(&VideoConfig {
                width: 64,
                height: 64,
                extradata,
            })
            .expect("configure decoder");
        let handle = std::thread::spawn(move || decode_with(decoder.as_mut(), &units));
        let frames = handle.join().expect("decode thread");
        assert_eq!(frames.len(), 12);
    }

    #[test]
    #[ignore = "requires REFLET_E2E_1080P_H265 pointing to a 1080p HEVC clip"]
    fn platform_decoder_keeps_up_with_1080p60() {
        let Some(path) = std::env::var_os("REFLET_E2E_1080P_H265") else {
            eprintln!("skipping: REFLET_E2E_1080P_H265 is not set");
            return;
        };
        let data = std::fs::read(&path).expect("read HEVC clip");
        let width = std::env::var("REFLET_E2E_WIDTH")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(1920);
        let height = std::env::var("REFLET_E2E_HEIGHT")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(1080);
        let (extradata, units) = split_access_units(&data);
        assert!(!extradata.is_empty(), "clip has no VPS/SPS/PPS");
        let mut decoder = new_decoder();
        decoder
            .configure(&VideoConfig {
                width,
                height,
                extradata,
            })
            .expect("configure decoder");
        let start = std::time::Instant::now();
        let frames = decode_with(decoder.as_mut(), &units);
        let elapsed = start.elapsed();
        assert!(!frames.is_empty());
        assert_eq!((frames[0].width, frames[0].height), (width, height));
        let per_frame = elapsed / frames.len() as u32;
        eprintln!(
            "decoded {} frames {}x{} with {} in {elapsed:?} ({per_frame:?}/frame)",
            frames.len(),
            width,
            height,
            decoder.name()
        );
        assert!(
            per_frame < std::time::Duration::from_micros(16_666),
            "average decode time {per_frame:?} exceeds the 60 fps budget"
        );
    }
}
