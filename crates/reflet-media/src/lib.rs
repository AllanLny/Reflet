//! Media traits and platform backends.
//!
//! Video decode, audio output and controller input are defined here as
//! cross-platform pieces. Nothing in this crate is UI code.

pub mod audio;
pub mod input;

/// Placeholder trait for a video decoder backend.
pub trait VideoDecoder {
    /// Returns the backend name for diagnostics.
    fn name(&self) -> &'static str;
}

/// A decoder that is not wired to the console yet.
pub struct NullDecoder;

impl VideoDecoder for NullDecoder {
    fn name(&self) -> &'static str {
        "null"
    }
}
