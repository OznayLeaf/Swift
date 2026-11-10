//! TMDb list client (architecture.md §7).
//!
//! One job: turn a list request into `Vec<Title>`, using the in-memory cache
//! first, then the on-disk copy (so a cold start paints instantly), then the
//! network. Certifications and details arrive in Phase 3.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::Deserialize;

use super::cache::{DiskCache, LIST_TTL};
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
}

impl RawItem {
    fn into_title(self, kind: MediaKind) -> Title {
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
    let raw: RawList = serde_json::from_str(body)?;
    Ok(raw
        .results
        .into_iter()
        .filter(|item| item.id != 0 && (item.poster_path.is_some() || item.backdrop_path.is_some()))
        .map(|item| item.into_title(kind))
        .collect())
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

        let mut attempt = 0u32;
        loop {
            attempt += 1;
            let mut query: Vec<(String, String)> = vec![
                ("include_adult".into(), "false".into()),
                ("language".into(), "en-US".into()),
            ];
            query.extend(request.params.iter().cloned());

            let response = self
                .http
                .get(format!("{API_BASE}/{}", request.path))
                .bearer_auth(&self.token)
                .query(&query)
                .send()
                .await;

            match response {
                Ok(response) if response.status().is_success() => {
                    let body = response.text().await?;
                    let titles = parse_list(&body, request.kind)?;
                    self.cache.write(&key, &body);
                    self.remember(&key, &titles);
                    return Ok(titles);
                }
                Ok(response) => {
                    let status = response.status().as_u16();
                    let retryable = status == 429 || status >= 500;
                    if !retryable || attempt >= 3 {
                        return Err(Error::Status(status));
                    }
                    log::warn!("TMDb {} returned {status}; retrying", request.path);
                    tokio::time::sleep(Duration::from_millis(400 * attempt as u64)).await;
                }
                Err(error) => {
                    if attempt >= 3 {
                        return Err(Error::Network(error));
                    }
                    log::warn!("TMDb {} failed: {error}; retrying", request.path);
                    tokio::time::sleep(Duration::from_millis(400 * attempt as u64)).await;
                }
            }
        }
    }

    fn remember(&self, key: &str, titles: &[Title]) {
        if let Ok(mut mem) = self.mem.lock() {
            mem.insert(key.to_string(), (Instant::now(), titles.to_vec()));
        }
    }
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
