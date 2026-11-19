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

use std::collections::{HashMap, HashSet};

use crate::models::{MediaKind, Title};

const REFERENCE_YEAR: f32 = 2026.0;
/// How many titles of one genre may appear before the diversity pass defers it.
const GENRE_CAP: usize = 2;
/// TMDb animation genre id.
const ANIMATION: u32 = 16;
/// Votes at which a title's own average counts as much as the catalogue mean.
const VOTE_PRIOR: f32 = 250.0;
/// The catalogue mean a thin vote count is pulled towards.
const MEAN_RATING: f32 = 6.8;
/// Nothing under this rating is ever recommended, however popular it is.
pub const MIN_RATING: f32 = 7.0;
/// Edge a title gets for charting in the viewer's own market. Small on purpose:
/// it decides near-ties in favour of the US list (then the UK one) without
/// letting a mediocre home-market title beat a genuinely better foreign one.
const HOME_MARKET_BONUS: f32 = 0.02;

/// Japanese, Chinese or Korean animation is what reads as anime in a TMDb
/// list; western animation (Pixar, adult sitcoms) is left alone.
pub fn is_anime(title: &Title) -> bool {
    title.genre_ids.contains(&ANIMATION)
        && matches!(title.original_language.as_str(), "ja" | "zh" | "ko")
}

/// Ranks and trims a page of candidates. Nothing unreleased, nothing under
/// seven stars, no anime — for browsing, searching or a shelf.
pub fn rank(titles: Vec<Title>, limit: usize) -> Vec<Title> {
    rank_scored(
        titles.into_iter().map(|title| (title, 0.0)).collect(),
        limit,
    )
}

/// Ranks the US pool ahead of the UK pool: US titles carry the home-market edge
/// and are seen first, so where a title appears in both markets the US copy is
/// the one that survives de-duplication.
pub fn rank_home(us: Vec<Title>, uk: Vec<Title>, limit: usize) -> Vec<Title> {
    let mut candidates = Vec::with_capacity(us.len() + uk.len());
    candidates.extend(us.into_iter().map(|title| (title, HOME_MARKET_BONUS)));
    candidates.extend(uk.into_iter().map(|title| (title, 0.0)));
    rank_scored(candidates, limit)
}

fn rank_scored(candidates: Vec<(Title, f32)>, limit: usize) -> Vec<Title> {
    let watched = crate::storage::watched::store();
    let today = crate::tmdb::today();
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
        // The quality floor and the anime ban are absolute (D69).
        if title.rating < MIN_RATING || is_anime(&title) {
            continue;
        }
        if watched.has_title(title.id, title.kind) {
            continue;
        }
        scored.push((score(&title) + bonus, title));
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
        let crowded = title
            .genre_ids
            .iter()
            .any(|genre| counts.get(genre).copied().unwrap_or(0) >= GENRE_CAP);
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
fn score(title: &Title) -> f32 {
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

    // Rating and popularity carry the page; recency only breaks ties, because
    // "best rated and most popular" is what the list is for.
    quality * 0.50 + attention * 0.34 + fresh * 0.16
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
    fn anime_is_never_recommended() {
        let anime_page: Vec<Title> = (0..5)
            .map(|id| {
                let mut anime = title(id, 9.5, 2025, 500.0, ANIMATION);
                anime.original_language = "ja".to_string();
                anime
            })
            .collect();
        assert!(rank(anime_page, 6).is_empty(), "a page of anime is empty");

        let mut mixed: Vec<Title> = (0..3)
            .map(|id| {
                let mut anime = title(id, 9.5, 2025, 500.0, ANIMATION);
                anime.original_language = "ja".to_string();
                anime
            })
            .collect();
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
}
