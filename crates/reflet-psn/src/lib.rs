//! PlayStation Network OAuth and console list for Remote Play.
//!
//! The stored refresh token belongs to the user and is never embedded in this
//! crate or printed in logs. Tokens stay in memory except for the local store
//! owned by the application layer.

pub mod holepunch;
pub mod psn_session;
pub mod regist;
pub mod remote_play;
pub mod rudp;
pub mod udp;
pub mod websocket;

use std::fmt;

use reflet_core::crypto::base64_encode;
use serde_json::Value;

/// Remote Play OAuth redirect.
pub const RP_REDIRECT: &str = "https://remoteplay.dl.playstation.net/remoteplay/redirect";
/// Remote Play OAuth token endpoint.
pub const RP_TOKEN_URL: &str = "https://auth.api.sonyentertainmentnetwork.com/2.0/oauth/token";
/// Remote Play authorize endpoint.
pub const RP_AUTHORIZE_URL: &str =
    "https://auth.api.sonyentertainmentnetwork.com/2.0/oauth/authorize";
/// Remote Play client id.
pub const RP_CLIENT_ID: &str = "ba495a24-818c-472b-b12d-ff231c1b5745";
/// Remote Play client basic credentials (protocol constants, not a user token).
const RP_BASIC_AUTH: &str =
    "YmE0OTVhMjQtODE4Yy00NzJiLWIxMmQtZmYyMzFjMWI1NzQ1Om12YWlaa1JzQXNJMUlCa1k=";
/// Scopes required by the holepunch and remote-play session.
pub const HOLEPUNCH_SCOPE: &str = "psn:clientapp referenceDataService:countryConfig.read \
pushNotification:webSocket.desktop.connect sessionManager:remotePlaySession.system.update";
const CLIENTS_URL: &str = "https://web.np.playstation.com/api/cloudAssistedNavigation/v2/users/me/clients?platform=PS5&includeFields=device&limit=10&offset=0";

/// One console returned by PSN.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PsnConsole {
    /// Device unique id.
    pub duid: String,
    /// Display name.
    pub name: String,
    /// Whether the console advertises Remote Play.
    pub remote_play_enabled: bool,
}

/// Authenticated PSN session.
#[derive(Clone)]
pub struct PsnSession {
    /// Bearer token, in memory only.
    pub access_token: String,
    /// Refresh token to persist locally.
    pub refresh_token: String,
    /// Decimal account id.
    pub account_id_decimal: String,
    /// Base64 wire form of the account id.
    pub account_id_base64: String,
    /// Public PSN online id.
    pub online_id: String,
    /// PSN profile avatar URL.
    pub avatar_url: String,
    /// Account consoles.
    pub consoles: Vec<PsnConsole>,
}

impl fmt::Debug for PsnSession {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PsnSession")
            .field("access_token", &"<redacted>")
            .field("refresh_token", &"<redacted>")
            .field("account_id_decimal", &self.account_id_decimal)
            .field("online_id", &self.online_id)
            .field("avatar_url", &self.avatar_url)
            .field("consoles", &self.consoles)
            .finish()
    }
}

/// Public PSN profile facts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PsnProfile {
    /// Public PSN online id.
    pub online_id: String,
    /// Profile avatar URL.
    pub avatar_url: String,
}

/// PSN failures.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PsnError {
    /// Transport failure.
    Network(String),
    /// HTTP failure with a short detail.
    Http {
        /// Status code.
        status: u16,
        /// Short response detail.
        detail: String,
    },
    /// Unexpected response.
    Protocol(String),
}

impl fmt::Display for PsnError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Network(message) => write!(formatter, "PSN network error: {message}"),
            Self::Http { status, detail } => {
                write!(formatter, "PSN HTTP {status}: {detail}")
            }
            Self::Protocol(message) => write!(formatter, "PSN protocol error: {message}"),
        }
    }
}

impl std::error::Error for PsnError {}

fn percent_encode(value: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        let allowed = byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~');
        if allowed {
            out.push(byte as char);
        } else {
            out.push('%');
            out.push(HEX[(byte >> 4) as usize] as char);
            out.push(HEX[(byte & 0x0f) as usize] as char);
        }
    }
    out
}

