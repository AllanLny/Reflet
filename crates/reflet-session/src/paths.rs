//! Per-user application directories.
//!
//! Settings and session logs live outside the installation so updates never
//! touch user data. `REFLET_DATA_DIR` overrides the platform location for
//! tests and portable installs.

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::Command;

fn data_dir_with_env<F>(get: F) -> Option<PathBuf>
where
    F: Fn(&str) -> Option<OsString>,
{
    if let Some(directory) = get("REFLET_DATA_DIR") {
        return Some(PathBuf::from(directory));
    }
    #[cfg(target_os = "macos")]
    {
        get("HOME")
            .map(PathBuf::from)
            .map(|home| home.join("Library/Application Support/Reflet"))
    }
    #[cfg(target_os = "windows")]
    {
        get("APPDATA")
            .map(PathBuf::from)
            .or_else(|| get("HOME").map(|home| PathBuf::from(home).join("AppData").join("Roaming")))
            .map(|directory| directory.join("Reflet"))
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        get("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| get("HOME").map(|home| PathBuf::from(home).join(".config")))
            .map(|directory| directory.join("reflet"))
    }
}

/// Platform data directory for settings and logs.
pub fn data_dir() -> Option<PathBuf> {
    data_dir_with_env(|key| std::env::var_os(key))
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

    fn lookup(pairs: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<OsString> {
        move |key| {
            pairs
                .iter()
                .find(|(name, _)| *name == key)
                .map(|(_, value)| OsString::from(value))
        }
    }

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

    #[test]
    fn explicit_override_wins_over_platform_variables() {
        let dir = data_dir_with_env(lookup(&[
            ("REFLET_DATA_DIR", "/tmp/reflet-data-test"),
            ("APPDATA", r"C:\Users\ana\AppData\Roaming"),
            ("HOME", "/home/ana"),
        ]))
        .expect("override");
        assert_eq!(dir, PathBuf::from("/tmp/reflet-data-test"));
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_uses_appdata_then_home_fallback() {
        let dir = data_dir_with_env(lookup(&[("APPDATA", r"C:\Users\ana\AppData\Roaming")]))
            .expect("appdata");
        assert_eq!(
            dir,
            PathBuf::from(r"C:\Users\ana\AppData\Roaming").join("Reflet")
        );
        let dir = data_dir_with_env(lookup(&[("HOME", r"C:\Users\ana")])).expect("home");
        assert_eq!(
            dir,
            PathBuf::from(r"C:\Users\ana")
                .join("AppData")
                .join("Roaming")
                .join("Reflet")
        );
        assert!(data_dir_with_env(lookup(&[])).is_none());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_uses_application_support() {
        let dir = data_dir_with_env(lookup(&[("HOME", "/Users/ana")])).expect("home");
        assert_eq!(
            dir,
            PathBuf::from("/Users/ana").join("Library/Application Support/Reflet")
        );
        assert!(data_dir_with_env(lookup(&[])).is_none());
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn linux_uses_xdg_config_home_then_home_fallback() {
        let dir = data_dir_with_env(lookup(&[("XDG_CONFIG_HOME", "/tmp/config")])).expect("xdg");
        assert_eq!(dir, PathBuf::from("/tmp/config").join("reflet"));
        let dir = data_dir_with_env(lookup(&[("HOME", "/home/ana")])).expect("home");
        assert_eq!(
            dir,
            PathBuf::from("/home/ana").join(".config").join("reflet")
        );
        assert!(data_dir_with_env(lookup(&[])).is_none());
    }
}
