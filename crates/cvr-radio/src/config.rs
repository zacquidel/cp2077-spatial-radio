//! Configuration and persisted OAuth session storage for `cvr-radio`.
//!
//! No third-party OAuth credentials are hardcoded in this crate. Users supply
//! their own OAuth client configuration in `radio_tidal.json` inside the
//! plugin's config directory.

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

/// Desired audio quality tier requested from TIDAL's playback endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AudioQuality {
    Low,
    High,
    #[default]
    Lossless,
    HiResLossless,
}

impl AudioQuality {
    /// Query value sent as `audioquality` to TIDAL's playback info endpoint.
    pub fn as_api_str(self) -> &'static str {
        match self {
            Self::Low => "LOW",
            Self::High => "HIGH",
            Self::Lossless => "LOSSLESS",
            Self::HiResLossless => "HI_RES_LOSSLESS",
        }
    }
}

/// Maps an in-game custom radio station slot to a TIDAL playlist, mix, or album.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StationConfig {
    /// Stable identifier passed from Redscript / CET (e.g. `"tidal_synthwave"`).
    pub id: String,
    /// Display name shown in the in-game radio HUD and VR overlay.
    pub display_name: String,
    /// Optional FM frequency label (e.g. `107.7`).
    #[serde(default)]
    pub fm: f32,
    /// Source kind: `"playlist"`, `"mix"`, `"favorites"`, or `"album"`.
    #[serde(default = "default_source_kind")]
    pub source_kind: String,
    /// TIDAL playlist UUID / mix ID / album ID / local folder path / desktop exe name(s).
    #[serde(default)]
    pub source_id: String,
    /// Optional audio endpoint name substring (e.g. `"CABLE Output"` or an unused HDMI output)
    /// for routing `"desktop_app"` audio through the full 3D XAudio2 spatial engine.
    /// Leave empty for zero-setup direct mixer volume control.
    #[serde(default)]
    pub capture_device: String,
    /// Shuffle track order when tuning into the station.
    #[serde(default = "default_true")]
    pub shuffle: bool,
    /// Per-station volume multiplier (1.0 = unity).
    #[serde(default = "default_one")]
    pub volume: f32,
}

fn default_source_kind() -> String {
    "playlist".to_string()
}
fn default_true() -> bool {
    true
}
fn default_one() -> f32 {
    1.0
}

/// Spatial audio tuning knobs exposed in `radio_tidal.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpatialConfig {
    /// Master volume multiplier for the custom radio (0.0..=2.0).
    #[serde(default = "default_one")]
    pub master_volume: f32,
    /// Volume multiplier while dialogue or a holocall is active (default 0.25 = -12 dB).
    #[serde(default = "default_duck_gain")]
    pub dialogue_duck_gain: f32,
    /// Low-pass cutoff frequency (Hz) when outside the car with doors closed.
    #[serde(default = "default_closed_door_hz")]
    pub closed_door_lpf_hz: f32,
    /// Low-pass cutoff frequency (Hz) when outside the car with a door open.
    #[serde(default = "default_open_door_hz")]
    pub open_door_lpf_hz: f32,
    /// Distance (meters) where attenuation starts outside a vehicle/world radio.
    #[serde(default = "default_ref_dist")]
    pub reference_distance_m: f32,
    /// Distance (meters) where a world/vehicle radio fades to silence.
    #[serde(default = "default_max_dist")]
    pub max_distance_m: f32,
}

fn default_duck_gain() -> f32 {
    0.25
}
fn default_closed_door_hz() -> f32 {
    1800.0
}
fn default_open_door_hz() -> f32 {
    14_000.0
}
fn default_ref_dist() -> f32 {
    2.5
}
fn default_max_dist() -> f32 {
    24.0
}

impl Default for SpatialConfig {
    fn default() -> Self {
        Self {
            master_volume: 1.0,
            dialogue_duck_gain: default_duck_gain(),
            closed_door_lpf_hz: default_closed_door_hz(),
            open_door_lpf_hz: default_open_door_hz(),
            reference_distance_m: default_ref_dist(),
            max_distance_m: default_max_dist(),
        }
    }
}

/// User-supplied OAuth and endpoint settings for TIDAL.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TidalOAuthConfig {
    /// User-configured OAuth Client ID (must be supplied by the user; never hardcoded).
    #[serde(default)]
    pub client_id: String,
    /// Optional OAuth Client Secret (leave empty for public PKCE clients).
    #[serde(default)]
    pub client_secret: String,
    /// OAuth scopes requested during device-code / PKCE authorization.
    #[serde(default = "default_scopes")]
    pub scopes: String,
    /// OAuth authorization base URL.
    #[serde(default = "default_auth_base")]
    pub auth_base_url: String,
    /// TIDAL API base URL.
    #[serde(default = "default_api_base")]
    pub api_base_url: String,
    /// Country code fallback if not returned by session metadata.
    #[serde(default = "default_country")]
    pub country_code: String,
}

fn default_scopes() -> String {
    "r_usr w_usr w_sub".to_string()
}
fn default_auth_base() -> String {
    "https://auth.tidal.com/v1/oauth2".to_string()
}
fn default_api_base() -> String {
    "https://api.tidal.com/v1".to_string()
}
fn default_country() -> String {
    "US".to_string()
}

