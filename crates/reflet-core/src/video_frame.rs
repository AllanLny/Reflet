//! Decoded video frame shared between decoders and the native surface.

/// One RGBA8 frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VideoFrame {
    /// Frame width in pixels.
    pub width: u32,
    /// Frame height in pixels.
    pub height: u32,
    /// Tightly packed RGBA8 pixels, `width * height * 4` bytes.
    pub rgba: Vec<u8>,
}

impl VideoFrame {
    /// Builds a frame, returning `None` when the buffer size does not match.
    pub fn new(width: u32, height: u32, rgba: Vec<u8>) -> Option<Self> {
        let expected = width as usize * height as usize * 4;
        (rgba.len() == expected).then_some(Self {
            width,
            height,
            rgba,
        })
    }

    /// Expected byte length for a tightly packed RGBA8 frame.
    pub fn byte_len(width: u32, height: u32) -> usize {
        width as usize * height as usize * 4
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_mismatched_buffer_size() {
        assert!(VideoFrame::new(2, 2, vec![0; 16]).is_some());
        assert!(VideoFrame::new(2, 2, vec![0; 15]).is_none());
        assert_eq!(VideoFrame::byte_len(1920, 1080), 1920 * 1080 * 4);
    }
}
