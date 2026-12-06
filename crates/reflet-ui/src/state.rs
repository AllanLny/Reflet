//! UI state independent from the renderer.
//!
//! Keeping quality presets and their matching here makes the rules testable
//! without a window.

use serde::{Deserialize, Serialize};

/// Stream quality presets, mirroring the console-side options.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QualityPreset {
    /// 1080p60, 25 Mbit/s, HDR.
    Balanced,
    /// 1080p60, 50 Mbit/s, HDR.
    Performance,
    /// 720p60, 15 Mbit/s, no HDR.
    DataSaver,
}

impl QualityPreset {
    /// Presets in display order.
    pub const ALL: [Self; 3] = [Self::Balanced, Self::Performance, Self::DataSaver];

    /// Display name.
    pub fn name(self) -> &'static str {
        match self {
            Self::Balanced => "Balanced",
            Self::Performance => "Performance",
            Self::DataSaver => "Data saver",
        }
    }

    /// One-line description.
    pub fn summary(self) -> &'static str {
        match self {
            Self::Balanced => "1080p · 60 fps · 25 Mbit/s · HDR",
            Self::Performance => "1080p · 60 fps · 50 Mbit/s · HDR",
            Self::DataSaver => "720p · 60 fps · 15 Mbit/s",
        }
    }

    /// Concrete settings carried by this preset.
    pub fn settings(self) -> QualitySettings {
        match self {
            Self::Balanced => QualitySettings {
                width: 1920,
                height: 1080,
                fps: 60,
                bitrate_kbps: 25_000,
                hdr: true,
            },
            Self::Performance => QualitySettings {
                width: 1920,
                height: 1080,
                fps: 60,
                bitrate_kbps: 50_000,
                hdr: true,
            },
            Self::DataSaver => QualitySettings {
                width: 1280,
                height: 720,
                fps: 60,
                bitrate_kbps: 15_000,
                hdr: false,
            },
        }
    }
}

/// Stream settings negotiated at session start.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QualitySettings {
    /// Frame width in pixels.
    pub width: u32,
    /// Frame height in pixels.
    pub height: u32,
    /// Frame rate.
    pub fps: u32,
    /// Maximum video bitrate.
    pub bitrate_kbps: u32,
    /// Whether HDR is negotiated.
    pub hdr: bool,
}

/// Returns the matching preset when all negotiated fields align.
pub fn match_preset(settings: &QualitySettings) -> Option<QualityPreset> {
    QualityPreset::ALL
        .into_iter()
        .find(|preset| preset.settings() == *settings)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_match_their_own_settings() {
        for preset in QualityPreset::ALL {
            assert_eq!(match_preset(&preset.settings()), Some(preset));
        }
    }

    #[test]
    fn custom_settings_have_no_preset() {
        let mut settings = QualityPreset::Balanced.settings();
        settings.bitrate_kbps = 30_000;
        assert_eq!(match_preset(&settings), None);
    }

    #[test]
    fn performance_is_the_50_mbps_hdr_preset() {
        let settings = QualityPreset::Performance.settings();
        assert_eq!(settings.bitrate_kbps, 50_000);
        assert!(settings.hdr);
    }
}
