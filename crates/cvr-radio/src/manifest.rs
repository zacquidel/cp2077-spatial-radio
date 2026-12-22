//! Clean-room parser for TIDAL playback manifests:
//! - BTS JSON (`application/vnd.tidal.bts`)
//! - MPEG-DASH MPD XML (`application/dash+xml`)
//!
//! For MPEG-DASH `SegmentTimeline`, per ISO/IEC 23009-1 each `<S r="N">`
//! element defines `N + 1` consecutive media segments (`r` is the count of
//! *additional* repeats). Total URLs = `1 (init) + sum(r + 1)`.

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use serde::Deserialize;

/// Parsed stream playback plan ready for HTTP fetch and decoding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamManifest {
    /// MIME type of the underlying audio container (e.g. `audio/flac`, `audio/mp4`).
    pub audio_mime: String,
    /// Optional codec string from the manifest (e.g. `flac`, `mp4a.40.2`).
    pub codecs: Option<String>,
    /// Ordered list of HTTP(S) URLs to fetch sequentially.
    /// For BTS, a single direct file URL. For DASH, `[init_url, seg_1, seg_2, ...]`.
    pub urls: Vec<String>,
    /// Whether this stream originated from MPEG-DASH segmented delivery.
    pub is_dash: bool,
    /// Reported audio quality string from TIDAL (e.g. `LOSSLESS`, `HI_RES_LOSSLESS`).
    pub audio_quality: String,
}

/// Errors encountered while decoding a playback manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManifestError {
    UnsupportedMime(String),
    Base64(String),
    Utf8(String),
    Json(String),
    Xml(String),
    EncryptedStreamUnsupported(String),
    EmptyManifest,
}

impl std::fmt::Display for ManifestError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnsupportedMime(m) => write!(f, "unsupported manifest mime type: {m}"),
            Self::Base64(e) => write!(f, "manifest base64 decode failed: {e}"),
            Self::Utf8(e) => write!(f, "manifest UTF-8 decode failed: {e}"),
            Self::Json(e) => write!(f, "BTS manifest JSON parse failed: {e}"),
            Self::Xml(e) => write!(f, "DASH MPD XML parse failed: {e}"),
            Self::EncryptedStreamUnsupported(t) => {
                write!(f, "encrypted stream ({t}) is not supported by cvr-radio")
            }
            Self::EmptyManifest => write!(f, "manifest contained no playable URLs"),
        }
    }
}

impl std::error::Error for ManifestError {}

/// Raw JSON payload inside a `application/vnd.tidal.bts` base64 manifest.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BtsPayload {
    mime_type: String,
    #[serde(default)]
    codecs: Option<String>,
    #[serde(default)]
    encryption_type: Option<String>,
    #[serde(default)]
    urls: Vec<String>,
}

/// Decode a base64-encoded TIDAL manifest given its `manifestMimeType`.
pub fn parse_manifest(
    manifest_mime_type: &str,
    manifest_b64: &str,
    audio_quality: &str,
) -> Result<StreamManifest, ManifestError> {
    let raw = STANDARD
        .decode(manifest_b64.trim())
        .map_err(|e| ManifestError::Base64(e.to_string()))?;
    let text = String::from_utf8(raw).map_err(|e| ManifestError::Utf8(e.to_string()))?;

    if manifest_mime_type.contains("tidal.bts") {
        parse_bts_json(&text, audio_quality)
    } else if manifest_mime_type.contains("dash+xml") {
        parse_dash_mpd(&text, audio_quality)
    } else {
        Err(ManifestError::UnsupportedMime(manifest_mime_type.to_string()))
    }
}

/// Parse a decoded BTS JSON manifest string.
pub fn parse_bts_json(json_text: &str, audio_quality: &str) -> Result<StreamManifest, ManifestError> {
    let payload: BtsPayload =
        serde_json::from_str(json_text).map_err(|e| ManifestError::Json(e.to_string()))?;

    if let Some(enc) = payload.encryption_type.as_deref() {
        if !enc.is_empty() && !enc.eq_ignore_ascii_case("NONE") {
            return Err(ManifestError::EncryptedStreamUnsupported(enc.to_string()));
        }
    }
    if payload.urls.is_empty() {
        return Err(ManifestError::EmptyManifest);
    }

    Ok(StreamManifest {
        audio_mime: payload.mime_type,
        codecs: payload.codecs,
        urls: payload.urls,
        is_dash: false,
        audio_quality: audio_quality.to_string(),
    })
}

