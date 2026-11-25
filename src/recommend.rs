//! Building a better Discover page out of TMDb's lists.
//!
//! TMDb sorts a page by a single axis, so taking it as-is gives a wall of
//! whatever is trending, with the same franchise filling half the grid. This
//! module collects the candidates from more than one TMDb page and re-ranks
//! them on three things that actually matter when choosing something to watch:
//! how well rated it is, how recent it is, and how much attention it has.
//!
//! The rating half is a Bayesian average rather than the raw number: TMDb's
//! `vote_average` for a title with nine votes is noise, so a title is pulled
//! towards the catalogue mean until it has a real audience. That is what keeps
//! an obscure 9.4 out of the first row and puts the 8.2 with eight thousand
//! votes there instead.
//!
//! Three rules hold before anything is scored: nothing that is still unreleased,
//! nothing rated under seven, and no anime at all. TMDb's trending lists are
//! full of all three, and a recommendation page is only worth reading if every
//! card on it is something the viewer could watch tonight and would enjoy.
//!
//! Two more passes follow. Titles already watched are dropped, and no genre may
//! take more than a couple of slots near the top, so a single genre cannot own
//! the page. Everything is deterministic: the same candidates always rank the
//! same way, so paging forward does not reshuffle the screen.
//!
//! The viewer's markets are US first and UK second, so `rank_home` scores the US
//! pool with a small edge over the UK one. Quality still decides: the edge is
//! worth less than half a rating point.
//!
//! [`Config`] is the Settings screen's view of all of the above: the rating
//! floor, the anime ban, which markets feed the pools, the mix of quality,
//! attention and age, and how strictly genres are spread. Its `Default` is
//! exactly the shipped ranking — every constant below is that default — so a
//! viewer who never opens Settings gets the page this module has always built.

use std::collections::{HashMap, HashSet};

use crate::models::{MediaKind, Title};
use crate::storage::settings::{GenreVariety, Market, Ranking, Recommendation};

const REFERENCE_YEAR: f32 = 2026.0;
/// How many titles of one genre may appear before the diversity pass defers it.
pub const GENRE_CAP: usize = 2;
/// TMDb animation genre id.
const ANIMATION: u32 = 16;
/// Votes at which a title's own average counts as much as the catalogue mean.
const VOTE_PRIOR: f32 = 250.0;
/// The catalogue mean a thin vote count is pulled towards.
const MEAN_RATING: f32 = 6.8;
/// Nothing under this rating is ever recommended, however popular it is. The
/// Settings screen can raise or lower it; this is the shipped value.
pub const MIN_RATING: f32 = 7.0;
/// Edge a title gets for charting in the viewer's own market. Small on purpose:
/// it decides near-ties in favour of the first market (US, then the UK) without
/// letting a mediocre home-market title beat a genuinely better foreign one.
pub const HOME_MARKET_BONUS: f32 = 0.02;
/// Edge a title gets for being on TMDb's weekly trending list. Worth a little
/// more than the home-market edge (about half a rating point) so the page
/// follows what people are actually watching, while a clearly better-rated
/// title still wins.
pub const TRENDING_BONUS: f32 = 0.03;

/// How the score splits between quality, attention and freshness. The three
/// add up to one; the ranker normalises nothing, so they must.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Weights {
    pub quality: f32,
    pub attention: f32,
    pub freshness: f32,
}

const fn weights(quality: f32, attention: f32, freshness: f32) -> Weights {
    Weights {
        quality,
        attention,
        freshness,
    }
}

/// The shipped mix: rating and popularity carry the page, recency only nudges.
/// Quality is the largest share, attention is close behind, and freshness is
/// deliberately small: an 8.6 from 9 000 votes should beat a 7.4 that merely
/// came out this year.
pub const BALANCED: Weights = weights(0.52, 0.40, 0.08);
/// What everybody is watching right now.
pub const POPULAR: Weights = weights(0.45, 0.50, 0.05);
/// What came out recently, even if it is not trending.
pub const FRESH: Weights = weights(0.50, 0.18, 0.32);

/// The viewer's ranking choices.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Config {
    pub min_rating: f32,
    pub allow_anime: bool,
    /// Markets in preference order; the first gets the home edge.
    pub market: Market,
    pub ranking: Ranking,
    pub variety: GenreVariety,
}

impl Default for Config {
    fn default() -> Self {
        Self::from_settings(&Recommendation::default())
    }
}

impl Config {
    /// Builds the ranker's view of a saved `Recommendation`. A hand-edited file
    /// cannot take the floor outside the range Settings offers.
    pub fn from_settings(value: &Recommendation) -> Self {
        Self {
            min_rating: value.min_rating.clamp(6.0, 9.0),
            allow_anime: value.include_anime,
            market: value.market,
            ranking: value.ranking,
            variety: value.variety,
        }
    }

