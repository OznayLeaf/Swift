//! Raw-response disk cache for catalog lists (§7 request caching, §12 "use
//! cached rows immediately, refresh in the background").
//!
//! Bodies are stored verbatim under a stable hash of the request, so a cold
//! start offline can still paint the last known catalog.
//!
//! Reads and writes go through tokio's filesystem so they never block a runtime
//! worker thread: a page of twenty titles touches two dozen cache files, and
//! blocking the pool there serialised every other request behind them.

use std::path::PathBuf;
use std::time::{Duration, SystemTime};

/// Lists change slowly enough for this; details get a longer TTL (§7).
pub const LIST_TTL: Duration = Duration::from_secs(30 * 60);
pub const DETAIL_TTL: Duration = Duration::from_secs(24 * 60 * 60);
/// A title's IMDb id never changes, and the mature filter needs it for every
/// list item it checks, so the lookup is kept for a month.
pub const EXTERNAL_TTL: Duration = Duration::from_secs(30 * 24 * 60 * 60);
/// Files kept on disk. A session writes a few dozen; the cap is high enough
/// that a warm start still paints every page from cache and low enough that
/// the directory cannot grow without bound.
const CACHE_FILES: usize = 600;

#[derive(Debug, Clone)]
pub struct DiskCache {
    dir: Option<PathBuf>,
}

impl DiskCache {
    pub fn new(dir: Option<PathBuf>) -> Self {
        if let Some(dir) = dir.as_ref() {
            if let Err(error) = std::fs::create_dir_all(dir) {
                log::warn!("could not create the catalog cache at {}: {error}", dir.display());
            }
            crate::storage::prune_dir(dir, CACHE_FILES);
        }
        Self { dir }
    }

    /// FNV-1a: stable across runs and processes, and we do not need security.
    pub fn key(request: &str) -> String {
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for byte in request.as_bytes() {
            hash ^= *byte as u64;
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        format!("{hash:016x}")
    }

    fn path(&self, key: &str) -> Option<PathBuf> {
        self.dir.as_ref().map(|dir| dir.join(format!("{key}.json")))
    }

    /// Any cached body, however old — used when the network is unavailable.
    ///
    /// Every read reports how long ago the body was written: a caller that keeps
    /// the body (the in-memory layer does) must keep this age with it, or a
    /// months-old fallback would pass for something just fetched.
    pub async fn read_any(&self, key: &str) -> Option<(String, Duration)> {
        let path = self.path(key)?;
        let body = tokio::fs::read_to_string(&path).await.ok()?;
        if body.is_empty() {
            return None;
        }
        Some((body, self.age(&path).await.unwrap_or(Duration::MAX)))
    }

    /// A cached body younger than `ttl`, with how old it actually is.
    pub async fn read_fresh(&self, key: &str, ttl: Duration) -> Option<(String, Duration)> {
        let path = self.path(key)?;
        let age = self.age(&path).await?;
        if age > ttl {
            return None;
        }
        let body = tokio::fs::read_to_string(&path).await.ok()?;
        if body.is_empty() {
            return None;
        }
        Some((body, age))
    }

    /// Time since the file was written. `None` when the timestamp cannot be
    /// read, which callers must treat as "old", never as "new".
    async fn age(&self, path: &std::path::Path) -> Option<Duration> {
        let metadata = tokio::fs::metadata(path).await.ok()?;
        let modified = metadata.modified().ok()?;
        let elapsed = SystemTime::now().duration_since(modified).ok()?;
        Some(elapsed)
    }

    pub async fn write(&self, key: &str, body: &str) {
        let Some(path) = self.path(key) else {
            return;
        };
        // Atomic replace so a half-written file is never read back. Two requests
        // for the same list can finish together (Home and Discover ask for the
        // same URLs), so each writer gets its own temporary file.
        let temp = crate::storage::temp_path(&path);
        if let Err(error) = tokio::fs::write(&temp, body).await {
            log::warn!("could not cache {}: {error}", path.display());
            return;
        }
        if let Err(error) = tokio::fs::rename(&temp, &path).await {
            let _ = tokio::fs::remove_file(&temp).await;
            log::warn!("could not commit cache file {}: {error}", path.display());
        }
    }

}