/// Parse a decoded MPEG-DASH MPD XML document into an ordered segment URL list.
pub fn parse_dash_mpd(mpd_xml: &str, audio_quality: &str) -> Result<StreamManifest, ManifestError> {
    let doc = roxmltree::Document::parse(mpd_xml).map_err(|e| ManifestError::Xml(e.to_string()))?;

    // Pick the first AdaptationSet (preferring audio) and its highest-bandwidth Representation.
    let adaptation = doc
        .descendants()
        .find(|n| {
            n.has_tag_name("AdaptationSet")
                && n.attribute("contentType")
                    .map(|v| v == "audio")
                    .unwrap_or(true)
        })
        .ok_or(ManifestError::EmptyManifest)?;

    let rep = adaptation
        .descendants()
        .filter(|n| n.has_tag_name("Representation"))
        .max_by_key(|n| {
            n.attribute("bandwidth")
                .and_then(|b| b.parse::<u64>().ok())
                .unwrap_or(0)
        })
        .ok_or(ManifestError::EmptyManifest)?;

    let rep_id = rep.attribute("id").unwrap_or("0");
    let audio_mime = rep
        .attribute("mimeType")
        .or_else(|| adaptation.attribute("mimeType"))
        .unwrap_or("audio/mp4")
        .to_string();
    let codecs = rep
        .attribute("codecs")
        .or_else(|| adaptation.attribute("codecs"))
        .map(|s| s.to_string());

    let base_url = rep
        .children()
        .find(|n| n.has_tag_name("BaseURL"))
        .or_else(|| adaptation.children().find(|n| n.has_tag_name("BaseURL")))
        .or_else(|| doc.descendants().find(|n| n.has_tag_name("BaseURL")))
        .and_then(|n| n.text())
        .unwrap_or("");

    let seg_template = rep
        .children()
        .find(|n| n.has_tag_name("SegmentTemplate"))
        .or_else(|| adaptation.children().find(|n| n.has_tag_name("SegmentTemplate")))
        .ok_or(ManifestError::EmptyManifest)?;

    let init_tpl = seg_template
        .attribute("initialization")
        .ok_or(ManifestError::EmptyManifest)?;
    let media_tpl = seg_template
        .attribute("media")
        .ok_or(ManifestError::EmptyManifest)?;
    let start_number: u64 = seg_template
        .attribute("startNumber")
        .and_then(|v| v.parse().ok())
        .unwrap_or(1);

    let timeline = seg_template
        .children()
        .find(|n| n.has_tag_name("SegmentTimeline"))
        .ok_or(ManifestError::EmptyManifest)?;

    let mut urls = Vec::new();
    let init_url = join_base(base_url, &substitute_template(init_tpl, rep_id, 0, 0));
    urls.push(init_url);

    let mut seg_num = start_number;
    let mut current_time: u64 = 0;

    for s in timeline.children().filter(|n| n.has_tag_name("S")) {
        if let Some(t) = s.attribute("t").and_then(|v| v.parse::<u64>().ok()) {
            current_time = t;
        }
        let d = s
            .attribute("d")
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(0);
        // ISO/IEC 23009-1: r is the number of *additional* repeats after the first segment.
        let repeats = s
            .attribute("r")
            .and_then(|v| v.parse::<i64>().ok())
            .unwrap_or(0)
            .max(0) as u64;

        for _ in 0..=repeats {
            let expanded = substitute_template(media_tpl, rep_id, seg_num, current_time);
            urls.push(join_base(base_url, &expanded));
            seg_num = seg_num.saturating_add(1);
            current_time = current_time.saturating_add(d);
        }
    }

    if urls.len() <= 1 {
        return Err(ManifestError::EmptyManifest);
    }

    Ok(StreamManifest {
        audio_mime,
        codecs,
        urls,
        is_dash: true,
        audio_quality: audio_quality.to_string(),
    })
}

