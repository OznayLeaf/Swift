//! Raw-response disk cache for catalog lists (§7 request caching, §12 "use
//! cached rows immediately, refresh in the background").
//!
//! Bodies are stored verbatim under a stable hash of the request, so a cold
//! start offline can still paint the last known catalog.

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
    pub fn read_any(&self, key: &str) -> Option<String> {
        let path = self.path(key)?;
        std::fs::read_to_string(&path).ok().filter(|body| !body.is_empty())
    }

    /// A cached body younger than `ttl`.
    pub fn read_fresh(&self, key: &str, ttl: Duration) -> Option<String> {
        let path = self.path(key)?;
        let modified = std::fs::metadata(&path).ok()?.modified().ok()?;
        let age = SystemTime::now().duration_since(modified).ok()?;
        if age > ttl {
            return None;
        }
        std::fs::read_to_string(&path).ok().filter(|body| !body.is_empty())
    }

    pub fn write(&self, key: &str, body: &str) {
        let Some(path) = self.path(key) else { return };
        // Atomic replace so a half-written file is never read back. Two requests
        // for the same list can finish together (Home and Discover ask for the
        // same URLs), so each writer gets its own temporary file.
        let stamp = std::time::SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|elapsed| elapsed.subsec_nanos())
            .unwrap_or(0);
        let temp = path.with_extension(format!("json.{stamp}.tmp"));
        if let Err(error) = std::fs::write(&temp, body) {
            log::warn!("could not cache {}: {error}", path.display());
            return;
        }
        if let Err(error) = std::fs::rename(&temp, &path) {
            let _ = std::fs::remove_file(&temp);
            log::warn!("could not commit cache file {}: {error}", path.display());
        }
    }

}
