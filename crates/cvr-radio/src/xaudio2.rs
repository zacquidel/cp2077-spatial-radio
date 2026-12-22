//! Streaming XAudio2 output backend with live stereo panning and Low-Pass Filter.
//!
//! Uses the same dynamic `xaudio2_9.dll` loader pattern as `cvr-rig`'s
//! `port_sound.rs` so the plugin has zero hard link dependency on XAudio2.
//! On non-Windows hosts (e.g. Linux CI / unit tests), a no-op stub compiles so
//! all pure-Rust tests run natively.

use crate::decoder::PcmRingBuffer;
use crate::spatial::SpatialParams;
use std::sync::{Arc, Mutex};

/// Handle to the background XAudio2 streaming thread.
pub struct AudioOutput {
    #[cfg(windows)]
    stop: Arc<std::sync::atomic::AtomicBool>,
    #[cfg(windows)]
    thread: Option<std::thread::JoinHandle<()>>,
    params: Arc<Mutex<SpatialParams>>,
    paused: Arc<std::sync::atomic::AtomicBool>,
    #[cfg(not(windows))]
    _ring: Arc<PcmRingBuffer>,
}

impl AudioOutput {
    /// Start the streaming audio output thread consuming 48 kHz stereo `i16` PCM from `ring`.
    pub fn start(ring: Arc<PcmRingBuffer>) -> Self {
        let params = Arc::new(Mutex::new(SpatialParams::default()));
        let paused = Arc::new(std::sync::atomic::AtomicBool::new(false));

        #[cfg(windows)]
        {
            let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let stop_c = Arc::clone(&stop);
            let params_c = Arc::clone(&params);
            let paused_c = Arc::clone(&paused);
            let thread = std::thread::Builder::new()
                .name("cvr-radio-xaudio2".into())
                .spawn(move || win_impl::run_xaudio2_loop(ring, params_c, paused_c, stop_c))
                .ok();
            Self {
                stop,
                thread,
                params,
                paused,
            }
        }

        #[cfg(not(windows))]
        {
            Self {
                params,
                paused,
                _ring: ring,
            }
        }
    }

    /// Update the live spatial volume, stereo L/R pan, and low-pass cutoff.
    pub fn set_spatial(&self, p: SpatialParams) {
        if let Ok(mut guard) = self.params.lock() {
            *guard = p;
        }
    }

    /// Pause or resume draining PCM from the ring buffer.
    pub fn set_paused(&self, paused: bool) {
        self.paused
            .store(paused, std::sync::atomic::Ordering::SeqCst);
    }

    /// Cleanly stop the XAudio2 streaming thread.
    pub fn shutdown(&mut self) {
        #[cfg(windows)]
        {
            self.stop.store(true, std::sync::atomic::Ordering::SeqCst);
            if let Some(h) = self.thread.take() {
                let _ = h.join();
            }
        }
    }
}

