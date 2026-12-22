//! Top-level `RadioEngine`: coordinates station playback across:
//! - `"desktop_app"`: live Windows WASAPI Process Loopback + SMTC (`TIDAL.exe`, `Spotify.exe`, etc.)
//! - `"local_folder"`: recursive local FLAC/MP3/M4A/AAC/WAV folder shuffle
//! - `"favorites"` / `"playlist"` / `"album"` / `"mix"`: direct TIDAL OAuth API streaming
//!
//! All sources feed the same 48 kHz stereo [`PcmRingBuffer`] and 3D spatial XAudio2 voice.

use crate::auth::AuthState;
use crate::config::{RadioConfig, RadioPaths, StationConfig};
use crate::decoder::{stream_manifest_to_ring, PcmRingBuffer};
use crate::desktop_app;
use crate::local::{self, LocalTrack};
use crate::provider::{MusicProvider, Track};
use crate::spatial::{solve_spatial, RadioMode, SpatialInput};
use crate::tidal::TidalProvider;
use crate::xaudio2::AudioOutput;
use serde::Serialize;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

enum WorkerCmd {
    SelectStation(String),
    Stop,
    Next,
    Prev,
    BeginLogin,
    ReloadConfig,
    Shutdown,
}

enum QueueMode {
    None,
    DesktopApp {
        source_id: String,
        capture_device: String,
    },
    LocalFolder { tracks: Vec<LocalTrack> },
    TidalApi { tracks: Vec<Track> },
}

#[derive(Debug, Clone, Serialize)]
pub struct StationStatus {
    pub id: String,
    pub display_name: String,
    pub fm: f32,
    pub source_kind: String,
}

/// JSON snapshot returned by `VRRadioStatus()` and read by the native 3D VR Menu.
#[derive(Debug, Clone, Serialize)]
pub struct RadioStatusSnapshot {
    pub enabled: bool,
    pub provider: String,
    pub auth: AuthState,
    /// True if any configured station uses the direct TIDAL OAuth API.
    pub needs_tidal_login: bool,
    pub active_station_id: Option<String>,
    pub active_station_name: Option<String>,
    pub active_source_kind: Option<String>,
    pub paused: bool,
    pub buffering: bool,
    pub now_playing: Option<Track>,
    pub active_quality: Option<String>,
    pub last_error: Option<String>,
    pub stations: Vec<StationStatus>,
}

struct SharedState {
    config: RadioConfig,
    active_station: Option<StationConfig>,
    paused: bool,
    buffering: bool,
    now_playing: Option<Track>,
    active_quality: Option<String>,
    last_error: Option<String>,
    spatial_input: SpatialInput,
}

/// Thread-safe facade owned by `cvr-ffi` (and usable standalone in tests/tools).
pub struct RadioEngine {
    paths: RadioPaths,
    shared: Arc<Mutex<SharedState>>,
    provider: Arc<TidalProvider>,
    output: Arc<Mutex<AudioOutput>>,
    desktop_target_vol: Arc<std::sync::atomic::AtomicU32>,
    cancel_track: Arc<AtomicBool>,
    tx: mpsc::Sender<WorkerCmd>,
    worker: Option<JoinHandle<()>>,
}

impl RadioEngine {
    /// Create and start the radio engine using `config_dir` for `radio_tidal.json`
    /// and `radio_tidal_token.json`.
    pub fn start_in_dir(config_dir: &Path) -> Self {
        let paths = RadioPaths::in_dir(config_dir);
        let config = RadioConfig::load_or_default(&paths.config_file);
        let provider = Arc::new(TidalProvider::new(
            config.tidal.clone(),
            Some(paths.token_file.clone()),
        ));
        let ring = PcmRingBuffer::default_sized();
        let output = Arc::new(Mutex::new(AudioOutput::start(Arc::clone(&ring))));
        let desktop_target_vol = Arc::new(std::sync::atomic::AtomicU32::new(1.0f32.to_bits()));
        let cancel_track = Arc::new(AtomicBool::new(false));

        let shared = Arc::new(Mutex::new(SharedState {
            config,
            active_station: None,
            paused: false,
            buffering: false,
            now_playing: None,
            active_quality: None,
            last_error: None,
            spatial_input: SpatialInput::default(),
        }));

        let (tx, rx) = mpsc::channel::<WorkerCmd>();
        let worker_shared = Arc::clone(&shared);
        let worker_provider = Arc::clone(&provider);
        let worker_cancel = Arc::clone(&cancel_track);
        let worker_vol = Arc::clone(&desktop_target_vol);
        let worker_paths = paths.clone();

        let worker = std::thread::Builder::new()
            .name("cvr-radio-worker".into())
            .spawn(move || {
                run_worker(
                    rx,
                    worker_paths,
                    worker_shared,
                    worker_provider,
                    ring,
                    worker_vol,
                    worker_cancel,
                );
            })
            .ok();

        Self {
            paths,
            shared,
            provider,
            output,
            desktop_target_vol,
            cancel_track,
            tx,
            worker,
        }
    }

