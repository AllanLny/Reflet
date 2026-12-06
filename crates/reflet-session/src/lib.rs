//! Session orchestration.
//!
//! The UI talks to this crate through [`StreamProcess`]; it never handles
//! protocol or media details. The stream process decodes audio and video into
//! the native surface and audio output. Until the console transport lands, the
//! media source is a bundled loopback stream that exercises the real decoders.

pub mod console;
pub mod logging;
pub mod paths;
pub mod process;
pub mod psn;
pub mod stream;

pub use process::{LaunchSettings, StreamProcess, StreamStatus};
pub use stream::{run_loopback_stream, run_stream};
