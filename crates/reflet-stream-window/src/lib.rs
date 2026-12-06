//! Native stream surface.
//!
//! Low-latency video belongs on a native surface, not inside the Dioxus
//! webview. This crate will host the winit + wgpu window used on all desktop
//! platforms and expose a `StreamSurface` trait to the UI.

/// Placeholder for the native stream surface.
pub fn available() -> bool {
    false
}
