//! Session orchestration.
//!
//! The UI talks to this crate through [`StreamProcess`]; it never handles
//! protocol or media details. The stream process decodes audio and video into
//! the native surface and audio output. Until the console transport lands, the
//! media source is a bundled loopback stream that exercises the real decoders.

pub mod audio_worker;
pub mod console;
pub mod control_channel;
pub mod diagnostics;
pub mod discovery;
pub mod feedback_thread;
pub mod logging;
pub mod paths;
pub mod process;
pub mod psn;
pub mod psn_stream;
pub mod stream;
pub mod video_worker;

pub use process::{LaunchSettings, StreamProcess, StreamStatus};
pub use psn_stream::{pair_console, probe_psn, run_psn_stream, run_psn_stream_for};
pub use stream::{
    headless_duration_env, run_loopback_headless, run_loopback_stream, run_stream, HeadlessSummary,
};
