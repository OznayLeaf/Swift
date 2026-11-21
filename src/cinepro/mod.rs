//! Stream provider over the embedded engine (architecture.md §8).
//!
//! Resolves a movie or an episode into OMSS sources plus subtitles. Resolution
//! happens on tap of Watch, the whole response is kept for the player, and the
//! engine's own readiness is awaited here so callers only deal with one future.

use std::sync::OnceLock;
use std::time::Duration;

use crate::models::ResolvedMedia;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const TOTAL_TIMEOUT: Duration = Duration::from_secs(35);
/// Scraping is slow; the Watch button shows a "getting ready" state until then.
const READY_TIMEOUT: Duration = Duration::from_secs(15);

pub struct StreamProvider {
    base: String,
    token: String,
    client: reqwest::Client,
}

#[derive(Debug)]
pub enum ProviderError {
    NotReady,
    Http(String),
    Empty,
}

impl ProviderError {
    /// One line a person can read.
    pub fn message(&self) -> String {
        match self {
            ProviderError::NotReady => "The engine is still starting. Try again in a moment.".into(),
            ProviderError::Http(detail) => {
                if detail.contains("404") {
                    "No sources were found for this title.".into()
                } else {
                    format!("Could not reach the engine: {detail}")
                }
            }
            ProviderError::Empty => "No sources were found for this title.".into(),
        }
    }
}

impl StreamProvider {
    /// One provider per process. It owns a `reqwest` client, which carries the
    /// connection pool and the TLS configuration; building a new one for every
    /// tap and every prefetch throws both away.
    pub fn shared() -> &'static StreamProvider {
        static PROVIDER: OnceLock<StreamProvider> = OnceLock::new();
        PROVIDER.get_or_init(StreamProvider::new)
    }

    fn new() -> Self {
        let config = crate::engine::launch_config();
        let client = reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(TOTAL_TIMEOUT)
            .build()
            .unwrap_or_default();
        Self {
            base: format!("http://127.0.0.1:{}", config.port),
            token: config.token.clone(),
            client,
        }
    }

    pub async fn resolve_movie(&self, tmdb_id: u64) -> Result<ResolvedMedia, ProviderError> {
        self.get(&format!("/v1/movies/{tmdb_id}")).await
    }

    pub async fn resolve_episode(
        &self,
        tmdb_id: u64,
        season: u16,
        episode: u16,
    ) -> Result<ResolvedMedia, ProviderError> {
        self.get(&format!("/v1/tv/{tmdb_id}/seasons/{season}/episodes/{episode}"))
            .await
    }

    /// Phase 1 accepted the engine on `/v1/health`; wait for the same endpoint
    /// so a tap just after launch still plays instead of failing.
    async fn wait_ready(&self) -> Result<(), ProviderError> {
        let url = format!("{}/v1/health", self.base);
        let deadline = std::time::Instant::now() + READY_TIMEOUT;
        loop {
            match self.client.get(&url).header("X-Swift-Token", &self.token).send().await {
                Ok(response) if response.status().is_success() => return Ok(()),
                Ok(response) if response.status().as_u16() == 403 => {
                    return Err(ProviderError::Http("missing engine token".into()))
                }
                Ok(_) | Err(_) => {}
            }
            if std::time::Instant::now() >= deadline {
                return Err(ProviderError::NotReady);
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
    }

    async fn get(&self, path: &str) -> Result<ResolvedMedia, ProviderError> {
        self.wait_ready().await?;
        let url = format!("{}{}", self.base, path);
        let response = self
            .client
            .get(&url)
            .header("X-Swift-Token", &self.token)
            .send()
            .await
            .map_err(|error| ProviderError::Http(error.to_string()))?;

        let status = response.status();
        if !status.is_success() {
            return Err(ProviderError::Http(format!("HTTP {status}")));
        }

        let media = response
            .json::<ResolvedMedia>()
            .await
            .map_err(|error| ProviderError::Http(format!("unreadable response: {error}")))?;

        if media.sources.is_empty() {
            return Err(ProviderError::Empty);
        }
        log::info!(
            "resolved {} sources and {} subtitles for {path}",
            media.sources.len(),
            media.subtitles.len()
        );
        Ok(media)
    }
}
