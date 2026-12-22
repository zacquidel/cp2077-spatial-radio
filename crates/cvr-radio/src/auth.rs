//! OAuth 2.0 Device Authorization, PKCE helpers, and resilient token refresh.
//!
//! Design invariant: a saved refresh token is only deleted when the auth server
//! positively refuses it with HTTP 401 or 403. Transient network failures,
//! timeouts, 429 rate limits, or 5xx server errors keep the saved token intact.

use crate::config::{SavedToken, TidalOAuthConfig};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

/// Current authentication state exposed to the in-game UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum AuthState {
    /// No client ID configured in `radio_tidal.json`.
    Unconfigured,
    /// Client ID present, waiting for user sign-in.
    SignedOut,
    /// Device authorization HTTP request is currently in flight.
    Connecting,
    /// Device authorization started; user should open `verification_uri` and enter `user_code`.
    AwaitingDeviceCode {
        verification_uri: String,
        user_code: String,
        expires_at_unix: u64,
    },
    /// Signed in with a valid or refreshable OAuth token.
    SignedIn {
        user_id: Option<u64>,
        country_code: String,
    },
    /// Non-fatal auth error message for display in UI.
    Error { message: String },
}

/// Response from `POST /device_authorization`.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceAuthResponse {
    pub device_code: String,
    pub user_code: String,
    pub verification_uri: String,
    #[serde(default)]
    pub verification_uri_complete: Option<String>,
    pub expires_in: u64,
    #[serde(default = "default_interval")]
    pub interval: u64,
}

fn default_interval() -> u64 {
    5
}

/// Response from `POST /token`.
#[derive(Debug, Clone, Deserialize)]
pub struct TokenResponse {
    pub access_token: String,
    #[serde(default)]
    pub refresh_token: Option<String>,
    #[serde(default = "default_bearer")]
    pub token_type: String,
    #[serde(default = "default_expires")]
    pub expires_in: u64,
    #[serde(default)]
    pub user: Option<TokenUser>,
}

fn default_bearer() -> String {
    "Bearer".to_string()
}
fn default_expires() -> u64 {
    3600
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenUser {
    #[serde(default)]
    pub user_id: Option<u64>,
    #[serde(default)]
    pub country_code: Option<String>,
}

/// Outcome of polling `/token` during device authorization.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DevicePollResult {
    Pending,
    Authorized(SavedToken),
    Expired,
    Denied(String),
}

/// Errors returned by OAuth operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthError {
    MissingClientId,
    Refused(u16, String),
    Transient(Option<u16>, String),
    Parse(String),
}

impl std::fmt::Display for AuthError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingClientId => write!(f, "tidal.client_id is empty in radio_tidal.json"),
            Self::Refused(code, msg) => write!(f, "TIDAL auth refused ({code}): {msg}"),
            Self::Transient(Some(code), msg) => write!(f, "TIDAL auth transient HTTP {code}: {msg}"),
            Self::Transient(None, msg) => write!(f, "TIDAL auth network error: {msg}"),
            Self::Parse(msg) => write!(f, "TIDAL auth response parse error: {msg}"),
        }
    }
}

impl std::error::Error for AuthError {}

/// Only HTTP 401 and 403 mean the server positively rejected the saved credential.
pub fn should_invalidate_saved_token(http_status: Option<u16>) -> bool {
    matches!(http_status, Some(401 | 403))
}

/// Compute an RFC 7636 PKCE `S256` code challenge from a code verifier.
pub fn pkce_s256_challenge(verifier: &str) -> String {
    let digest = Sha256::digest(verifier.as_bytes());
    URL_SAFE_NO_PAD.encode(digest)
}

