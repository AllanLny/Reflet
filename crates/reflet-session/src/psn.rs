//! PSN account session storage and application wrappers.
//!
//! The refresh token is read from the local store and is never compiled into
//! the binary or logged.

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
    psn_session_id: String,
    online_id: String,
    avatar_url: String,
}

/// Saved PSN session summary.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PsnStatus {
    /// Whether a refresh token is stored.
    pub connected: bool,
    /// Decimal account id.
    pub account_id: String,
    /// Public PSN online id.
    pub online_id: String,
    /// PSN profile avatar URL.
    pub avatar_url: String,
}

/// Live PSN account summary returned to the UI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PsnSummary {
    /// Decimal account id.
    pub account_id: String,
    /// Public PSN online id.
    pub online_id: String,
    /// PSN profile avatar URL.
    pub avatar_url: String,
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
            generate_client_duid()
        } else {
            previous.client_duid
        },
        psn_session_id: previous.psn_session_id,
        online_id: session.online_id.clone(),
        avatar_url: session.avatar_url.clone(),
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

fn client_duid() -> String {
    store_path()
        .and_then(|path| load_from(&path))
        .map(|store| store.client_duid)
        .filter(|value| !value.is_empty())
        .unwrap_or_else(generate_client_duid)
}

/// Current saved connection state.
pub fn status() -> PsnStatus {
    let stored = store_path().and_then(|path| load_from(&path));
    match stored {
        Some(store) if !store.refresh_token.is_empty() => PsnStatus {
            connected: true,
            account_id: store.account_id_decimal,
            online_id: store.online_id,
            avatar_url: store.avatar_url,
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
            client_duid: generate_client_duid(),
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
        online_id: session.online_id.clone(),
        avatar_url: session.avatar_url.clone(),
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

/// Credentials kept in memory for the PSN stream process.
pub struct PsnCredentials {
    /// Live PSN session (access token in memory only).
    pub session: PsnSession,
    /// Client device unique id used for the WebSocket join.
    pub client_duid: String,
}

/// Refreshes the saved session and keeps the access token for a PSN stream.
pub fn refresh_credentials() -> Result<PsnCredentials, String> {
    let path = store_path().ok_or_else(|| "no application data directory".to_string())?;
    let stored = load_from(&path).unwrap_or_default();
    let token = stored.refresh_token.clone();
    if token.is_empty() {
        return Err("no saved PSN session".to_string());
    }
    let session = reflet_psn::refresh(&token).map_err(map_error)?;
    persist(&session)?;
    let client_duid = if stored.client_duid.is_empty() {
        generate_client_duid()
    } else {
        stored.client_duid
    };
    Ok(PsnCredentials {
        session,
        client_duid,
    })
}

/// Takes the PSN session id saved by the previous pairing/stream, if any.
pub fn take_session_id() -> Result<Option<String>, String> {
    let path = store_path().ok_or_else(|| "no application data directory".to_string())?;
    let mut store = load_from(&path).unwrap_or_default();
    let session_id = std::mem::take(&mut store.psn_session_id);
    if !session_id.is_empty() {
        save_to(&path, &store)?;
    }
    Ok((!session_id.is_empty()).then_some(session_id))
}

/// Remembers the PSN session id so a crash can clean it up on the next run.
pub fn remember_session_id(session_id: &str) -> Result<(), String> {
    let path = store_path().ok_or_else(|| "no application data directory".to_string())?;
    let mut store = load_from(&path).unwrap_or_default();
    store.psn_session_id = session_id.to_string();
    save_to(&path, &store)
}

/// Clears the remembered PSN session id after a clean finish.
pub fn clear_session_id() -> Result<(), String> {
    let path = store_path().ok_or_else(|| "no application data directory".to_string())?;
    let mut store = load_from(&path).unwrap_or_default();
    if store.psn_session_id.is_empty() {
        return Ok(());
    }
    store.psn_session_id.clear();
    save_to(&path, &store)
}

/// Persists the console registration keys for the PSN stream.
///
/// The configuration helper updates the file in place and keeps a `.bak` copy.
pub fn save_registration(
    host: &reflet_psn::regist::RegisteredHost,
    console_ip: &str,
) -> Result<(), String> {
    use reflet_core::crypto::hex_encode;
    crate::console::update_config_value("host", console_ip)?;
    crate::console::update_config_value("regist_key", &hex_encode(&host.rp_regist_key))?;
    crate::console::update_config_value("rp_key", &hex_encode(&host.rp_key))?;
    Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stores_the_psn_session_id_round_trip() {
        let path = std::env::temp_dir().join(format!(
            "reflet-psn-store-{}-{}.json",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or_default()
        ));
        let store = StoredPsn {
            refresh_token: "token".to_string(),
            psn_session_id: "session".to_string(),
            ..StoredPsn::default()
        };
        save_to(&path, &store).expect("save");
        let loaded = load_from(&path).expect("load");
        assert_eq!(loaded.psn_session_id, "session");
        let _ = std::fs::remove_file(path);
    }
}
