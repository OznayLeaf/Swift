//! JSON stores in the app's private directory (architecture.md §6).
//!
//! Every file carries a `version` for future migrations, is written atomically
//! (temp file + rename) and is flushed on a short debounce so a burst of edits
//! never writes repeatedly. Data is loaded once at startup and kept in memory.

pub mod progress;
pub mod settings;
pub mod watched;
pub mod watch_later;

use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;
use serde::Serialize;

/// Directory holding the JSON stores (`filesDir`).
pub fn dir() -> Option<PathBuf> {
    let files = crate::paths::get()?.files.clone();
    if let Err(error) = std::fs::create_dir_all(&files) {
        log::warn!("could not create {}: {error}", files.display());
    }
    Some(files)
}

pub fn read_json<T: DeserializeOwned>(path: &Path) -> Option<T> {
    let body = std::fs::read_to_string(path).ok()?;
    match serde_json::from_str(&body) {
        Ok(value) => Some(value),
        Err(error) => {
            // A corrupt file must never take the app down; start fresh.
            log::warn!("ignoring unreadable {}: {error}", path.display());
            None
        }
    }
}

pub fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let body = serde_json::to_vec_pretty(value)
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    let temp = path.with_extension("json.tmp");
    std::fs::write(&temp, body)?;
    std::fs::rename(&temp, path)
}

/// Current unix time in seconds, used for `added_at` ordering.
pub fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or_default()
}
