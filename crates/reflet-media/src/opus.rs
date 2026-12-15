//! Opus decoding.
//!
//! The console streams raw Opus packets (no Ogg framing). The backend is pure
//! Rust, so every desktop target decodes without native libraries.

use opus_decoder::{OpusDecoder as CoreDecoder, OpusError};
use reflet_core::audio_header::AudioFormat;

/// Opus decoder failures.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AudioDecodeError {
    /// The decoder could not be created for the requested format.
    Open(String),
    /// The packet was rejected.
    Decode(String),
}

impl From<OpusError> for AudioDecodeError {
    fn from(error: OpusError) -> Self {
        Self::Decode(error.to_string())
    }
}

/// Stereo Opus decoder. Mono streams are upmixed to stereo so the output path
/// always receives interleaved pairs.
pub struct OpusDecoder {
    inner: CoreDecoder,
    channels: usize,
    scratch: Vec<f32>,
}

impl OpusDecoder {
    /// Creates a 48 kHz decoder for the negotiated channel count.
    pub fn new(format: &AudioFormat) -> Result<Self, AudioDecodeError> {
        let channels = usize::from(format.channels.clamp(1, 2));
        let inner = CoreDecoder::new(48_000, channels)
            .map_err(|error| AudioDecodeError::Open(error.to_string()))?;
        Ok(Self {
            inner,
            channels,
            scratch: vec![0.0; CoreDecoder::MAX_FRAME_SIZE_48K * channels],
        })
    }

    /// Output channel count (1 or 2).
    pub fn channels(&self) -> usize {
        self.channels
    }

    /// Decodes one packet into interleaved stereo `f32` samples, replacing
    /// `out`. Returns the number of samples per channel. Mono streams are
    /// duplicated so the output path always receives stereo pairs.
    pub fn decode_into(
        &mut self,
        packet: &[u8],
        out: &mut Vec<f32>,
    ) -> Result<usize, AudioDecodeError> {
        out.clear();
        let samples = self.inner.decode_float(packet, &mut self.scratch, false)?;
        let total = samples * self.channels;
        if total > self.scratch.len() {
            return Err(AudioDecodeError::Decode(
                "decoder wrote past its frame budget".into(),
            ));
        }
        if self.channels == 1 {
            out.reserve(samples * 2);
            for sample in &self.scratch[..samples] {
                out.push(*sample);
                out.push(*sample);
            }
        } else {
            out.extend_from_slice(&self.scratch[..total]);
        }
        Ok(samples)
    }

    /// Decodes one packet into a fresh buffer.
    pub fn decode(&mut self, packet: &[u8]) -> Result<Vec<f32>, AudioDecodeError> {
        let mut out = Vec::new();
        self.decode_into(packet, &mut out)?;
        Ok(out)
    }

