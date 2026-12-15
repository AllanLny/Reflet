//! Video decoding traits.
//!
//! macOS uses VideoToolbox for hardware HEVC decoding; other platforms and
//! unsupported streams fall back to the portable `rust_h265` decoder. Decoded
//! frames are RGBA and go to the native stream surface through a frame sink.

use reflet_core::video_frame::VideoFrame;

#[cfg(target_os = "macos")]
mod macos;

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
    #[cfg(not(target_os = "macos"))]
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
}

#[cfg(target_os = "macos")]
pub use platform::MacVideoDecoder;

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
    use super::*;

    #[test]
    fn null_decoder_accepts_units_without_frames() {
        let mut decoder = NullDecoder;
        decoder
            .configure(&VideoConfig::default())
            .expect("configure");
        assert!(decoder.decode(&[1, 2, 3]).expect("decode").is_empty());
        assert_eq!(decoder.name(), "null");
    }
}
