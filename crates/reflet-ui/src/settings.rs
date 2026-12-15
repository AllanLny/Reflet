//! Persisted UI settings.
//!
//! Settings live in the per-user data directory so the app reopens where it
//! left off.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::state::{QualityPreset, QualitySettings};

/// A console saved by the onboarding wizard.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ConsoleEntry {
    /// Display name.
    pub name: String,
    /// Network address for a local console; empty for a PSN console.
    pub host: String,
    /// Whether the console finished the remote-play handshake.
    pub paired: bool,
    /// PSN device unique id.
    pub duid: String,
    /// Whether this console is reached through PSN.
    pub psn: bool,
}

/// Last session used for quick relaunch.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastSession {
    /// Console address used by the session, empty for a loopback session.
    pub host: String,
    /// Unix time of the launch.
    pub at_epoch: u64,
}

/// Everything the shell remembers between launches.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiSettings {
    /// `light`, `auto` or `dark`.
    pub theme: String,
    /// Negotiated stream quality.
    pub quality: QualitySettings,
    /// Output volume, 0 to 100.
    pub volume: u8,
    /// Output mute.
    pub muted: bool,
    /// Saved consoles.
    pub consoles: Vec<ConsoleEntry>,
    /// Index of the selected console.
    pub selected: usize,
    /// Last launched session.
    pub last_session: Option<LastSession>,
}

impl Default for UiSettings {
    fn default() -> Self {
        let mut quality = QualityPreset::Balanced.settings();
        quality.hdr = false;
        Self {
            theme: "auto".to_string(),
            quality,
            volume: 80,
            muted: false,
            consoles: Vec::new(),
            selected: 0,
            last_session: None,
        }
    }
}

impl UiSettings {
    /// Loads the settings, falling back to defaults on any error.
    pub fn load() -> Self {
        settings_path()
            .and_then(|path| Self::load_from(&path).ok())
            .unwrap_or_default()
    }

    /// Loads from an explicit path. A missing file yields defaults.
    pub fn load_from(path: &Path) -> Result<Self, String> {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self::default())
            }
            Err(error) => return Err(format!("cannot read {}: {error}", path.display())),
        };
        let mut settings: Self = serde_json::from_str(&text)
            .map_err(|error| format!("cannot parse {}: {error}", path.display()))?;
        settings.sanitize();
        Ok(settings)
    }

    /// Saves to the platform settings path.
    pub fn save(&self) -> Result<(), String> {
        let path = settings_path().ok_or_else(|| "no application data directory".to_string())?;
        self.save_to(&path)
    }

    /// Saves atomically to an explicit path.
    pub fn save_to(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
        }
        let json = serde_json::to_string_pretty(self)
            .map_err(|error| format!("cannot serialize settings: {error}"))?;
        let temporary = path.with_extension("json.tmp");
        std::fs::write(&temporary, json)
            .map_err(|error| format!("cannot write {}: {error}", temporary.display()))?;
        #[cfg(windows)]
        {
            let _ = std::fs::remove_file(path);
        }
        std::fs::rename(&temporary, path)
            .map_err(|error| format!("cannot replace {}: {error}", path.display()))
    }

    /// Adds a console, or updates the entry with the same address/DUID.
    pub fn upsert_console(&mut self, entry: ConsoleEntry) {
        let matches = |console: &ConsoleEntry| {
            if entry.psn {
                console.psn && !entry.duid.is_empty() && console.duid == entry.duid
            } else {
                !console.psn && console.host == entry.host
            }
        };
        if let Some(index) = self.consoles.iter().position(matches) {
            self.consoles[index] = entry;
            self.selected = index;
        } else {
            self.consoles.push(entry);
            self.selected = self.consoles.len().saturating_sub(1);
        }
    }

    /// Resets preferences but keeps consoles and the last session.
    pub fn reset_preferences(&mut self) {
        let consoles = std::mem::take(&mut self.consoles);
        let selected = self.selected;
        let last_session = self.last_session.take();
        *self = Self::default();
        self.consoles = consoles;
        self.selected = selected;
        self.last_session = last_session;
    }

    fn sanitize(&mut self) {
        self.volume = self.volume.min(100);
        if !matches!(self.theme.as_str(), "light" | "auto" | "dark") {
            self.theme = "auto".to_string();
        }
        self.consoles.retain(|console| {
            (console.psn && !console.duid.trim().is_empty())
                || (!console.psn && !console.host.trim().is_empty())
        });
        // A PSN console is the primary path. Drop stale, unpaired local entries
        // left by the old manual onboarding so Play cannot silently use the
        // closed local control port instead.
        if self.consoles.iter().any(|console| console.psn) {
            self.consoles
                .retain(|console| console.psn || console.paired);
        }
        if self.selected >= self.consoles.len() {
            self.selected = 0;
        }
    }
}

/// Platform settings file.
pub fn settings_path() -> Option<PathBuf> {
    reflet_session::paths::data_dir().map(|directory| directory.join("settings.json"))
}

