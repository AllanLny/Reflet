//! Shared live audio levels between the session and the stream overlay.
//!
//! The audio callback reads these atomics, so volume and mute can change while
//! a stream is playing without rebuilding the output device.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;

/// Thread-safe volume and mute state.
#[derive(Clone, Debug)]
pub struct AudioLevels {
    volume: Arc<AtomicU32>,
    muted: Arc<AtomicBool>,
}

impl Default for AudioLevels {
    fn default() -> Self {
        Self {
            volume: Arc::new(AtomicU32::new(1.0_f32.to_bits())),
            muted: Arc::new(AtomicBool::new(false)),
        }
    }
}

impl AudioLevels {
    /// Current gain (`1.0` is unity).
    pub fn volume(&self) -> f32 {
        f32::from_bits(self.volume.load(Ordering::Relaxed))
    }

    /// Sets the gain, clamped to the output range.
    pub fn set_volume(&self, volume: f32) {
        self.volume
            .store(volume.clamp(0.0, 2.0).to_bits(), Ordering::Relaxed);
    }

    /// Whether output is muted.
    pub fn muted(&self) -> bool {
        self.muted.load(Ordering::Relaxed)
    }

    /// Mutes or unmutes without losing the gain.
    pub fn set_muted(&self, muted: bool) {
        self.muted.store(muted, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_levels_are_clamped_and_independent() {
        let levels = AudioLevels::default();
        let handle = levels.clone();
        handle.set_volume(3.0);
        assert_eq!(handle.volume(), 2.0);
        assert!(!levels.muted());
        levels.set_muted(true);
        assert!(handle.muted());
    }
}