    /// The saved choices. Read once per page, then passed down: ranking a page
    /// must not take a lock per title.
    pub fn current() -> Self {
        Self::from_settings(&crate::storage::settings::recommendation())
    }

    pub fn weights(&self) -> Weights {
        match self.ranking {
            Ranking::Balanced => BALANCED,
            Ranking::Popular => POPULAR,
            Ranking::Fresh => FRESH,
        }
    }

    /// Titles of one genre allowed near the top; zero turns the pass off.
    pub fn genre_cap(&self) -> usize {
        match self.variety {
            GenreVariety::Balanced => GENRE_CAP,
            GenreVariety::Off => 0,
            GenreVariety::Strict => 1,
        }
    }

    /// The TMDb regions to draw from, most important first.
    pub fn markets(&self) -> Vec<&'static str> {
        match self.market {
            Market::UsAndUk => vec!["US", "GB"],
            Market::UsOnly => vec!["US"],
            Market::UkOnly => vec!["GB"],
            Market::UkAndUs => vec!["GB", "US"],
        }
    }
}

/// Japanese, Chinese or Korean animation is what reads as anime in a TMDb
/// list; western animation (Pixar, adult sitcoms) is left alone.
pub fn is_anime(title: &Title) -> bool {
    title.genre_ids.contains(&ANIMATION)
        && matches!(title.original_language.as_str(), "ja" | "zh" | "ko")
}

/// Ranks and trims a page of candidates with the shipped rules. Tests only:
/// the app always passes the viewer's [`Config`] explicitly.
#[cfg(test)]
pub fn rank(titles: Vec<Title>, limit: usize) -> Vec<Title> {
    rank_with(titles, limit, &Config::default())
}

/// Ranks and trims a page of candidates: nothing unreleased, nothing under the
/// configured rating, no anime unless asked for — for browsing, searching or a
/// shelf.
pub fn rank_with(titles: Vec<Title>, limit: usize, config: &Config) -> Vec<Title> {
    rank_scored(
        titles.into_iter().map(|title| (title, 0.0)).collect(),
        limit,
        config,
    )
}

/// Ranks the US pool ahead of the UK pool with the shipped rules. Tests only.
#[cfg(test)]
pub fn rank_home(us: Vec<Title>, uk: Vec<Title>, limit: usize) -> Vec<Title> {
    rank_feeds(
        vec![(us, HOME_MARKET_BONUS), (uk, 0.0)],
        limit,
        &Config::default(),
    )
}

/// Ranks any set of candidate feeds together, each with its own edge (the
/// leading market, the trending list). Feeds are visited in order, so where a
/// title appears twice the earlier feed's copy is the one kept.
pub fn rank_feeds(feeds: Vec<(Vec<Title>, f32)>, limit: usize, config: &Config) -> Vec<Title> {
    let size = feeds.iter().map(|(pool, _)| pool.len()).sum();
    let mut candidates = Vec::with_capacity(size);
    for (pool, bonus) in feeds {
        candidates.extend(pool.into_iter().map(|title| (title, bonus)));
    }
    rank_scored(candidates, limit, config)
}

fn rank_scored(candidates: Vec<(Title, f32)>, limit: usize, config: &Config) -> Vec<Title> {
    let watched = crate::storage::watched::store();
    let today = crate::tmdb::today();
    let weights = config.weights();
    let genre_cap = config.genre_cap();
    let mut seen: HashSet<(u64, MediaKind)> = HashSet::new();
    let mut scored: Vec<(f32, Title)> = Vec::with_capacity(candidates.len());

    for (title, bonus) in candidates {
        if !seen.insert((title.id, title.kind)) {
            continue;
        }
        // TMDb's trending and popularity lists are full of films that are
        // still months away; nothing unreleased ever reaches a page (D67).
        if !title.is_released(&today) {
            continue;
        }
        // The quality floor and the anime ban (D69). Both are the viewer's to
        // move, and their defaults are the shipped rules.
        if title.rating < config.min_rating || (!config.allow_anime && is_anime(&title)) {
            continue;
        }
        if watched.has_title(title.id, title.kind) {
            continue;
        }
        scored.push((score(&title, &weights) + bonus, title));
    }

    scored.sort_by(|a, b| {
        b.0.partial_cmp(&a.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.1.id.cmp(&b.1.id))
    });

    let soft_limit = limit * 3 / 4;
    let mut counts: HashMap<u32, usize> = HashMap::new();
    let mut picked: Vec<Title> = Vec::with_capacity(limit);
    let mut deferred: Vec<Title> = Vec::new();

    for (_, title) in scored {
        if picked.len() >= limit {
            break;
        }
        let crowded = genre_cap > 0
            && title
                .genre_ids
                .iter()
                .any(|genre| counts.get(genre).copied().unwrap_or(0) >= genre_cap);
        if crowded && picked.len() < soft_limit {
            deferred.push(title);
            continue;
        }
        for genre in &title.genre_ids {
            *counts.entry(*genre).or_insert(0) += 1;
        }
        picked.push(title);
    }

    // Anything the diversity pass held back fills whatever room is left.
    for title in deferred {
        if picked.len() >= limit {
            break;
        }
        picked.push(title);
    }
    picked
}