    pub fn set_enabled(&self, enabled: bool) {
        {
            let mut st = self.shared.lock().unwrap();
            st.config.enabled = enabled;
            let _ = st.config.save_atomic(&self.paths.config_file);
        }
        if !enabled {
            self.stop();
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.shared.lock().unwrap().config.enabled
    }

    /// Select a configured station by ID (e.g. `"tidal_live"` or `"local_flac"`).
    pub fn select_station(&self, station_id: &str) -> bool {
        let exists = {
            let st = self.shared.lock().unwrap();
            st.config.enabled && st.config.find_station(station_id).is_some()
        };
        if !exists {
            return false;
        }
        self.cancel_track.store(true, Ordering::SeqCst);
        if let Ok(out) = self.output.lock() {
            out.set_paused(false);
        }
        let _ = self.tx.send(WorkerCmd::SelectStation(station_id.to_string()));
        true
    }

    pub fn stop(&self) {
        self.cancel_track.store(true, Ordering::SeqCst);
        if let Ok(mut st) = self.shared.lock() {
            st.paused = false;
        }
        self.desktop_target_vol
            .store(0.0f32.to_bits(), Ordering::Relaxed);
        let _ = self.tx.send(WorkerCmd::Stop);
        if let Ok(out) = self.output.lock() {
            out.set_paused(false);
            out.set_spatial(Default::default());
        }
    }

    fn apply_paused_state(&self, paused: bool) {
        if let Ok(out) = self.output.lock() {
            out.set_paused(paused);
            if paused {
                out.set_spatial(Default::default());
            }
        }
        if paused {
            self.desktop_target_vol
                .store(0.0f32.to_bits(), Ordering::Relaxed);
        }
    }

    /// Execute a high-level transport or auth command from Redscript / CET / VR Menu.
    pub fn command(&self, cmd: &str) -> bool {
        let normalized = cmd.trim().to_ascii_lowercase();

        // For live desktop_app capture, forward transport buttons straight to SMTC
        // without tearing down the session loop!
        let desktop_source = {
            let st = self.shared.lock().unwrap();
            st.active_station
                .as_ref()
                .filter(|s| s.source_kind.eq_ignore_ascii_case("desktop_app"))
                .map(|s| s.source_id.clone())
        };
        if let Some(source_id) = desktop_source {
            match normalized.as_str() {
                "play" | "pause" | "toggle" | "next" | "prev" | "previous" => {
                    let (smtc_cmd, now_paused): (String, Option<bool>) = if normalized == "toggle" {
                        let mut st = self.shared.lock().unwrap();
                        st.paused = !st.paused;
                        (
                            if st.paused { "pause".into() } else { "play".into() },
                            Some(st.paused),
                        )
                    } else if normalized == "pause" {
                        self.shared.lock().unwrap().paused = true;
                        ("pause".into(), Some(true))
                    } else if normalized == "play" {
                        self.shared.lock().unwrap().paused = false;
                        ("play".into(), Some(false))
                    } else {
                        (normalized.clone(), None)
                    };
                    if let Some(p) = now_paused {
                        self.apply_paused_state(p);
                    }
                    std::thread::spawn(move || {
                        desktop_app::send_media_command(&source_id, &smtc_cmd);
                    });
                    return true;
                }
                _ => {}
            }
        }

        match normalized.as_str() {
            "play" => {
                self.shared.lock().unwrap().paused = false;
                self.apply_paused_state(false);
                true
            }
            "pause" => {
                self.shared.lock().unwrap().paused = true;
                self.apply_paused_state(true);
                true
            }
            "toggle" => {
                let paused = {
                    let mut st = self.shared.lock().unwrap();
                    st.paused = !st.paused;
                    st.paused
                };
                self.apply_paused_state(paused);
                true
            }
            "next" => {
                self.shared.lock().unwrap().paused = false;
                self.apply_paused_state(false);
                self.cancel_track.store(true, Ordering::SeqCst);
                let _ = self.tx.send(WorkerCmd::Next);
                true
            }
            "prev" | "previous" => {
                self.shared.lock().unwrap().paused = false;
                self.apply_paused_state(false);
                self.cancel_track.store(true, Ordering::SeqCst);
                let _ = self.tx.send(WorkerCmd::Prev);
                true
            }
            "login" => {
                let _ = self.tx.send(WorkerCmd::BeginLogin);
                true
            }
            "reload" | "refresh" => {
                let _ = self.tx.send(WorkerCmd::ReloadConfig);
                true
            }
            "stop" => {
                self.stop();
                true
            }
            _ => false,
        }
    }

    /// Push the current frame's listener/emitter spatial state from the game.
    pub fn update_spatial(&self, mut input: SpatialInput) {
        let (cfg, station_vol, active, paused) = {
            let mut st = self.shared.lock().unwrap();
            st.spatial_input = input;
            let station_vol = st.active_station.as_ref().map(|s| s.volume).unwrap_or(1.0);
            let active = st.config.enabled && st.active_station.is_some();
            (st.config.spatial.clone(), station_vol, active, st.paused)
        };

        if !active || paused {
            input.mode = RadioMode::Off;
        }
        let solved = solve_spatial(&input, &cfg, station_vol);
        self.desktop_target_vol.store(
            solved.effective_scalar_volume().clamp(0.0, 1.0).to_bits(),
            Ordering::Relaxed,
        );
        if let Ok(out) = self.output.lock() {
            out.set_spatial(solved);
        }
    }

    /// Short `"Artist - Title"` label for the car dashboard / Radioport HUD.
    pub fn now_playing_label(&self) -> String {
        let st = self.shared.lock().unwrap();
        if let Some(track) = &st.now_playing {
            track.display_label()
        } else if st.buffering {
            "Buffering...".to_string()
        } else if let Some(s) = &st.active_station {
            s.display_name.clone()
        } else {
            String::new()
        }
    }

    /// Full JSON status snapshot for the VR menu / CET overlay.
    pub fn status_json(&self) -> String {
        let snap = self.status_snapshot();
        serde_json::to_string(&snap).unwrap_or_else(|_| "{}".to_string())
    }

    pub fn status_snapshot(&self) -> RadioStatusSnapshot {
        let st = self.shared.lock().unwrap();
        let needs_tidal_login = st.config.stations.iter().any(|s| {
            let k = s.source_kind.to_ascii_lowercase();
            !matches!(k.as_str(), "desktop_app" | "local_folder")
        });
        RadioStatusSnapshot {
            enabled: st.config.enabled,
            provider: self.provider.name().to_string(),
            auth: self.provider.auth_state(),
            needs_tidal_login,
            active_station_id: st.active_station.as_ref().map(|s| s.id.clone()),
            active_station_name: st.active_station.as_ref().map(|s| s.display_name.clone()),
            active_source_kind: st.active_station.as_ref().map(|s| s.source_kind.clone()),
            paused: st.paused,
            buffering: st.buffering,
            now_playing: st.now_playing.clone(),
            active_quality: st.active_quality.clone(),
            last_error: st.last_error.clone(),
            stations: st
                .config
                .stations
                .iter()
                .map(|s| StationStatus {
                    id: s.id.clone(),
                    display_name: s.display_name.clone(),
                    fm: s.fm,
                    source_kind: s.source_kind.clone(),
                })
                .collect(),
        }
    }

    pub fn shutdown(&mut self) {
        self.cancel_track.store(true, Ordering::SeqCst);
        let _ = self.tx.send(WorkerCmd::Shutdown);
        if let Some(h) = self.worker.take() {
            let _ = h.join();
        }
        if let Ok(mut out) = self.output.lock() {
            out.shutdown();
        }
    }
}

impl Drop for RadioEngine {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn run_worker(
    rx: mpsc::Receiver<WorkerCmd>,
    paths: RadioPaths,
    shared: Arc<Mutex<SharedState>>,
    provider: Arc<TidalProvider>,
    ring: Arc<PcmRingBuffer>,
    desktop_target_vol: Arc<std::sync::atomic::AtomicU32>,
    cancel_track: Arc<AtomicBool>,
) {
    let http_agent = crate::auth::build_http_agent(Duration::from_secs(30));

    let mut mode = QueueMode::None;
    let mut track_index: usize = 0;

    loop {
        let mut pending_cmd = rx.try_recv().ok();
        let is_idle = matches!(mode, QueueMode::None);
        if pending_cmd.is_none() && is_idle {
            if matches!(provider.auth_state(), AuthState::AwaitingDeviceCode { .. }) {
                let _ = provider.poll_login();
            }
            match rx.recv_timeout(Duration::from_secs(2)) {
                Ok(cmd) => pending_cmd = Some(cmd),
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }

        if let Some(cmd) = pending_cmd {
            match cmd {
                WorkerCmd::Shutdown => break,
                WorkerCmd::Stop => {
                    mode = QueueMode::None;
                    ring.clear();
                    let mut st = shared.lock().unwrap();
                    st.active_station = None;
                    st.now_playing = None;
                    st.active_quality = None;
                    st.buffering = false;
                    continue;
                }
                WorkerCmd::BeginLogin => {
                    if let Err(e) = provider.begin_login() {
                        shared.lock().unwrap().last_error = Some(e.to_string());
                    } else {
                        shared.lock().unwrap().last_error = None;
                    }
                    continue;
                }
                WorkerCmd::ReloadConfig => {
                    let fresh = RadioConfig::load_or_default(&paths.config_file);
                    shared.lock().unwrap().config = fresh;
                    continue;
                }
                WorkerCmd::Next => {
                    let len = queue_len(&mode);
                    if len > 0 {
                        track_index = (track_index + 1) % len;
                        ring.clear();
                    }
                }
                WorkerCmd::Prev => {
                    let len = queue_len(&mode);
                    if len > 0 {
                        track_index = if track_index == 0 {
                            len - 1
                        } else {
                            track_index - 1
                        };
                        ring.clear();
                    }
                }
                WorkerCmd::SelectStation(station_id) => {
                    ring.clear();
                    let station = {
                        let mut st = shared.lock().unwrap();
                        let found = st.config.find_station(&station_id).cloned();
                        st.active_station = found.clone();
                        st.buffering = found.is_some();
                        st.now_playing = None;
                        st.active_quality = None;
                        st.paused = false;
                        st.last_error = None;
                        found
                    };
                    let Some(station) = station else {
                        mode = QueueMode::None;
                        continue;
                    };

                    let kind = station.source_kind.to_ascii_lowercase();
                    match kind.as_str() {
                        "desktop_app" => {
                            mode = QueueMode::DesktopApp {
                                source_id: station.source_id.clone(),
                                capture_device: station.capture_device.clone(),
                            };
                            track_index = 0;
                        }
                        "local_folder" => {
                            let root = Path::new(station.source_id.trim());
                            match local::scan_local_folder(root) {
                                Ok(mut tracks) => {
                                    if station.shuffle {
                                        shuffle_slice(&mut tracks);
                                    }
                                    mode = QueueMode::LocalFolder { tracks };
                                    track_index = 0;
                                }
                                Err(e) => {
                                    let mut st = shared.lock().unwrap();
                                    st.buffering = false;
                                    st.last_error = Some(e);
                                    mode = QueueMode::None;
                                    continue;
                                }
                            }
                        }
                        _ => match provider.load_station_tracks(&station) {
                            Ok(mut tracks) if !tracks.is_empty() => {
                                if station.shuffle {
                                    shuffle_slice(&mut tracks);
                                }
                                mode = QueueMode::TidalApi { tracks };
                                track_index = 0;
                            }
                            Ok(_) => {
                                let mut st = shared.lock().unwrap();
                                st.buffering = false;
                                st.last_error = Some("Selected TIDAL station has 0 tracks".into());
                                mode = QueueMode::None;
                                continue;
                            }
                            Err(e) => {
                                let mut st = shared.lock().unwrap();
                                st.buffering = false;
                                st.last_error = Some(e.to_string());
                                mode = QueueMode::None;
                                continue;
                            }
                        },
                    }
                }
            }
        }

        match &mode {
            QueueMode::None => continue,
            QueueMode::DesktopApp {
                source_id,
                capture_device,
            } => {
                let src = source_id.clone();
                let cap_dev = capture_device.trim().to_string();
                cancel_track.store(false, Ordering::SeqCst);
                let badge = if !cap_dev.is_empty() {
                    format!("3D LIVE: {}", src.to_ascii_uppercase())
                } else if src.trim().is_empty() {
                    "LIVE: DESKTOP APP".to_string()
                } else {
                    format!("LIVE: {}", src.to_ascii_uppercase())
                };
                {
                    let mut st = shared.lock().unwrap();
                    st.buffering = false;
                    st.active_quality = Some(badge);
                    st.last_error = None;
                }

                // Bridge now_playing updates from the session loop into SharedState.
                let np_slot: Arc<Mutex<Option<Track>>> = Arc::new(Mutex::new(None));
                let sync_cancel = Arc::clone(&cancel_track);
                let sync_shared = Arc::clone(&shared);
                let sync_np = Arc::clone(&np_slot);
                let syncer = std::thread::Builder::new()
                    .name("cvr-radio-np-sync".into())
                    .spawn(move || {
                        while !sync_cancel.load(Ordering::Relaxed) {
                            if let Ok(mut g) = sync_np.lock() {
                                if let Some(track) = g.take() {
                                    if let Ok(mut st) = sync_shared.lock() {
                                        st.now_playing = Some(track);
                                    }
                                }
                            }
                            std::thread::sleep(Duration::from_millis(200));
                        }
                    })
                    .ok();

                let res = if !cap_dev.is_empty() {
                    desktop_app::run_device_capture_session(
                        &src,
                        &cap_dev,
                        &ring,
                        np_slot,
                        &cancel_track,
                    )
                } else {
                    desktop_app::run_desktop_app_session(
                        &src,
                        Arc::clone(&desktop_target_vol),
                        np_slot,
                        &cancel_track,
                    )
                };
                cancel_track.store(true, Ordering::SeqCst);
                if let Some(h) = syncer {
                    let _ = h.join();
                }

                if let Err(e) = res {
                    let mut st = shared.lock().unwrap();
                    st.last_error = Some(e);
                    st.buffering = false;
                    mode = QueueMode::None;
                }
            }
            QueueMode::LocalFolder { tracks } => {
                if tracks.is_empty() {
                    mode = QueueMode::None;
                    continue;
                }
                if shared.lock().unwrap().paused {
                    std::thread::sleep(Duration::from_millis(50));
                    continue;
                }
                let item = tracks[track_index].clone();
                cancel_track.store(false, Ordering::SeqCst);
                {
                    let mut st = shared.lock().unwrap();
                    st.buffering = false;
                    st.now_playing = Some(item.track.clone());
                    st.active_quality = Some(item.format_label.clone());
                    st.last_error = None;
                }
                if let Err(e) = local::stream_local_file_to_ring(&item.path, &ring, &cancel_track) {
                    shared.lock().unwrap().last_error = Some(e);
                    std::thread::sleep(Duration::from_millis(400));
                }
                if !cancel_track.load(Ordering::Relaxed) {
                    track_index = (track_index + 1) % tracks.len();
                }
            }
            QueueMode::TidalApi { tracks } => {
                if tracks.is_empty() {
                    mode = QueueMode::None;
                    continue;
                }
                if shared.lock().unwrap().paused {
                    std::thread::sleep(Duration::from_millis(50));
                    continue;
                }
                let track = tracks[track_index].clone();
                let quality = shared.lock().unwrap().config.quality;
                cancel_track.store(false, Ordering::SeqCst);
                {
                    let mut st = shared.lock().unwrap();
                    st.buffering = true;
                    st.now_playing = Some(track.clone());
                }
                match provider.resolve_stream(&track.id, quality) {
                    Ok(manifest) => {
                        {
                            let mut st = shared.lock().unwrap();
                            st.buffering = false;
                            st.active_quality = Some(manifest.audio_quality.clone());
                            st.last_error = None;
                        }
                        if let Err(e) =
                            stream_manifest_to_ring(&http_agent, &manifest, &ring, &cancel_track)
                        {
                            shared.lock().unwrap().last_error = Some(e);
                            std::thread::sleep(Duration::from_millis(500));
                        }
                    }
                    Err(e) => {
                        let mut st = shared.lock().unwrap();
                        st.buffering = false;
                        st.last_error = Some(e.to_string());
                        std::thread::sleep(Duration::from_secs(1));
                    }
                }
                if !cancel_track.load(Ordering::Relaxed) {
                    track_index = (track_index + 1) % tracks.len();
                }
            }
        }
    }
}

fn queue_len(mode: &QueueMode) -> usize {
    match mode {
        QueueMode::LocalFolder { tracks } => tracks.len(),
        QueueMode::TidalApi { tracks } => tracks.len(),
        QueueMode::None | QueueMode::DesktopApp { .. } => 0,
    }
}

/// Fisher-Yates shuffle using system clock entropy (no `rand` crate needed).
fn shuffle_slice<T>(items: &mut [T]) {
    let mut state = crate::auth::now_unix()
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407)
        ^ (items.len() as u64);
    for i in (1..items.len()).rev() {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let j = ((state >> 33) as usize) % (i + 1);
        items.swap(i, j);
    }
}
