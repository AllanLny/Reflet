//! PSN account session storage and application wrappers.
//!
//! The refresh token is read from the local store (or the legacy configuration
//! for an explicit test) and is never compiled into the binary or logged.

use std::fs;
use std::path::{Path, PathBuf};

use reflet_psn::{PsnConsole, PsnError, PsnSession};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct StoredPsn {
    refresh_token: String,
    account_id_decimal: String,
    account_id_base64: String,
    client_duid: String,
}

/// Saved PSN session summary.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PsnStatus {
    /// Whether a refresh token is stored.
    pub connected: bool,
    /// Decimal account id.
    pub account_id: String,
}

/// Live PSN account summary returned to the UI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PsnSummary {
    /// Decimal account id.
    pub account_id: String,
    /// Account consoles.
    pub consoles: Vec<PsnConsole>,
}

fn store_path() -> Option<PathBuf> {
    crate::paths::data_dir().map(|directory| directory.join("psn.json"))
}

fn load_from(path: &Path) -> Option<StoredPsn> {
    let text = fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

fn save_to(path: &Path, store: &StoredPsn) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
    }
    let json = serde_json::to_string_pretty(store)
        .map_err(|error| format!("cannot serialize PSN session: {error}"))?;
    let temporary = path.with_extension("json.tmp");
    fs::write(&temporary, json)
        .map_err(|error| format!("cannot write {}: {error}", temporary.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&temporary, fs::Permissions::from_mode(0o600));
    }
    fs::rename(&temporary, path)
        .map_err(|error| format!("cannot replace {}: {error}", path.display()))
}

fn persist(session: &PsnSession) -> Result<(), String> {
    let path = store_path().ok_or_else(|| "no application data directory".to_string())?;
    let previous = load_from(&path).unwrap_or_default();
    let store = StoredPsn {
        refresh_token: session.refresh_token.clone(),
        account_id_decimal: session.account_id_decimal.clone(),
        account_id_base64: session.account_id_base64.clone(),
        client_duid: if previous.client_duid.is_empty() {
            legacy_client_duid().unwrap_or_else(generate_client_duid)
        } else {
            previous.client_duid
        },
    };
    save_to(&path, &store)
}

fn generate_client_duid() -> String {
    let mut bytes = [0_u8; 16];
    let _ = getrandom::fill(&mut bytes);
    let mut duid = String::from("0000000700410080");
    for byte in bytes {
        duid.push_str(&format!("{byte:02x}"));
    }
    duid
}

fn legacy_client_duid() -> Option<String> {
    crate::console::legacy_config_value("client_duid").filter(|value| !value.is_empty())
}

fn client_duid() -> String {
    store_path()
        .and_then(|path| load_from(&path))
        .map(|store| store.client_duid)
        .filter(|value| !value.is_empty())
        .or_else(legacy_client_duid)
        .unwrap_or_else(generate_client_duid)
}

/// Current saved connection state.
pub fn status() -> PsnStatus {
    let stored = store_path().and_then(|path| load_from(&path));
    match stored {
        Some(store) if !store.refresh_token.is_empty() => PsnStatus {
            connected: true,
            account_id: store.account_id_decimal,
        },
        _ => PsnStatus::default(),
    }
}

/// Stores the generated client DUID before opening the authorize page.
pub fn prepare_login() -> Result<(), String> {
    let path = store_path().ok_or_else(|| "no application data directory".to_string())?;
    if load_from(&path).is_some() {
        return Ok(());
    }
    save_to(
        &path,
        &StoredPsn {
            client_duid: legacy_client_duid().unwrap_or_else(generate_client_duid),
            ..StoredPsn::default()
        },
    )
}

/// Remote Play authorize URL for the login page.
pub fn authorize_url() -> String {
    reflet_psn::authorize_url(&client_duid())
}

/// Opens the PSN sign-in page in the system browser.
pub fn open_authorize_url() -> Result<(), String> {
    prepare_login()?;
    crate::paths::open_url(&authorize_url())
}

fn summary(session: &PsnSession) -> PsnSummary {
    PsnSummary {
        account_id: session.account_id_decimal.clone(),
        consoles: session.consoles.clone(),
    }
}

fn map_error(error: PsnError) -> String {
    error.to_string()
}

/// Exchanges the pasted redirect code for a session and stores the refresh token.
pub fn login_code(input: &str) -> Result<PsnSummary, String> {
    let code = reflet_psn::extract_code(input)
        .ok_or_else(|| "no authorization code in the pasted value".to_string())?;
    let session = reflet_psn::login_code(&code).map_err(map_error)?;
    persist(&session)?;
    Ok(summary(&session))
}

/// Refreshes the stored session and returns the console list.
pub fn refresh_saved() -> Result<PsnSummary, String> {
    let path = store_path().ok_or_else(|| "no application data directory".to_string())?;
    let store = load_from(&path).ok_or_else(|| "no saved PSN session".to_string())?;
    if store.refresh_token.is_empty() {
        return Err("no saved PSN session".to_string());
    }
    let session = reflet_psn::refresh(&store.refresh_token).map_err(map_error)?;
    persist(&session)?;
    Ok(summary(&session))
}

/// Uses the legacy configuration's refresh token for a live test.
///
/// When Sony rotates the refresh token, both the local store and the legacy
/// configuration are updated (the latter with a `.bak` backup) so the existing
/// client keeps working.
pub fn refresh_from_legacy() -> Result<PsnSummary, String> {
    let token = crate::console::legacy_config_value("psn_refresh_token")
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "no psn_refresh_token in the legacy configuration".to_string())?;
    let session = reflet_psn::refresh(&token).map_err(map_error)?;
    persist(&session)?;
    if session.refresh_token != token {
        crate::console::update_legacy_config_value("psn_refresh_token", &session.refresh_token)?;
    }
    Ok(summary(&session))
}

/// Removes the saved PSN session.
pub fn clear() -> Result<(), String> {
    if let Some(path) = store_path() {
        if path.exists() {
            fs::remove_file(&path)
                .map_err(|error| format!("cannot remove {}: {error}", path.display()))?;
        }
    }
    Ok(())
}
