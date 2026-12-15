//! Reflet protocol core.
//!
//! Platform-independent pieces of the Remote Play client live here: the
//! Takion transport, RUDP, control/stream state machines, crypto, feedback
//! encoding and AV parsing. OS-specific media and UI code stays out of this
//! crate.

pub mod audio_header;
pub mod audio_levels;
pub mod crypto;
pub mod ctrl;
pub mod ecdh;
pub mod fec;
pub mod feedback;
pub mod feedback_sender;
pub mod gkcrypt;
pub mod http;
pub mod input_mapping;
pub mod launch_spec;
pub mod messages;
pub mod protobuf;
pub mod rpcrypt;
pub mod stream_controls;
pub mod takion;
pub mod video_frame;

/// Crate version, useful in logs and diagnostics.
pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

#[cfg(test)]
mod tests {
    #[test]
    fn version_is_not_empty() {
        assert!(!super::version().is_empty());
    }
}