/// Human-readable age of a timestamp, in coarse buckets.
pub fn relative_time(now_epoch: u64, then_epoch: u64) -> String {
    let seconds = now_epoch.saturating_sub(then_epoch);
    match seconds {
        0..=59 => "just now".to_string(),
        60..=3_599 => format!("{} min ago", seconds / 60),
        3_600..=86_399 => format!("{} h ago", seconds / 3_600),
        _ => format!("{} d ago", seconds / 86_400),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path(name: &str) -> PathBuf {
        let directory = std::env::temp_dir().join(format!(
            "reflet-settings-test-{}-{name}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&directory);
        directory.join("settings.json")
    }

    #[test]
    fn missing_file_yields_defaults() {
        let path = temp_path("missing");
        let settings = UiSettings::load_from(&path).expect("load");
        assert_eq!(settings, UiSettings::default());
    }

    #[test]
    fn roundtrips_through_disk() {
        let path = temp_path("roundtrip");
        let mut settings = UiSettings::default();
        settings.quality.bitrate_kbps = 31_000;
        settings.volume = 55;
        settings.muted = true;
        settings.theme = "dark".to_string();
        settings.upsert_console(ConsoleEntry {
            name: "Living room".to_string(),
            host: "192.168.1.50".to_string(),
            paired: false,
            ..ConsoleEntry::default()
        });
        settings.save_to(&path).expect("save");
        let loaded = UiSettings::load_from(&path).expect("load");
        assert_eq!(loaded, settings);
        let _ = std::fs::remove_dir_all(path.parent().expect("parent"));
    }

    #[test]
    fn sanitizes_invalid_values() {
        let path = temp_path("sanitize");
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(
            &path,
            r#"{
                "theme": "neon",
                "volume": 250,
                "selected": 9,
                "consoles": [{"name": "Empty", "host": "  ", "paired": false}]
            }"#,
        )
        .expect("write");
        let settings = UiSettings::load_from(&path).expect("load");
        assert_eq!(settings.theme, "auto");
        assert_eq!(settings.volume, 100);
        assert_eq!(settings.selected, 0);
        assert!(settings.consoles.is_empty());
        let _ = std::fs::remove_dir_all(path.parent().expect("parent"));
    }

    #[test]
    fn upsert_updates_matching_host() {
        let mut settings = UiSettings::default();
        settings.upsert_console(ConsoleEntry {
            name: "PS5".to_string(),
            host: "10.0.0.2".to_string(),
            paired: false,
            ..ConsoleEntry::default()
        });
        settings.upsert_console(ConsoleEntry {
            name: "Renamed".to_string(),
            host: "10.0.0.2".to_string(),
            paired: true,
            ..ConsoleEntry::default()
        });
        assert_eq!(settings.consoles.len(), 1);
        assert_eq!(settings.consoles[0].name, "Renamed");
        assert!(settings.consoles[0].paired);
    }

    #[test]
    fn reset_preferences_keeps_consoles() {
        let mut settings = UiSettings::default();
        settings.upsert_console(ConsoleEntry {
            name: "PS5".to_string(),
            host: "10.0.0.2".to_string(),
            paired: false,
            ..ConsoleEntry::default()
        });
        settings.volume = 10;
        settings.theme = "dark".to_string();
        settings.reset_preferences();
        assert_eq!(settings.volume, 80);
        assert_eq!(settings.theme, "auto");
        assert_eq!(settings.consoles.len(), 1);
    }

    #[test]
    fn upserts_psn_consoles_by_duid() {
        let mut settings = UiSettings::default();
        settings.upsert_console(ConsoleEntry {
            name: "PS5-379".to_string(),
            duid: "ABC".to_string(),
            psn: true,
            paired: true,
            ..ConsoleEntry::default()
        });
        settings.upsert_console(ConsoleEntry {
            name: "PS5-379 renamed".to_string(),
            duid: "ABC".to_string(),
            psn: true,
            paired: true,
            ..ConsoleEntry::default()
        });
        settings.upsert_console(ConsoleEntry {
            name: "Local".to_string(),
            host: String::new(),
            ..ConsoleEntry::default()
        });
        assert_eq!(settings.consoles.len(), 2);
        assert_eq!(settings.consoles[0].name, "PS5-379 renamed");
        assert_eq!(settings.selected, 1);
    }

    #[test]
    fn keeps_psn_entries_without_a_local_host() {
        let mut settings = UiSettings::default();
        settings.upsert_console(ConsoleEntry {
            name: "PS5-379".to_string(),
            duid: "ABC".to_string(),
            psn: true,
            ..ConsoleEntry::default()
        });
        let path = temp_path("psn-keep");
        settings.save_to(&path).expect("save");
        let loaded = UiSettings::load_from(&path).expect("load");
        assert_eq!(loaded.consoles.len(), 1);
        assert!(loaded.consoles[0].psn);
        let _ = std::fs::remove_dir_all(path.parent().expect("parent"));
    }

    #[test]
    fn drops_stale_local_entries_when_a_psn_console_exists() {
        let mut settings = UiSettings {
            consoles: vec![
                ConsoleEntry {
                    name: "PS5-379".to_string(),
                    host: "192.168.1.171".to_string(),
                    paired: false,
                    ..ConsoleEntry::default()
                },
                ConsoleEntry {
                    name: "PS5-379".to_string(),
                    duid: "ABC".to_string(),
                    psn: true,
                    paired: true,
                    ..ConsoleEntry::default()
                },
            ],
            ..UiSettings::default()
        };
        settings.sanitize();
        assert_eq!(settings.consoles.len(), 1);
        assert!(settings.consoles[0].psn);
        assert_eq!(settings.selected, 0);
    }

    #[test]
    fn relative_time_buckets() {
        assert_eq!(relative_time(100, 100), "just now");
        assert_eq!(relative_time(1_000, 100), "15 min ago");
        assert_eq!(relative_time(10_000, 100), "2 h ago");
        assert_eq!(relative_time(200_000, 100), "2 d ago");
    }
}
