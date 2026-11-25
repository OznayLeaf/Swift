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

const VERSION: u32 = 2;
const FILE_NAME: &str = "settings.json";

/// Languages offered in Settings, with the codes streams use in their track
/// metadata. The list lives in `languages` so the player names a code the same
/// way the picker does.
pub use crate::languages::LANGUAGES;

/// Which TMDb markets the recommendation pools are drawn from, in the order
/// they are preferred.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Market {
    UsAndUk,
    UsOnly,
    UkOnly,
    UkAndUs,
}

impl Default for Market {
    fn default() -> Self {
        Market::UsAndUk
    }
}

/// How the recommendation score splits between quality, attention and age.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ranking {
    Balanced,
    Popular,
    Fresh,
}

impl Default for Ranking {
    fn default() -> Self {
        Ranking::Balanced
    }
}

/// How strictly one genre is kept out of the top of a page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GenreVariety {
    Balanced,
    Off,
    Strict,
}

impl Default for GenreVariety {
    fn default() -> Self {
        GenreVariety::Balanced
    }
}

/// The recommendation knobs. Every default here is the ranking Swift shipped
/// with, so an untouched install ranks exactly as before.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Recommendation {
    /// Titles below this rating are never recommended.
    #[serde(default = "default_min_rating")]
    pub min_rating: f32,
    /// The anime ban is on by default; this lifts it.
    #[serde(default)]
    pub include_anime: bool,
    #[serde(default)]
    pub market: Market,
    #[serde(default)]
    pub ranking: Ranking,
    #[serde(default)]
    pub variety: GenreVariety,
}

fn default_min_rating() -> f32 {
    crate::recommend::MIN_RATING
}

impl Default for Recommendation {
    fn default() -> Self {
        Self {
            min_rating: default_min_rating(),
            include_anime: false,
            market: Market::default(),
            ranking: Ranking::default(),
            variety: GenreVariety::default(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Settings {
    #[serde(default)]
    pub version: u32,
    /// Hides titles certified R / NC-17 / TV-MA and above. On by default;
    /// a file that already saved `false` keeps that choice.
    #[serde(default = "default_true")]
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
    /// Highest picture the player may start with, in lines; 0 is Auto, which
    /// lets the adaptive selector pick for the connection (the shipped
    /// behaviour).
    #[serde(default)]
    pub default_quality: u32,
    /// Ranking choices for Discover and the Home suggestions.
    #[serde(default)]
    pub recommendation: Recommendation,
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
            block_mature: true,
            audio_language: default_audio(),
            caption_language: String::new(),
            autoplay: true,
            animations: true,
            default_quality: 0,
            recommendation: Recommendation::default(),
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
        let ranking = &settings.recommendation;
        log::info!(
            "settings: mature filter {}, audio {:?}, captions {:?}, recommendations {:.1}+ anime {} market {:?} ranking {:?} variety {:?}",
            settings.block_mature,
            settings.audio_language,
            settings.caption_language,
            ranking.min_rating,
            ranking.include_anime,
            ranking.market,
            ranking.ranking,
            ranking.variety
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

/// The saved picture cap for the player; 0 means Auto.
pub fn default_quality() -> u32 {
    get().default_quality
}

/// The saved recommendation knobs. A copy, so callers never hold the lock.
pub fn recommendation() -> Recommendation {
    get().recommendation
}

/// A picker's entries: the empty code first, then every language. Both the
/// audio and the caption menu are this list with a different leading label.
fn languages(first: &str) -> Vec<(String, String)> {
    let mut options = vec![(String::new(), first.to_string())];
    options.extend(
        LANGUAGES
            .iter()
            .map(|(code, name)| (code.to_string(), name.to_string())),
    );
    options
}

/// Audio menu entries: Auto, then every language.
pub fn audio_options() -> Vec<(String, String)> {
    languages("Auto")
}

/// Caption menu entries: Off, then every language.
pub fn caption_options() -> Vec<(String, String)> {
    languages("Off")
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_mature_filter_is_on_for_a_new_install() {
        assert!(Settings::default().block_mature);
        let settings: Settings = serde_json::from_str("{}").expect("parse");
        assert!(
            settings.block_mature,
            "a file without the field takes the new default"
        );
    }

    #[test]
    fn a_new_install_starts_the_picture_below_no_cap() {
        assert_eq!(Settings::default().default_quality, 0);
        let settings: Settings = serde_json::from_str("{}").expect("parse");
        assert_eq!(settings.default_quality, 0);
        let saved: Settings =
            serde_json::from_str(r#"{"default_quality":720}"#).expect("parse");
        assert_eq!(saved.default_quality, 720);
    }

    #[test]
    fn a_saved_mature_choice_survives_loading() {
        let settings: Settings =
            serde_json::from_str(r#"{"block_mature":false}"#).expect("parse");
        assert!(!settings.block_mature, "an explicit choice is not overridden");
    }

    #[test]
    fn an_old_settings_file_keeps_the_shipped_recommendations() {
        // v1 wrote no recommendation block at all: every new field must fall
        // back to the ranking the app already had.
        let settings: Settings = serde_json::from_str(
            r#"{"version":1,"block_mature":true,"audio_language":"it","autoplay":false}"#,
        )
        .expect("parse a v1 file");
        assert_eq!(settings.recommendation, Recommendation::default());
        assert!(settings.block_mature, "the old fields still load");
        assert_eq!(settings.recommendation.min_rating, crate::recommend::MIN_RATING);
        assert!(!settings.recommendation.include_anime);
        assert_eq!(settings.recommendation.market, Market::UsAndUk);
        assert_eq!(settings.recommendation.ranking, Ranking::Balanced);
        assert_eq!(settings.recommendation.variety, GenreVariety::Balanced);
    }

    #[test]
    fn a_partial_recommendation_block_fills_the_rest_with_defaults() {
        let settings: Settings =
            serde_json::from_str(r#"{"recommendation":{"min_rating":8.0}}"#).expect("parse");
        assert_eq!(settings.recommendation.min_rating, 8.0);
        assert_eq!(settings.recommendation.market, Market::UsAndUk);
    }

    #[test]
    fn recommendation_choices_round_trip_through_json() {
        let custom = Recommendation {
            min_rating: 8.0,
            include_anime: true,
            market: Market::UkAndUs,
            ranking: Ranking::Fresh,
            variety: GenreVariety::Off,
        };
        let settings = Settings {
            recommendation: custom.clone(),
            ..Settings::default()
        };
        let body = serde_json::to_string(&settings).expect("serialise");
        let back: Settings = serde_json::from_str(&body).expect("parse");
        assert_eq!(back.recommendation, custom);
    }
}
