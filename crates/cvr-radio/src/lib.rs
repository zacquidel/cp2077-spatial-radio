//! `cvr-radio`: optional self-contained spatial music radio engine for
//! CyberpunkVRPort supporting live desktop audio player capture (WASAPI
//! Process Loopback + SMTC), local folder FLAC/audio shuffle, and clean-room
//! TIDAL API streaming.

pub mod auth;
pub mod config;
pub mod decoder;
pub mod desktop_app;
pub mod engine;
pub mod local;
pub mod manifest;
pub mod provider;
pub mod spatial;
pub mod tidal;
pub mod xaudio2;

pub use config::{AudioQuality, RadioConfig, RadioPaths, SpatialConfig, StationConfig};
pub use engine::{RadioEngine, RadioStatusSnapshot};
pub use provider::{MusicProvider, PlaylistSummary, ProviderError, Track};
pub use spatial::{
    RadioMode, SpatialInput, SpatialParams, Vec3, SIDE_ALL, SIDE_BACK, SIDE_FRONT, SIDE_LEFT,
    SIDE_RIGHT,
};
