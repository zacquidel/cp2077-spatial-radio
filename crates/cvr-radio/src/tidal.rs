//! Clean-room TIDAL streaming provider implementing [`MusicProvider`].
//!
//! Uses user-configured OAuth 2.0 credentials from `radio_tidal.json`, resilient
//! token refresh, and BTS / MPEG-DASH manifest resolution.

use crate::auth::{
    now_unix, poll_device_token, refresh_token, should_invalidate_saved_token, start_device_auth,
    AuthState, DevicePollResult,
};
use crate::config::{AudioQuality, SavedToken, StationConfig, TidalOAuthConfig};
use crate::manifest::{parse_manifest, StreamManifest};
use crate::provider::{MusicProvider, PlaylistSummary, ProviderError, Track};
use serde::Deserialize;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

struct PendingDevice {
    device_code: String,
    user_code: String,
    verification_uri: String,
    expires_at_unix: u64,
}

struct SessionState {
    token: Option<SavedToken>,
    pending: Option<PendingDevice>,
    connecting: bool,
    last_error: Option<String>,
}

/// Clean-room TIDAL API & stream manifest client.
pub struct TidalProvider {
    cfg: TidalOAuthConfig,
    token_path: Option<PathBuf>,
    agent: ureq::Agent,
    session: Mutex<SessionState>,
}

impl TidalProvider {
    pub fn new(cfg: TidalOAuthConfig, token_path: Option<PathBuf>) -> Self {
        let token = token_path.as_deref().and_then(SavedToken::load);
        let agent = crate::auth::build_http_agent(Duration::from_secs(20));
        Self {
            cfg,
            token_path,
            agent,
            session: Mutex::new(SessionState {
                token,
                pending: None,
                connecting: false,
                last_error: None,
            }),
        }
    }

    /// Return a fresh `(access_token, country_code, user_id)`, refreshing if near expiry.
    fn valid_token(&self) -> Result<(String, String, Option<u64>), ProviderError> {
        let existing = {
            let guard = self.session.lock().unwrap();
            guard.token.clone()
        }
        .ok_or(ProviderError::NotAuthenticated)?;

        let active = if existing.is_expired_at(now_unix(), 90) && !existing.refresh_token.is_empty()
        {
            match refresh_token(&self.agent, &self.cfg, &existing, self.token_path.as_deref()) {
                Ok(fresh) => {
                    let mut guard = self.session.lock().unwrap();
                    guard.token = Some(fresh.clone());
                    guard.last_error = None;
                    fresh
                }
                Err(e) => {
                    if matches!(e, crate::auth::AuthError::Refused(_, _)) {
                        let mut guard = self.session.lock().unwrap();
                        guard.token = None;
                        guard.last_error = Some(e.to_string());
                    }
                    return Err(ProviderError::Auth(e.to_string()));
                }
            }
        } else {
            existing
        };

        let country = active
            .country_code
            .clone()
            .filter(|c| !c.is_empty())
            .unwrap_or_else(|| self.cfg.country_code.clone());
        Ok((active.access_token, country, active.user_id))
    }

    fn api_get_json<T: for<'de> Deserialize<'de>>(
        &self,
        path: &str,
        query: &[(&str, &str)],
    ) -> Result<T, ProviderError> {
        let (access_token, country, _) = self.valid_token()?;
        let base = self.cfg.api_base_url.trim_end_matches('/');
        let url = format!("{base}/{path}");

        let mut req = self
            .agent
            .get(&url)
            .set("Authorization", &format!("Bearer {access_token}"))
            .query("countryCode", &country);
        for (k, v) in query {
            req = req.query(k, v);
        }

        match req.call() {
            Ok(ok) => ok
                .into_json::<T>()
                .map_err(|e| ProviderError::Parse(e.to_string())),
            Err(ureq::Error::Status(code, r)) => {
                let body = r.into_string().unwrap_or_default();
                if should_invalidate_saved_token(Some(code)) {
                    let mut guard = self.session.lock().unwrap();
                    guard.last_error = Some(format!("HTTP {code}: {body}"));
                }
                Err(ProviderError::Http(Some(code), body))
            }
            Err(ureq::Error::Transport(t)) => Err(ProviderError::Http(None, t.to_string())),
        }
    }