impl Drop for AudioOutput {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(windows)]
mod win_impl {
    use crate::decoder::{PcmRingBuffer, OUTPUT_CHANNELS, OUTPUT_SAMPLE_RATE};
    use crate::spatial::{hz_to_xaudio2_freq, SpatialParams, SpatialSmoother, ThreeBandFilter};
    use core::ffi::c_void;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};
    use windows::core::{PCSTR, PCWSTR};
    use windows::Win32::Media::Audio::XAudio2::{
        IXAudio2, IXAudio2MasteringVoice, IXAudio2SourceVoice, LowPassFilter, XAUDIO2_BUFFER,
        XAUDIO2_FILTER_PARAMETERS, XAUDIO2_VOICE_STATE,
    };
    use windows::Win32::Media::Audio::{AudioCategory_GameEffects, WAVEFORMATEX};
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
    use windows::Win32::System::LibraryLoader::{
        GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32,
    };

    const WAVE_FORMAT_PCM: u16 = 1;
    const XAUDIO2_VOICE_USEFILTER: u32 = 0x8;
    const XAUDIO2_VOICE_NOSAMPLESPLAYED: u32 = 0x100;
    const XAUDIO2_DEFAULT_PROCESSOR: u32 = 1;
    const XAUDIO2_DEFAULT_FREQ_RATIO: f32 = 2.0;

    /// 20 ms chunks at 48 kHz stereo = 960 frames = 1920 i16 samples per buffer.
    const CHUNK_FRAMES: usize = 960;
    const CHUNK_SAMPLES: usize = CHUNK_FRAMES * (OUTPUT_CHANNELS as usize);
    const NUM_BUFFERS: usize = 4;

    type XAudio2CreateFn = unsafe extern "system" fn(*mut *mut c_void, u32, u32) -> i32;

    fn create_xaudio2() -> Option<IXAudio2> {
        let dll_wide: Vec<u16> = "xaudio2_9.dll\0".encode_utf16().collect();
        // SAFETY: system32-only load of Windows inbox XAudio2.9 DLL.
        let module = unsafe { LoadLibraryExW(PCWSTR(dll_wide.as_ptr()), None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()? };
        let sym = unsafe { GetProcAddress(module, PCSTR(b"XAudio2Create\0".as_ptr()))? };
        let create_fn: XAudio2CreateFn = unsafe { core::mem::transmute(sym) };
        let mut raw: *mut c_void = core::ptr::null_mut();
        let hr = unsafe { create_fn(&mut raw, 0, XAUDIO2_DEFAULT_PROCESSOR) };
        if hr < 0 || raw.is_null() {
            return None;
        }
        // SAFETY: XAudio2Create returned a valid COM IXAudio2 pointer with refcount 1.
        Some(unsafe { core::mem::transmute::<*mut c_void, IXAudio2>(raw) })
    }

    pub(super) fn run_xaudio2_loop(
        ring: Arc<PcmRingBuffer>,
        params: Arc<Mutex<SpatialParams>>,
        paused: Arc<AtomicBool>,
        stop: Arc<AtomicBool>,
    ) {
        // SAFETY: initialize COM on this dedicated audio feeder thread.
        let com_ok = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() };

        let Some(xa) = create_xaudio2() else {
            if com_ok {
                unsafe { CoUninitialize() };
            }
            return;
        };

        let mut master: Option<IXAudio2MasteringVoice> = None;
        let hr = unsafe {
            xa.CreateMasteringVoice(
                &mut master,
                2,
                OUTPUT_SAMPLE_RATE,
                0,
                PCWSTR::null(),
                None,
                AudioCategory_GameEffects,
            )
        };
        let Some(master) = (if hr.is_ok() { master } else { None }) else {
            if com_ok {
                unsafe { CoUninitialize() };
            }
            return;
        };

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

        let mut source: Option<IXAudio2SourceVoice> = None;
        let hr = unsafe {
            xa.CreateSourceVoice(
                &mut source,
                &fmt,
                XAUDIO2_VOICE_USEFILTER,
                XAUDIO2_DEFAULT_FREQ_RATIO,
                None,
                None,
                None,
            )
        };
        let Some(source) = (if hr.is_ok() { source } else { None }) else {
            unsafe { master.DestroyVoice() };
            if com_ok {
                unsafe { CoUninitialize() };
            }
            return;
        };

        let _ = unsafe { source.Start(0, 0) };

        let mut buffers: Vec<Vec<i16>> = (0..NUM_BUFFERS).map(|_| vec![0i16; CHUNK_SAMPLES]).collect();
        let mut next_buf = 0usize;
        let mut smoother = SpatialSmoother::default();
        let mut band_filter = ThreeBandFilter::new(OUTPUT_SAMPLE_RATE);
        let mut last_tick = Instant::now();

        while !stop.load(Ordering::Relaxed) {
            let now = Instant::now();
            let dt = now.duration_since(last_tick).as_secs_f32();
            last_tick = now;

            let target = params.lock().map(|g| *g).unwrap_or_default();
            let smooth = smoother.step(target, dt);

            // Apply live volume, full 2x2 stereo panning/speaker matrix, and 1-pole LPF.
            let lpf = XAUDIO2_FILTER_PARAMETERS {
                Type: LowPassFilter,
                Frequency: hz_to_xaudio2_freq(smooth.lpf_hz, OUTPUT_SAMPLE_RATE),
                OneOverQ: 1.0,
            };
            unsafe {
                let _ = source.SetVolume(smooth.volume, 0);
                let _ = source.SetOutputMatrix(&master, 2, 2, smooth.matrix.as_ptr(), 0);
                let _ = source.SetFilterParameters(&lpf, 0);
            }

            // Keep up to NUM_BUFFERS queued in XAudio2.
            let mut state = XAUDIO2_VOICE_STATE::default();
            unsafe { source.GetState(&mut state, XAUDIO2_VOICE_NOSAMPLESPLAYED) };

            let is_paused = paused.load(Ordering::Relaxed);
            let mut queued = state.BuffersQueued as usize;
            while queued < NUM_BUFFERS {
                let buf = &mut buffers[next_buf];
                if is_paused {
                    buf.fill(0);
                } else {
                    ring.pop_into(buf);
                    band_filter.process_interleaved_i16(buf, smooth.band_gains);
                }
                let xa_buf = XAUDIO2_BUFFER {
                    Flags: 0,
                    AudioBytes: (buf.len() * 2) as u32,
                    pAudioData: buf.as_ptr().cast(),
                    PlayBegin: 0,
                    PlayLength: 0,
                    LoopBegin: 0,
                    LoopLength: 0,
                    LoopCount: 0,
                    pContext: core::ptr::null_mut(),
                };
                if unsafe { source.SubmitSourceBuffer(&xa_buf, None) }.is_err() {
                    break;
                }
                next_buf = (next_buf + 1) % NUM_BUFFERS;
                queued += 1;
            }

            std::thread::sleep(Duration::from_millis(8));
        }

        unsafe {
            let _ = source.Stop(0, 0);
            let _ = source.FlushSourceBuffers();
            source.DestroyVoice();
            master.DestroyVoice();
            if com_ok {
                CoUninitialize();
            }
        }
    }
}
