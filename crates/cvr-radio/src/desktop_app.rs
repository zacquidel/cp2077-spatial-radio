//! Live desktop music player bridge (`source_kind = "desktop_app"`).
//!
//! On Windows 10 / 11:
//! - Controls the target desktop player's WASAPI render session (`ISimpleAudioVolume`)
//!   directly from our 3D spatial/distance/ducking/pause solver so full lossless/MAX
//!   audio plays cleanly without muting-before-loopback silence or virtual cables.
//! - Unconditionally restores the target app's original Windows mixer volume and
//!   mute state via an RAII guard on stop, station switch, or shutdown.
//! - Uses Windows SMTC (`GlobalSystemMediaTransportControls`) with proper MTA COM
//!   initialization (plus Win32 `VK_MEDIA_*` fallback) to read live Now Playing
//!   (`Artist - Title`) and handle rapid successive Prev / Play-Pause / Next clicks.

use crate::decoder::PcmRingBuffer;
use crate::provider::Track;
use std::sync::atomic::{AtomicBool, AtomicU32};
use std::sync::{Arc, Mutex};

/// Default process name candidates when `source_id` is empty.
const DEFAULT_PROCESS_CANDIDATES: &[&str] = &[
    "TIDALPlayer.exe",
    "TIDAL.exe",
    "Spotify.exe",
    "AppleMusic.exe",
];

/// Parse a `source_id` (e.g. `"TIDAL.exe"` or `"TIDAL.exe,TIDALPlayer.exe"`) into
/// lowercase candidate executable names.
pub fn parse_target_executables(source_id: &str) -> Vec<String> {
    let custom: Vec<String> = source_id
        .split([',', ';'])
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase())
        .collect();
    if !custom.is_empty() {
        return custom;
    }
    DEFAULT_PROCESS_CANDIDATES
        .iter()
        .map(|s| s.to_ascii_lowercase())
        .collect()
}

/// Derive a short SMTC app hint (e.g. `"tidal"` from `"TIDAL.exe"`).
pub fn smtc_hint_from_source(source_id: &str) -> String {
    let first = source_id
        .split([',', ';'])
        .map(|s| s.trim())
        .find(|s| !s.is_empty())
        .unwrap_or("tidal");
    first
        .trim_end_matches(".exe")
        .trim_end_matches(".EXE")
        .to_ascii_lowercase()
}

/// Drive the target desktop music player's live Windows audio session volume
/// (distance attenuation, dialogue ducking, pause mute, VR Radio volume slider)
/// and poll SMTC Now Playing until `cancel` is set.
pub fn run_desktop_app_session(
    source_id: &str,
    target_volume_bits: Arc<AtomicU32>,
    now_playing_out: Arc<Mutex<Option<Track>>>,
    cancel: &AtomicBool,
) -> Result<(), String> {
    #[cfg(windows)]
    {
        win_impl::session_loop(source_id, target_volume_bits, now_playing_out, cancel)
    }
    #[cfg(not(windows))]
    {
        let _ = (source_id, target_volume_bits, now_playing_out, cancel);
        Err("desktop_app bridge is only supported on Windows".into())
    }
}

/// Capture live 48 kHz stereo PCM from a named Windows audio endpoint
/// (`capture_device`, e.g. `"CABLE Output"` or an unused HDMI render output via
/// WASAPI loopback) into `ring` for full 3D XAudio2 spatialization, while
/// polling SMTC Now Playing and cleanly pausing on exit.
pub fn run_device_capture_session(
    source_id: &str,
    capture_device: &str,
    ring: &PcmRingBuffer,
    now_playing_out: Arc<Mutex<Option<Track>>>,
    cancel: &AtomicBool,
) -> Result<(), String> {
    #[cfg(windows)]
    {
        win_impl::device_capture_loop(source_id, capture_device, ring, now_playing_out, cancel)
    }
    #[cfg(not(windows))]
    {
        let _ = (source_id, capture_device, ring, now_playing_out, cancel);
        Err("capture_device is only supported on Windows".into())
    }
}

/// Send a transport command (`"play"`, `"pause"`, `"toggle"`, `"next"`, `"prev"`)
/// to the target media player via Windows SMTC (with `VK_MEDIA_*` fallback).
pub fn send_media_command(source_id: &str, cmd: &str) -> bool {
    #[cfg(windows)]
    {
        win_impl::send_smtc_command(source_id, cmd)
    }
    #[cfg(not(windows))]
    {
        let _ = (source_id, cmd);
        false
    }
}

