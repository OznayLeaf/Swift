//! TMDb list client (architecture.md §7).
//!
//! One job: turn a list request into `Vec<Title>`, using the in-memory cache
//! first, then the on-disk copy (so a cold start paints instantly), then the
//! network. Certifications and details arrive in Phase 3.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::Deserialize;

use super::cache::{DiskCache, DETAIL_TTL, KEYWORD_TTL, LIST_TTL};
use crate::models::{MediaKind, Title};

pub const API_BASE: &str = "https://api.themoviedb.org/3";
pub const IMAGE_BASE: &str = "https://image.tmdb.org/t/p";
pub const POSTER_SIZE: &str = "w342";
pub const BACKDROP_SIZE: &str = "w780";

/// Width (physical pixels) posters are decoded to. A card is 132 dp wide, so
/// this covers ~2.7x density; decoding larger only wastes memory.
pub const POSTER_TARGET_WIDTH: u32 = 360;
pub const BACKDROP_TARGET_WIDTH: u32 = 1080;

pub fn image_url(size: &str, path: &str) -> String {
    format!("{IMAGE_BASE}/{size}{path}")
}

/// A list request: an endpoint plus its query parameters.
#[derive(Debug, Clone)]
pub struct ListRequest {
    pub kind: MediaKind,
    pub path: String,
    pub params: Vec<(String, String)>,
}

impl ListRequest {
    pub fn new(kind: MediaKind, path: &str, params: &[(&str, &str)]) -> Self {
        Self {
            kind,
            path: path.to_string(),
            params: params
                .iter()
                .map(|(key, value)| (key.to_string(), value.to_string()))
                .collect(),
        }
    }

    fn cache_key(&self) -> String {
        let mut params = self.params.clone();
        params.sort();
        let joined = params
            .iter()
            .map(|(key, value)| format!("{key}={value}"))
            .collect::<Vec<_>>()
            .join("&");
        DiskCache::key(&format!("{}?{}", self.path, joined))
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("network error: {0}")]
    Network(#[from] reqwest::Error),
    #[error("TLS setup failed: {0}")]
    Tls(String),
    #[error("TMDb returned HTTP {0}")]
    Status(u16),
    #[error("unexpected response body: {0}")]
    Decode(#[from] serde_json::Error),
}

impl Error {
    /// Message shown inline on a page (§13).
    pub fn user_message(&self) -> String {
        match self {
            Error::Network(_) => "No connection. Showing what we already have.".to_string(),
            Error::Status(401 | 403) => "TMDb rejected the API key.".to_string(),
            Error::Status(429) => "TMDb is rate limiting us. Try again in a moment.".to_string(),
            Error::Status(code) => format!("TMDb is unavailable (HTTP {code})."),
            Error::Decode(_) => "TMDb sent something unexpected.".to_string(),
            Error::Tls(_) => "Secure connection setup failed.".to_string(),
        }
    }
}

#[derive(Debug, Deserialize)]
struct RawList {
    #[serde(default)]
    results: Vec<RawItem>,
    #[serde(default)]
    total_pages: u32,
}

#[derive(Debug, Deserialize)]
struct RawItem {
    id: u64,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    overview: String,
    #[serde(default)]
    poster_path: Option<String>,
    #[serde(default)]
    backdrop_path: Option<String>,
    #[serde(default)]
    vote_average: f32,
    #[serde(default)]
    release_date: Option<String>,
    #[serde(default)]
    first_air_date: Option<String>,
    // search/multi answers with a mix; every other endpoint is single-kind.
    #[serde(default)]
    media_type: Option<String>,
}

impl RawItem {
    fn into_title(self, kind: MediaKind) -> Title {
        let kind = match self.media_type.as_deref() {
            Some("tv") => MediaKind::Tv,
            Some("movie") => MediaKind::Movie,
            _ => kind,
        };
        let date = self
            .release_date
            .or(self.first_air_date)
            .unwrap_or_default();
        let year = date
            .split('-')
            .next()
            .and_then(|year| year.parse::<u16>().ok())
            .filter(|year| *year > 1880);
        Title {
            id: self.id,
            kind,
            name: self
                .title
                .or(self.name)
                .unwrap_or_else(|| "Untitled".to_string()),
            year,
            overview: self.overview,
            poster_path: self.poster_path,
            backdrop_path: self.backdrop_path,
            rating: self.vote_average,
            certification: None,
        }
    }
}

/// Mozilla's roots, bundled. Android has no libc trust store for rustls and
/// the platform verifier needs JVM glue we do not want in the UI process.
fn tls_config() -> Result<rustls::ClientConfig, Error> {
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let provider = std::sync::Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|error| Error::Tls(error.to_string()))?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(config)
}

fn parse_list(body: &str, kind: MediaKind) -> Result<Vec<Title>, Error> {
    Ok(parse_paged(body, kind)?.0)
}

/// Titles plus the number of pages the query has, for the endless grid.
fn parse_paged(body: &str, kind: MediaKind) -> Result<(Vec<Title>, u32), Error> {
    let raw: RawList = serde_json::from_str(body)?;
    let titles = raw
        .results
        .into_iter()
        .filter(|item| item.media_type.as_deref() != Some("person"))
        .filter(|item| item.id != 0 && (item.poster_path.is_some() || item.backdrop_path.is_some()))
        .map(|item| item.into_title(kind))
        .collect();
    Ok((titles, raw.total_pages))
}

pub struct Client {
    http: reqwest::Client,
    token: String,
    cache: DiskCache,
    mem: Mutex<HashMap<String, (Instant, Vec<Title>)>>,
}

impl Client {
    pub fn new(token: String, cache_dir: Option<PathBuf>) -> Result<Self, Error> {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(20))
            .user_agent("Swift/0.1 (Android; personal use)")
            .use_preconfigured_tls(tls_config()?)
            .build()?;
        Ok(Self {
            http,
            token,
            cache: DiskCache::new(cache_dir),
            mem: Mutex::new(HashMap::new()),
        })
    }