    /// Generates a concealment frame after a lost packet.
    pub fn conceal_into(&mut self, out: &mut Vec<f32>) -> Result<usize, AudioDecodeError> {
        self.decode_into(&[], out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Audible packet of the official RFC 8251 test vector 01.
    // Packet 39 of the first RFC 8251 test vector (audible CELT frame).
    const PACKET: [u8; 211] = [
        0xff, 0x41, 0x01, 0x5b, 0x3b, 0xe7, 0xb6, 0x42, 0xf9, 0x98, 0xd2, 0xc7, 0x32, 0x6f, 0x75,
        0x47, 0x91, 0xfa, 0x67, 0xf3, 0x4e, 0xc5, 0xdf, 0xcb, 0x2e, 0xe8, 0x76, 0xa1, 0x1b, 0x38,
        0xb2, 0x7a, 0xb7, 0x11, 0x6a, 0x37, 0x79, 0x4e, 0xaf, 0x70, 0x48, 0x1a, 0x46, 0x82, 0x8a,
        0x1a, 0xc7, 0x66, 0xfc, 0x86, 0x6b, 0xd5, 0x14, 0x19, 0x0c, 0xa6, 0x6b, 0x66, 0xf3, 0x25,
        0xba, 0x32, 0xe9, 0x68, 0xaa, 0xa6, 0x6a, 0x65, 0x5e, 0x95, 0xf3, 0x01, 0xa3, 0xf3, 0x61,
        0x72, 0x6e, 0xe6, 0xc5, 0xdf, 0x68, 0x1b, 0x99, 0x83, 0x9f, 0x11, 0x61, 0x00, 0x54, 0x9e,
        0xa1, 0x21, 0x2e, 0xa5, 0x58, 0xa0, 0xbf, 0x5f, 0x96, 0x1d, 0xda, 0x91, 0x60, 0x7e, 0x93,
        0xfa, 0xa3, 0xdc, 0xd4, 0x49, 0xa4, 0x6f, 0x39, 0xe7, 0xb5, 0x2d, 0x8a, 0x67, 0x6c, 0x90,
        0x5a, 0x53, 0x13, 0xdc, 0x5a, 0x0e, 0x87, 0xb0, 0x5a, 0x11, 0x87, 0xd8, 0x9c, 0xcc, 0xa5,
        0x17, 0x9b, 0x20, 0x5a, 0x49, 0x97, 0xe3, 0x90, 0xc3, 0x30, 0x8b, 0xce, 0x34, 0xdd, 0xd5,
        0x8a, 0x9d, 0x22, 0xee, 0x70, 0xee, 0xdf, 0xce, 0x2d, 0xf8, 0xad, 0xfe, 0x46, 0x33, 0x13,
        0x2b, 0xf9, 0x5c, 0xf4, 0x5b, 0x23, 0xdc, 0x10, 0x0e, 0x18, 0xb4, 0x92, 0xe9, 0x85, 0xdc,
        0xcf, 0x44, 0x17, 0x3a, 0xf1, 0x8f, 0x38, 0xa7, 0xfc, 0x2a, 0x64, 0x98, 0xa3, 0x72, 0x98,
        0xc4, 0xac, 0x06, 0x83, 0xf5, 0x74, 0x87, 0xf8, 0xab, 0xab, 0x20, 0x36, 0x80, 0x5c, 0x06,
        0x53,
    ];

    #[test]
    fn decodes_a_conformance_packet() {
        let mut decoder = OpusDecoder::new(&AudioFormat::default()).expect("create decoder");
        assert_eq!(decoder.channels(), 2);
        let pcm = decoder.decode(&PACKET).expect("decode packet");
        assert_eq!(pcm.len(), 960 * 2);
        assert!(pcm.iter().all(|sample| sample.is_finite()));
        let rms = (pcm.iter().map(|sample| sample * sample).sum::<f32>() / pcm.len() as f32).sqrt();
        assert!(rms > 0.001, "expected audible output, rms={rms}");
    }

    #[test]
    fn concealment_emits_a_full_frame() {
        let mut decoder = OpusDecoder::new(&AudioFormat::default()).expect("create decoder");
        decoder.decode(&PACKET).expect("decode packet");
        let mut pcm = Vec::new();
        let samples = decoder.conceal_into(&mut pcm).expect("conceal");
        assert_eq!(samples, 960);
        assert_eq!(pcm.len(), 960 * 2);
        assert!(pcm.iter().all(|sample| sample.is_finite()));
    }

    #[test]
    fn mono_stream_upmixes_to_stereo() {
        let format = AudioFormat {
            channels: 1,
            ..AudioFormat::default()
        };
        let mut decoder = OpusDecoder::new(&format).expect("create decoder");
        assert_eq!(decoder.channels(), 1);
        let pcm = decoder.decode(&PACKET).expect("decode packet");
        assert_eq!(pcm.len(), 960 * 2);
        let (pairs, _) = pcm.as_chunks::<2>();
        for pair in pairs {
            assert_eq!(pair[0], pair[1]);
        }
    }
}
