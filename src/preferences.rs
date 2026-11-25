//! The Settings screen: it reads and writes `storage::settings` and pushes the
//! two things that change other pages (the mature filter and the animation
//! switch) to the places that use them.
//!
//! The recommendation rows are the same idea: every change is saved, painted
//! back and then re-ranks the pages that use it. A change that only moves
//! weights or the genre cap re-ranks the cached TMDb bodies, so it costs
//! nothing; one that moves the rating floor or the markets changes the request
//! parameters, so those lists are fetched fresh.

use slint::{ComponentHandle, ModelRc, SharedString, VecModel, Weak};

use crate::storage::settings::{self, GenreVariety, Market, Ranking, Recommendation};
use crate::MainWindow;

/// The rating floors the picker offers, lowest first.
const RATING_OPTIONS: [(f32, &str); 4] = [(6.5, "6.5+"), (7.0, "7.0+"), (7.5, "7.5+"), (8.0, "8.0+")];

/// Picture caps the video quality row offers, in menu order. 0 is Auto: no
/// cap at all, which is what the app shipped with.
const QUALITY_OPTIONS: [(u32, &str); 8] = [
    (0, "Auto"),
    (2160, "2160p"),
    (1440, "1440p"),
    (1080, "1080p"),
    (720, "720p"),
    (480, "480p"),
    (360, "360p"),
    (240, "240p"),
];

/// Picker entries for the market, ranking and variety rows.
const MARKET_LABELS: [&str; 4] = ["US, then UK", "US only", "UK only", "UK, then US"];
const RANKING_LABELS: [&str; 3] = ["Balanced", "Popular now", "Newest first"];
const VARIETY_LABELS: [&str; 3] = ["Up to 2 per genre", "No cap", "1 per genre"];

