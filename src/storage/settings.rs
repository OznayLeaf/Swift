//! `settings.json` — the preferences the Settings screen edits.
//!
//! Everything here has an immediate effect somewhere real: the mature-content
//! filter changes what Discover and the home shelves request, the audio and
//! caption languages seed the player, autoplay decides what happens at the end
//! of an episode and the animations switch collapses every transition to zero.

use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

use serde::{Deserialize, Serialize};

use super::{dir, read_json, write_json_atomic};

const VERSION: u32 = 1;
const FILE_NAME: &str = "settings.json";

/// Languages offered in Settings, with the codes streams use in their track
/// metadata.
pub const LANGUAGES: &[(&str, &str)] = &[
    ("en", "English"),
    ("it", "Italian"),
    ("es", "Spanish"),
    ("fr", "French"),
    ("de", "German"),
    ("pt", "Portuguese"),
    ("hi", "Hindi"),
    ("ja", "Japanese"),
    ("ko", "Korean"),
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Settings {
    #[serde(default)]
    pub version: u32,
    /// Hides titles certified R / NC-17 / TV-MA and above.
    #[serde(default)]
    pub block_mature: bool,
    /// Preferred audio track; empty means "whatever the stream defaults to".
    #[serde(default = "default_audio")]
    pub audio_language: String,
    /// Captions to start with; empty means off.
    #[serde(default)]
    pub caption_language: String,
    #[serde(default = "default_true")]
    pub autoplay: bool,
    #[serde(default = "default_true")]
    pub animations: bool,
}

fn default_audio() -> String {
    "en".to_string()
}

fn default_true() -> bool {
    true
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            version: VERSION,
            block_mature: false,
            audio_language: default_audio(),
            caption_language: String::new(),
            autoplay: true,
            animations: true,
        }
    }
}

pub struct Store {
    path: PathBuf,
    value: Mutex<Settings>,
}

impl Store {
    fn load() -> Self {
        let path = dir()
            .map(|dir| dir.join(FILE_NAME))
            .unwrap_or_else(|| PathBuf::from(FILE_NAME));
        let mut settings = read_json::<Settings>(&path).unwrap_or_default();
        if settings.version > VERSION {
            log::warn!(
                "settings.json is version {} but this build knows {VERSION}",
                settings.version
            );
        }
        settings.version = VERSION;
        log::info!(
            "settings: mature filter {}, audio {:?}, captions {:?}",
            settings.block_mature,
            settings.audio_language,
            settings.caption_language
        );
        Self {
            path,
            value: Mutex::new(settings),
        }
    }

    fn get(&self) -> Settings {
        self.value
            .lock()
            .map(|value| value.clone())
            .unwrap_or_default()
    }

    fn update(&self, change: impl FnOnce(&mut Settings)) {
        let snapshot = {
            let Ok(mut value) = self.value.lock() else {
                return;
            };
            change(&mut value);
            value.version = VERSION;
            value.clone()
        };
        if let Err(error) = write_json_atomic(&self.path, &snapshot) {
            log::error!("could not write {}: {error}", self.path.display());
        }
    }
}

static STORE: OnceLock<Store> = OnceLock::new();

pub fn store() -> &'static Store {
    STORE.get_or_init(Store::load)
}

pub fn get() -> Settings {
    store().get()
}

pub fn update(change: impl FnOnce(&mut Settings)) {
    store().update(change);
}

pub fn block_mature() -> bool {
    get().block_mature
}

pub fn audio_language() -> String {
    get().audio_language
}

pub fn caption_language() -> String {
    get().caption_language
}

pub fn autoplay() -> bool {
    get().autoplay
}

pub fn animations() -> bool {
    get().animations
}

/// Audio menu entries: Auto, then every language.
pub fn audio_options() -> Vec<(String, String)> {
    let mut options = vec![(String::new(), "Auto".to_string())];
    options.extend(
        LANGUAGES
            .iter()
            .map(|(code, name)| (code.to_string(), name.to_string())),
    );
    options
}

/// Caption menu entries: Off, then every language.
pub fn caption_options() -> Vec<(String, String)> {
    let mut options = vec![(String::new(), "Off".to_string())];
    options.extend(
        LANGUAGES
            .iter()
            .map(|(code, name)| (code.to_string(), name.to_string())),
    );
    options
}

pub fn labels(options: &[(String, String)]) -> Vec<String> {
    options.iter().map(|(_, name)| name.clone()).collect()
}

/// Menu index of a language code, falling back to the first entry.
pub fn index_of(options: &[(String, String)], code: &str) -> usize {
    options
        .iter()
        .position(|(value, _)| value == code)
        .unwrap_or(0)
}

/// Language code at a menu index, empty when out of range.
pub fn code_at(options: &[(String, String)], index: usize) -> String {
    options
        .get(index)
        .map(|(code, _)| code.clone())
        .unwrap_or_default()
}