/// 0–1: quality, how much attention it is getting, then freshness.
fn score(title: &Title, weights: &Weights) -> f32 {
    // Bayesian average: a rating only outweighs the catalogue mean once the
    // title has a real number of votes behind it.
    let votes = title.vote_count as f32;
    let bayes = (votes / (votes + VOTE_PRIOR)) * title.rating
        + (VOTE_PRIOR / (votes + VOTE_PRIOR)) * MEAN_RATING;
    let quality = (bayes / 10.0).clamp(0.0, 1.0);

    // Exponential decay: three years old is still fresh, thirty is not.
    let age = (REFERENCE_YEAR - title.year.unwrap_or(1990) as f32).max(0.0);
    let fresh = (-age / 16.0).exp();

    // log-scaled: 10 popularity and 2000 popularity must not differ by 200x.
    let attention = ((title.popularity.max(0.0) + 1.0).ln() / 9.0).clamp(0.0, 1.0);

    // Rating and popularity carry the page by default; recency only breaks
    // ties, because "best rated and most popular" is what the list is for.
    quality * weights.quality + attention * weights.attention + fresh * weights.freshness
}

#[cfg(test)]
mod tests {
    use super::*;

    fn title(id: u64, rating: f32, year: u16, popularity: f32, genre: u32) -> Title {
        Title {
            id,
            kind: MediaKind::Movie,
            name: format!("Title {id}"),
            year: Some(year),
            overview: String::new(),
            poster_path: Some("/p.jpg".to_string()),
            backdrop_path: None,
            rating,
            popularity,
            vote_count: 4_000,
            original_language: "en".to_string(),
            genre_ids: vec![genre],
            certification: None,
            release_date: Some(format!("{year}-05-01")),
        }
    }

    fn anime(id: u64) -> Title {
        let mut title = title(id, 9.5, 2025, 500.0, ANIMATION);
        title.original_language = "ja".to_string();
        title
    }

    #[test]
    fn unreleased_titles_are_dropped() {
        let mut future = title(1, 9.0, 2026, 900.0, 18);
        future.release_date = Some("2999-01-01".to_string());
        let ranked = rank(vec![future, title(2, 7.0, 2024, 20.0, 18)], 4);
        assert_eq!(ranked.len(), 1);
        assert_eq!(ranked[0].id, 2);
    }

    #[test]
    fn drops_duplicates_and_keeps_the_best_rated_first() {
        let ranked = rank(
            vec![
                title(1, 7.0, 2020, 50.0, 18),
                title(2, 8.6, 2024, 20.0, 18),
                title(2, 8.6, 2024, 20.0, 18),
            ],
            10,
        );
        assert_eq!(ranked.len(), 2);
        assert_eq!(ranked[0].id, 2);
    }

    #[test]
    fn a_single_genre_cannot_own_the_page() {
        let mut candidates: Vec<Title> = (0..6).map(|id| title(id, 8.0, 2025, 30.0, 28)).collect();
        candidates.push(title(99, 7.2, 2005, 5.0, 35));
        let ranked = rank(candidates, 4);
        assert_eq!(ranked.len(), 4);
        // The comedy gets in early, and the crime run is broken up.
        assert!(ranked.iter().take(3).any(|title| title.id == 99));
    }

    #[test]
    fn newer_and_better_rated_wins() {
        let ranked = rank(
            vec![title(1, 7.0, 2019, 40.0, 18), title(2, 7.4, 2025, 40.0, 18)],
            2,
        );
        assert_eq!(ranked[0].id, 2);
    }

    #[test]
    fn a_thin_vote_count_loses_to_a_real_audience() {
        let mut noisy = title(1, 9.4, 2025, 60.0, 18);
        noisy.vote_count = 9;
        let solid = title(2, 8.2, 2025, 60.0, 18);
        let ranked = rank(vec![noisy, solid], 2);
        assert_eq!(ranked[0].id, 2);
    }