    pub fn http(&self) -> &reqwest::Client {
        &self.http
    }

    /// Fresh in-memory copy, if a request for this list ran recently.
    pub fn cached_fresh(&self, request: &ListRequest) -> Option<Vec<Title>> {
        let key = request.cache_key();
        let mem = self.mem.lock().ok()?;
        mem.get(&key)
            .filter(|(at, _)| at.elapsed() < LIST_TTL)
            .map(|(_, titles)| titles.clone())
    }

    /// Any copy we have: memory, then disk (ignoring its age).
    pub fn cached_any(&self, request: &ListRequest) -> Option<Vec<Title>> {
        if let Some(titles) = self.cached_fresh(request) {
            return Some(titles);
        }
        let key = request.cache_key();
        if let Ok(mem) = self.mem.lock() {
            if let Some((_, titles)) = mem.get(&key) {
                return Some(titles.clone());
            }
        }
        let body = self.cache.read_any(&key)?;
        parse_list(&body, request.kind).ok()
    }

    /// Network fetch with two retries on 429/5xx and a 30 min disk TTL.
    pub async fn fetch(&self, request: &ListRequest) -> Result<Vec<Title>, Error> {
        let key = request.cache_key();

        if let Some(body) = self.cache.read_fresh(&key, LIST_TTL) {
            if let Ok(titles) = parse_list(&body, request.kind) {
                self.remember(&key, &titles);
                return Ok(titles);
            }
        }

        let mut params: Vec<(&str, &str)> = vec![("include_adult", "false")];
        for (name, value) in &request.params {
            params.push((name.as_str(), value.as_str()));
        }
        let body = self
            .fetch_body(&request.path, &params, &key, LIST_TTL)
            .await?;
        let titles = parse_list(&body, request.kind)?;
        self.remember(&key, &titles);
        Ok(titles)
    }

    /// One page of a list or search, plus how many pages exist. The page number
    /// joins the cache key, so scrolling back never re-downloads.
    pub async fn page(&self, request: &ListRequest, page: u32) -> Result<(Vec<Title>, u32), Error> {
        let mut request = request.clone();
        request
            .params
            .push(("page".to_string(), page.max(1).to_string()));
        let key = request.cache_key();
        let mut params: Vec<(&str, &str)> = vec![("include_adult", "false")];
        for (name, value) in &request.params {
            params.push((name.as_str(), value.as_str()));
        }
        let body = self
            .fetch_body(&request.path, &params, &key, LIST_TTL)
            .await?;
        parse_paged(&body, request.kind)
    }

