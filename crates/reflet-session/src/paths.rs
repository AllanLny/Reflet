//! Per-user application directories.
//!
//! Settings and session logs live outside the installation so updates never
//! touch user data. `REFLET_DATA_DIR` overrides the platform location for
//! tests and portable installs.

use std::path::PathBuf;
use std::process::Command;

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

/// Platform data directory for settings and logs.
pub fn data_dir() -> Option<PathBuf> {
    if let Some(directory) = std::env::var_os("REFLET_DATA_DIR") {
        return Some(PathBuf::from(directory));
    }
    #[cfg(target_os = "macos")]
    {
        home().map(|home| home.join("Library/Application Support/Reflet"))
    }
    #[cfg(target_os = "windows")]
    {
        std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .or_else(|| home().map(|home| home.join("AppData").join("Roaming")))
            .map(|directory| directory.join("Reflet"))
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| home().map(|home| home.join(".config")))
            .map(|directory| directory.join("reflet"))
    }
}

/// Session log directory.
pub fn logs_dir() -> Option<PathBuf> {
    data_dir().map(|directory| directory.join("logs"))
}

/// Opens a URL in the platform browser.
pub fn open_url(url: &str) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    let mut command = Command::new("open");
    #[cfg(target_os = "windows")]
    let mut command = Command::new("explorer");
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut command = Command::new("xdg-open");
    command
        .arg(url)
        .spawn()
        .map(|_| ())
        .map_err(|error| format!("cannot open {url}: {error}"))
}

/// Opens a directory in the platform file manager.
pub fn open_folder(path: &std::path::Path) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    let mut command = Command::new("open");
    #[cfg(target_os = "windows")]
    let mut command = Command::new("explorer");
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut command = Command::new("xdg-open");
    command
        .arg(path)
        .spawn()
        .map(|_| ())
        .map_err(|error| format!("cannot open {}: {error}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_dir_can_be_overridden() {
        std::env::set_var("REFLET_DATA_DIR", "/tmp/reflet-data-test");
        assert_eq!(data_dir(), Some(PathBuf::from("/tmp/reflet-data-test")));
        assert_eq!(
            logs_dir(),
            Some(PathBuf::from("/tmp/reflet-data-test/logs"))
        );
        std::env::remove_var("REFLET_DATA_DIR");
    }
}