/// Query current Now Playing metadata (`Artist - Title`) via Windows SMTC.
pub fn poll_now_playing(source_id: &str) -> Option<Track> {
    #[cfg(windows)]
    {
        win_impl::poll_smtc_now_playing(source_id)
    }
    #[cfg(not(windows))]
    {
        let _ = source_id;
        None
    }
}

#[cfg(windows)]
mod win_impl {
    use super::{parse_target_executables, smtc_hint_from_source};
    use crate::decoder::{PcmRingBuffer, OUTPUT_CHANNELS, OUTPUT_SAMPLE_RATE};
    use crate::provider::Track;
    use std::collections::{HashMap, HashSet};
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use std::sync::{Arc, Mutex, OnceLock};
    use std::time::{Duration, Instant};
    use windows::core::{Interface, GUID};
    use windows::Media::Control::GlobalSystemMediaTransportControlsSessionManager;
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::Media::Audio::{
        eCapture, eMultimedia, eRender, IAudioCaptureClient, IAudioClient, IAudioSessionControl2,
        IAudioSessionManager2, IMMDevice, IMMDeviceEnumerator, ISimpleAudioVolume,
        MMDeviceEnumerator, AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED,
        AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_LOOPBACK,
        AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, DEVICE_STATE_ACTIVE, WAVEFORMATEX,
    };
    use windows::Win32::System::Com::StructuredStorage::PropVariantToStringAlloc;
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
        COINIT_MULTITHREADED, STGM_READ,
    };
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        keybd_event, KEYEVENTF_KEYUP, VK_MEDIA_NEXT_TRACK, VK_MEDIA_PLAY_PAUSE,
        VK_MEDIA_PREV_TRACK,
    };
    use windows::Win32::Foundation::PROPERTYKEY;

    const WAVE_FORMAT_PCM: u16 = 1;
    /// `PKEY_Device_FriendlyName` = `{A45C254E-DF1C-4EFD-8020-67D146A850E0}, 14`.
    const PKEY_DEVICE_FRIENDLY_NAME: PROPERTYKEY = PROPERTYKEY {
        fmtid: GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0),
        pid: 14,
    };

    /// Serializes SMTC transport commands so rapid successive VR clicks never race.
    static SMTC_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

    struct ComGuard(bool);
    impl ComGuard {
        fn init_mta() -> Self {
            let ok = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() };
            Self(ok)
        }
    }
    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.0 {
                unsafe { CoUninitialize() };
            }
        }
    }

    /// Find all PIDs matching any target executable name.
    fn find_matching_pids(targets: &[String]) -> Vec<u32> {
        let mut pids = Vec::new();
        let Ok(snap) = (unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }) else {
            return pids;
        };
        let mut entry = PROCESSENTRY32W {
            dwSize: core::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        if unsafe { Process32FirstW(snap, &mut entry) }.is_ok() {
            loop {
                let end = entry
                    .szExeFile
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(entry.szExeFile.len());
                let name = String::from_utf16_lossy(&entry.szExeFile[..end]).to_ascii_lowercase();
                if targets
                    .iter()
                    .any(|t| name == *t || name.starts_with(t.trim_end_matches(".exe")))
                {
                    pids.push(entry.th32ProcessID);
                }
                if unsafe { Process32NextW(snap, &mut entry) }.is_err() {
                    break;
                }
            }
        }
        unsafe {
            let _ = CloseHandle(snap);
        }
        pids
    }

    struct ManagedSession {
        vol: ISimpleAudioVolume,
        orig_volume: f32,
        orig_mute: bool,
    }

    /// RAII guard tracking all WASAPI sessions belonging to the target music app.
    /// Restores every session's original volume & mute state unconditionally on drop.
    struct SessionVolumeGuard {
        sessions: HashMap<u32, ManagedSession>,
    }

    impl SessionVolumeGuard {
        fn new() -> Self {
            Self {
                sessions: HashMap::new(),
            }
        }

        /// Discover any active WASAPI sessions belonging to `pid_set` on the default render device.
        fn refresh(&mut self, pid_set: &HashSet<u32>) {
            let enumerator: Result<IMMDeviceEnumerator, _> =
                unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) };
            let Ok(enumerator) = enumerator else { return };
            let Ok(device) = (unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eMultimedia) })
            else {
                return;
            };
            let Ok(mgr) = (unsafe { device.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) })
            else {
                return;
            };
            let Ok(list) = (unsafe { mgr.GetSessionEnumerator() }) else {
                return;
            };
            let count = unsafe { list.GetCount() }.unwrap_or(0);

            for i in 0..count {
                let Ok(ctrl) = (unsafe { list.GetSession(i) }) else {
                    continue;
                };
                let Ok(ctrl2) = ctrl.cast::<IAudioSessionControl2>() else {
                    continue;
                };
                let Ok(pid) = (unsafe { ctrl2.GetProcessId() }) else {
                    continue;
                };
                if !pid_set.contains(&pid) || self.sessions.contains_key(&pid) {
                    continue;
                }
                if let Ok(vol) = ctrl.cast::<ISimpleAudioVolume>() {
                    let orig_volume = unsafe { vol.GetMasterVolume() }.unwrap_or(1.0);
                    let orig_mute = unsafe { vol.GetMute() }.map(|b| b.as_bool()).unwrap_or(false);
                    self.sessions.insert(
                        pid,
                        ManagedSession {
                            vol,
                            orig_volume,
                            orig_mute,
                        },
                    );
                }
            }
        }

        /// Apply smoothed spatial/ducking volume (0.0..=1.0) to all matched sessions.
        fn apply_volume(&self, gain: f32) {
            let clamped = gain.clamp(0.0, 1.0);
            let mute = clamped <= 0.001;
            for s in self.sessions.values() {
                let target = (s.orig_volume * clamped).clamp(0.0, 1.0);
                unsafe {
                    let _ = s.vol.SetMasterVolume(target, core::ptr::null());
                    let _ = s.vol.SetMute(mute, core::ptr::null());
                }
            }
        }
    }

    impl Drop for SessionVolumeGuard {
        fn drop(&mut self) {
            for (_, s) in self.sessions.drain() {
                unsafe {
                    let _ = s.vol.SetMasterVolume(s.orig_volume, core::ptr::null());
                    let _ = s.vol.SetMute(s.orig_mute, core::ptr::null());
                }
            }
        }
    }

    pub(super) fn session_loop(
        source_id: &str,
        target_volume_bits: Arc<AtomicU32>,
        now_playing_out: Arc<Mutex<Option<Track>>>,
        cancel: &AtomicBool,
    ) -> Result<(), String> {
        let _com = ComGuard::init_mta();

        let targets = parse_target_executables(source_id);
        let initial_pids = find_matching_pids(&targets);
        if initial_pids.is_empty() {
            return Err(format!(
                "Music app not running ({}). Start TIDAL and try again.",
                if source_id.trim().is_empty() {
                    "TIDAL.exe"
                } else {
                    source_id
                }
            ));
        }

        let mut guard = SessionVolumeGuard::new();
        let pid_set: HashSet<u32> = initial_pids.into_iter().collect();
        guard.refresh(&pid_set);

        // Nudge SMTC play if the app is currently paused when the user tunes in.
        let _ = send_smtc_command_inner(source_id, "play");

        let mut current_vol = 0.0f32;
        let mut last_refresh = Instant::now();
        let mut last_smtc = Instant::now() - Duration::from_secs(2);

        while !cancel.load(Ordering::Relaxed) {
            let target_vol = f32::from_bits(target_volume_bits.load(Ordering::Relaxed)).clamp(0.0, 1.0);
            // Smooth ~60 ms slew to prevent clicks on pause/ducking transitions.
            current_vol += (target_vol - current_vol) * 0.35;
            if (target_vol - current_vol).abs() < 0.002 {
                current_vol = target_vol;
            }
            guard.apply_volume(current_vol);

            // Re-scan WASAPI sessions every 2s in case TIDAL created a new audio session.
            if last_refresh.elapsed() >= Duration::from_secs(2) {
                last_refresh = Instant::now();
                let pids: HashSet<u32> = find_matching_pids(&targets).into_iter().collect();
                guard.refresh(&pids);
            }

            // Poll SMTC Now Playing every 1s on this COM-initialized thread.
            if last_smtc.elapsed() >= Duration::from_secs(1) {
                last_smtc = Instant::now();
                if let Some(np) = poll_smtc_now_playing_inner(source_id) {
                    if let Ok(mut slot) = now_playing_out.lock() {
                        *slot = Some(np);
                    }
                }
            }

            std::thread::sleep(Duration::from_millis(33));
        }

        // Pause the desktop player cleanly BEFORE SessionVolumeGuard restores its Windows
        // mixer volume so TIDAL/Spotify never keeps playing over another radio station.
        guard.apply_volume(0.0);
        let _ = send_smtc_command_inner(source_id, "pause");
        std::thread::sleep(Duration::from_millis(120));

        Ok(())
    }

    fn device_friendly_name(dev: &IMMDevice) -> Option<String> {
        let store = unsafe { dev.OpenPropertyStore(STGM_READ) }.ok()?;
        let prop = unsafe { store.GetValue(&PKEY_DEVICE_FRIENDLY_NAME) }.ok()?;
        let pwstr = unsafe { PropVariantToStringAlloc(&prop) }.ok()?;
        let name = unsafe { pwstr.to_string() }.ok();
        unsafe { CoTaskMemFree(Some(pwstr.0.cast())) };
        name
    }

    /// Find an active Windows audio endpoint whose friendly name contains `needle`
    /// (case-insensitive). Checks Capture endpoints first (e.g. `CABLE Output`),
    /// then Render endpoints for WASAPI Loopback (e.g. an unused monitor HDMI output).
    fn find_named_endpoint(needle: &str) -> Result<(IMMDevice, bool), String> {
        let needle_lc = needle.trim().to_ascii_lowercase();
        let enumerator: IMMDeviceEnumerator =
            unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
                .map_err(|e| format!("MMDeviceEnumerator failed: {e}"))?;

        for (flow, is_loopback) in [(eCapture, false), (eRender, true)] {
            let Ok(coll) = (unsafe { enumerator.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE) })
            else {
                continue;
            };
            let count = unsafe { coll.GetCount() }.unwrap_or(0);
            for i in 0..count {
                let Ok(dev) = (unsafe { coll.Item(i) }) else {
                    continue;
                };
                if let Some(name) = device_friendly_name(&dev) {
                    if name.to_ascii_lowercase().contains(&needle_lc) {
                        return Ok((dev, is_loopback));
                    }
                }
            }
        }
        Err(format!(
            "Audio capture_device '{needle}' not found among active Windows audio devices"
        ))
    }

    pub(super) fn device_capture_loop(
        source_id: &str,
        capture_device: &str,
        ring: &PcmRingBuffer,
        now_playing_out: Arc<Mutex<Option<Track>>>,
        cancel: &AtomicBool,
    ) -> Result<(), String> {
        let _com = ComGuard::init_mta();
        let (device, is_loopback) = find_named_endpoint(capture_device)?;

        let client: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None) }
            .map_err(|e| format!("WASAPI Activate(IAudioClient) failed: {e}"))?;

        let block_align = OUTPUT_CHANNELS * 2;
        let fmt = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM,
            nChannels: OUTPUT_CHANNELS,
            nSamplesPerSec: OUTPUT_SAMPLE_RATE,
            nAvgBytesPerSec: OUTPUT_SAMPLE_RATE * (block_align as u32),
            nBlockAlign: block_align,
            wBitsPerSample: 16,
            cbSize: 0,
        };

        let mut flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        if is_loopback {
            flags |= AUDCLNT_STREAMFLAGS_LOOPBACK;
        }

        unsafe { client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 1_000_000, 0, &fmt, None) }
            .map_err(|e| format!("WASAPI Initialize('{capture_device}') failed: {e}"))?;

        let capture: IAudioCaptureClient = unsafe { client.GetService() }
            .map_err(|e| format!("WASAPI GetService(IAudioCaptureClient) failed: {e}"))?;

        unsafe { client.Start() }
            .map_err(|e| format!("WASAPI Start('{capture_device}') failed: {e}"))?;

        let _ = send_smtc_command_inner(source_id, "play");

        let mut silence_scratch: Vec<i16> = Vec::new();
        let mut last_smtc = Instant::now() - Duration::from_secs(2);

        while !cancel.load(Ordering::Relaxed) {
            loop {
                if cancel.load(Ordering::Relaxed) {
                    break;
                }
                let packet_frames = unsafe { capture.GetNextPacketSize() }.unwrap_or(0);
                if packet_frames == 0 {
                    break;
                }
                let mut data_ptr: *mut u8 = core::ptr::null_mut();
                let mut num_frames: u32 = 0;
                let mut buf_flags: u32 = 0;
                if unsafe {
                    capture.GetBuffer(&mut data_ptr, &mut num_frames, &mut buf_flags, None, None)
                }
                .is_err()
                {
                    break;
                }

                let sample_count = (num_frames as usize) * (OUTPUT_CHANNELS as usize);
                if (buf_flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0 || data_ptr.is_null() {
                    silence_scratch.resize(sample_count, 0);
                    ring.push_blocking(&silence_scratch[..sample_count], cancel);
                } else {
                    // SAFETY: WASAPI initialized as 16-bit stereo PCM with `num_frames` frames.
                    let samples =
                        unsafe { core::slice::from_raw_parts(data_ptr as *const i16, sample_count) };
                    ring.push_blocking(samples, cancel);
                }
                let _ = unsafe { capture.ReleaseBuffer(num_frames) };
            }

            if last_smtc.elapsed() >= Duration::from_secs(1) {
                last_smtc = Instant::now();
                if let Some(np) = poll_smtc_now_playing_inner(source_id) {
                    if let Ok(mut slot) = now_playing_out.lock() {
                        *slot = Some(np);
                    }
                }
            }

            std::thread::sleep(Duration::from_millis(8));
        }

        let _ = unsafe { client.Stop() };
        let _ = send_smtc_command_inner(source_id, "pause");
        Ok(())
    }

    fn find_smtc_session(
        source_id: &str,
    ) -> Option<windows::Media::Control::GlobalSystemMediaTransportControlsSession> {
        let mgr = GlobalSystemMediaTransportControlsSessionManager::RequestAsync()
            .ok()?
            .join()
            .ok()?;
        let hint = smtc_hint_from_source(source_id);
        if let Ok(sessions) = mgr.GetSessions() {
            let n = sessions.Size().unwrap_or(0);
            for i in 0..n {
                if let Ok(s) = sessions.GetAt(i) {
                    if let Ok(aumid) = s.SourceAppUserModelId() {
                        if aumid.to_string().to_ascii_lowercase().contains(&hint) {
                            return Some(s);
                        }
                    }
                }
            }
        }
        mgr.GetCurrentSession().ok()
    }

    fn send_media_vk_fallback(cmd: &str) -> bool {
        let vk = match cmd {
            "play" | "pause" | "toggle" => VK_MEDIA_PLAY_PAUSE.0 as u8,
            "next" => VK_MEDIA_NEXT_TRACK.0 as u8,
            "prev" | "previous" => VK_MEDIA_PREV_TRACK.0 as u8,
            _ => return false,
        };
        unsafe {
            keybd_event(vk, 0, Default::default(), 0);
            keybd_event(vk, 0, KEYEVENTF_KEYUP, 0);
        }
        true
    }

    fn send_smtc_command_inner(source_id: &str, cmd: &str) -> bool {
        let _lock = SMTC_LOCK.get_or_init(|| Mutex::new(())).lock().ok();
        let sent = if let Some(session) = find_smtc_session(source_id) {
            let op = match cmd {
                "play" => session.TryPlayAsync(),
                "pause" => session.TryPauseAsync(),
                "toggle" => session.TryTogglePlayPauseAsync(),
                "next" => session.TrySkipNextAsync(),
                "prev" | "previous" => session.TrySkipPreviousAsync(),
                _ => return false,
            };
            op.ok().and_then(|a| a.join().ok()).unwrap_or(false)
        } else {
            false
        };
        if sent {
            true
        } else {
            send_media_vk_fallback(cmd)
        }
    }

    pub(super) fn send_smtc_command(source_id: &str, cmd: &str) -> bool {
        let _com = ComGuard::init_mta();
        send_smtc_command_inner(source_id, cmd)
    }

    fn poll_smtc_now_playing_inner(source_id: &str) -> Option<Track> {
        let session = find_smtc_session(source_id)?;
        let props = session.TryGetMediaPropertiesAsync().ok()?.join().ok()?;
        let title = props.Title().ok()?.to_string();
        let artist = props.Artist().ok().map(|s| s.to_string()).unwrap_or_default();
        let album = props
            .AlbumTitle()
            .ok()
            .map(|s| s.to_string())
            .unwrap_or_default();
        if title.is_empty() && artist.is_empty() {
            return None;
        }
        Some(Track {
            id: "smtc".to_string(),
            title,
            artist,
            album,
            duration_secs: 0,
        })
    }

    pub(super) fn poll_smtc_now_playing(source_id: &str) -> Option<Track> {
        let _com = ComGuard::init_mta();
        poll_smtc_now_playing_inner(source_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_custom_and_default_executables() {
        let def = parse_target_executables("");
        assert!(def.iter().any(|e| e == "tidal.exe"));
        assert!(def.iter().any(|e| e == "spotify.exe"));

        let custom = parse_target_executables("TIDAL.exe, TIDALPlayer.exe");
        assert_eq!(custom, vec!["tidal.exe", "tidalplayer.exe"]);
    }

    #[test]
    fn derives_smtc_hint() {
        assert_eq!(smtc_hint_from_source("TIDAL.exe"), "tidal");
        assert_eq!(smtc_hint_from_source("Spotify.exe"), "spotify");
        assert_eq!(smtc_hint_from_source(""), "tidal");
    }
}