/// Builds the browser authorize URL for the Remote Play client.
pub fn authorize_url(client_duid: &str) -> String {
    format!(
        "{RP_AUTHORIZE_URL}?service_entity=urn:service-entity:psn&response_type=code&client_id={RP_CLIENT_ID}&redirect_uri={}&scope={}&duid={}&request_locale=en_US&ui=pr&service_logo=ps&layout_type=popup&smcid=remoteplay&prompt=always&PlatformPrivacyWs1=minimal&",
        percent_encode(RP_REDIRECT),
        percent_encode(HOLEPUNCH_SCOPE),
        percent_encode(client_duid),
    )
}

/// Extracts the authorization code from a redirect URL, a full URL, or a raw code.
pub fn extract_code(input: &str) -> Option<String> {
    let text = input.trim();
    if text.is_empty() {
        return None;
    }
    if let Some(position) = text.find("code=") {
        let rest = &text[position + 5..];
        let end = rest.find(['&', '#', ' ']).unwrap_or(rest.len());
        let code = &rest[..end];
        if !code.is_empty() {
            return Some(code.to_string());
        }
    }
    let valid = text
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'));
    (valid && text.len() >= 8).then(|| text.to_string())
}

fn snippet(body: &str) -> String {
    let text = body.trim();
    if text.len() > 200 {
        format!("{}…", &text[..200])
    } else {
        text.to_string()
    }
}

fn post_form(
    url: &str,
    basic: &str,
    form: &str,
    user_agent: Option<&str>,
) -> Result<(u16, String), PsnError> {
    let mut request = ureq::post(url)
        .set("Authorization", &format!("Basic {basic}"))
        .set("Content-Type", "application/x-www-form-urlencoded");
    if let Some(agent) = user_agent {
        request = request.set("User-Agent", agent);
    }
    match request.send_string(form) {
        Ok(response) => {
            let status = response.status();
            let body = response
                .into_string()
                .map_err(|error| PsnError::Network(error.to_string()))?;
            Ok((status, body))
        }
        Err(ureq::Error::Status(status, response)) => {
            Ok((status, response.into_string().unwrap_or_default()))
        }
        Err(ureq::Error::Transport(error)) => Err(PsnError::Network(error.to_string())),
    }
}

fn get(url: &str, authorization: &str, extra: &[(&str, &str)]) -> Result<(u16, String), PsnError> {
    let mut request = ureq::get(url).set("Authorization", authorization);
    for (name, value) in extra {
        request = request.set(name, value);
    }
    match request.call() {
        Ok(response) => {
            let status = response.status();
            let body = response
                .into_string()
                .map_err(|error| PsnError::Network(error.to_string()))?;
            Ok((status, body))
        }
        Err(ureq::Error::Status(status, response)) => {
            Ok((status, response.into_string().unwrap_or_default()))
        }
        Err(ureq::Error::Transport(error)) => Err(PsnError::Network(error.to_string())),
    }
}

fn token_request(form: &str) -> Result<(String, String), PsnError> {
    let (status, body) = post_form(RP_TOKEN_URL, RP_BASIC_AUTH, form, None)?;
    if status != 200 {
        return Err(PsnError::Http {
            status,
            detail: snippet(&body),
        });
    }
    let json: Value = serde_json::from_str(&body)
        .map_err(|error| PsnError::Protocol(format!("token response is not JSON: {error}")))?;
    let access = json
        .get("access_token")
        .and_then(Value::as_str)
        .ok_or_else(|| PsnError::Protocol("token response has no access_token".into()))?
        .to_string();
    let refresh = json
        .get("refresh_token")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    Ok((access, refresh))
}