impl Default for TidalOAuthConfig {
    fn default() -> Self {
        Self {
            client_id: String::new(),
            client_secret: String::new(),
            scopes: default_scopes(),
            auth_base_url: default_auth_base(),
            api_base_url: default_api_base(),
            country_code: default_country(),
        }
    }
}

/// Root configuration file (`radio_tidal.json`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RadioConfig {
    /// Master enable switch for the optional music radio module.
    #[serde(default)]
    pub enabled: bool,
    /// Requested TIDAL audio quality tier.
    #[serde(default)]
    pub quality: AudioQuality,
    /// OAuth & API endpoints.
    #[serde(default)]
    pub tidal: TidalOAuthConfig,
    /// 3D spatialization, door-muffle, and ducking parameters.
    #[serde(default)]
    pub spatial: SpatialConfig,
    /// Custom radio stations backed by TIDAL playlists/favorites.
    #[serde(default)]
    pub stations: Vec<StationConfig>,
}

impl Default for RadioConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            quality: AudioQuality::Lossless,
            tidal: TidalOAuthConfig::default(),
            spatial: SpatialConfig::default(),
            stations: vec![StationConfig {
                id: "tidal_favorites".to_string(),
                display_name: "99.9 TIDAL FM".to_string(),
                fm: 99.9,
                source_kind: "favorites".to_string(),
                source_id: String::new(),
                capture_device: String::new(),
                shuffle: true,
                volume: 1.0,
            }],
        }
    }
}

impl RadioConfig {
    /// Load `radio_tidal.json` if present, or return defaults.
    /// Strips a leading UTF-8 BOM (`\u{feff}`) that Windows Notepad / PowerShell 5.1 may write.
    pub fn load_or_default(path: &Path) -> Self {
        let Ok(raw) = fs::read_to_string(path) else {
            return Self::default();
        };
        let clean = raw.trim_start_matches('\u{feff}');
        serde_json::from_str(clean).unwrap_or_default()
    }

    /// Save configuration atomically (write `.tmp` then rename).
    pub fn save_atomic(&self, path: &Path) -> std::io::Result<()> {
        write_json_atomic(path, self)
    }

    /// Look up a configured station by its ID.
    pub fn find_station(&self, id: &str) -> Option<&StationConfig> {
        self.stations.iter().find(|s| s.id == id)
    }
}

/// Persisted OAuth token bundle (`radio_tidal_token.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedToken {
    pub token_type: String,
    pub access_token: String,
    pub refresh_token: String,
    /// Unix timestamp (seconds) when `access_token` expires.
    pub expires_at_unix: u64,
    /// Authenticated TIDAL user ID (if known).
    #[serde(default)]
    pub user_id: Option<u64>,
    /// Account country code returned during auth.
    #[serde(default)]
    pub country_code: Option<String>,
}

impl SavedToken {
    /// True if the access token expires within `leeway_secs` of `now_unix`.
    pub fn is_expired_at(&self, now_unix: u64, leeway_secs: u64) -> bool {
        now_unix.saturating_add(leeway_secs) >= self.expires_at_unix
    }

    pub fn load(path: &Path) -> Option<Self> {
        let raw = fs::read_to_string(path).ok()?;
        serde_json::from_str(raw.trim_start_matches('\u{feff}')).ok()
    }

    pub fn save_atomic(&self, path: &Path) -> std::io::Result<()> {
        write_json_atomic(path, self)
    }
}

/// Resolve the config and token paths inside a base config directory.
#[derive(Debug, Clone)]
pub struct RadioPaths {
    pub config_file: PathBuf,
    pub token_file: PathBuf,
}

impl RadioPaths {
    pub fn in_dir(dir: &Path) -> Self {
        let standalone = dir.join("radio.json");
        if standalone.exists() {
            Self {
                config_file: standalone,
                token_file: dir.join("radio_token.json"),
            }
        } else {
            Self {
                config_file: dir.join("radio_tidal.json"),
                token_file: dir.join("radio_tidal_token.json"),
            }
        }
    }
}

fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("json.tmp");
    let body = serde_json::to_string_pretty(value)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    fs::write(&tmp, body)?;
    fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_is_disabled_with_empty_credentials() {
        let cfg = RadioConfig::default();
        assert!(!cfg.enabled);
        assert!(cfg.tidal.client_id.is_empty());
        assert!(cfg.tidal.client_secret.is_empty());
        assert_eq!(cfg.quality, AudioQuality::Lossless);
        assert_eq!(cfg.stations.len(), 1);
    }

    #[test]
    fn token_expiry_respects_leeway() {
        let tok = SavedToken {
            token_type: "Bearer".into(),
            access_token: "a".into(),
            refresh_token: "r".into(),
            expires_at_unix: 1000,
            user_id: Some(42),
            country_code: Some("US".into()),
        };
        assert!(!tok.is_expired_at(900, 60));
        assert!(tok.is_expired_at(940, 60));
        assert!(tok.is_expired_at(1000, 0));
    }
}
