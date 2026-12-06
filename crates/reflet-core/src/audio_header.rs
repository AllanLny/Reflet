//! Audio format parsing and Opus magic-cookie synthesis.
//!
//! STREAMINFO does not carry an `OpusHead`: it carries chiaki's
//! `ChiakiAudioHeader` `{ channels, bits, rate (BE32), frame_size (BE32),
//! unknown (BE32) }`. Decoders need a real 19-byte identification header, so
//! this module parses both forms and synthesizes the cookie.

/// Default Opus frame duration in samples.
const DEFAULT_FRAME_SIZE: u32 = 960;

/// Parsed audio format.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioFormat {
    /// Channel count.
    pub channels: u8,
    /// Sample rate in Hz.
    pub sample_rate: u32,
    /// Opus frame duration in samples.
    pub frame_size: u32,
}

impl Default for AudioFormat {
    fn default() -> Self {
        Self {
            channels: 2,
            sample_rate: 48_000,
            frame_size: DEFAULT_FRAME_SIZE,
        }
    }
}

/// Parses an OpusHead or a ChiakiAudioHeader.
pub fn parse_audio_header(header: &[u8]) -> AudioFormat {
    let mut format = AudioFormat::default();
    if header.len() >= 19 && &header[..8] == b"OpusHead" {
        let channels = header[9];
        if (1..=8).contains(&channels) {
            format.channels = channels;
        }
        format.sample_rate = 48_000;
        return format;
    }
    if header.len() >= 0x0e {
        let channels = header[0];
        if (1..=2).contains(&channels) {
            format.channels = channels;
        }
        let rate = u32::from_be_bytes([header[2], header[3], header[4], header[5]]);
        if (8_000..=48_000).contains(&rate) {
            format.sample_rate = rate;
        }
        let frame_size = u32::from_be_bytes([header[6], header[7], header[8], header[9]]);
        if (120..=5_760).contains(&frame_size) {
            format.frame_size = frame_size;
        }
    }
    format
}

/// Builds a 19-byte OpusHead for the given format, or returns the header as-is
/// when it already is one.
pub fn opus_magic_cookie(header: &[u8], channels: u8, sample_rate: u32) -> Vec<u8> {
    if header.len() >= 19 && &header[..8] == b"OpusHead" {
        return header.to_vec();
    }
    let mut cookie = Vec::with_capacity(19);
    cookie.extend_from_slice(b"OpusHead");
    cookie.push(1);
    cookie.push(channels);
    cookie.push(0);
    cookie.push(0);
    cookie.extend_from_slice(&sample_rate.to_le_bytes());
    cookie.push(0);
    cookie.push(0);
    cookie.push(0);
    cookie
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chiaki_header_is_parsed() {
        let header = [2, 0, 0, 0, 0xbb, 0x80, 0, 0, 0x01, 0xe0, 0, 0, 0, 0];
        let format = parse_audio_header(&header);
        assert_eq!(format.channels, 2);
        assert_eq!(format.sample_rate, 48_000);
        assert_eq!(format.frame_size, 480);
    }

    #[test]
    fn real_opus_head_is_accepted() {
        let mut header = Vec::from(b"OpusHead".as_slice());
        header.extend_from_slice(&[1, 2, 0, 0, 0x80, 0xbb, 0, 0, 0, 0, 0]);
        let format = parse_audio_header(&header);
        assert_eq!(format.channels, 2);
        assert_eq!(format.sample_rate, 48_000);
        assert_eq!(format.frame_size, DEFAULT_FRAME_SIZE);
    }

    #[test]
    fn short_or_invalid_header_keeps_defaults() {
        assert_eq!(parse_audio_header(&[]), AudioFormat::default());
        assert_eq!(parse_audio_header(&[9]), AudioFormat::default());
    }

    #[test]
    fn magic_cookie_is_a_valid_opus_head() {
        let cookie = opus_magic_cookie(&[2, 0, 0, 0, 0xbb, 0x80], 2, 48_000);
        assert_eq!(cookie.len(), 19);
        assert_eq!(&cookie[..8], b"OpusHead");
        assert_eq!(cookie[8], 1);
        assert_eq!(cookie[9], 2);
        assert_eq!(&cookie[12..16], &48_000_u32.to_le_bytes());
        assert_eq!(cookie[18], 0);
        assert_eq!(opus_magic_cookie(&cookie, 1, 44_100), cookie);
    }
}