pub fn start(ui: &MainWindow) {
    let audio = settings::audio_options();
    let caption = settings::caption_options();
    ui.set_audio_labels(labels(&audio));
    ui.set_caption_labels(labels(&caption));

    let current = settings::get();
    ui.set_block_mature(current.block_mature);
    ui.set_autoplay(current.autoplay);
    ui.set_animations_on(current.animations);
    ui.set_animations(current.animations);
    ui.set_audio_choice(settings::index_of(&audio, &current.audio_language) as i32);
    ui.set_caption_choice(settings::index_of(&caption, &current.caption_language) as i32);
    ui.set_quality_value(quality_label(current.default_quality).into());
    publish_recommendation(ui);

    let weak = ui.as_weak();
    ui.on_settings_mature(move |value| {
        log::info!("mature content filter: {value}");
        settings::update(|settings| settings.block_mature = value);
        let _ = weak.upgrade_in_event_loop(move |ui| ui.set_block_mature(value));
        // Both pages filter server-side, so they have to ask again.
        if let Some(ui) = weak.upgrade() {
            crate::home::reload(&ui.as_weak());
        }
        crate::discover::refresh(&weak);
    });

    let weak = ui.as_weak();
    ui.on_settings_autoplay(move |value| {
        settings::update(|settings| settings.autoplay = value);
        let _ = weak.upgrade_in_event_loop(move |ui| ui.set_autoplay(value));
    });

    let weak = ui.as_weak();
    ui.on_settings_animations(move |value| {
        settings::update(|settings| settings.animations = value);
        let _ = weak.upgrade_in_event_loop(move |ui| {
            ui.set_animations_on(value);
            ui.set_animations(value);
        });
    });

    // ----------------------------------------------------- recommendations ---

    let weak = ui.as_weak();
    ui.on_settings_anime(move |value| {
        log::info!("recommendation: anime {value}");
        settings::update(|settings| settings.recommendation.include_anime = value);
        let _ = weak.upgrade_in_event_loop(move |ui| ui.set_include_anime(value));
        refresh_pages(&weak);
    });

    let weak = ui.as_weak();
    ui.on_settings_reset_recommendations(move || {
        log::info!("recommendation: restored the defaults");
        settings::update(|settings| settings.recommendation = Recommendation::default());
        if let Some(ui) = weak.upgrade() {
            publish_recommendation(&ui);
        }
        refresh_pages(&weak);
    });

    let weak = ui.as_weak();
    ui.on_settings_open_picker(move |which| {
        let _ = weak.upgrade_in_event_loop(move |ui| {
            // The audio and caption menus are filled at start-up; the four
            // recommendation menus depend on what is saved, so they are built
            // when the sheet opens.
            if which >= 3 {
                let (entries, choice, title, hint) = tune_menu(which);
                ui.set_tune_labels(text_labels(&entries));
                ui.set_tune_choice(choice as i32);
                ui.set_tune_title(title.into());
                ui.set_tune_hint(hint.into());
            }
            ui.set_settings_picker(which);
        });
    });
    let weak = ui.as_weak();
    ui.on_settings_close_picker(move || {
        let _ = weak.upgrade_in_event_loop(|ui| ui.set_settings_picker(0));
    });

    let weak = ui.as_weak();
    ui.on_settings_pick(move |index| {
        let which = weak
            .upgrade()
            .map(|ui| ui.get_settings_picker())
            .unwrap_or(0);
        let index = index.max(0) as usize;
        match which {
            1 => {
                let audio = settings::audio_options();
                let code = settings::code_at(&audio, index);
                log::info!("audio language set to {code:?}");
                settings::update(|settings| settings.audio_language = code);
                let _ = weak.upgrade_in_event_loop(move |ui| {
                    ui.set_audio_choice(index as i32);
                    ui.set_settings_picker(0);
                });
            }
            2 => {
                let caption = settings::caption_options();
                let code = settings::code_at(&caption, index);
                log::info!("caption language set to {code:?}");
                settings::update(|settings| settings.caption_language = code.clone());
                crate::player::set_default_caption(&code);
                let _ = weak.upgrade_in_event_loop(move |ui| {
                    ui.set_caption_choice(index as i32);
                    ui.set_settings_picker(0);
                });
            }
            7 => {
                let cap = QUALITY_OPTIONS[index.min(QUALITY_OPTIONS.len() - 1)].0;
                log::info!("video quality: {cap}p cap");
                settings::update(|settings| settings.default_quality = cap);
                let label: SharedString = quality_label(cap).into();
                let _ = weak.upgrade_in_event_loop(move |ui| {
                    ui.set_quality_value(label);
                    ui.set_settings_picker(0);
                });
            }
            3..=6 => {
                let mut recommendation = settings::recommendation();
                match which {
                    3 => recommendation.min_rating = RATING_OPTIONS[index.min(RATING_OPTIONS.len() - 1)].0,
                    4 => recommendation.market = market_at(index),
                    5 => recommendation.ranking = ranking_at(index),
                    _ => recommendation.variety = variety_at(index),
                }
                log::info!("recommendation: {recommendation:?}");
                settings::update(move |settings| settings.recommendation = recommendation);
                let _ = weak.upgrade_in_event_loop(move |ui| {
                    publish_recommendation(&ui);
                    ui.set_settings_picker(0);
                });
                refresh_pages(&weak);
            }
            _ => {}
        }
    });
}

/// Writes the saved recommendation choices into the rows and the current
/// labels. UI thread only.
fn publish_recommendation(ui: &MainWindow) {
    let current = settings::recommendation();
    ui.set_min_rating_value(RATING_OPTIONS[rating_index(current.min_rating)].1.into());
    ui.set_include_anime(current.include_anime);
    ui.set_market_value(MARKET_LABELS[market_index(current.market)].into());
    ui.set_ranking_value(RANKING_LABELS[ranking_index(current.ranking)].into());
    ui.set_variety_value(VARIETY_LABELS[variety_index(current.variety)].into());
}

/// Both pages are ranked, so both have to be rebuilt: Home's shelves and
/// Discover's grid.
fn refresh_pages(weak: &Weak<MainWindow>) {
    if let Some(ui) = weak.upgrade() {
        crate::home::reload(&ui.as_weak());
    }
    crate::discover::refresh(weak);
}

