//! Pure-Rust streaming audio decoder (`symphonia`) and stereo 48 kHz PCM ring buffer.
//!
//! Decodes FLAC, AAC, MP4/fMP4 (MPEG-DASH), MP3, and WAV into interleaved
//! 16-bit stereo PCM at [`OUTPUT_SAMPLE_RATE`] (48,000 Hz) for direct
//! consumption by the XAudio2 streaming voice.

use crate::manifest::StreamManifest;
use std::collections::VecDeque;
use std::io::Cursor;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;
use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::{DecoderOptions, CODEC_TYPE_NULL};
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::FormatOptions;
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;

/// Target output format for the XAudio2 streaming voice: 48 kHz stereo 16-bit PCM.
pub const OUTPUT_SAMPLE_RATE: u32 = 48_000;
pub const OUTPUT_CHANNELS: u16 = 2;

/// Ring buffer capacity (~3 seconds of 48 kHz stereo i16 samples = 288,000 samples).
const DEFAULT_CAPACITY_SAMPLES: usize = (OUTPUT_SAMPLE_RATE as usize) * (OUTPUT_CHANNELS as usize) * 3;

/// Bounded, thread-safe stereo `i16` PCM ring buffer between the decoder thread
/// and the XAudio2 audio feeder thread.
pub struct PcmRingBuffer {
    inner: Mutex<VecDeque<i16>>,
    capacity: usize,
    not_full: Condvar,
}

impl PcmRingBuffer {
    pub fn new(capacity_samples: usize) -> Self {
        Self {
            inner: Mutex::new(VecDeque::with_capacity(capacity_samples)),
            capacity: capacity_samples.max(4096),
            not_full: Condvar::new(),
        }
    }

    pub fn default_sized() -> Arc<Self> {
        Arc::new(Self::new(DEFAULT_CAPACITY_SAMPLES))
    }

    /// Push stereo interleaved samples, blocking briefly while full unless `cancel` is set.
    pub fn push_blocking(&self, samples: &[i16], cancel: &AtomicBool) -> bool {
        let mut offset = 0;
        while offset < samples.len() {
            if cancel.load(Ordering::Relaxed) {
                return false;
            }
            let mut q = self.inner.lock().unwrap();
            let free = self.capacity.saturating_sub(q.len());
            if free == 0 {
                let (guard, _) = self
                    .not_full
                    .wait_timeout(q, Duration::from_millis(25))
                    .unwrap();
                drop(guard);
                continue;
            }
            let take = free.min(samples.len() - offset);
            q.extend(&samples[offset..offset + take]);
            offset += take;
        }
        true
    }

    /// Pop up to `out.len()` samples, padding any shortfall with silence (`0`).
    /// Returns the number of real samples read.
    pub fn pop_into(&self, out: &mut [i16]) -> usize {
        let mut q = self.inner.lock().unwrap();
        let avail = q.len().min(out.len());
        for slot in out.iter_mut().take(avail) {
            *slot = q.pop_front().unwrap_or(0);
        }
        for slot in out.iter_mut().skip(avail) {
            *slot = 0;
        }
        if avail > 0 {
            self.not_full.notify_one();
        }
        avail
    }

    /// Discard all buffered audio immediately (used on station change / skip / stop).
    pub fn clear(&self) {
        let mut q = self.inner.lock().unwrap();
        q.clear();
        self.not_full.notify_all();
    }

    pub fn len(&self) -> usize {
        self.inner.lock().unwrap().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Download all URLs in a [`StreamManifest`] (BTS single file or MPEG-DASH segments)
/// and decode them into `ring`. Returns `Ok(())` when the track finishes or is cancelled.
pub fn stream_manifest_to_ring(
    agent: &ureq::Agent,
    manifest: &StreamManifest,
    ring: &PcmRingBuffer,
    cancel: &AtomicBool,
) -> Result<(), String> {
    if manifest.urls.is_empty() {
        return Err("empty stream manifest".into());
    }

    let mut data = Vec::new();
    for (idx, url) in manifest.urls.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            return Ok(());
        }
        let resp = agent
            .get(url)
            .call()
            .map_err(|e| format!("segment {idx} HTTP fetch failed: {e}"))?;
        let mut reader = resp.into_reader();
        std::io::copy(&mut reader, &mut data)
            .map_err(|e| format!("segment {idx} read failed: {e}"))?;
    }

