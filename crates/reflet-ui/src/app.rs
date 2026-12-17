//! Dioxus components for the Reflet shell.

use std::sync::LazyLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine;
use dioxus::html::Key;
use dioxus::prelude::*;
use reflet_session::psn_stream::{pair_console_with_progress, PairingProgress, PairingStage};
use reflet_session::{LaunchSettings, StreamProcess, StreamStatus};

use crate::settings::{relative_time, ConsoleEntry, LastSession, UiSettings};
use crate::state::{match_preset, QualityPreset, QualitySettings};

const MAIN_CSS: &str = include_str!("../assets/main.css");
const MARK_WHITE_BYTES: &[u8] = include_bytes!("../assets/mark.png");
const MARK_INK_BYTES: &[u8] = include_bytes!("../assets/mark-dark.png");
const FONT_SPACE_BYTES: &[u8] = include_bytes!("../assets/space-grotesk.woff2");
const FONT_JAKARTA_BYTES: &[u8] = include_bytes!("../assets/plus-jakarta-sans.woff2");

static MARK_WHITE: LazyLock<String> = LazyLock::new(|| data_uri(MARK_WHITE_BYTES));
static MARK_INK: LazyLock<String> = LazyLock::new(|| data_uri(MARK_INK_BYTES));
static FONT_CSS: LazyLock<String> = LazyLock::new(|| {
    format!(
        "@font-face {{ font-family: \"Space Grotesk\"; font-style: normal; font-weight: 300 700; font-display: swap; src: url(\"{}\") format(\"woff2\"); }}\n@font-face {{ font-family: \"Plus Jakarta Sans\"; font-style: normal; font-weight: 200 800; font-display: swap; src: url(\"{}\") format(\"woff2\"); }}",
        font_data_uri(FONT_SPACE_BYTES),
        font_data_uri(FONT_JAKARTA_BYTES),
    )
});

fn data_uri(bytes: &[u8]) -> String {
    format!(
        "data:image/png;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(bytes)
    )
}