    /// GET with caching and retry; returns the raw body so both list and detail
    /// shapes share one code path.
    async fn fetch_body(
        &self,
        path: &str,
        params: &[(&str, &str)],
        cache_key: &str,
        ttl: Duration,
    ) -> Result<String, Error> {
        if let Some(body) = self.cache.read_fresh(cache_key, ttl) {
            return Ok(body);
        }

        let mut attempt = 0u32;
        loop {
            attempt += 1;
            let mut query: Vec<(String, String)> = vec![("language".into(), "en-US".into())];
            query.extend(
                params
                    .iter()
                    .map(|(name, value)| (name.to_string(), value.to_string())),
            );

            let response = self
                .http
                .get(format!("{API_BASE}/{path}"))
                .bearer_auth(&self.token)
                .query(&query)
                .send()
                .await;

            match response {
                Ok(response) if response.status().is_success() => {
                    let body = response.text().await?;
                    self.cache.write(cache_key, &body);
                    return Ok(body);
                }
                Ok(response) => {
                    let status = response.status().as_u16();
                    let retryable = status == 429 || status >= 500;
                    if !retryable || attempt >= 3 {
                        return Err(Error::Status(status));
                    }
                    log::warn!("TMDb {path} returned {status}; retrying");
                    tokio::time::sleep(Duration::from_millis(400 * attempt as u64)).await;
                }
                Err(error) => {
                    if attempt >= 3 {
                        return Err(Error::Network(error));
                    }
                    log::warn!("TMDb {path} failed: {error}; retrying");
                    tokio::time::sleep(Duration::from_millis(400 * attempt as u64)).await;
                }
            }
        }
    }

    /// Movie or TV detail, with the age certification from the appended
    /// `release_dates` / `content_ratings` block.
    pub async fn detail(&self, id: u64, kind: MediaKind) -> Result<Detail, Error> {
        let (path, append) = match kind {
            MediaKind::Movie => (format!("movie/{id}"), "release_dates"),
            MediaKind::Tv => (format!("tv/{id}"), "content_ratings"),
        };
        let cache_key = DiskCache::key(&format!("detail:{}:{id}", kind.label()));
        let body = self
            .fetch_body(&path, &[("append_to_response", append)], &cache_key, DETAIL_TTL)
            .await?;
        parse_detail(&body, kind, id)
    }

    /// Lowercased keyword names TMDb has tagged a title with. Cached on disk
    /// for a month: the tags hardly ever change, and the mature filter reads
    /// them for every search result.
    pub async fn keywords(&self, id: u64, kind: MediaKind) -> Result<Vec<String>, Error> {
        let cache_key = DiskCache::key(&format!("keywords:{}:{id}", kind.label()));
        let path = format!("{}/{id}/keywords", kind.label());
        let body = self
            .fetch_body(&path, &[], &cache_key, KEYWORD_TTL)
            .await?;
        Ok(parse_keywords(&body))
    }

    pub async fn season(&self, tv_id: u64, season: u16) -> Result<Vec<Episode>, Error> {
        let cache_key = DiskCache::key(&format!("season:{tv_id}:{season}"));
        let body = self
            .fetch_body(
                &format!("tv/{tv_id}/season/{season}"),
                &[],
                &cache_key,
                DETAIL_TTL,
            )
            .await?;
        parse_season(&body)
    }

    fn remember(&self, key: &str, titles: &[Title]) {
        if let Ok(mut mem) = self.mem.lock() {
            mem.insert(key.to_string(), (Instant::now(), titles.to_vec()));
        }
    }
}

// ---------------------------------------------------------------- details ---

#[derive(Debug, Clone, PartialEq)]
pub struct Detail {
    pub id: u64,
    pub kind: MediaKind,
    pub name: String,
    pub year: Option<u16>,
    pub overview: String,
    pub poster_path: Option<String>,
    pub backdrop_path: Option<String>,
    pub rating: f32,
    pub certification: Option<String>,
    pub genres: Vec<String>,
    pub runtime_min: Option<u32>,
    pub seasons: Vec<Season>,
}

impl Detail {
    pub fn to_title(&self) -> Title {
        Title {
            id: self.id,
            kind: self.kind,
            name: self.name.clone(),
            year: self.year,
            overview: self.overview.clone(),
            poster_path: self.poster_path.clone(),
            backdrop_path: self.backdrop_path.clone(),
            rating: self.rating,
            certification: self.certification.clone(),
        }
    }