    #[test]
    fn anime_is_never_recommended_by_default() {
        let anime_page: Vec<Title> = (0..5).map(anime).collect();
        assert!(rank(anime_page, 6).is_empty(), "a page of anime is empty");

        let mut mixed: Vec<Title> = (0..3).map(anime).collect();
        mixed.extend((10..16).map(|id| title(id, 7.4, 2024, 20.0, 18)));
        let ranked = rank(mixed, 6);
        assert_eq!(ranked.len(), 6);
        assert!(ranked.iter().all(|title| !is_anime(title)));
    }

    #[test]
    fn the_us_pool_edges_out_an_equal_uk_title() {
        // Same quality, popularity and age, so only the market edge separates
        // them.
        let us = rank_home(vec![title(1, 8.0, 2025, 300.0, 18)], Vec::new(), 4);
        let uk = rank_home(Vec::new(), vec![title(2, 8.0, 2025, 300.0, 18)], 4);
        assert_eq!(us[0].id, 1);
        assert_eq!(uk[0].id, 2, "the UK pool still fills a page on its own");

        let mixed = rank_home(
            vec![title(3, 8.0, 2025, 300.0, 18)],
            vec![title(4, 8.0, 2025, 300.0, 18)],
            2,
        );
        assert_eq!(mixed[0].id, 3, "US first when the two are otherwise equal");
        assert_eq!(mixed.len(), 2, "the UK title still gets the free slot");
    }

    #[test]
    fn a_better_uk_title_still_beats_a_weaker_us_one() {
        let ranked = rank_home(
            vec![title(1, 7.6, 2024, 200.0, 18)],
            vec![title(2, 8.9, 2025, 900.0, 28)],
            2,
        );
        assert_eq!(ranked[0].id, 2, "quality outweighs the home-market edge");
    }

    #[test]
    fn rank_home_prefers_the_us_copy_of_a_title_in_both_markets() {
        // The same title (one id) is popular in both markets; the ranked page
        // must hold it once, and the filter rules still apply to both pools.
        let uk_only = title(7, 6.5, 2025, 900.0, 18);
        let ranked = rank_home(
            vec![title(1, 8.2, 2025, 400.0, 18)],
            vec![title(1, 8.2, 2025, 400.0, 18), uk_only],
            4,
        );
        assert_eq!(ranked.len(), 1);
        assert_eq!(ranked[0].id, 1);
    }

    #[test]
    fn nothing_below_seven_stars_is_recommended() {
        let ranked = rank(
            vec![
                title(1, 6.9, 2025, 900.0, 18),
                title(2, 6.0, 2025, 900.0, 28),
                title(3, 7.0, 2020, 5.0, 35),
            ],
            10,
        );
        assert_eq!(ranked.len(), 1);
        assert_eq!(ranked[0].id, 3);
    }

    #[test]
    fn the_default_config_builds_the_exact_shipped_ranking() {
        // A fixed candidate set with a fixed order: this is the regression
        // guard for "the default experience must not change".
        let candidates = vec![
            title(10, 8.4, 2024, 900.0, 28),
            title(11, 7.2, 2025, 1_400.0, 18),
            title(12, 8.9, 2015, 120.0, 35),
            title(13, 7.8, 2023, 300.0, 80),
            title(14, 6.4, 2026, 2_000.0, 18),
            anime(15),
        ];
        let config = Config::default();
        assert_eq!(config.markets(), vec!["US", "GB"]);
        assert_eq!(config.genre_cap(), GENRE_CAP);
        assert_eq!(config.weights(), BALANCED);
        assert!(!config.allow_anime);
        assert!((config.min_rating - MIN_RATING).abs() < f32::EPSILON);

        let ids: Vec<u64> = rank_with(candidates, 10, &config)
            .into_iter()
            .map(|title| title.id)
            .collect();
        // 10 leads on quality, 11 on popularity and freshness, 13 beats the
        // older 12; 14 is under 7.0 and 15 is anime.
        assert_eq!(ids, vec![10, 11, 13, 12]);
    }

    #[test]
    fn raising_the_rating_floor_drops_more_titles() {
        let mut strict = Config::default();
        strict.min_rating = 8.0;
        let ranked = rank_with(
            vec![
                title(1, 7.9, 2025, 500.0, 18),
                title(2, 8.1, 2019, 500.0, 28),
            ],
            4,
            &strict,
        );
        assert_eq!(ranked.len(), 1);
        assert_eq!(ranked[0].id, 2);
    }

