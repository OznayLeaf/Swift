//! Shared data types.
//!
//! The stream types follow the real OMSS v1.1 response shape returned by the
//! embedded engine (architecture.md §5 allows adjusting them): quality is the
//! string a provider reports ("1080p", "Auto"), `type` is hls/mp4/mkv/dash, and
//! every URL the engine hands back points at the tokenized loopback proxy.

use serde::Deserialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MediaKind {
    Movie,
    Tv,
}

impl MediaKind {
    pub fn from_code(code: i32) -> Self {
        match code {
            1 => MediaKind::Tv,
            _ => MediaKind::Movie,
        }
    }

    /// Studio id used by the UI models (`Poster.kind`).
    pub fn code(self) -> i32 {
        match self {
            MediaKind::Movie => 0,
            MediaKind::Tv => 1,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            MediaKind::Movie => "movie",
            MediaKind::Tv => "tv",
        }
    }
}

/// A catalog title from TMDb (architecture.md §5).
///
/// Certifications, genres and runtime arrive with the detail screen in Phase 3;
/// the list endpoints do not carry them.
#[derive(Debug, Clone, PartialEq)]
pub struct Title {
    pub id: u64,
    pub kind: MediaKind,
    pub name: String,
    pub year: Option<u16>,
    pub overview: String,
    pub poster_path: Option<String>,
    pub backdrop_path: Option<String>,
    pub rating: f32,
    /// TMDb genre ids, used to rank Discover rather than to display anything.
    pub genre_ids: Vec<u32>,
    /// TMDb's popularity score; Discover ranks on it.
    pub popularity: f32,
    /// How many votes the average came from. A 9.0 from twelve people is not a
    /// better title than an 8.2 from eight thousand, so the ranker weighs it.
    pub vote_count: u32,
    /// ISO code from TMDb. "ja" animation is anime, which Discover keeps rare.
    pub original_language: String,
    pub certification: Option<String>,
    /// ISO `YYYY-MM-DD` from TMDb when the entry carries one. Every list drops
    /// titles whose date is still in the future (D67).
    pub release_date: Option<String>,
}

impl Title {
    /// True when the title is already out, or when TMDb gives no date at all.
    /// TMDb dates are ISO, so they order correctly as plain strings.
    pub fn is_released(&self, today: &str) -> bool {
        match self.release_date.as_deref() {
            Some(date) if date.len() >= 10 => &date[..10] <= today,
            _ => true,
        }
    }

    /// "2006 · 7.9" — the one metadata line every card and hero shares.
    pub fn meta_line(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if let Some(year) = self.year {
            parts.push(year.to_string());
        }
        if self.rating > 0.0 {
            parts.push(format!("{:.1}", self.rating));
        }
        parts.join(" \u{b7} ")
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct StreamSource {
    pub url: String,
    #[serde(default)]
    pub quality: String,
    #[serde(default, rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub streamable: bool,
    /// Audio languages the engine could prove this exact file carries: the
    /// container's track tags for a progressive file, the manifest's audio
    /// renditions for HLS, or the dub named in the URL when a backend ships one
    /// file per language. Empty means "not known before playback".
    #[serde(default)]
    pub audio: Vec<String>,
    /// The provider's own line, kept for logs and for a menu hint.
    #[serde(default)]
    pub label: String,
    /// `avc`, `hevc`, `av1` or empty. At equal resolution the universally
    /// decodable codec is tried first; a phone without HEVC then costs seconds
    /// instead of the whole episode never starting.
    #[serde(default)]
    pub codec: String,
    /// Every rendition height an HLS master offers. The quality menu lists all
    /// of them, not only the one Media3 happens to be showing.
    #[serde(default)]
    pub heights: Vec<u32>,
    /// Audio codecs the engine could read from the file (`aac`, `ac3`, …).
    ///
    /// Kept for the report and for preferring a source whose sound this device
    /// can decode; the player never assumes a codec is unsupported without the
    /// decoder saying so.
    #[serde(default)]
    pub audio_codecs: Vec<String>,
    /// Request headers the CDN requires (`Referer` on VidLink's files, for
    /// one). Without them a perfectly good 1080p file answers 403 to the
    /// player, so the source carries them to Kotlin.
    #[serde(default)]
    pub headers: std::collections::HashMap<String, String>,
}

impl StreamSource {
    pub fn is_hls(&self) -> bool {
        self.kind.eq_ignore_ascii_case("hls")
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct SubtitleTrack {
    pub url: String,
    #[serde(default)]
    pub language: String,
    #[serde(default)]
    pub label: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ResolvedMedia {
    #[serde(default)]
    pub sources: Vec<StreamSource>,
    #[serde(default)]
    pub subtitles: Vec<SubtitleTrack>,
    /// The title's own language from TMDb (`"en"`, `"hi"`, …). The player
    /// prefers it over any dub and falls back to English.
    #[serde(default)]
    pub original_language: String,
}
