//! Decoded video frame shared between decoders and the native surface.

/// Byte order of a decoded frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PixelFormat {
    /// Tightly packed RGBA8.
    #[default]
    Rgba8,
    /// Tightly packed BGRA8, as produced by VideoToolbox.
    Bgra8,
}

/// One decoded frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VideoFrame {
    /// Frame width in pixels.
    pub width: u32,
    /// Frame height in pixels.
    pub height: u32,
    /// Byte order of `pixels`.
    pub format: PixelFormat,
    /// Frame index from the console.
    pub frame_index: u16,
    /// Whether this frame is a keyframe (IDR/CRA/BLA).
    pub is_keyframe: bool,
    /// Presentation timestamp in microseconds, zero when unknown.
    pub pts_us: u64,
    /// Tightly packed pixels, `width * height * 4` bytes.
    pub pixels: Vec<u8>,
}

impl VideoFrame {
    /// Builds a frame, returning `None` when the buffer size does not match.
    pub fn new(width: u32, height: u32, pixels: Vec<u8>) -> Option<Self> {
        let expected = width as usize * height as usize * 4;
        (pixels.len() == expected).then_some(Self {
            width,
            height,
            format: PixelFormat::Rgba8,
            frame_index: 0,
            is_keyframe: false,
            pts_us: 0,
            pixels,
        })
    }

    /// Sets the byte order and returns the frame.
    pub fn with_format(mut self, format: PixelFormat) -> Self {
        self.format = format;
        self
    }

    /// Attaches a presentation timestamp and returns the frame.
    pub fn with_pts(mut self, pts_us: u64) -> Self {
        self.pts_us = pts_us;
        self
    }

    /// Attaches the console frame index and keyframe flag.
    pub fn with_frame_info(mut self, frame_index: u16, is_keyframe: bool) -> Self {
        self.frame_index = frame_index;
        self.is_keyframe = is_keyframe;
        self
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