    #[test]
    fn anime_can_be_included_on_request() {
        let mut with_anime = Config::default();
        with_anime.allow_anime = true;
        let page: Vec<Title> = (0..3).map(anime).collect();
        let ranked = rank_with(page, 6, &with_anime);
        assert_eq!(ranked.len(), 3);
        assert!(ranked.iter().all(is_anime));
    }

    #[test]
    fn the_ranking_preset_decides_between_hot_and_new() {
        // Same rating and votes: one is an old blockbuster, the other a fresh
        // title nobody has found yet.
        let hot_old = title(1, 8.0, 2005, 3_000.0, 18);
        let quiet_new = title(2, 8.0, 2026, 40.0, 28);

        let balanced = rank(
            vec![hot_old.clone(), quiet_new.clone()],
            2,
        );
        assert_eq!(balanced[0].id, 1, "popularity still carries the default page");

        let mut fresh = Config::default();
        fresh.ranking = Ranking::Fresh;
        let newer_first = rank_with(vec![hot_old.clone(), quiet_new.clone()], 2, &fresh);
        assert_eq!(newer_first[0].id, 2);

        let mut popular = Config::default();
        popular.ranking = Ranking::Popular;
        let hottest_first = rank_with(vec![quiet_new, hot_old], 2, &popular);
        assert_eq!(hottest_first[0].id, 1);
    }

    #[test]
    fn genre_variety_can_be_relaxed_or_tightened() {
        let mut candidates: Vec<Title> = (0..5).map(|id| title(id, 8.0, 2025, 30.0, 28)).collect();
        candidates.push(title(90, 7.6, 2025, 25.0, 18));
        candidates.push(title(91, 7.5, 2025, 24.0, 35));

        let mut off = Config::default();
        off.variety = GenreVariety::Off;
        let all_crime: Vec<u64> = rank_with(candidates.clone(), 3, &off)
            .into_iter()
            .map(|title| title.id)
            .collect();
        assert_eq!(all_crime, vec![0, 1, 2], "no cap keeps the best three");

        let mut strict = Config::default();
        strict.variety = GenreVariety::Strict;
        let spread: Vec<u64> = rank_with(candidates, 3, &strict)
            .into_iter()
            .map(|title| title.id)
            .collect();
        assert_eq!(spread[0], 0, "the first title is always taken");
        assert_eq!(spread.len(), 3);
        assert!(
            spread.iter().filter(|id| **id < 5).count() == 1,
            "a cap of one leaves a single crime title: {spread:?}"
        );
    }

    #[test]
    fn a_trending_title_wins_a_near_tie() {
        // Same rating, votes, year and genre: only the trending edge separates
        // them, and it is large enough to order the pair but not to beat a
        // clearly better-rated title.
        let normal = title(1, 8.0, 2025, 300.0, 18);
        let trending = title(2, 8.0, 2025, 300.0, 28);
        let ranked = rank_feeds(
            vec![
                (vec![normal.clone()], 0.0),
                (vec![trending.clone()], TRENDING_BONUS),
            ],
            2,
            &Config::default(),
        );
        assert_eq!(ranked[0].id, 2);

        let better = title(3, 8.8, 2025, 300.0, 35);
        let ranked = rank_feeds(
            vec![(vec![better], 0.0), (vec![trending], TRENDING_BONUS)],
            2,
            &Config::default(),
        );
        assert_eq!(ranked[0].id, 3, "quality still outweighs trending");
    }

    #[test]
    fn the_market_order_decides_who_gets_the_edge() {
        let mut uk_first = Config::default();
        uk_first.market = Market::UkAndUs;
        assert_eq!(uk_first.markets(), vec!["GB", "US"]);

        let us = vec![title(1, 8.0, 2025, 300.0, 18)];
        let uk = vec![title(2, 8.0, 2025, 300.0, 18)];
        let ranked = rank_feeds(
            vec![(uk.to_vec(), HOME_MARKET_BONUS), (us.to_vec(), 0.0)],
            2,
            &uk_first,
        );
        assert_eq!(ranked[0].id, 2, "the first market wins the near-tie");
    }

    #[test]
    fn a_single_market_pool_still_fills_a_page() {
        let mut us_only = Config::default();
        us_only.market = Market::UsOnly;
        assert_eq!(us_only.markets(), vec!["US"]);
        let ranked = rank_feeds(
            vec![(
                vec![title(1, 8.0, 2025, 300.0, 18), title(2, 7.6, 2024, 80.0, 28)],
                HOME_MARKET_BONUS,
            )],
            4,
            &us_only,
        );
        assert_eq!(ranked.len(), 2);
        assert_eq!(ranked[0].id, 1);
    }
}
