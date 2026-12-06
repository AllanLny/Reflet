//! Dioxus app shell.
//!
//! Onboarding, console home, settings and stream HUD live here. The UI renders
//! state and sends intents; protocol and media code stay in `reflet-core` and
//! `reflet-media`.

pub mod app;
pub mod settings;
pub mod state;

use dioxus::desktop::{Config, LogicalSize, WindowBuilder};

/// Launch the desktop shell.
pub fn launch() {
    let window = WindowBuilder::new()
        .with_title("Reflet")
        .with_inner_size(LogicalSize::new(1120.0, 760.0))
        .with_min_inner_size(LogicalSize::new(900.0, 640.0))
        .with_focused(true);
    dioxus::LaunchBuilder::desktop()
        .with_cfg(Config::new().with_window(window))
        .launch(app::App);
}
