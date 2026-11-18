//! Building a better Discover page out of TMDb's popularity lists.
//!
//! TMDb sorts a page by a single axis, so taking it as-is gives a wall of
//! whatever is trending, with the same franchise filling half the grid. This
//! module collects the candidates from more than one TMDb page and re-ranks
//! them on three things that actually matter when choosing something to watch:
//! how well rated it is, how recent it is, and how much attention it has.
//!
//! Two more passes follow. Titles already watched are dropped, and no genre may
//! take more than a couple of slots near the top, so a single genre cannot own
//! the page. Everything is deterministic: the same candidates always rank the
//! same way, so paging forward does not reshuffle what is already on screen.

use std::collections::{HashMap, HashSet};

use crate::models::{MediaKind, Title};

const REFERENCE_YEAR: f32 = 2026.0;
/// How many titles of one genre may appear before the diversity pass defers it.
const GENRE_CAP: usize = 2;

/// Ranks and trims a page of candidates.
pub fn rank(titles: Vec<Title>, limit: usize) -> Vec<Title> {
    let watched = crate::storage::watched::store();
    let mut seen: HashSet<(u64, MediaKind)> = HashSet::new();
    let mut scored: Vec<(f32, Title)> = Vec::new();

    for title in titles {
        if !seen.insert((title.id, title.kind)) {
            continue;
        }
        if watched.has_title(title.id, title.kind) {
            continue;
        }
        scored.push((score(&title), title));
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
        let genre = title.genre_ids.first().copied().unwrap_or(0);
        let count = counts.entry(genre).or_insert(0);
        if *count >= GENRE_CAP && picked.len() < soft_limit {
            deferred.push(title);
            continue;
        }
        *count += 1;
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

/// 0–1: half quality, a quarter freshness, a fifth attention.
fn score(title: &Title) -> f32 {
    let rating = (title.rating / 10.0).clamp(0.0, 1.0);
    let age = (REFERENCE_YEAR - title.year.unwrap_or(1990) as f32).max(0.0);
    let fresh = (1.0 - age / 40.0).clamp(0.0, 1.0);
    // log-scaled: 10 popularity and 2000 popularity must not differ by 200x.
    let attention = ((title.popularity.max(0.0) + 1.0).ln() / 8.0).clamp(0.0, 1.0);
    rating * 0.55 + fresh * 0.25 + attention * 0.20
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
            genre_ids: vec![genre],
            certification: None,
        }
    }

    #[test]
    fn drops_duplicates_and_keeps_the_best_rated_first() {
        let ranked = rank(
            vec![
                title(1, 6.0, 2020, 50.0, 18),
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
        candidates.push(title(99, 6.0, 2005, 5.0, 35));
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
}
