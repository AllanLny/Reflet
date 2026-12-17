//! Child-process launcher for the native stream window.
//!
//! `winit` requires its event loop on the main thread, and the Dioxus desktop
//! app already owns that thread. The stream therefore runs in a child of the
//! same executable (`--stream`), which owns its own event loop, decoder and
//! audio output.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

/// Stream quality and audio passed to the child process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LaunchSettings {
    /// Frame width.
    pub width: u32,
    /// Frame height.
    pub height: u32,
    /// Frame rate.
    pub fps: u32,
    /// Maximum bitrate.
    pub bitrate_kbps: u32,
    /// HDR requested.
    pub hdr: bool,
    /// Output volume.
    pub volume: u8,
    /// Output mute.
    pub muted: bool,
}

impl Default for LaunchSettings {
    fn default() -> Self {
        Self {
            width: 1920,
            height: 1080,
            fps: 60,
            bitrate_kbps: 25_000,
            hdr: false,
            volume: 80,
            muted: false,
        }
    }
}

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
    log_path: Option<PathBuf>,
}

impl StreamProcess {
    /// Starts the stream process with the requested quality and audio.
    pub fn launch(settings: LaunchSettings) -> Result<Self, String> {
        Self::launch_with_psn(settings, None)
    }

    /// Starts the stream process for a PSN console.
    pub fn launch_psn(settings: LaunchSettings, console_duid: &str) -> Result<Self, String> {
        Self::launch_with_psn(settings, Some(console_duid))
    }

    fn launch_with_psn(
        settings: LaunchSettings,
        psn_console_duid: Option<&str>,
    ) -> Result<Self, String> {
        let executable = std::env::current_exe()
            .map_err(|error| format!("cannot locate the app executable: {error}"))?;
        let mut command = stream_command(&executable, &settings, psn_console_duid);
        let log = crate::logging::create_session_log(settings.volume, settings.muted).ok();
        if let Some((_, file)) = &log {
            if let Ok(stdout) = file.try_clone() {
                command.stdout(Stdio::from(stdout));
            }
            if let Ok(stderr) = file.try_clone() {
                command.stderr(Stdio::from(stderr));
            }
        }
        let child = command
            .spawn()
            .map_err(|error| format!("cannot start the stream process: {error}"))?;
        Ok(Self {
            child,
            log_path: log.map(|(path, _)| path),
        })
    }

    /// Log file receiving the stream process output.
    pub fn log_path(&self) -> Option<&Path> {
        self.log_path.as_deref()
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

fn stream_command(
    executable: &Path,
    settings: &LaunchSettings,
    psn_console_duid: Option<&str>,
) -> Command {
    let mut command = Command::new(executable);
    command
        .arg("--stream")
        .env("REFLET_VOLUME", settings.volume.min(100).to_string())
        .env("REFLET_WIDTH", settings.width.to_string())
        .env("REFLET_HEIGHT", settings.height.to_string())
        .env("REFLET_FPS", settings.fps.to_string())
        .env("REFLET_BITRATE", settings.bitrate_kbps.to_string())
        .env("REFLET_HDR", if settings.hdr { "1" } else { "0" });
    if settings.muted {
        command.env("REFLET_MUTED", "1");
    } else {
        command.env_remove("REFLET_MUTED");
    }
    if let Some(duid) = psn_console_duid {
        command.env("REFLET_PSN_CONSOLE_DUID", duid);
    } else {
        command.env_remove("REFLET_PSN_CONSOLE_DUID");
    }
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

impl Drop for StreamProcess {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn environment<'a>(command: &'a Command, name: &str) -> Option<&'a std::ffi::OsStr> {
        command
            .get_envs()
            .find(|(key, _)| *key == std::ffi::OsStr::new(name))
            .and_then(|(_, value)| value)
    }

    #[test]
    fn psn_launch_passes_the_console_duid() {
        let command = stream_command(
            Path::new("reflet"),
            &LaunchSettings::default(),
            Some("00000007000a"),
        );
        assert_eq!(
            environment(&command, "REFLET_PSN_CONSOLE_DUID"),
            Some(std::ffi::OsStr::new("00000007000a"))
        );
        assert!(command.get_args().any(|arg| arg == "--stream"));
    }

    #[test]
    fn local_launch_removes_a_stale_psn_duid() {
        let command = stream_command(Path::new("reflet"), &LaunchSettings::default(), None);
        assert!(environment(&command, "REFLET_PSN_CONSOLE_DUID").is_none());
    }
}