fn account_id(access_token: &str) -> Result<(String, String), PsnError> {
    let url = format!("{RP_TOKEN_URL}/{access_token}");
    let (status, body) = get(
        &url,
        &format!("Basic {RP_BASIC_AUTH}"),
        &[("Accept", "application/json")],
    )
    .map_err(|_| PsnError::Network("account request failed".into()))?;
    if status != 200 {
        return Err(PsnError::Http {
            status,
            detail: snippet(&body),
        });
    }
    let json: Value = serde_json::from_str(&body)
        .map_err(|error| PsnError::Protocol(format!("account response is not JSON: {error}")))?;
    let user_id = json
        .get("user_id")
        .and_then(|value| {
            value
                .as_str()
                .map(str::to_string)
                .or_else(|| value.as_u64().map(|value| value.to_string()))
        })
        .ok_or_else(|| PsnError::Protocol("account response has no user_id".into()))?;
    let base64 = account_id_base64(&user_id)
        .ok_or_else(|| PsnError::Protocol("account id is not a decimal number".into()))?;
    Ok((user_id, base64))
}

fn account_id_base64(decimal: &str) -> Option<String> {
    let value: u64 = decimal.parse().ok()?;
    Some(base64_encode(&value.to_le_bytes()))
}

fn fetch_profile(access_token: &str, account_id_base64: &str) -> Result<PsnProfile, PsnError> {
    let extra = [
        ("User-Agent", "RpNetHttpUtilImpl"),
        ("Accept", "application/json"),
    ];
    let urls = [
        "https://us-prof.np.community.playstation.net/userProfile/v1/users/me/profile2?fields=onlineId,avatarUrls".to_string(),
        format!(
            "https://us-prof.np.community.playstation.net/userProfile/v1/users/{}/profile2?fields=onlineId,avatarUrls",
            percent_encode(account_id_base64)
        ),
    ];
    let mut last_error = None;
    for url in urls {
        match get(&url, &format!("Bearer {access_token}"), &extra) {
            Ok((200, body)) => return parse_profile(&body),
            Ok((status, body)) => {
                last_error = Some(PsnError::Http {
                    status,
                    detail: snippet(&body),
                });
            }
            Err(error) => last_error = Some(error),
        }
    }
    Err(last_error.unwrap_or_else(|| PsnError::Protocol("profile request failed".into())))
}

