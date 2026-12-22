//! Extensible music service provider abstraction.
//!
//! Implementing [`MusicProvider`] allows new services (TIDAL first, later
//! Spotify, Apple Music, local FLAC folders, etc.) to plug into the same
//! `cvr-radio` spatial audio engine and in-game UI.

use crate::auth::AuthState;
use crate::config::{AudioQuality, StationConfig};
use crate::manifest::StreamManifest;
use serde::{Deserialize, Serialize};

/// Normalized track metadata shown in the car dashboard, Radioport, and VR HUD.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Track {
    pub id: String,
    pub title: String,
    pub artist: String,
    #[serde(default)]
    pub album: String,
    pub duration_secs: u32,
}

impl Track {
    /// Formatted label for the in-game radio display (`"Artist - Title"`).
    pub fn display_label(&self) -> String {
        if self.artist.is_empty() {
            self.title.clone()
        } else {
            format!("{} - {}", self.artist, self.title)
        }
    }
}

/// Summary of a user playlist or mix returned by a provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlaylistSummary {
    pub id: String,
    pub title: String,
    pub track_count: u32,
}

/// Provider errors surfaced to the engine and UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderError {
    NotAuthenticated,
    Auth(String),
    Http(Option<u16>, String),
    Manifest(String),
    Parse(String),
    UnsupportedSource(String),
}

impl std::fmt::Display for ProviderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotAuthenticated => write!(f, "music provider is not signed in"),
            Self::Auth(m) => write!(f, "auth error: {m}"),
            Self::Http(Some(code), m) => write!(f, "HTTP {code}: {m}"),
            Self::Http(None, m) => write!(f, "network error: {m}"),
            Self::Manifest(m) => write!(f, "manifest error: {m}"),
            Self::Parse(m) => write!(f, "parse error: {m}"),
            Self::UnsupportedSource(s) => write!(f, "unsupported station source: {s}"),
        }
    }
}

impl std::error::Error for ProviderError {}

/// Trait implemented by each music service backend.
pub trait MusicProvider: Send + Sync {
    /// Short provider name (e.g. `"tidal"`).
    fn name(&self) -> &'static str;

    /// Current authentication state.
    fn auth_state(&self) -> AuthState;

    /// Begin interactive sign-in (e.g. OAuth 2.0 Device Authorization).
    fn begin_login(&self) -> Result<AuthState, ProviderError>;

    /// Poll an in-progress interactive sign-in, if any.
    fn poll_login(&self) -> Result<AuthState, ProviderError>;

    /// Fetch the track queue for a configured station.
    fn load_station_tracks(&self, station: &StationConfig) -> Result<Vec<Track>, ProviderError>;

    /// Resolve a playable HTTP stream manifest for `track_id`.
    fn resolve_stream(
        &self,
        track_id: &str,
        quality: AudioQuality,
    ) -> Result<StreamManifest, ProviderError>;

    /// List the authenticated user's playlists (optional; default empty).
    fn list_user_playlists(&self) -> Result<Vec<PlaylistSummary>, ProviderError> {
        Ok(Vec::new())
    }
}
