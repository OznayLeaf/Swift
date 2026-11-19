//! JSON stores in the app's private directory (architecture.md §6).
//!
//! Every file carries a `version` for future migrations, is written atomically
//! (temp file + rename) and is flushed on a short debounce so a burst of edits
//! never writes repeatedly. Data is loaded once at startup and kept in memory.

pub mod list;
pub mod progress;
pub mod settings;
pub mod watched;
pub mod watch_later;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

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
    let temp = temp_path(path);
    std::fs::write(&temp, body)?;
    std::fs::rename(&temp, path)
}

/// A temp path no other write can share, not even a stale one left by a crash
/// or a second writer of the same file.
pub fn temp_path(path: &Path) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "swift.json".to_string());
    let serial = COUNTER.fetch_add(1, Ordering::Relaxed);
    path.with_file_name(format!("{name}.{}.{serial}.tmp", std::process::id()))
}

/// Deletes the oldest files in `dir` until at most `keep` remain. The cache
/// directories are written on every request and never read as a whole, so
/// bounding them by count at startup is what keeps them from growing forever.
/// A stale `.tmp` file is freed by the same sweep.
pub fn prune_dir(dir: &Path, keep: usize) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = entries
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let metadata = entry.metadata().ok()?;
            if !metadata.is_file() {
                return None;
            }
            Some((metadata.modified().ok()?, entry.path()))
        })
        .collect();
    if files.len() <= keep {
        return;
    }
    // Oldest first: the files least likely to be asked for again go first.
    files.sort_by_key(|(modified, _)| *modified);
    let excess = files.len() - keep;
    let mut removed = 0;
    for (_, path) in files.into_iter().take(excess) {
        if std::fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    log::info!(
        "pruned {removed} cache files from {}",
        dir.display()
    );
}

/// Current unix time in seconds, used for `added_at` ordering.
pub fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or_default()
}