/// Build a `ureq::Agent` with TLS properly configured on every target.
///
/// In `ureq` 2.x, enabling `native-tls` without `tls` (rustls) requires
/// explicitly passing `native_tls::TlsConnector` to `AgentBuilder::tls_connector`.
pub(crate) fn build_http_agent(timeout_read: std::time::Duration) -> ureq::Agent {
    let builder = ureq::AgentBuilder::new()
        .timeout_connect(std::time::Duration::from_secs(10))
        .timeout_read(timeout_read)
        .user_agent("CyberpunkVRPort-Radio/0.1");

    #[cfg(windows)]
    let builder = match native_tls::TlsConnector::new() {
        Ok(conn) => builder.tls_connector(std::sync::Arc::new(conn)),
        Err(_) => builder,
    };

    builder.build()
}

/// Current Unix epoch seconds.
pub fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Start OAuth 2.0 Device Authorization against `cfg.auth_base_url`.
pub fn start_device_auth(agent: &ureq::Agent, cfg: &TidalOAuthConfig) -> Result<DeviceAuthResponse, AuthError> {
    if cfg.client_id.trim().is_empty() {
        return Err(AuthError::MissingClientId);
    }
    let url = format!("{}/device_authorization", cfg.auth_base_url.trim_end_matches('/'));
    let resp = agent
        .post(&url)
        .send_form(&[
            ("client_id", cfg.client_id.as_str()),
            ("scope", cfg.scopes.as_str()),
        ]);

    match resp {
        Ok(ok) => ok
            .into_json::<DeviceAuthResponse>()
            .map_err(|e| AuthError::Parse(e.to_string())),
        Err(ureq::Error::Status(code, r)) => {
            let body = r.into_string().unwrap_or_default();
            if should_invalidate_saved_token(Some(code)) {
                Err(AuthError::Refused(code, body))
            } else {
                Err(AuthError::Transient(Some(code), body))
            }
        }
        Err(ureq::Error::Transport(t)) => Err(AuthError::Transient(None, t.to_string())),
    }
}

/// Poll the token endpoint once for a pending device authorization.
pub fn poll_device_token(
    agent: &ureq::Agent,
    cfg: &TidalOAuthConfig,
    device_code: &str,
) -> Result<DevicePollResult, AuthError> {
    if cfg.client_id.trim().is_empty() {
        return Err(AuthError::MissingClientId);
    }
    let url = format!("{}/token", cfg.auth_base_url.trim_end_matches('/'));
    let mut form: Vec<(&str, &str)> = vec![
        ("client_id", cfg.client_id.as_str()),
        ("device_code", device_code),
        ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
        ("scope", cfg.scopes.as_str()),
    ];
    if !cfg.client_secret.is_empty() {
        form.push(("client_secret", cfg.client_secret.as_str()));
    }

    match agent.post(&url).send_form(&form) {
        Ok(ok) => {
            let tr = ok
                .into_json::<TokenResponse>()
                .map_err(|e| AuthError::Parse(e.to_string()))?;
            let saved = token_response_to_saved(tr, None, now_unix());
            Ok(DevicePollResult::Authorized(saved))
        }
        Err(ureq::Error::Status(400, r)) => {
            let body = r.into_string().unwrap_or_default();
            if body.contains("authorization_pending") || body.contains("slow_down") {
                Ok(DevicePollResult::Pending)
            } else if body.contains("expired_token") {
                Ok(DevicePollResult::Expired)
            } else {
                Ok(DevicePollResult::Denied(body))
            }
        }
        Err(ureq::Error::Status(code, r)) => {
            let body = r.into_string().unwrap_or_default();
            if should_invalidate_saved_token(Some(code)) {
                Err(AuthError::Refused(code, body))
            } else {
                Err(AuthError::Transient(Some(code), body))
            }
        }
        Err(ureq::Error::Transport(t)) => Err(AuthError::Transient(None, t.to_string())),
    }
}