    if cancel.load(Ordering::Relaxed) {
        return Ok(());
    }

    let hint_ext = mime_to_ext(&manifest.audio_mime);
    decode_bytes_to_ring(data, hint_ext, ring, cancel)
}

/// Decode an in-memory audio container (`flac`, `mp4`, `aac`, `mp3`, `wav`) into `ring`.
pub fn decode_bytes_to_ring(
    bytes: Vec<u8>,
    ext_hint: Option<&str>,
    ring: &PcmRingBuffer,
    cancel: &AtomicBool,
) -> Result<(), String> {
    decode_reader_to_ring(Box::new(Cursor::new(bytes)), ext_hint, ring, cancel)
}

/// Stream-decode any [`symphonia::core::io::MediaSource`] (e.g. a local `File` or
/// in-memory `Cursor`) into `ring`.
pub fn decode_reader_to_ring(
    source: Box<dyn symphonia::core::io::MediaSource>,
    ext_hint: Option<&str>,
    ring: &PcmRingBuffer,
    cancel: &AtomicBool,
) -> Result<(), String> {
    let mss = MediaSourceStream::new(source, Default::default());
    let mut hint = Hint::new();
    if let Some(ext) = ext_hint {
        hint.with_extension(ext);
    }

    let probed = symphonia::default::get_probe()
        .format(
            &hint,
            mss,
            &FormatOptions::default(),
            &MetadataOptions::default(),
        )
        .map_err(|e| format!("symphonia probe failed: {e}"))?;

    let mut format = probed.format;
    let track = format
        .tracks()
        .iter()
        .find(|t| t.codec_params.codec != CODEC_TYPE_NULL)
        .ok_or_else(|| "no playable audio track found".to_string())?;
    let track_id = track.id;

    let mut decoder = symphonia::default::get_codecs()
        .make(&track.codec_params, &DecoderOptions::default())
        .map_err(|e| format!("symphonia codec init failed: {e}"))?;

    let mut resampler = LinearStereoResampler::default();

    loop {
        if cancel.load(Ordering::Relaxed) {
            return Ok(());
        }
        let packet = match format.next_packet() {
            Ok(p) => p,
            Err(SymphoniaError::IoError(ref e))
                if e.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                break;
            }
            Err(SymphoniaError::ResetRequired) => {
                decoder.reset();
                continue;
            }
            Err(e) => return Err(format!("demux error: {e}")),
        };

        if packet.track_id() != track_id {
            continue;
        }

        let decoded = match decoder.decode(&packet) {
            Ok(d) => d,
            Err(SymphoniaError::DecodeError(_)) => continue,
            Err(SymphoniaError::IoError(ref e))
                if e.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                break;
            }
            Err(e) => return Err(format!("decode error: {e}")),
        };

        let spec = *decoded.spec();
        let src_channels = spec.channels.count().max(1);
        let src_rate = spec.rate.max(8000);

        let mut sample_buf = SampleBuffer::<f32>::new(decoded.capacity() as u64, spec);
        sample_buf.copy_interleaved_ref(decoded);
        let interleaved = sample_buf.samples();

        let out_i16 = resampler.process_to_48k_stereo(interleaved, src_channels, src_rate);
        if !out_i16.is_empty() && !ring.push_blocking(&out_i16, cancel) {
            return Ok(());
        }
    }

    Ok(())
}

fn mime_to_ext(mime: &str) -> Option<&'static str> {
    if mime.contains("flac") {
        Some("flac")
    } else if mime.contains("mp4") || mime.contains("m4a") {
        Some("mp4")
    } else if mime.contains("aac") {
        Some("aac")
    } else if mime.contains("mpeg") || mime.contains("mp3") {
        Some("mp3")
    } else if mime.contains("wav") {
        Some("wav")
    } else {
        None
    }
}

/// Lightweight linear stereo resampler converting any input sample rate
/// (44.1 kHz, 48 kHz, 96 kHz, 192 kHz) and channel layout into 48 kHz stereo `i16`.
#[derive(Default)]
struct LinearStereoResampler {
    frac_pos: f64,
}

