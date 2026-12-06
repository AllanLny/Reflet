//! Dioxus components for the Reflet shell.

use std::sync::LazyLock;

use crate::state::{match_preset, QualityPreset};
use base64::Engine;
use dioxus::prelude::*;
use reflet_session::{StreamProcess, StreamStatus};

const MAIN_CSS: &str = include_str!("../assets/main.css");
const MARK_WHITE_BYTES: &[u8] = include_bytes!("../assets/mark.png");
const MARK_INK_BYTES: &[u8] = include_bytes!("../assets/mark-dark.png");

static MARK_WHITE: LazyLock<String> = LazyLock::new(|| data_uri(MARK_WHITE_BYTES));
static MARK_INK: LazyLock<String> = LazyLock::new(|| data_uri(MARK_INK_BYTES));

fn data_uri(bytes: &[u8]) -> String {
    format!(
        "data:image/png;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(bytes)
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Appearance {
    Light,
    Auto,
    Dark,
}

impl Appearance {
    fn attr(self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::Auto => "auto",
            Self::Dark => "dark",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Light => "Light",
            Self::Auto => "Auto",
            Self::Dark => "Dark",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Screen {
    Home,
    Onboarding,
}

/// Root component: sidebar, console home and settings sheet.
#[component]
pub fn App() -> Element {
    let initial_appearance = match std::env::var("REFLET_UI_THEME").as_deref() {
        Ok("light") => Appearance::Light,
        Ok("dark") => Appearance::Dark,
        _ => Appearance::Auto,
    };
    let mut appearance = use_signal(|| initial_appearance);
    let mut screen = use_signal(|| Screen::Home);
    let mut settings_open = use_signal(|| std::env::var("REFLET_UI_SETTINGS").is_ok());
    let mut quality = use_signal(|| QualityPreset::Performance.settings());
    let mut volume = use_signal(|| 80_u8);
    let mut muted = use_signal(|| false);
    let mut note = use_signal(|| {
        String::from("Ready. Play starts the loopback media session in a native window.")
    });
    let mut process = use_signal(|| None::<StreamProcess>);
    let current = quality();
    let preset = match_preset(&current);
    let preset_label = preset.map_or("Custom", QualityPreset::name);
    let theme = appearance().attr();
    let streaming = process.read().is_some();

    rsx! {
        style { dangerous_inner_html: MAIN_CSS }
        div { class: "app", "data-theme": theme,
            aside { class: "sidebar",
                div { class: "brand",
                    img { class: "mark mark-white", src: MARK_WHITE.as_str(), alt: "Reflet" }
                    img { class: "mark mark-ink", src: MARK_INK.as_str(), alt: "Reflet" }
                    span { class: "brand-name", "Reflet" }
                }
                p { class: "section-label", "Consoles" }
                button {
                    class: "console-row selected",
                    onclick: move |_| screen.set(Screen::Home),
                    span { class: "console-dot" }
                    span { class: "console-copy",
                        span { class: "console-name", "PS5" }
                        span { class: "console-meta", "192.168.1.20 · Paired" }
                    }
                }
                button {
                    class: "add-console",
                    onclick: move |_| screen.set(Screen::Onboarding),
                    "+ Add a console"
                }
                div { class: "sidebar-footer",
                    p { class: "section-label", "Appearance" }
                    div { class: "segmented",
                        for candidate in [Appearance::Light, Appearance::Auto, Appearance::Dark] {
                            button {
                                key: "{candidate.label()}",
                                class: if appearance() == candidate {
                                    "segment selected"
                                } else {
                                    "segment"
                                },
                                onclick: move |_| appearance.set(candidate),
                                "{candidate.label()}"
                            }
                        }
                    }
                }
            }
            main { class: "main",
                if screen() == Screen::Home {
                    header { class: "top-bar",
                        div {
                            p { class: "eyebrow", "Your console" }
                            h1 { "PS5" }
                        }
                        span { class: "pill",
                            span { class: "console-dot" }
                            if streaming { "Streaming" } else { "Ready" }
                        }
                    }
                    section { class: "card",
                        div { class: "card-header",
                            div {
                                h2 { "PlayStation 5" }
                                p { class: "card-subtitle", "192.168.1.20 · local network" }
                            }
                            span { class: "badge", "Paired" }
                        }
                        div { class: "hairline" }
                        div { class: "meta-grid",
                            Meta { label: "Resolution", value: format!("{} × {}", current.width, current.height) }
                            Meta { label: "Frame rate", value: format!("{} fps", current.fps) }
                            Meta { label: "Bitrate", value: format!("{} Mbit/s", current.bitrate_kbps / 1000) }
                            Meta {
                                label: "Dynamic range",
                                value: if current.hdr { "HDR".to_string() } else { "SDR".to_string() },
                            }
                        }
                        div { class: "hairline" }
                        p { class: "source",
                            "Quality: {preset_label}. Play runs the loopback media session; console networking comes next."
                        }
                    }
                    div { class: "actions",
                        button {
                            class: "primary",
                            onclick: move |_| {
                                let running = {
                                    let mut slot = process.write();
                                    slot.as_mut()
                                        .is_some_and(|stream| matches!(stream.poll(), StreamStatus::Streaming))
                                };
                                if running {
                                    if let Some(mut stream) = process.write().take() {
                                        stream.stop();
                                    }
                                    note.set("Session stopped.".to_string());
                                } else {
                                    let _ = process.write().take();
                                    match StreamProcess::launch(volume(), muted()) {
                                        Ok(stream) => {
                                            process.set(Some(stream));
                                            note.set(
                                                "Loopback media session: HEVC and Opus decode into the native window. Close it or press Stop to end."
                                                    .to_string(),
                                            );
                                        }
                                        Err(error) => {
                                            note.set(format!("Could not start the stream: {error}"));
                                        }
                                    }
                                }
                            },
                            if streaming { "Stop" } else { "Play" }
                        }
                        button {
                            class: "secondary",
                            onclick: move |_| settings_open.set(true),
                            "Settings"
                        }
                        button { class: "secondary", disabled: true, "Re-pair" }
                        button {
                            class: "secondary",
                            onclick: move |_| screen.set(Screen::Onboarding),
                            "New PS5"
                        }
                    }
                    p { class: "note", "{note}" }
                } else {
                    Onboarding {
                        on_start: move |_| screen.set(Screen::Home)
                    }
                }
            }
            if settings_open() {
                div {
                    class: "scrim",
                    onclick: move |_| settings_open.set(false),
                    section {
                        class: "sheet",
                        onclick: move |event| event.stop_propagation(),
                        header { class: "sheet-header",
                            div {
                                p { class: "eyebrow", "Stream settings" }
                                h2 { "Stream quality" }
                            }
                            button {
                                class: "ghost",
                                onclick: move |_| settings_open.set(false),
                                "Done"
                            }
                        }
                        p { class: "sheet-note",
                            "Resolution, frame rate and HDR are negotiated at launch, so changes apply to the next session."
                        }
                        p { class: "field-label", "Preset" }
                        div { class: "preset-grid",
                            for candidate in QualityPreset::ALL {
                                button {
                                    key: "{candidate.name()}",
                                    class: if preset == Some(candidate) {
                                        "preset selected"
                                    } else {
                                        "preset"
                                    },
                                    onclick: move |_| quality.set(candidate.settings()),
                                    span { class: "preset-name", "{candidate.name()}" }
                                    span { class: "preset-summary", "{candidate.summary()}" }
                                }
                            }
                        }
                        p { class: "field-label", "Max bitrate" }
                        div { class: "slider-row",
                            input {
                                r#type: "range",
                                min: "5000",
                                max: "50000",
                                step: "1000",
                                value: "{current.bitrate_kbps}",
                                oninput: move |event| {
                                    if let Ok(value) = event.value().parse::<u32>() {
                                        quality.write().bitrate_kbps = value;
                                    }
                                },
                            }
                            span { class: "slider-value", "{current.bitrate_kbps / 1000} Mbit/s" }
                        }
                        div { class: "toggle-row",
                            div {
                                p { class: "toggle-title", "HDR" }
                                p { class: "toggle-subtitle", "High dynamic range when the console and display support it." }
                            }
                            button {
                                class: if current.hdr { "switch on" } else { "switch" },
                                onclick: move |_| {
                                    let mut next = quality.write();
                                    next.hdr = !next.hdr;
                                },
                                span { class: "switch-knob" }
                            }
                        }
                        div { class: "hairline" }
                        p { class: "field-label", "Audio" }
                        div { class: "slider-row",
                            input {
                                r#type: "range",
                                min: "0",
                                max: "100",
                                step: "1",
                                value: "{volume}",
                                oninput: move |event| {
                                    if let Ok(value) = event.value().parse::<u8>() {
                                        volume.set(value);
                                    }
                                },
                            }
                            span { class: "slider-value", "{volume}%" }
                        }
                        div { class: "toggle-row",
                            p { class: "toggle-title", "Mute" }
                            button {
                                class: if muted() { "switch on" } else { "switch" },
                                onclick: move |_| muted.set(!muted()),
                                span { class: "switch-knob" }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn Meta(label: String, value: String) -> Element {
    rsx! {
        div { class: "meta",
            span { class: "meta-label", "{label}" }
            span { class: "meta-value", "{value}" }
        }
    }
}

#[component]
fn Onboarding(on_start: EventHandler<()>) -> Element {
    rsx! {
        header { class: "top-bar",
            div {
                p { class: "eyebrow", "Set up a console" }
                h1 { "Welcome" }
            }
        }
        section { class: "card onboarding",
            h2 { "Your PS5, reflected on this computer." }
            p { class: "card-subtitle",
                "Reflet streams over your local network. Pair your console once, then play from this Mac, PC or Linux machine."
            }
            ol { class: "steps",
                li { "Sign in to PSN to discover your console." }
                li { "Pair with the Remote Play PIN shown on the PS5." }
                li { "Choose a quality preset and play." }
            }
            div { class: "actions",
                button {
                    class: "primary",
                    onclick: move |_| on_start.call(()),
                    "Continue"
                }
                button {
                    class: "secondary",
                    onclick: move |_| on_start.call(()),
                    "Skip for now"
                }
            }
        }
        p { class: "note", "Pairing and console discovery arrive with the PSN transport port." }
    }
}