    pub fn genre_line(&self) -> String {
        self.genres.join(" \u{b7} ")
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Season {
    pub number: u16,
    pub name: String,
    pub episodes: u16,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Episode {
    pub number: u16,
    pub name: String,
    pub overview: String,
    pub still_path: Option<String>,
    pub runtime: Option<u32>,
    pub air_date: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RawGenre {
    #[serde(default)]
    name: String,
}

#[derive(Debug, Deserialize)]
struct RawSeason {
    #[serde(default)]
    season_number: u16,
    #[serde(default)]
    name: String,
    #[serde(default)]
    episode_count: u16,
}

#[derive(Debug, Deserialize, Default)]
struct ReleaseDates {
    #[serde(default)]
    results: Vec<ReleaseCountry>,
}

#[derive(Debug, Deserialize)]
struct ReleaseCountry {
    #[serde(default, rename = "iso_3166_1")]
    country: String,
    #[serde(default, rename = "release_dates")]
    dates: Vec<ReleaseEntry>,
}

#[derive(Debug, Deserialize)]
struct ReleaseEntry {
    #[serde(default)]
    certification: String,
    #[serde(default, rename = "type")]
    kind: u8,
}

#[derive(Debug, Deserialize, Default)]
struct ContentRatings {
    #[serde(default)]
    results: Vec<RatingEntry>,
}

#[derive(Debug, Deserialize)]
struct RatingEntry {
    #[serde(default, rename = "iso_3166_1")]
    country: String,
    #[serde(default)]
    rating: String,
}

#[derive(Debug, Deserialize)]
struct RawDetail {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    overview: String,
    #[serde(default)]
    poster_path: Option<String>,
    #[serde(default)]
    backdrop_path: Option<String>,
    #[serde(default)]
    vote_average: f32,
    #[serde(default)]
    runtime: Option<u32>,
    #[serde(default)]
    episode_run_time: Vec<u32>,
    #[serde(default)]
    genres: Vec<RawGenre>,
    #[serde(default)]
    release_date: Option<String>,
    #[serde(default)]
    first_air_date: Option<String>,
    #[serde(default)]
    seasons: Vec<RawSeason>,
    #[serde(default)]
    release_dates: Option<ReleaseDates>,
    #[serde(default)]
    content_ratings: Option<ContentRatings>,
}

fn year_of(date: Option<&str>) -> Option<u16> {
    date?.split('-').next()?.parse::<u16>().ok().filter(|y| *y > 1880)
}

/// US theatrical first, then any US entry, then any country at all. The filter
/// fails closed later, so an unknown rating is a real answer.
fn movie_certification(dates: &ReleaseDates) -> Option<String> {
    let mut best: Option<(u8, String)> = None;
    for country in &dates.results {
        for entry in &country.dates {
            if entry.certification.trim().is_empty() {
                continue;
            }
            let rank = match (country.country.as_str(), entry.kind) {
                ("US", 3) => 0,
                ("US", 2) => 1,
                ("US", _) => 2,
                (_, _) => 3,
            };
            if best.as_ref().map(|(current, _)| rank < *current).unwrap_or(true) {
                best = Some((rank, entry.certification.trim().to_string()));
            }
        }
    }
    best.map(|(_, certification)| certification)
}

fn tv_certification(ratings: &ContentRatings) -> Option<String> {
    let pick = |country: &str| {
        ratings
            .results
            .iter()
            .find(|entry| entry.country == country && !entry.rating.trim().is_empty())
            .map(|entry| entry.rating.trim().to_string())
    };
    pick("US").or_else(|| {
        ratings
            .results
            .iter()
            .find(|entry| !entry.rating.trim().is_empty())
            .map(|entry| entry.rating.trim().to_string())
    })
}

fn parse_detail(body: &str, kind: MediaKind, id: u64) -> Result<Detail, Error> {
    let raw: RawDetail = serde_json::from_str(body)?;
    let certification = match kind {
        MediaKind::Movie => raw.release_dates.as_ref().and_then(movie_certification),
        MediaKind::Tv => raw.content_ratings.as_ref().and_then(tv_certification),
    };
    Ok(Detail {
        id,
        kind,
        name: raw
            .title
            .or(raw.name)
            .unwrap_or_else(|| "Untitled".to_string()),
        year: year_of(raw.release_date.as_deref().or(raw.first_air_date.as_deref())),
        overview: raw.overview,
        poster_path: raw.poster_path,
        backdrop_path: raw.backdrop_path,
        rating: raw.vote_average,
        certification,
        genres: raw.genres.into_iter().map(|genre| genre.name).collect(),
        runtime_min: raw.runtime.or_else(|| raw.episode_run_time.first().copied()),
        seasons: raw
            .seasons
            .into_iter()
            // Season 0 is "Specials"; it is not part of the normal flow (§11).
            .filter(|season| season.season_number > 0)
            .map(|season| Season {
                number: season.season_number,
                name: season.name,
                episodes: season.episode_count,
            })
            .collect(),
    })
}

#[derive(Debug, Deserialize, Default)]
struct RawKeywords {
    // Movies answer with `keywords`, TV with `results`.
    #[serde(default)]
    keywords: Vec<RawKeyword>,
    #[serde(default)]
    results: Vec<RawKeyword>,
}

#[derive(Debug, Deserialize)]
struct RawKeyword {
    #[serde(default)]
    name: String,
}

fn parse_keywords(body: &str) -> Vec<String> {
    let raw: RawKeywords = serde_json::from_str(body).unwrap_or_default();
    raw.keywords
        .into_iter()
        .chain(raw.results)
        .map(|keyword| keyword.name.to_lowercase())
        .collect()
}

/// Drops every title TMDb tags with sexual keywords. Search has no server-side
/// keyword filter, so this costs one small keywords request per result; the
/// answers come from the disk cache after the first lookup, and a failed
/// lookup never hides a title.
pub async fn without_sexual(client: Arc<Client>, titles: Vec<Title>) -> Vec<Title> {
    let mut lookups = tokio::task::JoinSet::new();
    for title in &titles {
        let client = client.clone();
        let (id, kind) = (title.id, title.kind);
        lookups.spawn(async move {
            let sexual = client
                .keywords(id, kind)
                .await
                .map(|names| crate::mature::describes_sex(&names))
                .unwrap_or(false);
            (id, sexual)
        });
    }

    let mut flagged: HashSet<u64> = HashSet::new();
    while let Some(joined) = lookups.join_next().await {
        if let Ok((id, true)) = joined {
            flagged.insert(id);
        }
    }
    titles
        .into_iter()
        .filter(|title| !flagged.contains(&title.id))
        .collect()
}

#[derive(Debug, Deserialize)]
struct RawSeasonDetail {
    #[serde(default)]
    episodes: Vec<RawEpisode>,
}

#[derive(Debug, Deserialize)]
struct RawEpisode {
    #[serde(default)]
    episode_number: u16,
    #[serde(default)]
    name: String,
    #[serde(default)]
    overview: String,
    #[serde(default)]
    still_path: Option<String>,
    #[serde(default)]
    runtime: Option<u32>,
    #[serde(default)]
    air_date: Option<String>,
}

fn parse_season(body: &str) -> Result<Vec<Episode>, Error> {
    let raw: RawSeasonDetail = serde_json::from_str(body)?;
    Ok(raw
        .episodes
        .into_iter()
        .map(|episode| Episode {
            number: episode.episode_number,
            name: episode.name,
            overview: episode.overview,
            still_path: episode.still_path,
            runtime: episode.runtime,
            air_date: episode.air_date,
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_movies_and_tv_into_titles() {
        let body = r#"{"results":[
            {"id":1,"title":"Fight Club","overview":"x","poster_path":"/a.jpg","backdrop_path":"/b.jpg","vote_average":8.4,"release_date":"1999-10-15"},
            {"id":2,"name":"Severance","overview":"y","poster_path":"/c.jpg","first_air_date":"2022-02-18","vote_average":8.3}
        ]}"#;
        let titles = parse_list(body, MediaKind::Movie).expect("parse");
        assert_eq!(titles.len(), 2);
        assert_eq!(titles[0].name, "Fight Club");
        assert_eq!(titles[0].year, Some(1999));
        assert_eq!(titles[0].meta_line(), "1999 \u{b7} 8.4");
        assert_eq!(titles[1].name, "Severance");
        assert_eq!(titles[1].kind, MediaKind::Movie);
    }

    #[test]
    fn drops_items_without_artwork_and_bad_dates() {
        let body = r#"{"results":[
            {"id":3,"title":"No Art","release_date":"2020-01-01"},
            {"id":4,"title":"No Date","poster_path":"/p.jpg","release_date":""}
        ]}"#;
        let titles = parse_list(body, MediaKind::Movie).expect("parse");
        assert_eq!(titles.len(), 1);
        assert_eq!(titles[0].name, "No Date");
        assert_eq!(titles[0].year, None);
        assert_eq!(titles[0].meta_line(), "");
    }

    #[test]
    fn cache_keys_ignore_parameter_order() {
        let a = ListRequest::new(MediaKind::Movie, "discover/movie", &[("a", "1"), ("b", "2")]);
        let b = ListRequest::new(MediaKind::Movie, "discover/movie", &[("b", "2"), ("a", "1")]);
        assert_eq!(a.cache_key(), b.cache_key());
    }
}
