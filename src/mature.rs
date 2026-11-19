//! The "Block mature content" filter.
//!
//! The decision comes from IMDb's parents guide, not from a keyword list: a
//! title is blocked when IMDb rates its *Sex & Nudity* content at Mild or above
//! (`parental.rs`). Age certifications are deliberately not consulted — an
//! R-rated horror film with no sexual content stays, an R-rated erotic thriller
//! does not.
//!
//! A page is twenty titles, so a lookup costs one TMDb `external_ids` request
//! per title plus one batched IMDb query. Both answers are cached on disk for a
//! month, which is why a page is filtered for free the second time it is shown.

use std::sync::Arc;

use crate::models::Title;
use crate::tmdb::Client;

/// How many `external_ids` requests run at once. TMDb is happy with this and a
/// page of twenty resolves in about a second on a cold cache.
const CONCURRENCY: usize = 16;

/// Drops every title IMDb rates Mild or higher for sexual content. A title we
/// could not resolve is kept: the filter hides what it knows about, it does not
/// guess.
pub async fn filter(client: Arc<Client>, titles: Vec<Title>) -> Vec<Title> {
    if titles.is_empty() {
        return titles;
    }
    let started = std::time::Instant::now();
    let mask = keep(&client, &titles).await;
    let total = titles.len();
    let kept = select(titles, mask);
    log::info!(
        "mature filter: kept {} of {} titles in {} ms",
        kept.len(),
        total,
        started.elapsed().as_millis()
    );
    kept
}

/// Filters the US and UK pools in one pass. Home and Discover rank from both
/// markets at once, and a title popular in both would otherwise be resolved,
/// looked up and judged twice; here the `external_ids` sweep and the batched
/// IMDb query cover both pools together.
pub async fn filter_pair(
    client: Arc<Client>,
    us: Vec<Title>,
    uk: Vec<Title>,
) -> (Vec<Title>, Vec<Title>) {
    if us.is_empty() || uk.is_empty() {
        let us = filter(client.clone(), us).await;
        let uk = filter(client, uk).await;
        return (us, uk);
    }

    let started = std::time::Instant::now();
    let (us_total, uk_total) = (us.len(), uk.len());
    let mut merged = us.clone();
    merged.extend(uk.iter().cloned());
    let mut mask = keep(&client, &merged).await;
    let uk_mask = mask.split_off(us_total);
    let us = select(us, mask);
    let uk = select(uk, uk_mask);
    log::info!(
        "mature filter: kept {} of {} US and {} of {} UK titles in {} ms",
        us.len(),
        us_total,
        uk.len(),
        uk_total,
        started.elapsed().as_millis()
    );
    (us, uk)
}

/// Decides, in title order, whether each title is kept.
async fn keep(client: &Arc<Client>, titles: &[Title]) -> Vec<bool> {
    let mut imdb_ids: Vec<Option<String>> = vec![None; titles.len()];
    for (offset, chunk) in titles.chunks(CONCURRENCY).enumerate() {
        let mut tasks = tokio::task::JoinSet::new();
        for (index, title) in chunk.iter().enumerate() {
            let client = client.clone();
            let (id, kind) = (title.id, title.kind);
            tasks.spawn(async move { (index, client.imdb_id(id, kind).await) });
        }
        while let Some(joined) = tasks.join_next().await {
            if let Ok((index, found)) = joined {
                imdb_ids[offset * CONCURRENCY + index] = found;
            }
        }
    }

    // One IMDb request for everything we have never asked about. The same title
    // appears in several lists, so the de-duplication set keeps that request
    // from asking about it twice.
    let mut unknown: Vec<String> = Vec::new();
    {
        let mut seen: std::collections::HashSet<&String> = std::collections::HashSet::new();
        for id in imdb_ids.iter().flatten() {
            if crate::parental::cached(id).is_none() && seen.insert(id) {
                unknown.push(id.clone());
            }
        }
    }
    if !unknown.is_empty() {
        crate::parental::lookup(client.http(), &unknown).await;
    }

    imdb_ids
        .into_iter()
        .map(|imdb_id| match imdb_id {
            Some(id) => crate::parental::cached(&id)
                .map(|level| !crate::parental::blocks(level))
                .unwrap_or(true),
            None => true,
        })
        .collect()
}

fn select(titles: Vec<Title>, mask: Vec<bool>) -> Vec<Title> {
    titles
        .into_iter()
        .zip(mask)
        .filter(|(_, keep)| *keep)
        .map(|(title, _)| title)
        .collect()
}
