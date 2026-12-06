//! Dioxus components for the Reflet shell.

use std::sync::LazyLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine;
use dioxus::html::Key;
use dioxus::prelude::*;
use reflet_session::{LaunchSettings, StreamProcess, StreamStatus};

use crate::settings::{relative_time, ConsoleEntry, LastSession, UiSettings};
use crate::state::{match_preset, QualityPreset};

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
    const ALL: [Self; 3] = [Self::Light, Self::Auto, Self::Dark];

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

    fn from_setting(value: &str) -> Self {
        match value {
            "light" => Self::Light,
            "dark" => Self::Dark,
            _ => Self::Auto,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Screen {
    Home,
    Onboarding,
    Psn,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct OnboardingSeed {
    name: String,
    host: String,
}

/// Root component: sidebar, console home, onboarding and settings sheet.
#[component]
pub fn App() -> Element {
    let mut settings = use_signal(|| {
        let mut settings = UiSettings::load();
        if let Ok(theme) = std::env::var("REFLET_UI_THEME") {
            if matches!(theme.as_str(), "light" | "auto" | "dark") {
                settings.theme = theme;
            }
        }
        settings
    });
    let mut screen = use_signal(|| match std::env::var("REFLET_UI_SCREEN").as_deref() {
        Ok("onboarding") => Screen::Onboarding,
        Ok("psn") => Screen::Psn,
        _ => Screen::Home,
    });
    let mut settings_open = use_signal(|| std::env::var("REFLET_UI_SETTINGS").is_ok());
    let mut process = use_signal(|| None::<StreamProcess>);
    let mut note = use_signal(|| {
        String::from("Ready. Play connects to your console when its credentials are configured.")
    });
    let mut onboarding_seed = use_signal(OnboardingSeed::default);

    use_effect(move || {
        let snapshot = settings.read().clone();
        if let Err(error) = snapshot.save() {
            eprintln!("settings: {error}");
        }
    });

    let mut autoplay_started = use_signal(|| false);
    use_effect(move || {
        if std::env::var("REFLET_UI_AUTOPLAY").is_ok()
            && !autoplay_started()
            && process.read().is_none()
        {
            autoplay_started.set(true);
            start_stream(process, settings, note);
        }
    });

    use_future(move || async move {
        loop {
            tokio::time::sleep(Duration::from_millis(750)).await;
            let stopped = {
                let mut slot = process.write();
                match slot.as_mut() {
                    Some(stream) => !matches!(stream.poll(), StreamStatus::Streaming),
                    None => false,
                }
            };
            if stopped {
                let _ = process.write().take();
                note.set("Session ended. The stream window was closed.".to_string());
            }
        }
    });

    let snapshot = settings.read().clone();
    let current = snapshot.quality;
    let preset = match_preset(&current);
    let preset_label = preset.map_or("Custom", QualityPreset::name);
    let appearance = Appearance::from_setting(&snapshot.theme);
    let theme = appearance.attr();
    let streaming = process.read().is_some();
    let selected_console = snapshot.consoles.get(snapshot.selected).cloned();
    let console_name = selected_console
        .as_ref()
        .map(|console| console.name.clone())
        .unwrap_or_else(|| "No console".to_string());
    let logs_display =
        reflet_session::paths::logs_dir().map(|directory| directory.display().to_string());
    let logs_open = reflet_session::paths::logs_dir();
    let current_log = process
        .read()
        .as_ref()
        .and_then(|stream| stream.log_path().map(|path| path.display().to_string()));
    let last_session = snapshot.last_session.as_ref().map(|last| {
        let host = if last.host.is_empty() {
            "Loopback".to_string()
        } else {
            last.host.clone()
        };
        format!("{host} · {}", relative_time(now_epoch(), last.at_epoch))
    });
    let repair_console_main = selected_console.clone();
    let repair_console_sheet = selected_console.clone();

    rsx! {
        style { dangerous_inner_html: MAIN_CSS }
        a { class: "skip-link", href: "#main", "Skip to content" }
        div { class: "app", "data-theme": theme,
            aside { class: "sidebar",
                div { class: "brand",
                    img { class: "mark mark-white", src: MARK_WHITE.as_str(), alt: "Reflet" }
                    img { class: "mark mark-ink", src: MARK_INK.as_str(), alt: "Reflet" }
                    span { class: "brand-name", "Reflet" }
                }
                p { class: "section-label", "Consoles" }
                for (index, console) in snapshot.consoles.iter().enumerate() {
                    button {
                        key: "{index}",
                        class: if index == snapshot.selected { "console-row selected" } else { "console-row" },
                        aria_current: if index == snapshot.selected { "true" } else { "false" },
                        onclick: move |_| settings.write().selected = index,
                        span { class: if console.paired { "console-dot" } else { "console-dot pending" } }
                        span { class: "console-copy",
                            span { class: "console-name", "{console.name}" }
                            span { class: "console-meta", "{console_meta(console)}" }
                        }
                    }
                }
                if snapshot.consoles.is_empty() {
                    p { class: "console-meta empty-row", "No console configured" }
                }
                button {
                    class: "add-console",
                    onclick: move |_| {
                        onboarding_seed.set(OnboardingSeed::default());
                        screen.set(Screen::Onboarding);
                    },
                    "+ Add a console"
                }
                button {
                    class: "add-console",
                    onclick: move |_| screen.set(Screen::Psn),
                    "PSN account"
                }
                div { class: "sidebar-footer",
                    p { class: "section-label", "Appearance" }
                    div { class: "segmented",
                        for candidate in Appearance::ALL {
                            button {
                                key: "{candidate.label()}",
                                class: if appearance == candidate {
                                    "segment selected"
                                } else {
                                    "segment"
                                },
                                aria_pressed: if appearance == candidate { "true" } else { "false" },
                                onclick: move |_| settings.write().theme = candidate.attr().to_string(),
                                "{candidate.label()}"
                            }
                        }
                    }
                }
            }
            main { class: "main", id: "main",
                if screen() == Screen::Home {
                    header { class: "top-bar",
                        div {
                            p { class: "eyebrow", "Your console" }
                            h1 { "{console_name}" }
                        }
                        span { class: "pill",
                            span { class: if streaming { "console-dot" } else { "console-dot pending" } }
                            if streaming { "Streaming" } else { "Ready" }
                        }
                    }
                    section { class: "card",
                        div { class: "card-header",
                            div {
                                h2 { "{console_name}" }
                                p { class: "card-subtitle",
                                    if let Some(console) = &selected_console {
                                        "{console.host}"
                                    } else {
                                        "Add a console to prepare pairing."
                                    }
                                }
                            }
                            if let Some(console) = &selected_console {
                                span {
                                    class: if console.paired { "badge" } else { "badge pending" },
                                    if console.paired { "Paired" } else { "Pairing pending" }
                                }
                            }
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
                            "Quality: {preset_label}. Play connects to the configured console; without credentials it runs the loopback media session."
                        }
                        if selected_console.is_none() {
                            div { class: "empty-state",
                                p { class: "card-subtitle", "No console saved yet. Add its address to prepare pairing." }
                                button {
                                    class: "secondary",
                                    onclick: move |_| {
                                        onboarding_seed.set(OnboardingSeed::default());
                                        screen.set(Screen::Onboarding);
                                    },
                                    "Set up a console"
                                }
                            }
                        }
                    }
                    div { class: "actions",
                        button {
                            class: "primary",
                            onclick: move |_| toggle_stream(process, settings, note),
                            if streaming { "Stop" } else { "Play" }
                        }
                        button {
                            class: "secondary",
                            onclick: move |_| settings_open.set(true),
                            "Settings"
                        }
                        button {
                            class: "secondary",
                            disabled: selected_console.is_none(),
                            onclick: move |_| {
                                let seed = repair_console_main
                                    .as_ref()
                                    .map(|console| OnboardingSeed {
                                        name: console.name.clone(),
                                        host: console.host.clone(),
                                    })
                                    .unwrap_or_default();
                                onboarding_seed.set(seed);
                                screen.set(Screen::Onboarding);
                            },
                            "Re-pair"
                        }
                        button {
                            class: "secondary",
                            onclick: move |_| {
                                onboarding_seed.set(OnboardingSeed::default());
                                screen.set(Screen::Onboarding);
                            },
                            "New PS5"
                        }
                    }
                    p { class: "note", aria_live: "polite", "{note}" }
                    if let Some(last) = &last_session {
                        div { class: "last-session",
                            p { class: "note", "Last session · {last}" }
                            button {
                                class: "secondary",
                                onclick: move |_| start_stream(process, settings, note),
                                "Reconnect"
                            }
                        }
                    }
                } else if screen() == Screen::Onboarding {
                    Onboarding {
                        seed: onboarding_seed(),
                        on_save: move |entry: ConsoleEntry| {
                            settings.write().upsert_console(entry);
                            note.set(
                                "Console saved. Pairing completes with the console transport."
                                    .to_string(),
                            );
                            screen.set(Screen::Home);
                        },
                        on_cancel: move |_| screen.set(Screen::Home),
                    }
                } else {
                    PsnPage { on_back: move |_| screen.set(Screen::Home) }
                }
            }
            if settings_open() {
                div {
                    class: "scrim",
                    onclick: move |_| settings_open.set(false),
                    section {
                        class: "sheet",
                        role: "dialog",
                        aria_modal: "true",
                        aria_labelledby: "settings-title",
                        tabindex: "-1",
                        autofocus: true,
                        onkeydown: move |event: KeyboardEvent| {
                            if event.key() == Key::Escape {
                                settings_open.set(false);
                            }
                        },
                        onclick: move |event| event.stop_propagation(),
                        header { class: "sheet-header",
                            div {
                                p { class: "eyebrow", "Stream settings" }
                                h2 { id: "settings-title", "Stream quality" }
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
                                    onclick: move |_| settings.write().quality = candidate.settings(),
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
                                aria_label: "Maximum video bitrate",
                                oninput: move |event| {
                                    if let Ok(value) = event.value().parse::<u32>() {
                                        settings.write().quality.bitrate_kbps = value;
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
                                role: "switch",
                                aria_checked: if current.hdr { "true" } else { "false" },
                                aria_label: "HDR",
                                onclick: move |_| {
                                    let mut next = settings.write();
                                    next.quality.hdr = !next.quality.hdr;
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
                                value: "{snapshot.volume}",
                                aria_label: "Volume",
                                oninput: move |event| {
                                    if let Ok(value) = event.value().parse::<u8>() {
                                        settings.write().volume = value;
                                    }
                                },
                            }
                            span { class: "slider-value", "{snapshot.volume}%" }
                        }
                        div { class: "toggle-row",
                            p { class: "toggle-title", "Mute" }
                            button {
                                class: if snapshot.muted { "switch on" } else { "switch" },
                                role: "switch",
                                aria_checked: if snapshot.muted { "true" } else { "false" },
                                aria_label: "Mute audio",
                                onclick: move |_| {
                                    let mut next = settings.write();
                                    next.muted = !next.muted;
                                },
                                span { class: "switch-knob" }
                            }
                        }
                        div { class: "hairline" }
                        p { class: "field-label", "Console" }
                        if let Some(console) = &selected_console {
                            div { class: "row-between",
                                div {
                                    p { class: "toggle-title", "{console.name}" }
                                    p { class: "toggle-subtitle", "{console.host}" }
                                }
                                button {
                                    class: "secondary",
                                    onclick: move |_| {
                                        let seed = repair_console_sheet
                                            .as_ref()
                                            .map(|console| OnboardingSeed {
                                                name: console.name.clone(),
                                                host: console.host.clone(),
                                            })
                                            .unwrap_or_default();
                                        onboarding_seed.set(seed);
                                        settings_open.set(false);
                                        screen.set(Screen::Onboarding);
                                    },
                                    "Re-pair"
                                }
                            }
                        } else {
                            p { class: "sheet-note", "No console saved yet." }
                        }
                        div { class: "hairline" }
                        p { class: "field-label", "Diagnostics" }
                        p { class: "sheet-note",
                            "Session logs capture decoder, GPU and audio errors for the current run."
                        }
                        if let Some(path) = &logs_display {
                            p { class: "logs-path", "{path}" }
                        }
                        if let Some(log) = &current_log {
                            p { class: "sheet-note", "Current session log: {log}" }
                        }
                        div { class: "actions",
                            if let Some(directory) = logs_open {
                                button {
                                    class: "secondary",
                                    onclick: move |_| {
                                        if let Err(error) =
                                            reflet_session::paths::open_folder(&directory)
                                        {
                                            eprintln!("logs: {error}");
                                        }
                                    },
                                    "Open logs folder"
                                }
                            }
                            button {
                                class: "ghost",
                                onclick: move |_| {
                                    settings.write().reset_preferences();
                                    note.set("Preferences reset.".to_string());
                                },
                                "Reset preferences"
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
fn Onboarding(
    seed: OnboardingSeed,
    on_save: EventHandler<ConsoleEntry>,
    on_cancel: EventHandler<()>,
) -> Element {
    let mut step = use_signal(|| {
        std::env::var("REFLET_UI_STEP")
            .ok()
            .and_then(|value| value.parse::<u8>().ok())
            .unwrap_or(0)
            .min(2)
    });
    let mut name = use_signal(|| {
        if seed.name.trim().is_empty() {
            "PlayStation 5".to_string()
        } else {
            seed.name.clone()
        }
    });
    let mut host = use_signal(|| seed.host.clone());
    let mut pin = use_signal(String::new);
    let mut error = use_signal(String::new);
    let current_step = step();
    let steps = ["Console", "PIN", "Review"];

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
            ol { class: "wizard-steps",
                for (index, label) in steps.iter().enumerate() {
                    li {
                        key: "{index}",
                        class: if current_step == index as u8 {
                            "active"
                        } else if current_step > index as u8 {
                            "done"
                        } else {
                            ""
                        },
                        span { class: "step-index", "{index + 1}" }
                        "{label}"
                    }
                }
            }
            if current_step == 0 {
                div { class: "field",
                    label { class: "field-label", r#for: "console-host", "Console address" }
                    input {
                        id: "console-host",
                        r#type: "text",
                        placeholder: "192.168.1.20",
                        value: "{host}",
                        autofocus: true,
                        aria_label: "Console address",
                        oninput: move |event| host.set(event.value()),
                    }
                    p { class: "toggle-subtitle", "The local IP shown in the PS5 network settings." }
                }
                div { class: "field",
                    label { class: "field-label", r#for: "console-name", "Console name" }
                    input {
                        id: "console-name",
                        r#type: "text",
                        value: "{name}",
                        aria_label: "Console name",
                        oninput: move |event| name.set(event.value()),
                    }
                }
            } else if current_step == 1 {
                div { class: "field",
                    label { class: "field-label", r#for: "console-pin", "Pairing PIN" }
                    input {
                        id: "console-pin",
                        r#type: "text",
                        inputmode: "numeric",
                        autocomplete: "off",
                        placeholder: "12345678",
                        value: "{pin}",
                        autofocus: true,
                        aria_label: "Eight-digit pairing PIN",
                        oninput: move |event| {
                            let digits: String = event
                                .value()
                                .chars()
                                .filter(|character| character.is_ascii_digit())
                                .take(8)
                                .collect();
                            pin.set(digits);
                        },
                    }
                    p { class: "toggle-subtitle",
                        "The 8-digit code shown on the PS5. The console transport is not wired yet, so no pairing request is sent and the PIN is never stored."
                    }
                }
            } else {
                div { class: "review",
                    div {
                        p { class: "field-label", "Console" }
                        p { class: "toggle-title", "{name}" }
                        p { class: "toggle-subtitle", "{host}" }
                    }
                    p { class: "sheet-note",
                        "Pairing pending: the console transport completes the handshake in the next protocol step. The PIN was used only for this screen."
                    }
                }
            }
            if !error().is_empty() {
                p { class: "error-text", role: "alert", "{error}" }
            }
            div { class: "actions",
                if current_step == 0 {
                    button {
                        class: "primary",
                        onclick: move |_| {
                            let value = host().trim().to_string();
                            if value.is_empty() || value.chars().any(char::is_whitespace) {
                                error.set("Enter the console address without spaces.".to_string());
                            } else {
                                error.set(String::new());
                                step.set(1);
                            }
                        },
                        "Continue"
                    }
                } else if current_step == 1 {
                    button {
                        class: "secondary",
                        onclick: move |_| {
                            error.set(String::new());
                            step.set(0);
                        },
                        "Back"
                    }
                    button {
                        class: "primary",
                        onclick: move |_| {
                            if pin().len() == 8 {
                                error.set(String::new());
                                step.set(2);
                            } else {
                                error.set(
                                    "Enter the 8-digit PIN shown on the console.".to_string(),
                                );
                            }
                        },
                        "Continue"
                    }
                } else {
                    button {
                        class: "secondary",
                        onclick: move |_| {
                            error.set(String::new());
                            step.set(1);
                        },
                        "Back"
                    }
                    button {
                        class: "primary",
                        onclick: move |_| {
                            let entry_name = if name().trim().is_empty() {
                                "PlayStation 5".to_string()
                            } else {
                                name().trim().to_string()
                            };
                            on_save.call(ConsoleEntry {
                                name: entry_name,
                                host: host().trim().to_string(),
                                paired: false,
                            });
                        },
                        "Save console"
                    }
                }
                button {
                    class: "ghost",
                    onclick: move |_| on_cancel.call(()),
                    "Cancel"
                }
            }
        }
        p { class: "note",
            "Console networking is the next transport step; the loopback media session is already available."
        }
    }
}

#[component]
fn PsnPage(on_back: EventHandler<()>) -> Element {
    let mut status = use_signal(reflet_session::psn::status);
    let mut summary = use_signal(|| None::<reflet_session::psn::PsnSummary>);
    let mut code = use_signal(String::new);
    let mut note = use_signal(|| {
        String::from(
            "Sign in to PSN to list your consoles. The refresh token is stored locally, never in the app code.",
        )
    });
    let mut busy = use_signal(|| false);
    let current = status();
    let connected = current.connected;
    let account = current.account_id.clone();
    let consoles = summary().map(|value| value.consoles).unwrap_or_default();
    let signed_in = !account.is_empty();

    use_effect(move || {
        if std::env::var("REFLET_UI_PSN_REFRESH").is_ok() && summary.read().is_none() && !busy() {
            refresh_psn_session(status, summary, note, busy);
        }
    });

    rsx! {
        header { class: "top-bar",
            div {
                p { class: "eyebrow", "Account" }
                h1 { "PlayStation Network" }
            }
            span { class: "pill",
                span { class: if connected { "console-dot" } else { "console-dot pending" } }
                if connected { "Connected" } else { "Not connected" }
            }
        }
        section { class: "card",
            div { class: "card-header",
                div {
                    h2 { "PSN account" }
                    p { class: "card-subtitle",
                        if signed_in {
                            "Signed in as {account}."
                        } else {
                            "Connect your PSN account to discover your console."
                        }
                    }
                }
                if connected {
                    span { class: "badge", "Session saved" }
                }
            }
            div { class: "hairline" }
            div { class: "actions",
                button {
                    class: "primary",
                    disabled: busy(),
                    onclick: move |_| refresh_psn_session(status, summary, note, busy),
                    if busy() { "Working…" } else { "Refresh consoles" }
                }
                button {
                    class: "secondary",
                    disabled: busy(),
                    onclick: move |_| {
                        match reflet_session::psn::open_authorize_url() {
                            Ok(()) => note.set(
                                "PSN sign-in opened in your browser. Sign in, then copy the full redirect URL (it contains code=…) below."
                                    .to_string(),
                            ),
                            Err(error) => note.set(error),
                        }
                    },
                    "Open PSN sign-in"
                }
                button {
                    class: "secondary",
                    disabled: busy(),
                    onclick: move |_| match reflet_session::psn::clear() {
                        Ok(()) => {
                            summary.set(None);
                            status.set(reflet_session::psn::status());
                            note.set("PSN session removed from this computer.".to_string());
                        }
                        Err(error) => note.set(error),
                    },
                    "Sign out"
                }
                button {
                    class: "ghost",
                    onclick: move |_| on_back.call(()),
                    "Back"
                }
            }
            div { class: "field",
                label { class: "field-label", r#for: "psn-code", "Redirect URL or authorization code" }
                input {
                    id: "psn-code",
                    r#type: "text",
                    placeholder: "https://remoteplay.dl.playstation.net/remoteplay/redirect?code=…",
                    value: "{code}",
                    aria_label: "PSN authorization code",
                    oninput: move |event| code.set(event.value()),
                }
                p { class: "toggle-subtitle",
                    "After signing in, paste the redirect URL (or just the code) here. The app exchanges it and stores only the refresh token locally."
                }
            }
            div { class: "actions",
                button {
                    class: "primary",
                    disabled: busy() || code().trim().is_empty(),
                    onclick: move |_| {
                        if busy() {
                            return;
                        }
                        let value = code();
                        busy.set(true);
                        note.set("Exchanging PSN authorization code…".to_string());
                        let mut status = status;
                        let mut summary = summary;
                        let mut note = note;
                        let mut busy = busy;
                        spawn(async move {
                            let result = tokio::task::spawn_blocking(move || {
                                reflet_session::psn::login_code(&value)
                            })
                            .await;
                            match result {
                                Ok(Ok(session)) => {
                                    status.set(reflet_session::psn::status());
                                    note.set(format!(
                                        "PSN connected. {} console(s) found.",
                                        session.consoles.len()
                                    ));
                                    summary.set(Some(session));
                                }
                                Ok(Err(error)) => note.set(error),
                                Err(error) => note.set(format!("PSN task failed: {error}")),
                            }
                            busy.set(false);
                        });
                    },
                    "Validate code"
                }
            }
            if !consoles.is_empty() {
                div { class: "hairline" }
                p { class: "field-label", "Consoles on this account" }
                for console in consoles {
                    div { class: "psn-console",
                        div {
                            p { class: "toggle-title", "{console.name}" }
                            p { class: "psn-duid", "{console.duid}" }
                        }
                        span {
                            class: if console.remote_play_enabled { "badge" } else { "badge pending" },
                            if console.remote_play_enabled { "Remote Play" } else { "Remote Play off" }
                        }
                    }
                }
            }
            p { class: "note", aria_live: "polite", "{note}" }
        }
        p { class: "note",
            "PSN streaming (remote play data, WebSocket/holepunch and RUDP) is the next transport step; this page already authenticates the account and lists its consoles."
        }
    }
}

fn refresh_psn_session(
    mut status: Signal<reflet_session::psn::PsnStatus>,
    mut summary: Signal<Option<reflet_session::psn::PsnSummary>>,
    mut note: Signal<String>,
    mut busy: Signal<bool>,
) {
    if busy() {
        return;
    }
    busy.set(true);
    note.set("Refreshing PSN session…".to_string());
    spawn(async move {
        let result = tokio::task::spawn_blocking(reflet_session::psn::refresh_saved).await;
        match result {
            Ok(Ok(session)) => {
                status.set(reflet_session::psn::status());
                note.set(format!("{} console(s) found.", session.consoles.len()));
                summary.set(Some(session));
            }
            Ok(Err(error)) => note.set(error),
            Err(error) => note.set(format!("PSN task failed: {error}")),
        }
        busy.set(false);
    });
}

fn console_meta(console: &ConsoleEntry) -> String {
    format!(
        "{} · {}",
        console.host,
        if console.paired {
            "Paired"
        } else {
            "Pairing pending"
        }
    )
}

fn now_epoch() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

fn start_stream(
    mut process: Signal<Option<StreamProcess>>,
    mut settings: Signal<UiSettings>,
    mut note: Signal<String>,
) {
    if let Some(mut existing) = process.write().take() {
        existing.stop();
    }
    let snapshot = settings.read().clone();
    let launch = LaunchSettings {
        width: snapshot.quality.width,
        height: snapshot.quality.height,
        fps: snapshot.quality.fps,
        bitrate_kbps: snapshot.quality.bitrate_kbps,
        hdr: snapshot.quality.hdr,
        volume: snapshot.volume,
        muted: snapshot.muted,
    };
    match StreamProcess::launch(launch) {
        Ok(stream) => {
            let host = snapshot
                .consoles
                .get(snapshot.selected)
                .map(|console| console.host.clone())
                .unwrap_or_default();
            settings.write().last_session = Some(LastSession {
                host,
                at_epoch: now_epoch(),
            });
            process.set(Some(stream));
            note.set(
                "Session started in the native window. If the console closes it, the reason is in Settings → Diagnostics."
                    .to_string(),
            );
        }
        Err(error) => note.set(format!("Could not start the stream: {error}")),
    }
}

fn stop_stream(mut process: Signal<Option<StreamProcess>>, mut note: Signal<String>) {
    if let Some(mut stream) = process.write().take() {
        stream.stop();
    }
    note.set("Session stopped.".to_string());
}

fn toggle_stream(
    mut process: Signal<Option<StreamProcess>>,
    settings: Signal<UiSettings>,
    mut note: Signal<String>,
) {
    let state = {
        let mut slot = process.write();
        slot.as_mut()
            .map(|stream| matches!(stream.poll(), StreamStatus::Streaming))
    };
    match state {
        Some(true) => stop_stream(process, note),
        Some(false) => {
            let _ = process.write().take();
            note.set("Session ended. The stream window was closed.".to_string());
        }
        None => start_stream(process, settings, note),
    }
}