/// Refresh an expired access token. Only deletes `token_path` on explicit 401/403 refusal.
pub fn refresh_token(
    agent: &ureq::Agent,
    cfg: &TidalOAuthConfig,
    existing: &SavedToken,
    token_path: Option<&Path>,
) -> Result<SavedToken, AuthError> {
    if cfg.client_id.trim().is_empty() {
        return Err(AuthError::MissingClientId);
    }
    let url = format!("{}/token", cfg.auth_base_url.trim_end_matches('/'));
    let mut form: Vec<(&str, &str)> = vec![
        ("client_id", cfg.client_id.as_str()),
        ("refresh_token", existing.refresh_token.as_str()),
        ("grant_type", "refresh_token"),
        ("scope", cfg.scopes.as_str()),
    ];
    if !cfg.client_secret.is_empty() {
        form.push(("client_secret", cfg.client_secret.as_str()));
    }

    match agent.post(&url).send_form(&form) {
        Ok(ok) => {
            let tr = ok
                .into_json::<TokenResponse>()
                .map_err(|e| AuthError::Parse(e.to_string()))?;
            let saved = token_response_to_saved(tr, Some(existing), now_unix());
            if let Some(p) = token_path {
                let _ = saved.save_atomic(p);
            }
            Ok(saved)
        }
        Err(ureq::Error::Status(code, r)) => {
            let body = r.into_string().unwrap_or_default();
            if should_invalidate_saved_token(Some(code)) {
                if let Some(p) = token_path {
                    let _ = std::fs::remove_file(p);
                }
                Err(AuthError::Refused(code, body))
            } else {
                Err(AuthError::Transient(Some(code), body))
            }
        }
        Err(ureq::Error::Transport(t)) => Err(AuthError::Transient(None, t.to_string())),
    }
}

fn token_response_to_saved(tr: TokenResponse, prior: Option<&SavedToken>, now: u64) -> SavedToken {
    let refresh_token = tr
        .refresh_token
        .filter(|s| !s.is_empty())
        .or_else(|| prior.map(|p| p.refresh_token.clone()))
        .unwrap_or_default();
    let user_id = tr
        .user
        .as_ref()
        .and_then(|u| u.user_id)
        .or_else(|| prior.and_then(|p| p.user_id));
    let country_code = tr
        .user
        .as_ref()
        .and_then(|u| u.country_code.clone())
        .or_else(|| prior.and_then(|p| p.country_code.clone()));

    SavedToken {
        token_type: tr.token_type,
        access_token: tr.access_token,
        refresh_token,
        expires_at_unix: now.saturating_add(tr.expires_in),
        user_id,
        country_code,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_invalidation_is_strictly_401_or_403() {
        assert!(should_invalidate_saved_token(Some(401)));
        assert!(should_invalidate_saved_token(Some(403)));
        assert!(!should_invalidate_saved_token(Some(429)));
        assert!(!should_invalidate_saved_token(Some(500)));
        assert!(!should_invalidate_saved_token(Some(502)));
        assert!(!should_invalidate_saved_token(Some(503)));
        assert!(!should_invalidate_saved_token(None));
    }

    #[test]
    fn pkce_s256_matches_rfc7636_appendix_b() {
        // RFC 7636 Appendix B test vector
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        let expected = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
        assert_eq!(pkce_s256_challenge(verifier), expected);
    }

    #[test]
    fn token_refresh_preserves_prior_refresh_token_and_user_fields() {
        let prior = SavedToken {
            token_type: "Bearer".into(),
            access_token: "old".into(),
            refresh_token: "keep-me".into(),
            expires_at_unix: 100,
            user_id: Some(777),
            country_code: Some("US".into()),
        };
        let tr = TokenResponse {
            access_token: "new".into(),
            refresh_token: None,
            token_type: "Bearer".into(),
            expires_in: 3600,
            user: None,
        };
        let merged = token_response_to_saved(tr, Some(&prior), 500);
        assert_eq!(merged.access_token, "new");
        assert_eq!(merged.refresh_token, "keep-me");
        assert_eq!(merged.expires_at_unix, 4100);
        assert_eq!(merged.user_id, Some(777));
        assert_eq!(merged.country_code.as_deref(), Some("US"));
    }
}