impl LinearStereoResampler {
    fn process_to_48k_stereo(
        &mut self,
        input: &[f32],
        src_channels: usize,
        src_rate: u32,
    ) -> Vec<i16> {
        let frames = input.len() / src_channels;
        if frames == 0 {
            return Vec::new();
        }

        let read_lr = |frame_idx: usize| -> (f32, f32) {
            let base = frame_idx * src_channels;
            let l = input[base];
            let r = if src_channels >= 2 {
                input[base + 1]
            } else {
                l
            };
            (l, r)
        };

        if src_rate == OUTPUT_SAMPLE_RATE {
            let mut out = Vec::with_capacity(frames * 2);
            for i in 0..frames {
                let (l, r) = read_lr(i);
                out.push(f32_to_i16(l));
                out.push(f32_to_i16(r));
            }
            return out;
        }

        let step = (src_rate as f64) / (OUTPUT_SAMPLE_RATE as f64);
        let est_out = ((frames as f64 / step) as usize + 4) * 2;
        let mut out = Vec::with_capacity(est_out);

        while (self.frac_pos as usize) + 1 < frames {
            let i0 = self.frac_pos as usize;
            let t = (self.frac_pos - i0 as f64) as f32;
            let (l0, r0) = read_lr(i0);
            let (l1, r1) = read_lr(i0 + 1);
            out.push(f32_to_i16(l0 + (l1 - l0) * t));
            out.push(f32_to_i16(r0 + (r1 - r0) * t));
            self.frac_pos += step;
        }
        self.frac_pos = (self.frac_pos - frames as f64).max(0.0);
        out
    }
}

#[inline]
fn f32_to_i16(v: f32) -> i16 {
    (v.clamp(-1.0, 1.0) * 32767.0).round() as i16
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_test_wav(sample_rate: u32, frames: usize) -> Vec<u8> {
        let data_bytes = (frames * 2 * 2) as u32;
        let mut buf = Vec::with_capacity(44 + data_bytes as usize);
        buf.extend_from_slice(b"RIFF");
        buf.extend_from_slice(&(36 + data_bytes).to_le_bytes());
        buf.extend_from_slice(b"WAVE");
        buf.extend_from_slice(b"fmt ");
        buf.extend_from_slice(&16u32.to_le_bytes());
        buf.extend_from_slice(&1u16.to_le_bytes()); // PCM
        buf.extend_from_slice(&2u16.to_le_bytes()); // stereo
        buf.extend_from_slice(&sample_rate.to_le_bytes());
        buf.extend_from_slice(&(sample_rate * 4).to_le_bytes());
        buf.extend_from_slice(&4u16.to_le_bytes());
        buf.extend_from_slice(&16u16.to_le_bytes());
        buf.extend_from_slice(b"data");
        buf.extend_from_slice(&data_bytes.to_le_bytes());
        for i in 0..frames {
            let phase = 2.0 * core::f32::consts::PI * 440.0 * (i as f32) / (sample_rate as f32);
            let s = (phase.sin() * 16000.0) as i16;
            buf.extend_from_slice(&s.to_le_bytes());
            buf.extend_from_slice(&s.to_le_bytes());
        }
        buf
    }

    #[test]
    fn decodes_44100_wav_and_resamples_to_48k_ring() {
        let wav = make_test_wav(44_100, 4410); // 100 ms
        let ring = PcmRingBuffer::default_sized();
        let cancel = AtomicBool::new(false);
        decode_bytes_to_ring(wav, Some("wav"), &ring, &cancel).unwrap();

        // ~100 ms at 48 kHz stereo = ~9600 samples
        let len = ring.len();
        assert!(len > 8500 && len < 10_500, "unexpected resampled len: {len}");

        let mut out = vec![0i16; 512];
        let read = ring.pop_into(&mut out);
        assert_eq!(read, 512);
        assert!(out.iter().any(|&s| s != 0));
    }

    #[test]
    fn ring_buffer_pads_silence_on_underrun() {
        let ring = PcmRingBuffer::new(1024);
        let cancel = AtomicBool::new(false);
        ring.push_blocking(&[100, -100, 200, -200], &cancel);
        let mut out = [999i16; 8];
        let read = ring.pop_into(&mut out);
        assert_eq!(read, 4);
        assert_eq!(&out[..4], &[100, -100, 200, -200]);
        assert_eq!(&out[4..], &[0, 0, 0, 0]);
    }
}