    fn ensure_user_id(&self) -> Result<u64, ProviderError> {
        let (_, _, cached_uid) = self.valid_token()?;
        if let Some(uid) = cached_uid {
            return Ok(uid);
        }
        let info: SessionInfoResponse = self.api_get_json("sessions", &[])?;
        let uid = info
            .user_id
            .ok_or_else(|| ProviderError::Parse("sessions response missing userId".into()))?;
        let mut guard = self.session.lock().unwrap();
        if let Some(tok) = guard.token.as_mut() {
            tok.user_id = Some(uid);
            if let Some(cc) = info.country_code {
                tok.country_code = Some(cc);
            }
            if let Some(path) = self.token_path.as_deref() {
                let _ = tok.save_atomic(path);
            }
        }
        Ok(uid)
    }
}

impl MusicProvider for TidalProvider {
    fn name(&self) -> &'static str {
        "tidal"
    }

    fn auth_state(&self) -> AuthState {
        if self.cfg.client_id.trim().is_empty() {
            return AuthState::Unconfigured;
        }
        let guard = self.session.lock().unwrap();
        if let Some(tok) = &guard.token {
            return AuthState::SignedIn {
                user_id: tok.user_id,
                country_code: tok
                    .country_code
                    .clone()
                    .unwrap_or_else(|| self.cfg.country_code.clone()),
            };
        }
        if guard.connecting {
            return AuthState::Connecting;
        }
        if let Some(p) = &guard.pending {
            if now_unix() < p.expires_at_unix {
                return AuthState::AwaitingDeviceCode {
                    verification_uri: p.verification_uri.clone(),
                    user_code: p.user_code.clone(),
                    expires_at_unix: p.expires_at_unix,
                };
            }
        }
        if let Some(err) = &guard.last_error {
            return AuthState::Error {
                message: err.clone(),
            };
        }
        AuthState::SignedOut
    }

    fn begin_login(&self) -> Result<AuthState, ProviderError> {
        {
            let mut guard = self.session.lock().unwrap();
            guard.connecting = true;
            guard.last_error = None;
        }
        let resp = match start_device_auth(&self.agent, &self.cfg) {
            Ok(r) => r,
            Err(e) => {
                let msg = e.to_string();
                let mut guard = self.session.lock().unwrap();
                guard.connecting = false;
                guard.last_error = Some(msg.clone());
                return Err(ProviderError::Auth(msg));
            }
        };
        let verification_uri = resp
            .verification_uri_complete
            .unwrap_or(resp.verification_uri);
        let expires_at_unix = now_unix().saturating_add(resp.expires_in);
        let state = AuthState::AwaitingDeviceCode {
            verification_uri: verification_uri.clone(),
            user_code: resp.user_code.clone(),
            expires_at_unix,
        };
        let mut guard = self.session.lock().unwrap();
        guard.connecting = false;
        guard.pending = Some(PendingDevice {
            device_code: resp.device_code,
            user_code: resp.user_code,
            verification_uri,
            expires_at_unix,
        });
        guard.last_error = None;
        Ok(state)
    }

    fn poll_login(&self) -> Result<AuthState, ProviderError> {
        let device_code = {
            let guard = self.session.lock().unwrap();
            match &guard.pending {
                Some(p) if now_unix() < p.expires_at_unix => p.device_code.clone(),
                _ => return Ok(self.auth_state()),
            }
        };

        match poll_device_token(&self.agent, &self.cfg, &device_code)
            .map_err(|e| ProviderError::Auth(e.to_string()))?
        {
            DevicePollResult::Pending => Ok(self.auth_state()),
            DevicePollResult::Authorized(tok) => {
                if let Some(path) = self.token_path.as_deref() {
                    let _ = tok.save_atomic(path);
                }
                let state = AuthState::SignedIn {
                    user_id: tok.user_id,
                    country_code: tok
                        .country_code
                        .clone()
                        .unwrap_or_else(|| self.cfg.country_code.clone()),
                };
                let mut guard = self.session.lock().unwrap();
                guard.token = Some(tok);
                guard.pending = None;
                guard.last_error = None;
                Ok(state)
            }
            DevicePollResult::Expired => {
                let mut guard = self.session.lock().unwrap();
                guard.pending = None;
                guard.last_error = Some("Device authorization expired; try Sign In again.".into());
                Ok(self.auth_state())
            }
            DevicePollResult::Denied(reason) => {
                let mut guard = self.session.lock().unwrap();
                guard.pending = None;
                guard.last_error = Some(format!("Device authorization denied: {reason}"));
                Ok(self.auth_state())
            }
        }
    }

    fn load_station_tracks(&self, station: &StationConfig) -> Result<Vec<Track>, ProviderError> {
        let kind = station.source_kind.to_ascii_lowercase();
        match kind.as_str() {
            "playlist" => {
                let path = format!("playlists/{}/tracks", station.source_id.trim());
                let page: TrackPage = self.api_get_json(&path, &[("limit", "100"), ("offset", "0")])?;
                Ok(page.items.into_iter().map(TidalTrack::into_track).collect())
            }
            "album" => {
                let path = format!("albums/{}/tracks", station.source_id.trim());
                let page: TrackPage = self.api_get_json(&path, &[("limit", "100"), ("offset", "0")])?;
                Ok(page.items.into_iter().map(TidalTrack::into_track).collect())
            }
            "mix" => {
                let path = format!("mixes/{}/items", station.source_id.trim());
                let page: WrappedTrackPage =
                    self.api_get_json(&path, &[("limit", "100"), ("offset", "0")])?;
                Ok(page
                    .items
                    .into_iter()
                    .filter_map(|w| w.item.map(TidalTrack::into_track))
                    .collect())
            }
            "favorites" => {
                let uid = self.ensure_user_id()?;
                let path = format!("users/{uid}/favorites/tracks");
                let page: WrappedTrackPage =
                    self.api_get_json(&path, &[("limit", "100"), ("offset", "0")])?;
                Ok(page
                    .items
                    .into_iter()
                    .filter_map(|w| w.item.map(TidalTrack::into_track))
                    .collect())
            }
            other => Err(ProviderError::UnsupportedSource(other.to_string())),
        }
    }

    fn resolve_stream(
        &self,
        track_id: &str,
        quality: AudioQuality,
    ) -> Result<StreamManifest, ProviderError> {
        let path = format!("tracks/{track_id}/playbackinfopostpaywall");
        let resp: PlaybackInfoResponse = self.api_get_json(
            &path,
            &[
                ("playbackmode", "STREAM"),
                ("assetpresentation", "FULL"),
                ("audioquality", quality.as_api_str()),
            ],
        )?;
        parse_manifest(
            &resp.manifest_mime_type,
            &resp.manifest,
            resp.audio_quality.as_deref().unwrap_or(quality.as_api_str()),
        )
        .map_err(|e| ProviderError::Manifest(e.to_string()))
    }

    fn list_user_playlists(&self) -> Result<Vec<PlaylistSummary>, ProviderError> {
        let uid = self.ensure_user_id()?;
        let path = format!("users/{uid}/playlists");
        let page: PlaylistPage = self.api_get_json(&path, &[("limit", "50"), ("offset", "0")])?;
        Ok(page
            .items
            .into_iter()
            .map(|p| PlaylistSummary {
                id: p.uuid,
                title: p.title,
                track_count: p.number_of_tracks,
            })
            .collect())
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionInfoResponse {
    #[serde(default)]
    user_id: Option<u64>,
    #[serde(default)]
    country_code: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PlaybackInfoResponse {
    manifest_mime_type: String,
    manifest: String,
    #[serde(default)]
    audio_quality: Option<String>,
}

#[derive(Debug, Deserialize)]
struct TrackPage {
    #[serde(default)]
    items: Vec<TidalTrack>,
}

#[derive(Debug, Deserialize)]
struct WrappedTrackPage {
    #[serde(default)]
    items: Vec<WrappedTrack>,
}

#[derive(Debug, Deserialize)]
struct WrappedTrack {
    #[serde(default)]
    item: Option<TidalTrack>,
}

#[derive(Debug, Deserialize)]
struct TidalTrack {
    id: u64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    duration: u32,
    #[serde(default)]
    artist: Option<TidalArtist>,
    #[serde(default)]
    artists: Vec<TidalArtist>,
    #[serde(default)]
    album: Option<TidalAlbum>,
}

impl TidalTrack {
    fn into_track(self) -> Track {
        let artist = if !self.artists.is_empty() {
            self.artists
                .into_iter()
                .map(|a| a.name)
                .collect::<Vec<_>>()
                .join(", ")
        } else {
            self.artist.map(|a| a.name).unwrap_or_default()
        };
        Track {
            id: self.id.to_string(),
            title: self.title,
            artist,
            album: self.album.map(|a| a.title).unwrap_or_default(),
            duration_secs: self.duration,
        }
    }
}

#[derive(Debug, Deserialize)]
struct TidalArtist {
    #[serde(default)]
    name: String,
}

#[derive(Debug, Deserialize)]
struct TidalAlbum {
    #[serde(default)]
    title: String,
}

#[derive(Debug, Deserialize)]
struct PlaylistPage {
    #[serde(default)]
    items: Vec<TidalPlaylist>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TidalPlaylist {
    uuid: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    number_of_tracks: u32,
}