/// The entries, current index, title and hint of one recommendation picker.
fn tune_menu(which: i32) -> (Vec<&'static str>, usize, &'static str, &'static str) {
    let current = settings::recommendation();
    match which {
        3 => (
            RATING_OPTIONS.iter().map(|(_, label)| *label).collect(),
            rating_index(current.min_rating),
            "Minimum rating",
            "Titles rated below this are never recommended. 7.0+ is the Swift default.",
        ),
        4 => (
            MARKET_LABELS.to_vec(),
            market_index(current.market),
            "Markets",
            "Which TMDb markets the shelves draw from. The first market wins near-ties.",
        ),
        5 => (
            RANKING_LABELS.to_vec(),
            ranking_index(current.ranking),
            "Ranking",
            "Rating is always half the score. This splits the rest between popularity and how new a title is.",
        ),
        7 => (
            QUALITY_OPTIONS.iter().map(|(_, label)| *label).collect(),
            quality_index(settings::default_quality()),
            "Video quality",
            "The highest picture the player starts with. Auto lets it pick for the connection; a cap keeps mobile data down.",
        ),
        _ => (
            VARIETY_LABELS.to_vec(),
            variety_index(current.variety),
            "Genre variety",
            "How many titles of one genre may sit near the top of a page.",
        ),
    }
}

fn quality_index(cap: u32) -> usize {
    QUALITY_OPTIONS
        .iter()
        .position(|(option, _)| *option == cap)
        .unwrap_or(0)
}

fn quality_label(cap: u32) -> &'static str {
    QUALITY_OPTIONS[quality_index(cap)].1
}

fn rating_index(value: f32) -> usize {
    RATING_OPTIONS
        .iter()
        .position(|(option, _)| (option - value).abs() < 0.01)
        .unwrap_or(1)
}

fn market_index(market: Market) -> usize {
    match market {
        Market::UsAndUk => 0,
        Market::UsOnly => 1,
        Market::UkOnly => 2,
        Market::UkAndUs => 3,
    }
}

fn market_at(index: usize) -> Market {
    match index {
        1 => Market::UsOnly,
        2 => Market::UkOnly,
        3 => Market::UkAndUs,
        _ => Market::UsAndUk,
    }
}

fn ranking_index(ranking: Ranking) -> usize {
    match ranking {
        Ranking::Balanced => 0,
        Ranking::Popular => 1,
        Ranking::Fresh => 2,
    }
}

fn ranking_at(index: usize) -> Ranking {
    match index {
        1 => Ranking::Popular,
        2 => Ranking::Fresh,
        _ => Ranking::Balanced,
    }
}

fn variety_index(variety: GenreVariety) -> usize {
    match variety {
        GenreVariety::Balanced => 0,
        GenreVariety::Off => 1,
        GenreVariety::Strict => 2,
    }
}

fn variety_at(index: usize) -> GenreVariety {
    match index {
        1 => GenreVariety::Off,
        2 => GenreVariety::Strict,
        _ => GenreVariety::Balanced,
    }
}

fn labels(options: &[(String, String)]) -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from(
        options
            .iter()
            .map(|(_, name)| SharedString::from(name.as_str()))
            .collect::<Vec<_>>(),
    ))
}

fn text_labels(values: &[&str]) -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from(
        values
            .iter()
            .map(|value| SharedString::from(*value))
            .collect::<Vec<_>>(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_picker_index_round_trips_to_its_value() {
        for (index, (rating, _)) in RATING_OPTIONS.iter().enumerate() {
            assert_eq!(rating_index(*rating), index);
            assert_eq!(RATING_OPTIONS[rating_index(*rating)].0, *rating);
        }
        for index in 0..MARKET_LABELS.len() {
            assert_eq!(market_index(market_at(index)), index);
        }
        for index in 0..RANKING_LABELS.len() {
            assert_eq!(ranking_index(ranking_at(index)), index);
        }
        for index in 0..VARIETY_LABELS.len() {
            assert_eq!(variety_index(variety_at(index)), index);
        }
    }

    #[test]
    fn the_default_row_shows_the_shipped_values() {
        let default = Recommendation::default();
        assert_eq!(RATING_OPTIONS[rating_index(default.min_rating)].1, "7.0+");
        assert_eq!(MARKET_LABELS[market_index(default.market)], "US, then UK");
        assert_eq!(RANKING_LABELS[ranking_index(default.ranking)], "Balanced");
        assert_eq!(VARIETY_LABELS[variety_index(default.variety)], "Up to 2 per genre");
    }
}
