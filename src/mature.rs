//! The "Block mature content" filter.
//!
//! The decision comes from IMDb's parents guide, not from a keyword list: a
//! title is blocked when IMDb rates its *Sex & Nudity* content at Moderate or
//! above (`parental.rs`, D112). Mild is not enough: it is IMDb's rating for most
//! ordinary network TV and would hide half the catalogue. Age certifications are
//! deliberately not consulted — an R-rated horror film with no sexual content
//! stays, an R-rated erotic thriller does not.
//!
//! A page is twenty titles, so a lookup costs one TMDb `external_ids` request
//! per title plus one batched IMDb query. Both answers are cached on disk for a
//! month, which is why a page is filtered for free the second time it is shown.

use std::sync::Arc;

use crate::models::Title;
use crate::tmdb::Client;

/// How many `external_ids` requests run at once. A page is twenty titles, so
/// this resolves a whole page in one wave instead of two; TMDb's rate limit is
/// around fifty requests a second, well above this.
const CONCURRENCY: usize = 24;

/// Drops every title IMDb rates Moderate or higher for sexual content. A title
/// we could not resolve is kept: the filter hides what it knows about, it does
/// not guess.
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

/// Filters every market pool in one pass. Home and Discover rank from all
/// their markets at once, and a title popular in two of them would otherwise be
/// resolved, looked up and judged twice; here the `external_ids` sweep and the
/// batched IMDb query cover every pool together. The pools come back in the
/// order they went in, each trimmed to the titles it may keep.
pub async fn filter_pools(client: Arc<Client>, pools: Vec<Vec<Title>>) -> Vec<Vec<Title>> {
    let sizes: Vec<usize> = pools.iter().map(Vec::len).collect();
    let total: usize = sizes.iter().sum();
    if total == 0 {
        return pools;
    }

    let started = std::time::Instant::now();
    let mut merged = Vec::with_capacity(total);
    for pool in &pools {
        merged.extend(pool.iter().cloned());
    }
    let mask = keep(&client, &merged).await;
    drop(merged);

    let mut rest: &[bool] = &mask;
    let mut out = Vec::with_capacity(pools.len());
    let mut counts: Vec<String> = Vec::with_capacity(pools.len());
    for (pool, size) in pools.into_iter().zip(sizes) {
        let (head, tail) = rest.split_at(size);
        rest = tail;
        let survivors = select(pool, head.to_vec());
        counts.push(format!("{} of {size}", survivors.len()));
        out.push(survivors);
    }
    log::info!(
        "mature filter: kept {} titles in {} ms",
        counts.join(", "),
        started.elapsed().as_millis()
    );
    out
}

/// Decides, in title order, whether each title is kept.
async fn keep(client: &Arc<Client>, titles: &[Title]) -> Vec<bool> {
    let mut imdb_ids: Vec<Option<String>> = vec![None; titles.len()];
    // One pool rather than waves of sixteen: an `external_ids` call that is slow
    // no longer holds fifteen finished slots idle while the rest of its chunk
    // waits.
    let gate = Arc::new(tokio::sync::Semaphore::new(CONCURRENCY));
    let mut tasks = tokio::task::JoinSet::new();
    for (index, title) in titles.iter().enumerate() {
        let client = client.clone();
        let gate = gate.clone();
        let (id, kind) = (title.id, title.kind);
        tasks.spawn(async move {
            let _permit = gate.acquire().await.ok()?;
            Some((index, client.imdb_id(id, kind).await))
        });
    }
    while let Some(joined) = tasks.join_next().await {
        if let Ok(Some((index, found))) = joined {
            imdb_ids[index] = found;
        }
    }

    // One IMDb request for everything we have never asked about. The same title
    // appears in several lists, so the de-duplication set keeps that request
    // from asking about it twice. `known` also covers titles IMDb had no rating
    // for, which used to cost a round trip on every single launch.
    let mut unknown: Vec<String> = Vec::new();
    {
        let mut seen: std::collections::HashSet<&String> = std::collections::HashSet::new();
        for id in imdb_ids.iter().flatten() {
            if !crate::parental::known(id) && seen.insert(id) {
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