fn substitute_template(tpl: &str, rep_id: &str, number: u64, time: u64) -> String {
    tpl.replace("$RepresentationID$", rep_id)
        .replace("$Number$", &number.to_string())
        .replace("$Time$", &time.to_string())
}

fn join_base(base: &str, rel: &str) -> String {
    if base.is_empty() || rel.starts_with("http://") || rel.starts_with("https://") {
        rel.to_string()
    } else if base.ends_with('/') || rel.starts_with('/') {
        format!("{base}{rel}")
    } else {
        format!("{base}/{rel}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_bts_manifest() {
        let json = r#"{
            "mimeType": "audio/flac",
            "codecs": "flac",
            "encryptionType": "NONE",
            "urls": ["https://sp-pr-cf.audio.tidal.com/mediatracks/example.flac"]
        }"#;
        let b64 = STANDARD.encode(json);
        let m = parse_manifest("application/vnd.tidal.bts", &b64, "LOSSLESS").unwrap();
        assert!(!m.is_dash);
        assert_eq!(m.audio_mime, "audio/flac");
        assert_eq!(m.codecs.as_deref(), Some("flac"));
        assert_eq!(m.urls.len(), 1);
    }

    #[test]
    fn rejects_encrypted_bts_manifest() {
        let json = r#"{
            "mimeType": "audio/flac",
            "encryptionType": "OLD_AES",
            "urls": ["https://example.invalid/a.flac"]
        }"#;
        let err = parse_bts_json(json, "LOSSLESS").unwrap_err();
        assert!(matches!(err, ManifestError::EncryptedStreamUnsupported(_)));
    }

    #[test]
    fn dash_segment_timeline_exact_count_single_short_segment() {
        // Single <S d="1000"/> (r omitted -> 0 repeats -> 1 media segment + 1 init = 2 URLs)
        let mpd = r#"<?xml version="1.0" encoding="UTF-8"?>
        <MPD xmlns="urn:mpeg:dash:schema:mpd:2011">
          <Period>
            <AdaptationSet contentType="audio" mimeType="audio/mp4">
              <Representation id="0" codecs="flac" bandwidth="1411200">
                <SegmentTemplate initialization="https://cdn.example/init.mp4" media="https://cdn.example/seg_$Number$.m4s" startNumber="1">
                  <SegmentTimeline>
                    <S d="176400"/>
                  </SegmentTimeline>
                </SegmentTemplate>
              </Representation>
            </AdaptationSet>
          </Period>
        </MPD>"#;
        let m = parse_dash_mpd(mpd, "HI_RES_LOSSLESS").unwrap();
        assert!(m.is_dash);
        assert_eq!(m.urls.len(), 2);
        assert_eq!(m.urls[0], "https://cdn.example/init.mp4");
        assert_eq!(m.urls[1], "https://cdn.example/seg_1.m4s");
    }

    #[test]
    fn dash_segment_timeline_multiple_repeated_s_elements() {
        // Two repeated S elements: r=2 (3 segs) + r=1 (2 segs) + final r=0 (1 seg) = 6 media + 1 init = 7 URLs
        let mpd = r#"<?xml version="1.0" encoding="UTF-8"?>
        <MPD xmlns="urn:mpeg:dash:schema:mpd:2011">
          <Period>
            <AdaptationSet contentType="audio" mimeType="audio/mp4">
              <Representation id="1" codecs="flac" bandwidth="3000000">
                <SegmentTemplate initialization="https://cdn.example/$RepresentationID$/0.mp4" media="https://cdn.example/$RepresentationID$/$Number$.mp4" startNumber="1">
                  <SegmentTimeline>
                    <S d="176400" r="2"/>
                    <S d="176400" r="1"/>
                    <S d="88200"/>
                  </SegmentTimeline>
                </SegmentTemplate>
              </Representation>
            </AdaptationSet>
          </Period>
        </MPD>"#;
        let m = parse_dash_mpd(mpd, "HI_RES_LOSSLESS").unwrap();
        assert_eq!(m.urls.len(), 7);
        assert_eq!(m.urls[0], "https://cdn.example/1/0.mp4");
        assert_eq!(m.urls[1], "https://cdn.example/1/1.mp4");
        assert_eq!(m.urls[6], "https://cdn.example/1/6.mp4");
    }
}