fn font_data_uri(bytes: &[u8]) -> String {
    format!(
        "data:font/woff2;base64,{}",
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
        if let Some(index) = settings.consoles.iter().position(|console| console.psn) {
            settings.selected = index;
        }
        settings
    });
    let initial_needs_setup = settings
        .read()
        .consoles
        .iter()
        .all(|console| !console.psn && !console.paired);
    let mut screen = use_signal(move || match std::env::var("REFLET_UI_SCREEN").as_deref() {
        Ok("onboarding") => Screen::Onboarding,
        Ok("psn") => Screen::Psn,
        Ok("home") => Screen::Home,
        _ if initial_needs_setup => Screen::Onboarding,
        _ => Screen::Home,
    });
    let mut settings_open = use_signal(|| std::env::var("REFLET_UI_SETTINGS").is_ok());
    let mut process = use_signal(|| None::<StreamProcess>);
    let mut psn_status = use_signal(reflet_session::psn::status);
    let mut note = use_signal(|| String::from("Ready. Select a console and press Play."));
    let mut pairing = use_signal(|| None::<PairingProgress>);
    let mut pairing_cancel = use_signal(|| None::<std::sync::Arc<std::sync::atomic::AtomicBool>>);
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

    use_effect(move || {
        let _ = screen();
        let current = reflet_session::psn::status();
        let needs_profile = current.connected && current.online_id.is_empty();
        psn_status.set(current);
        if needs_profile {
            spawn(async move {
                let result = tokio::task::spawn_blocking(reflet_session::psn::refresh_saved).await;
                if matches!(result, Ok(Ok(_))) {
                    psn_status.set(reflet_session::psn::status());
                }
            });
        }
    });

    use_future(move || async move {
        loop {
            tokio::time::sleep(Duration::from_millis(750)).await;
            let (stopped, progress) = {
                let mut slot = process.write();
                match slot.as_mut() {
                    Some(stream) => {
                        let stopped = !matches!(stream.poll(), StreamStatus::Streaming);
                        let progress = if stopped {
                            None
                        } else {
                            stream.log_path().and_then(session_progress)
                        };
                        (stopped, progress)
                    }
                    None => (false, None),
                }
            };
            if stopped {
                let detail = {
                    let slot = process.read();
                    slot.as_ref()
                        .and_then(|stream| stream.log_path())
                        .and_then(session_error)
                };
                let _ = process.write().take();
                note.set(match detail {
                    Some(error) => {
                        let mut message = format!("Session failed: {error}");
                        if error.contains("did not join") {
                            message.push_str(
                                " Fully power-cycle the PS5 (not just rest mode), then retry.",
                            );
                        }
                        if error.contains("9295") || error.contains("Connection refused") {
                            message.push_str(
                                " Check that the console is selected on Home and powered on.",
                            );
                        }
                        message
                    }
                    None => "Session ended. The stream window was closed.".to_string(),
                });
            } else if let Some(progress) = progress {
                if note.read().as_str() != progress {
                    note.set(progress);
                }
            }
        }
    });

    let snapshot = settings.read().clone();
    let psn = psn_status();
    let psn_avatar = psn.avatar_url.replace("http://", "https://");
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
        style { dangerous_inner_html: FONT_CSS.as_str() }
        style { dangerous_inner_html: MAIN_CSS }
        a { class: "skip-link", href: "#main", "Skip to content" }
        div { class: "app", "data-theme": theme,
            aside { class: "sidebar",
                div { class: "brand",
                    img { class: "mark mark-white", src: MARK_WHITE.as_str(), alt: "" }
                    img { class: "mark mark-ink", src: MARK_INK.as_str(), alt: "" }
                    span { class: "brand-name", "REFLET" }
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
                    class: "sidebar-account",
                    onclick: move |_| screen.set(Screen::Psn),
                    if psn.connected && !psn_avatar.is_empty() {
                        img { class: "sidebar-avatar", src: "{psn_avatar}", alt: "" }
                    } else {
                        span { class: "sidebar-account-icon", PsnLogo {} }
                    }
                    span {
                        class: "sidebar-account-label",
                        if psn.connected && !psn.online_id.is_empty() {
                            "{psn.online_id}"
                        } else {
                            "PSN account"
                        }
                    }
                    span { class: "sidebar-account-chevron", "›" }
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
                                        "{console_address(console)}"
                                    } else {
                                        "Connect PSN to discover your console."
                                    }
                                }
                            }
                            if let Some(console) = &selected_console {
                                span {
                                    class: if console.paired { "badge" } else { "badge pending" },
                                    if console.psn {
                                        if console.paired {
                                            "PSN"
                                        } else {
                                            "Pair with PSN"
                                        }
                                    } else if console.paired {
                                        "Paired"
                                    } else {
                                        "Pairing pending"
                                    }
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
                            "Quality: {preset_label}. Play starts Remote Play for the selected console."
                        }
                        if selected_console.is_none() {
                            div { class: "empty-state",
                                p { class: "card-subtitle",
                                    "No console saved yet. Connect PSN to discover your PS5."
                                }
                                button {
                                    class: "primary",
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
                            disabled: pairing_is_active(&pairing())
                                || (!streaming && selected_console.is_none()),
                            onclick: move |_| toggle_stream(process, settings, note),
                            if pairing_is_active(&pairing()) {
                                "Pairing…"
                            } else if streaming {
                                "Stop"
                            } else {
                                "Play"
                            }
                        }
                        button {
                            class: "secondary",
                            onclick: move |_| settings_open.set(true),
                            "Settings"
                        }
                        button {
                            class: "secondary",
                            disabled: selected_console.is_none()
                                || streaming
                                || pairing_is_active(&pairing()),
                            onclick: move |_| {
                                if pairing_is_active(&pairing()) {
                                    return;
                                }
                                let Some(console) = repair_console_main.clone() else {
                                    return;
                                };
                                if console.psn && !console.duid.is_empty() {
                                    let duid = console.duid.clone();
                                    let (sender, receiver) = std::sync::mpsc::channel();
                                    let cancel = std::sync::Arc::new(
                                        std::sync::atomic::AtomicBool::new(false),
                                    );
                                    let finished = std::sync::Arc::new(
                                        std::sync::atomic::AtomicBool::new(false),
                                    );
                                    pairing.set(Some(PairingProgress::Attempt {
                                        current: 0,
                                        total: 3,
                                    }));
                                    pairing_cancel.set(Some(cancel.clone()));
                                    note.set("Pairing the console over PSN…".to_string());
                                    let mut pairing_signal = pairing;
                                    let receiver_finished = finished.clone();
                                    spawn(async move {
                                        loop {
                                            match receiver.try_recv() {
                                                Ok(progress) => {
                                                    if !receiver_finished.load(
                                                        std::sync::atomic::Ordering::Relaxed,
                                                    ) {
                                                        pairing_signal.set(Some(progress));
                                                    }
                                                }
                                                Err(std::sync::mpsc::TryRecvError::Empty) => {
                                                    tokio::time::sleep(Duration::from_millis(100))
                                                        .await
                                                }
                                                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                                                    break
                                                }
                                            }
                                        }
                                    });
                                    let mut settings = settings;
                                    let mut note = note;
                                    let mut pairing = pairing;
                                    let mut pairing_cancel = pairing_cancel;
                                    spawn(async move {
                                        let result = tokio::task::spawn_blocking(move || {
                                            pair_console_with_progress(&duid, sender, cancel)
                                        })
                                        .await;
                                        finished.store(
                                            true,
                                            std::sync::atomic::Ordering::Relaxed,
                                        );
                                        match result {
                                            Ok(Ok(())) => {
                                                let index = settings.read().selected;
                                                if let Some(entry) =
                                                    settings.write().consoles.get_mut(index)
                                                {
                                                    entry.paired = true;
                                                }
                                                pairing.set(Some(PairingProgress::Succeeded));
                                                note.set("Console paired over PSN.".to_string());
                                            }
                                            Ok(Err(error)) => {
                                                note.set(error.clone());
                                                pairing.set(Some(PairingProgress::Failed(error)));
                                            }
                                            Err(error) => {
                                                let message =
                                                    format!("Pairing task failed: {error}");
                                                note.set(message.clone());
                                                pairing.set(Some(PairingProgress::Failed(message)));
                                            }
                                        }
                                        pairing_cancel.set(None);
                                    });
                                } else {
                                    let seed = OnboardingSeed {
                                        name: console.name.clone(),
                                        host: console.host.clone(),
                                    };
                                    onboarding_seed.set(seed);
                                    screen.set(Screen::Onboarding);
                                }
                            },
                            "Re-pair"
                        }
                    }
                    p { class: "note", aria_live: "polite", "{note}" }
                    if let Some(progress) = pairing() {
                        p { class: "note", aria_live: "polite", "{pairing_label(&progress)}" }
                        if pairing_is_active(&Some(progress)) {
                            button {
                                class: "secondary",
                                onclick: move |_| {
                                    if let Some(flag) = pairing_cancel() {
                                        flag.store(true, std::sync::atomic::Ordering::Relaxed);
                                        note.set("Cancelling pairing…".to_string());
                                    }
                                },
                                "Cancel pairing"
                            }
                        }
                    }
                    if let Some(last) = &last_session {
                        p { class: "note", "Last session · {last}" }
                    }
                } else if screen() == Screen::Onboarding {
                    Onboarding {
                        seed: onboarding_seed(),
                        on_save: move |result: OnboardingResult| {
                            settings.write().quality = result.quality;
                            settings.write().upsert_console(result.console);
                            note.set("Console saved. Press Play to start.".to_string());
                            screen.set(Screen::Home);
                        },
                        on_cancel: move |_| screen.set(Screen::Home),
                    }
                } else {
                    PsnPage {
                        status: psn_status,
                        on_use: move |entry| {
                            settings.write().upsert_console(entry);
                            note.set(
                                "PSN console selected. Play starts its Remote Play session."
                                    .to_string(),
                            );
                            screen.set(Screen::Home);
                        },
                    }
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

#[derive(Clone, Debug, PartialEq, Eq)]
struct OnboardingResult {
    console: ConsoleEntry,
    quality: QualitySettings,
}

fn entry_key(entry: &ConsoleEntry) -> String {
    if entry.psn {
        entry.duid.clone()
    } else {
        entry.host.clone()
    }
}

fn onboarding_entries(
    discovered: &[reflet_session::discovery::DiscoveredHost],
    summary: &Option<reflet_session::psn::PsnSummary>,
) -> Vec<ConsoleEntry> {
    let mut entries = Vec::new();
    if let Some(summary) = summary {
        for console in &summary.consoles {
            let local = discovered
                .iter()
                .find(|host| !host.id.is_empty() && host.id.eq_ignore_ascii_case(&console.duid));
            entries.push(ConsoleEntry {
                name: console.name.clone(),
                host: local.map(|host| host.address.clone()).unwrap_or_default(),
                paired: false,
                duid: console.duid.clone(),
                psn: true,
            });
        }
    }
    for host in discovered {
        if entries
            .iter()
            .any(|entry| entry.psn && entry.duid.eq_ignore_ascii_case(&host.id))
        {
            continue;
        }
        entries.push(ConsoleEntry {
            name: if host.name.is_empty() {
                host.address.clone()
            } else {
                host.name.clone()
            },
            host: host.address.clone(),
            paired: false,
            duid: host.id.clone(),
            psn: false,
        });
    }
    entries
}

fn run_discovery(
    mut busy: Signal<bool>,
    mut note: Signal<String>,
    mut found: Signal<Vec<reflet_session::discovery::DiscoveredHost>>,
) {
    if busy() {
        return;
    }
    busy.set(true);
    note.set("Searching for consoles on your network…".to_string());
    spawn(async move {
        let result = tokio::task::spawn_blocking(|| {
            reflet_session::discovery::discover_consoles(std::time::Duration::from_millis(1500))
        })
        .await;
        match result {
            Ok(hosts) => {
                note.set(if hosts.is_empty() {
                    "No console detected. Check that the PS5 is on and Remote Play is enabled."
                        .to_string()
                } else if hosts.len() == 1 {
                    "1 console found on your local network.".to_string()
                } else {
                    format!("{} consoles found on your local network.", hosts.len())
                });
                found.set(hosts);
            }
            Err(error) => note.set(format!("Discovery failed: {error}")),
        }
        busy.set(false);
    });
}

fn refresh_psn_into(
    mut summary: Signal<Option<reflet_session::psn::PsnSummary>>,
    mut note: Signal<String>,
    mut busy: Signal<bool>,
) {
    if busy() {
        return;
    }
    busy.set(true);
    note.set("Refreshing PSN consoles…".to_string());
    spawn(async move {
        let result = tokio::task::spawn_blocking(reflet_session::psn::refresh_saved).await;
        match result {
            Ok(Ok(session)) => {
                note.set(format!("{} PSN console(s) found.", session.consoles.len()));
                summary.set(Some(session));
            }
            Ok(Err(error)) => note.set(error),
            Err(error) => note.set(format!("PSN task failed: {error}")),
        }
        busy.set(false);
    });
}

#[component]
fn Onboarding(
    seed: OnboardingSeed,
    on_save: EventHandler<OnboardingResult>,
    on_cancel: EventHandler<()>,
) -> Element {
    let initial_selected = if seed.host.trim().is_empty() {
        None
    } else {
        Some(ConsoleEntry {
            name: if seed.name.trim().is_empty() {
                "PlayStation 5".to_string()
            } else {
                seed.name.clone()
            },
            host: seed.host.clone(),
            paired: false,
            ..ConsoleEntry::default()
        })
    };
    let mut step = use_signal(|| {
        std::env::var("REFLET_UI_STEP")
            .ok()
            .and_then(|value| value.parse::<u8>().ok())
            .unwrap_or(0)
            .min(4)
    });
    let discovered = use_signal(Vec::<reflet_session::discovery::DiscoveredHost>::new);
    let discovering = use_signal(|| false);
    let discovery_note = use_signal(|| "Searching for consoles on your network…".to_string());
    let summary = use_signal(|| None::<reflet_session::psn::PsnSummary>);
    let psn_connected = use_signal(|| reflet_session::psn::status().connected);
    let mut psn_code = use_signal(String::new);
    let mut psn_busy = use_signal(|| false);
    let mut psn_note = use_signal(|| {
        "Sign in on the Sony page, then paste the redirect URL containing code=…".to_string()
    });
    let mut selected = use_signal(|| initial_selected);
    let mut preset = use_signal(|| 1_usize);
    let mut hdr = use_signal(|| false);
    let mut bitrate = use_signal(|| 25_u32);
    let mut error = use_signal(String::new);
    let mut started = use_signal(|| false);
    let current_step = step();
    let steps = ["Welcome", "Console", "PSN", "Quality", "Ready"];
    let entries = onboarding_entries(&discovered(), &summary());
    let selected_key = selected().map(|entry| entry_key(&entry));
    let quality = QualityPreset::ALL[preset()].settings();
    let bitrate_percent = ((bitrate().saturating_sub(2) as f32 / 48.0) * 100.0).clamp(0.0, 100.0);
    let quality_line = format!(
        "Quality: {} × {} · {} fps · {} Mbit/s{}",
        quality.width,
        quality.height,
        quality.fps,
        bitrate(),
        if hdr() { " · HDR" } else { "" }
    );

    use_effect(move || {
        if started() {
            return;
        }
        started.set(true);
        run_discovery(discovering, discovery_note, discovered);
        if reflet_session::psn::status().connected {
            refresh_psn_into(summary, psn_note, psn_busy);
        }
    });

    rsx! {
        header { class: "top-bar",
            div {
                p { class: "eyebrow", "Set up a console" }
                h1 { "Welcome" }
            }
        }
        section { class: "card onboarding",
            div { class: "wizard-progress",
                div { class: "wizard-progress-copy",
                    span { class: "wizard-kicker", "Step {current_step + 1} of {steps.len()}" }
                    span { class: "wizard-current", "{steps[current_step as usize]}" }
                }
                div {
                    class: "wizard-track",
                    role: "progressbar",
                    aria_label: "Setup progress",
                    aria_valuemin: "1",
                    aria_valuemax: "{steps.len()}",
                    aria_valuenow: "{current_step + 1}",
                    for index in 0..steps.len() {
                        span {
                            key: "{index}",
                            class: if index < current_step as usize {
                                "wizard-segment done"
                            } else if index == current_step as usize {
                                "wizard-segment active"
                            } else {
                                "wizard-segment"
                            },
                        }
                    }
                }
            }
            if current_step == 0 {
                h2 { "Play your PS5 on this computer." }
                p { class: "card-subtitle",
                    "Find your PS5, sign in with PlayStation Network, and start playing in a few steps."
                }
                ul { class: "feature-list",
                    li { "Your PS5 is found automatically on your local network." }
                    li { "Sign in with PlayStation Network once; your password stays with Sony." }
                    li { "Choose the quality preset that fits your connection." }
                }
                div { class: "actions",
                    button {
                        class: "primary",
                        onclick: move |_| step.set(1),
                        "Get started"
                    }
                    button {
                        class: "ghost",
                        onclick: move |_| on_cancel.call(()),
                        "Cancel"
                    }
                }
            } else if current_step == 1 {
                h2 { "Choose your console" }
                p { class: "card-subtitle", "We search your local network for your PS5." }
                div { class: "console-picker",
                    div { class: "discovery",
                        div { class: "discovery-copy",
                            p { class: "toggle-title", "Consoles on your network" }
                            p { class: "toggle-subtitle", "{discovery_note}" }
                        }
                        button {
                            class: "secondary",
                            disabled: discovering(),
                            onclick: move |_| run_discovery(discovering, discovery_note, discovered),
                            if discovering() { "Searching…" } else { "Search" }
                        }
                    }
                    if entries.is_empty() {
                        div { class: "empty-state",
                            p { class: "card-subtitle",
                                "No console detected yet. Check that the PS5 is on, on the same Wi-Fi, and Remote Play is enabled."
                            }
                        }
                    } else {
                        div { class: "console-list",
                            for entry in entries {
                                button {
                                    key: "{entry_key(&entry)}",
                                    class: if selected_key.as_deref() == Some(entry_key(&entry).as_str()) {
                                        "console-row selected"
                                    } else {
                                        "console-row"
                                    },
                                    onclick: {
                                        let entry = entry.clone();
                                        move |_| selected.set(Some(entry.clone()))
                                    },
                                    span { class: if entry.paired { "console-dot" } else { "console-dot pending" } }
                                    span { class: "console-copy",
                                        span { class: "console-name", "{entry.name}" }
                                        span { class: "console-meta",
                                            if entry.psn {
                                                if entry.host.is_empty() {
                                                    "Listed via PSN — turn it on, on the same network"
                                                } else {
                                                    "{entry.host} · PSN"
                                                }
                                            } else {
                                                "{entry.host}"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                div { class: "actions",
                    button {
                        class: "secondary",
                        onclick: move |_| step.set(0),
                        "Back"
                    }
                    button {
                        class: "primary",
                        onclick: move |_| {
                            if selected().is_none() {
                                error.set("Select a console to continue.".to_string());
                            } else {
                                error.set(String::new());
                                step.set(2);
                            }
                        },
                        "Continue"
                    }
                    button {
                        class: "ghost",
                        onclick: move |_| on_cancel.call(()),
                        "Cancel"
                    }
                }
            } else if current_step == 2 {
                h2 { "Connect your PSN account" }
                p { class: "card-subtitle",
                    "Sony only allows pairing a new device with a PSN account. Your password stays with Sony."
                }
                div { class: "actions",
                    button {
                        class: "secondary",
                        disabled: psn_busy(),
                        onclick: move |_| match reflet_session::psn::open_authorize_url() {
                            Ok(()) => psn_note.set(
                                "PSN sign-in opened in your browser. Sign in, then paste the full redirect URL below."
                                    .to_string(),
                            ),
                            Err(error) => psn_note.set(error),
                        },
                        "Open the sign-in page"
                    }
                }
                div { class: "field",
                    label { class: "field-label", r#for: "psn-code", "Redirect URL or authorization code" }
                    input {
                        id: "psn-code",
                        r#type: "text",
                        placeholder: "https://remoteplay.dl.playstation.net/remoteplay/redirect?code=…",
                        value: "{psn_code}",
                        aria_label: "PSN authorization code",
                        oninput: move |event| psn_code.set(event.value()),
                    }
                }
                div { class: "actions",
                    button {
                        class: "primary",
                        disabled: psn_busy() || psn_code().trim().is_empty(),
                        onclick: move |_| {
                            if psn_busy() {
                                return;
                            }
                            let value = psn_code();
                            psn_busy.set(true);
                            psn_note.set("Connecting to PSN…".to_string());
                            let mut summary = summary;
                            let mut connected = psn_connected;
                            let mut note = psn_note;
                            let mut busy = psn_busy;
                            spawn(async move {
                                let result = tokio::task::spawn_blocking(move || {
                                    reflet_session::psn::login_code(&value)
                                })
                                .await;
                                match result {
                                    Ok(Ok(session)) => {
                                        connected.set(true);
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
                        if psn_busy() { "Working…" } else { "Verify" }
                    }
                }
                if let Some(session) = summary() {
                    p { class: "field-label", "Consoles on this account" }
                    for console in session.consoles {
                        button {
                            key: "{console.duid}",
                            class: "psn-console",
                            onclick: {
                                let name = console.name.clone();
                                let duid = console.duid.clone();
                                let enabled = console.remote_play_enabled;
                                move |_| selected.set(Some(ConsoleEntry {
                                    name: name.clone(),
                                    host: String::new(),
                                    paired: enabled,
                                    duid: duid.clone(),
                                    psn: true,
                                }))
                            },
                            span { class: "console-copy",
                                span { class: "console-name", "{console.name}" }
                                span { class: "console-meta", "{console.duid}" }
                            }
                        }
                    }
                }
                p { class: "note", aria_live: "polite", "{psn_note}" }
                div { class: "actions",
                    button {
                        class: "secondary",
                        onclick: move |_| step.set(1),
                        "Back"
                    }
                    button {
                        class: "primary",
                        onclick: move |_| {
                            if !psn_connected() {
                                error.set("Connect your PSN account to continue.".to_string());
                            } else {
                                error.set(String::new());
                                step.set(3);
                            }
                        },
                        "Continue"
                    }
                    button {
                        class: "ghost",
                        onclick: move |_| on_cancel.call(()),
                        "Cancel"
                    }
                }
            } else if current_step == 3 {
                h2 { "Set the quality" }
                p { class: "card-subtitle", "Presets can be adjusted afterwards." }
                div { class: "quality-presets",
                    for (index, candidate) in QualityPreset::ALL.iter().enumerate() {
                        button {
                            key: "{index}",
                            class: if preset() == index { "console-row selected" } else { "console-row" },
                            onclick: move |_| {
                                preset.set(index);
                                let settings = QualityPreset::ALL[index].settings();
                                hdr.set(settings.hdr);
                                bitrate.set(settings.bitrate_kbps / 1000);
                            },
                            span { class: "console-copy",
                                span { class: "console-name", "{candidate.name()}" }
                                span { class: "console-meta", "{candidate.summary()}" }
                            }
                        }
                    }
                }
                div { class: "field",
                    label { class: "field-label", r#for: "psn-bitrate", "Max bitrate: {bitrate} Mbit/s" }
                    input {
                        id: "psn-bitrate",
                        r#type: "range",
                        min: "2",
                        max: "50",
                        value: "{bitrate}",
                        style: "--range: {bitrate_percent:.0}%;",
                        oninput: move |event| {
                            if let Ok(value) = event.value().parse::<u32>() {
                                bitrate.set(value);
                            }
                        },
                    }
                }
                label { class: "toggle",
                    input {
                        r#type: "checkbox",
                        checked: hdr(),
                        onchange: move |_| hdr.set(!hdr()),
                    }
                    span { "HDR (if the console and display support it)" }
                }
                div { class: "actions",
                    button {
                        class: "secondary",
                        onclick: move |_| step.set(2),
                        "Back"
                    }
                    button {
                        class: "primary",
                        onclick: move |_| step.set(4),
                        "Continue"
                    }
                    button {
                        class: "ghost",
                        onclick: move |_| on_cancel.call(()),
                        "Cancel"
                    }
                }
            } else {
                h2 { "Ready to play" }
                if let Some(console) = selected() {
                    div { class: "review",
                        div {
                            p { class: "field-label", "Console" }
                            p { class: "toggle-title", "{console.name}" }
                            p { class: "toggle-subtitle",
                                if console.psn {
                                    "PSN · {console.duid}"
                                } else {
                                    "{console.host}"
                                }
                            }
                        }
                    }
                } else {
                    p { class: "error-text", role: "alert", "Select a console first." }
                }
                p { class: "toggle-subtitle", "{quality_line}" }
                p { class: "note", aria_live: "polite", "{psn_note}" }
                div { class: "actions",

                    button {
                        class: "primary",
                        onclick: move |_| {
                            let Some(console) = selected() else {
                                error.set("Select a console first.".to_string());
                                return;
                            };
                            let mut quality = QualityPreset::ALL[preset()].settings();
                            quality.hdr = quality.hdr && hdr();
                            quality.bitrate_kbps = bitrate() * 1000;
                            on_save.call(OnboardingResult { console, quality });
                        },
                        "Save console"
                    }
                    button {
                        class: "secondary",
                        onclick: move |_| step.set(3),
                        "Back"
                    }
                }
            }
            if !error().is_empty() {
                p { class: "error-text", role: "alert", "{error}" }
            }
        }
    }
}

#[component]
fn PsnPage(
    status: Signal<reflet_session::psn::PsnStatus>,
    on_use: EventHandler<ConsoleEntry>,
) -> Element {
    let mut status = status;
    let mut summary = use_signal(|| None::<reflet_session::psn::PsnSummary>);
    let mut code = use_signal(String::new);
    let mut note = use_signal(|| {
        String::from(
            "Sign in with PlayStation Network to list the consoles linked to your account. Your credentials stay with Sony.",
        )
    });
    let mut busy = use_signal(|| false);
    let current = status();
    let connected = current.connected;
    let account = current.account_id.clone();
    let online_id = current.online_id.clone();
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
                            if !online_id.is_empty() {
                                "Signed in as {online_id}."
                            } else {
                                "Signed in as {account}."
                            }
                        } else {
                            "Connect your PSN account to discover your console."
                        }
                    }
                }
            }
            div { class: "hairline" }
            div { class: "actions",
                if connected {
                    button {
                        class: "primary",
                        disabled: busy(),
                        onclick: move |_| refresh_psn_session(status, summary, note, busy),
                        if busy() { "Working…" } else { "Refresh consoles" }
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
                } else {
                    button {
                        class: "primary",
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
                }
            }
            if !connected {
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
                        "Paste the redirect URL or the authorization code shown by PlayStation."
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
                        button {
                            class: "secondary",
                            disabled: !console.remote_play_enabled,
                            onclick: {
                                let name = console.name.clone();
                                let duid = console.duid.clone();
                                let enabled = console.remote_play_enabled;
                                move |_| on_use.call(ConsoleEntry {
                                    name: name.clone(),
                                    duid: duid.clone(),
                                    paired: enabled,
                                    psn: true,
                                    host: String::new(),
                                })
                            },
                            "Use on Home"
                        }
                    }
                }
            }
            p { class: "note", aria_live: "polite", "{note}" }
        }
        p { class: "note",
            "Select a console to use it on Home. Play starts Remote Play for this console."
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
    if console.psn {
        let tail = console
            .duid
            .get(console.duid.len().saturating_sub(8)..)
            .unwrap_or(&console.duid);
        format!("PlayStation Network · {tail}")
    } else {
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
}

fn console_address(console: &ConsoleEntry) -> String {
    if console.psn {
        "PlayStation Network".to_string()
    } else if console.host.trim().is_empty() {
        "No address".to_string()
    } else {
        console.host.clone()
    }
}

#[component]
fn PsnLogo() -> Element {
    rsx! {
        svg {
            class: "psn-logo",
            view_box: "0 0 24 24",
            fill: "currentColor",
            path {
                d: "M8.985 2.596v17.548l3.915 1.261V6.688c0-.69.304-1.151.794-.991.636.181.76.814.76 1.505v5.876c2.441 1.193 4.362-.002 4.362-3.153 0-3.237-1.126-4.675-4.438-5.827-1.307-.448-3.728-1.186-5.39-1.502zm4.656 16.242l6.296-2.275c.715-.258.826-.625.246-.818-.586-.192-1.637-.139-2.357.123l-4.185 1.5V14.98l.24-.085s1.201-.42 2.913-.615c1.696-.18 3.792.03 5.437.661 1.848.601 2.04 1.472 1.576 2.072s-1.622 1.036-1.622 1.036l-8.544 3.107V18.84zM1.807 18.6c-1.9-.545-2.214-1.668-1.352-2.32.801-.586 2.16-1.052 2.16-1.052l5.615-2.013v2.313L4.205 17c-.705.271-.825.632-.239.826.586.195 1.637.15 2.343-.12L8.247 17v2.074c-.12.03-.256.044-.39.073-1.939.331-3.996.196-6.15-.038z"
            }
        }
    }
}

fn pairing_is_active(progress: &Option<PairingProgress>) -> bool {
    matches!(
        progress,
        Some(PairingProgress::Attempt { .. }) | Some(PairingProgress::Stage(_))
    )
}

fn pairing_stage_label(stage: &PairingStage) -> &'static str {
    match stage {
        PairingStage::Preparing => "preparing",
        PairingStage::SessionCreated => "session ready",
        PairingStage::WebSocketConnected => "connected",
        PairingStage::CommandSent => "starting Remote Play",
        PairingStage::WaitingForConsole => "waiting for your PS5",
        PairingStage::ConsoleJoined => "your PS5 joined",
        PairingStage::CustomData1 => "finishing the connection",
        PairingStage::ControlReady => "connection ready",
        PairingStage::Registering => "registering your console",
        PairingStage::Saving => "saving",
    }
}

fn pairing_label(progress: &PairingProgress) -> String {
    match progress {
        PairingProgress::Attempt { current, total } => {
            if *current == 0 {
                "Pairing…".to_string()
            } else {
                format!("Pairing attempt {current}/{total}…")
            }
        }
        PairingProgress::Stage(stage) => format!("Pairing: {}…", pairing_stage_label(stage)),
        PairingProgress::Failed(error) => format!("Pairing failed: {}", friendly_error(error)),
        PairingProgress::Succeeded => "Console paired.".to_string(),
    }
}

fn friendly_error(error: &str) -> String {
    let lower = error.to_ascii_lowercase();
    if lower.contains("did not join") {
        "the PS5 did not join the session. Power-cycle the PS5 and try again.".to_string()
    } else if lower.contains("rudp") || lower.contains("ctrl") || lower.contains("customdata") {
        "the console stopped responding. Power-cycle the PS5 and try again.".to_string()
    } else if lower.contains("connection refused") || lower.contains("9295") {
        "the console refused the connection. Check that it is powered on and selected.".to_string()
    } else if lower.contains("timed out") {
        "the console did not respond. Check the connection and try again.".to_string()
    } else if lower.contains("http 403") {
        "PlayStation Network refused the session. Sign in again.".to_string()
    } else if lower.contains("no console") {
        "no console is selected. Choose one on Home.".to_string()
    } else {
        error.to_string()
    }
}

fn session_progress(path: &std::path::Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    for line in lines.iter().rev() {
        if line.contains("first video packet") || line.contains("stream: decoded") {
            return Some("Streaming.".to_string());
        }
        if line.contains("psn-connect: connected")
            || line.contains("console: connected")
            || line.contains("STREAMINFO")
        {
            return Some("Connected. Starting the video stream…".to_string());
        }
        if line.contains("controller connection") {
            return Some("Starting the video stream…".to_string());
        }
        if line.contains("remote play command") {
            return Some("Starting Remote Play…".to_string());
        }
        if line.contains("client present") || line.contains("self join") {
            return Some("Connecting to your PS5…".to_string());
        }
        if line.starts_with("psn-connect:") || line.starts_with("console:") {
            return Some("Connecting…".to_string());
        }
    }
    None
}

fn session_error(path: &std::path::Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    text.lines()
        .rev()
        .map(str::trim)
        .find(|line| {
            !line.is_empty()
                && (line.contains("did not join")
                    || line.contains("failed")
                    || line.contains("error")
                    || line.contains("refused")
                    || line.contains("unavailable")
                    || line.contains("timed out")
                    || line.contains("panicked")
                    || line.contains("HTTP 403"))
        })
        .map(friendly_error)
}

fn now_epoch() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

fn launch_settings(settings: &UiSettings) -> LaunchSettings {
    LaunchSettings {
        width: settings.quality.width,
        height: settings.quality.height,
        fps: settings.quality.fps,
        bitrate_kbps: settings.quality.bitrate_kbps,
        hdr: settings.quality.hdr,
        volume: settings.volume,
        muted: settings.muted,
    }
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
    let launch = launch_settings(&snapshot);
    let selected = snapshot.consoles.get(snapshot.selected);
    let psn_duid = selected
        .filter(|console| console.psn && !console.duid.is_empty())
        .map(|console| console.duid.clone());
    let launched = match &psn_duid {
        Some(duid) => StreamProcess::launch_psn(launch, duid),
        None => StreamProcess::launch(launch),
    };
    match launched {
        Ok(stream) => {
            let host = selected
                .map(|console| {
                    if console.psn {
                        console.name.clone()
                    } else {
                        console.host.clone()
                    }
                })
                .unwrap_or_default();
            settings.write().last_session = Some(LastSession {
                host,
                at_epoch: now_epoch(),
            });
            process.set(Some(stream));
            note.set(
                if psn_duid.is_some() {
                    "PSN Remote Play session starting in the native window. Progress is in Settings → Diagnostics."
                } else {
                    "Local session starting in the native window. If the console closes it, the reason is in Settings → Diagnostics."
                }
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

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    struct TempLog {
        path: PathBuf,
    }

    impl TempLog {
        fn new(name: &str, text: &str) -> Self {
            let directory =
                std::env::temp_dir().join(format!("reflet-ui-tests-{}-{name}", std::process::id()));
            std::fs::create_dir_all(&directory).expect("temp dir");
            let path = directory.join("session.log");
            std::fs::write(&path, text).expect("write log");
            Self { path }
        }

        fn write(&self, text: &str) {
            std::fs::write(&self.path, text).expect("write log");
        }
    }

    impl Drop for TempLog {
        fn drop(&mut self) {
            if let Some(parent) = self.path.parent() {
                let _ = std::fs::remove_dir_all(parent);
            }
        }
    }

    #[test]
    fn session_progress_tracks_handshake_and_streaming_stages() {
        let log = TempLog::new("progress", "");
        let cases = [
            (
                "psn: self join candidate duid=x\n",
                "Connecting to your PS5…",
            ),
            ("console: Takion handshake\n", "Connecting…"),
            (
                "console: remote play command HTTP 202\n",
                "Starting Remote Play…",
            ),
            (
                "console: controller connection\n",
                "Starting the video stream…",
            ),
            (
                "console: connected\n",
                "Connected. Starting the video stream…",
            ),
            (
                "psn-connect: connected\n",
                "Connected. Starting the video stream…",
            ),
            (
                "stream: first video packet frame=1 unit=0/55 fec=1\n",
                "Streaming.",
            ),
            (
                "stream: decoded 64x64 frame=0 key=true mean=128\n",
                "Streaming.",
            ),
        ];
        for (text, expected) in cases {
            log.write(text);
            assert_eq!(
                session_progress(&log.path).as_deref(),
                Some(expected),
                "log: {text}"
            );
        }
        log.write("");
        assert!(session_progress(&log.path).is_none());
        assert!(session_progress(std::path::Path::new("missing-reflet-log")).is_none());
    }

    #[test]
    fn session_error_reports_friendly_failures() {
        let log = TempLog::new("errors", "");
        let cases = [
            (
                "psn: join attempt 1/3 failed: the console did not join the session\n",
                "Power-cycle",
            ),
            (
                "console: session init returned HTTP 403 (denied)\n",
                "PlayStation Network refused",
            ),
            (
                "console: video decode failed: Backend(\"bad\")\n",
                "video decode failed",
            ),
            (
                "console: audio output unavailable: Device(\"u8\")\n",
                "audio output unavailable",
            ),
            ("console: request timed out\n", "did not respond"),
        ];
        for (text, needle) in cases {
            log.write(text);
            let error = session_error(&log.path).expect("error");
            assert!(error.contains(needle), "error {error:?} lacks {needle:?}");
        }
        assert!(session_error(std::path::Path::new("missing-reflet-log")).is_none());
    }

    #[test]
    fn launch_settings_copy_quality_and_audio_values() {
        let mut settings = UiSettings::default();
        settings.quality.width = 1280;
        settings.quality.height = 720;
        settings.quality.fps = 30;
        settings.quality.bitrate_kbps = 15_000;
        settings.quality.hdr = true;
        settings.volume = 42;
        settings.muted = true;
        assert_eq!(
            launch_settings(&settings),
            LaunchSettings {
                width: 1280,
                height: 720,
                fps: 30,
                bitrate_kbps: 15_000,
                hdr: true,
                volume: 42,
                muted: true,
            }
        );
    }
}
