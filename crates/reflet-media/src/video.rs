//! Video decoding traits.
//!
//! The console negotiates HEVC in the launch spec. A concrete backend (FFmpeg
//! first, hardware decoders later) implements [`VideoDecoder`]; decoded frames
//! are RGBA and go to the native stream surface through a frame sink.

use reflet_core::video_frame::VideoFrame;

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
    /// Codec extradata (hvcC for HEVC).
    pub extradata: Vec<u8>,
}

/// A decoder backend.
pub trait VideoDecoder {
    /// Backend name for diagnostics.
    fn name(&self) -> &'static str;

    /// Applies the negotiated stream configuration.
    fn configure(&mut self, config: &VideoConfig) -> Result<(), DecodeError>;

    /// Decodes one AV unit. Returns zero or more frames.
    fn decode(&mut self, unit: &[u8]) -> Result<Vec<VideoFrame>, DecodeError>;

    /// Emits frames still buffered by the decoder at end of stream.
    fn flush(&mut self) -> Result<Vec<VideoFrame>, DecodeError> {
        Ok(Vec::new())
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
