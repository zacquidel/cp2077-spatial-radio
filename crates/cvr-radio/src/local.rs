//! Local folder music library provider (`source_kind = "local_folder"`).
//!
//! Recursively scans a directory (e.g. a Waves TIDAL download library) for
//! `.flac`, `.mp3`, `.m4a`, `.aac`, and `.wav` files, reads embedded tags (with
//! smart filename fallback), and streams them directly from disk through
//! `symphonia` into [`PcmRingBuffer`].

use crate::decoder::{decode_reader_to_ring, PcmRingBuffer};
use crate::provider::Track;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use symphonia::core::formats::FormatOptions;
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::{MetadataOptions, StandardTagKey};
use symphonia::core::probe::Hint;

const SUPPORTED_EXTS: &[&str] = &["flac", "mp3", "m4a", "aac", "wav"];

/// A discovered local audio file paired with normalized [`Track`] metadata.
#[derive(Debug, Clone)]
pub struct LocalTrack {
    pub path: PathBuf,
    pub track: Track,
    pub format_label: String,
}

/// Recursively scan `root` for supported audio files.
pub fn scan_local_folder(root: &Path) -> Result<Vec<LocalTrack>, String> {
    if !root.exists() {
        return Err(format!("Local folder not found: {}", root.display()));
    }
    if !root.is_dir() {
        return Err(format!("Local radio path is not a folder: {}", root.display()));
    }

    let mut files = Vec::new();
    collect_audio_files(root, &mut files);
    files.sort();

    if files.is_empty() {
        return Err(format!(
            "No supported audio files (.flac/.mp3/.m4a/.aac/.wav) found in {}",
            root.display()
        ));
    }

    let mut tracks = Vec::with_capacity(files.len());
    for path in files {
        let format_label = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| format!("LOCAL {}", e.to_ascii_uppercase()))
            .unwrap_or_else(|| "LOCAL AUDIO".to_string());
        let track = read_track_metadata(&path);
        tracks.push(LocalTrack {
            path,
            track,
            format_label,
        });
    }
    Ok(tracks)
}

/// Stream a local audio file directly from disk into `ring` via `symphonia`.
pub fn stream_local_file_to_ring(
    path: &Path,
    ring: &PcmRingBuffer,
    cancel: &AtomicBool,
) -> Result<(), String> {
    let file = File::open(path).map_err(|e| format!("failed to open {}: {e}", path.display()))?;
    let ext = path.extension().and_then(|e| e.to_str());
    decode_reader_to_ring(Box::new(file), ext, ring, cancel)
}

fn collect_audio_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_audio_files(&path, out);
        } else if is_supported_audio(&path) {
            out.push(path);
        }
    }
}

fn is_supported_audio(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    SUPPORTED_EXTS.iter().any(|&s| ext.eq_ignore_ascii_case(s))
}

fn read_track_metadata(path: &Path) -> Track {
    let (fallback_artist, fallback_title) = parse_filename_artist_title(path);
    let fallback_album = path
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_string();

    let mut title = String::new();
    let mut artist = String::new();
    let mut album = String::new();

    if let Ok(file) = File::open(path) {
        let mss = MediaSourceStream::new(Box::new(file), Default::default());
        let mut hint = Hint::new();
        if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
            hint.with_extension(ext);
        }
        if let Ok(mut probed) = symphonia::default::get_probe().format(
            &hint,
            mss,
            &FormatOptions::default(),
            &MetadataOptions::default(),
        ) {
            let mut extract = |rev: &symphonia::core::meta::MetadataRevision| {
                for tag in rev.tags() {
                    match tag.std_key {
                        Some(StandardTagKey::TrackTitle) if title.is_empty() => {
                            title = tag.value.to_string();
                        }
                        Some(StandardTagKey::Artist | StandardTagKey::AlbumArtist)
                            if artist.is_empty() =>
                        {
                            artist = tag.value.to_string();
                        }
                        Some(StandardTagKey::Album) if album.is_empty() => {
                            album = tag.value.to_string();
                        }
                        _ => {}
                    }
                }
            };
            if let Some(mut meta) = probed.metadata.get() {
                if let Some(rev) = meta.skip_to_latest() {
                    extract(rev);
                }
            }
            if let Some(rev) = probed.format.metadata().current() {
                extract(rev);
            }
        }
    }

    Track {
        id: path.to_string_lossy().into_owned(),
        title: if title.is_empty() { fallback_title } else { title },
        artist: if artist.is_empty() { fallback_artist } else { artist },
        album: if album.is_empty() { fallback_album } else { album },
        duration_secs: 0,
    }
}

/// Parse common music naming conventions such as:
/// - `01-03. Artist - Title.flac` (Waves default layout)
/// - `03. Artist - Title.flac`
/// - `03 - Title.mp3`
/// - `Artist - Title.flac`
pub fn parse_filename_artist_title(path: &Path) -> (String, String) {
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Unknown Track")
        .trim();

    // Strip leading track/disc numbers like "01-02. ", "03. ", "03 - "
    let stripped = strip_leading_track_num(stem);

    if let Some((a, t)) = stripped.split_once(" - ") {
        let a = a.trim();
        let t = t.trim();
        if !a.is_empty() && !t.is_empty() {
            return (a.to_string(), t.to_string());
        }
    }

    // Fallback: use grandparent folder as artist if structured as Artist/Album/Track
    let artist = path
        .parent()
        .and_then(|p| p.parent())
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_string();
    (artist, stripped.to_string())
}

fn strip_leading_track_num(s: &str) -> &str {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'-') {
        i += 1;
    }
    if i == 0 || i >= bytes.len() {
        return s;
    }
    let rest = &s[i..];
    if let Some(after) = rest.strip_prefix(". ") {
        after.trim()
    } else if let Some(after) = rest.strip_prefix(" - ") {
        after.trim()
    } else if let Some(after) = rest.strip_prefix(' ') {
        after.trim()
    } else {
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_waves_default_filename_layout() {
        let p = Path::new("/music/Perturbator/[2014] Dangerous Days/01-03. Perturbator - Future Club.flac");
        let (artist, title) = parse_filename_artist_title(p);
        assert_eq!(artist, "Perturbator");
        assert_eq!(title, "Future Club");
    }

    #[test]
    fn parses_simple_numbered_track() {
        let p = Path::new("/music/Carpenter Brut/Trilogy/04 - Turbo Killer.mp3");
        let (artist, title) = parse_filename_artist_title(p);
        assert_eq!(artist, "Carpenter Brut");
        assert_eq!(title, "Turbo Killer");
    }

    #[test]
    fn scans_temp_folder_recursively() {
        let dir = std::env::temp_dir().join(format!(
            "cvr_radio_local_test_{}",
            crate::auth::now_unix()
        ));
        let sub = dir.join("Artist").join("Album");
        fs::create_dir_all(&sub).unwrap();
        fs::write(sub.join("01. Synth - Drive.flac"), b"").unwrap();
        fs::write(sub.join("cover.jpg"), b"").unwrap();

        let tracks = scan_local_folder(&dir).unwrap();
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].track.artist, "Synth");
        assert_eq!(tracks[0].track.title, "Drive");
        assert_eq!(tracks[0].format_label, "LOCAL FLAC");

        let _ = fs::remove_dir_all(&dir);
    }
}
