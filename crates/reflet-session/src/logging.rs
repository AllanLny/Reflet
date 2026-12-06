//! Session log files.
//!
//! Each stream process writes its stdout and stderr to a per-session file so
//! decoder, GPU and audio failures remain diagnosable after the window closes.

use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Creates a session log in the platform log directory.
pub fn create_session_log(volume: u8, muted: bool) -> Result<(PathBuf, File), String> {
    let directory = crate::paths::logs_dir()
        .ok_or_else(|| "no application data directory available".to_string())?;
    create_session_log_in(&directory, volume, muted)
}

/// Creates a session log in an explicit directory.
pub fn create_session_log_in(
    directory: &Path,
    volume: u8,
    muted: bool,
) -> Result<(PathBuf, File), String> {
    std::fs::create_dir_all(directory)
        .map_err(|error| format!("cannot create {}: {error}", directory.display()))?;
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    let path = directory.join(format!("session-{seconds}-{}.log", std::process::id()));
    let mut file = File::create(&path)
        .map_err(|error| format!("cannot create {}: {error}", path.display()))?;
    writeln!(file, "Reflet stream session")
        .and_then(|_| writeln!(file, "started: {seconds}"))
        .and_then(|_| writeln!(file, "volume: {volume}"))
        .and_then(|_| writeln!(file, "muted: {muted}"))
        .and_then(|_| writeln!(file))
        .map_err(|error| format!("cannot write the session header: {error}"))?;
    Ok((path, file))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_the_session_header() {
        let directory =
            std::env::temp_dir().join(format!("reflet-logs-test-{}", std::process::id()));
        let (path, mut file) =
            create_session_log_in(&directory, 42, true).expect("create session log");
        writeln!(file, "child output").expect("append");
        drop(file);
        let text = std::fs::read_to_string(&path).expect("read log");
        assert!(text.contains("volume: 42"));
        assert!(text.contains("muted: true"));
        assert!(text.contains("child output"));
        let _ = std::fs::remove_dir_all(&directory);
    }
}
