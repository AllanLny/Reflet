//! Media traits and platform backends.
//!
//! Video decode, audio output and controller input are defined here as
//! cross-platform pieces. Nothing in this crate is UI code.

pub mod audio;
pub mod hevc;
pub mod input;
pub mod opus;
pub mod video;
