//! Media traits and platform backends.
//!
//! Video decode, audio output and controller input are defined here as
//! cross-platform traits. Concrete backends (FFmpeg, cpal, gilrs, platform
//! hardware decoders) plug into them; nothing in this crate is UI code.

/// Placeholder trait for a video decoder backend.
pub trait VideoDecoder {
    /// Returns the backend name for diagnostics.
    fn name(&self) -> &'static str;
}
