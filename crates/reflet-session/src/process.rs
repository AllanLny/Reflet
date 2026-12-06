//! Child-process launcher for the native stream window.
//!
//! `winit` requires its event loop on the main thread, and the Dioxus desktop
//! app already owns that thread. The stream therefore runs in a child of the
//! same executable (`--stream`), which owns its own event loop, decoder and
//! audio output.

use std::process::{Child, Command};

/// Observable state of the stream process.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StreamStatus {
    /// The process is running.
    Streaming,
    /// The process exited or the window was closed.
    Stopped,
    /// The process state could not be queried.
    Failed(String),
}

/// Owns the child process that hosts the native window.
pub struct StreamProcess {
    child: Child,
}

impl StreamProcess {
    /// Starts the stream process with the requested audio settings.
    pub fn launch(volume: u8, muted: bool) -> Result<Self, String> {
        let executable = std::env::current_exe()
            .map_err(|error| format!("cannot locate the app executable: {error}"))?;
        let mut command = Command::new(executable);
        command
            .arg("--stream")
            .env("REFLET_VOLUME", volume.min(100).to_string());
        if muted {
            command.env("REFLET_MUTED", "1");
        } else {
            command.env_remove("REFLET_MUTED");
        }
        let child = command
            .spawn()
            .map_err(|error| format!("cannot start the stream process: {error}"))?;
        Ok(Self { child })
    }

    /// Checks whether the stream is still running.
    pub fn poll(&mut self) -> StreamStatus {
        match self.child.try_wait() {
            Ok(None) => StreamStatus::Streaming,
            Ok(Some(_)) => StreamStatus::Stopped,
            Err(error) => StreamStatus::Failed(error.to_string()),
        }
    }

    /// Stops the stream process and reaps it.
    pub fn stop(&mut self) {
        if matches!(self.poll(), StreamStatus::Streaming) {
            let _ = self.child.kill();
        }
        let _ = self.child.wait();
    }
}