fn parse_profile(body: &str) -> Result<PsnProfile, PsnError> {
    let json: Value = serde_json::from_str(body)
        .map_err(|error| PsnError::Protocol(format!("profile is not JSON: {error}")))?;
    let profile = json.get("profile").unwrap_or(&json);
    let online_id = profile
        .get("onlineId")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let avatar_url = profile
        .get("avatarUrls")
        .and_then(Value::as_array)
        .map(|urls| {
            urls.iter()
                .find(|entry| entry.get("size").and_then(Value::as_str) == Some("l"))
                .or_else(|| urls.last())
                .and_then(|entry| entry.get("avatarUrl"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        })
        .unwrap_or_default();
    let avatar_url = if let Some(rest) = avatar_url.strip_prefix("http://") {
        format!("https://{rest}")
    } else {
        avatar_url
    };
    Ok(PsnProfile {
        online_id,
        avatar_url,
    })
}

fn list_consoles(
    access_token: &str,
    accept_language: Option<&str>,
) -> Result<Vec<PsnConsole>, PsnError> {
    let mut extra = vec![("User-Agent", "RpNetHttpUtilImpl")];
    if let Some(language) = accept_language {
        extra.push(("Accept-Language", language));
    }
    let (status, body) = get(CLIENTS_URL, &format!("Bearer {access_token}"), &extra)?;
    if status != 200 {
        return Err(PsnError::Http {
            status,
            detail: snippet(&body),
        });
    }
    parse_consoles(&body)
}

fn parse_consoles(body: &str) -> Result<Vec<PsnConsole>, PsnError> {
    let json: Value = serde_json::from_str(body)
        .map_err(|error| PsnError::Protocol(format!("console list is not JSON: {error}")))?;
    let clients = json
        .get("clients")
        .and_then(Value::as_array)
        .ok_or_else(|| PsnError::Protocol("console list has no clients".into()))?;
    let mut consoles = Vec::new();
    for client in clients {
        let duid = client
            .get("duid")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let device = client.get("device");
        let name = device
            .and_then(|device| device.get("name"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let mut remote_play_enabled = false;
        if let Some(features) = device
            .and_then(|device| device.get("enabledFeatures"))
            .and_then(Value::as_array)
        {
            for feature in features {
                let name = feature.as_str().or_else(|| {
                    feature
                        .get("feature")
                        .and_then(Value::as_str)
                        .or_else(|| feature.get("name").and_then(Value::as_str))
                });
                if name == Some("remotePlay") {
                    remote_play_enabled = true;
                }
            }
        }
        if !duid.is_empty() || !name.is_empty() {
            consoles.push(PsnConsole {
                duid,
                name,
                remote_play_enabled,
            });
        }
    }
    Ok(consoles)
}

fn build_session(access_token: String, refresh_token: String) -> Result<PsnSession, PsnError> {
    let (account_id_decimal, account_id_base64) = account_id(&access_token)?;
    let profile = fetch_profile(&access_token, &account_id_base64).unwrap_or_else(|error| {
        eprintln!("psn: profile unavailable: {error}");
        PsnProfile::default()
    });
    let consoles = list_consoles(&access_token, Some("jp"))?;
    Ok(PsnSession {
        access_token,
        refresh_token,
        account_id_decimal,
        account_id_base64,
        online_id: profile.online_id,
        avatar_url: profile.avatar_url,
        consoles,
    })
}

/// Restores a session from a stored refresh token.
pub fn refresh(refresh_token: &str) -> Result<PsnSession, PsnError> {
    if refresh_token.is_empty() {
        return Err(PsnError::Protocol("empty refresh token".into()));
    }
    let form = format!(
        "grant_type=refresh_token&refresh_token={}&scope={}&redirect_uri={}",
        percent_encode(refresh_token),
        percent_encode(HOLEPUNCH_SCOPE),
        percent_encode(RP_REDIRECT),
    );
    let (access, rotated) = token_request(&form)?;
    let refresh = if rotated.is_empty() {
        refresh_token.to_string()
    } else {
        rotated
    };
    build_session(access, refresh)
}

/// Exchanges an authorization code for a session.
pub fn login_code(code: &str) -> Result<PsnSession, PsnError> {
    if code.is_empty() {
        return Err(PsnError::Protocol("empty authorization code".into()));
    }
    let form = format!(
        "grant_type=authorization_code&code={}&scope={}&redirect_uri={}",
        percent_encode(code),
        percent_encode(HOLEPUNCH_SCOPE),
        percent_encode(RP_REDIRECT),
    );
    let (access, refresh) = token_request(&form)?;
    build_session(access, refresh)
}

#[cfg(test)]
mod tests {
    use super::*;
    use reflet_core::crypto::base64_decode;

    #[test]
    fn authorize_url_has_the_remote_play_client() {
        let url = authorize_url("abc123");
        assert!(url.contains(RP_CLIENT_ID));
        assert!(url.contains("remoteplay.dl.playstation.net"));
        assert!(url.contains("sessionManager%3AremotePlaySession.system.update"));
        assert!(url.contains("duid=abc123"));
    }

    #[test]
    fn extracts_codes_from_urls_and_raw_values() {
        assert_eq!(
            extract_code(
                "https://remoteplay.dl.playstation.net/remoteplay/redirect?code=abc-123_XYZ"
            )
            .as_deref(),
            Some("abc-123_XYZ")
        );
        assert_eq!(extract_code("abc-123_XYZ").as_deref(), Some("abc-123_XYZ"));
        assert_eq!(extract_code(""), None);
    }

    #[test]
    fn account_id_wire_form_is_little_endian() {
        let encoded = account_id_base64("1234567890").expect("account");
        let raw = base64_decode(&encoded);
        assert_eq!(raw, 1_234_567_890_u64.to_le_bytes());
    }

    #[test]
    fn parses_console_list() {
        let body = r#"{"clients":[
            {"duid":"ABC","device":{"name":"PS5-379","enabledFeatures":["remotePlay"]}},
            {"duid":"DEF","device":{"name":"Other","enabledFeatures":[{"feature":"remotePlay"}]}},
            {"device":{"name":"No id"}}
        ]}"#;
        let consoles = parse_consoles(body).expect("parse");
        assert_eq!(consoles.len(), 3);
        assert_eq!(consoles[0].duid, "ABC");
        assert_eq!(consoles[0].name, "PS5-379");
        assert!(consoles[0].remote_play_enabled);
        assert!(consoles[1].remote_play_enabled);
    }
}
