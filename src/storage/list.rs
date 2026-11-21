//! The debounced JSON list the catalog files share.
//!
//! `watch_later.json`, `watched.json` and `progress.json` are the same file:
//! a versioned envelope around a list of entries, loaded once, edited from the
//! UI thread and written atomically on a short debounce so a burst of edits
//! never writes repeatedly. `Store<T>` owns that machinery; each module keeps
//! only its entry type and its own edit rules.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde::de::DeserializeOwned;
use serde::Serialize;

use super::{dir, read_json, write_json_atomic};

const VERSION: u32 = 1;
/// One write per burst of edits, not one per edit.
const FLUSH_DELAY: std::time::Duration = std::time::Duration::from_millis(400);

/// The on-disk shape: a versioned envelope around the list.
#[derive(Debug, Serialize)]
struct File<T> {
    version: u32,
    items: Vec<T>,
}

/// Reads the list out of its envelope. Read through `serde_json::Value` so a
/// versioned file from a newer build still yields whatever it shares, and a
/// malformed one never takes the app down.
fn load_items<T: DeserializeOwned>(file_name: &str, path: &std::path::Path) -> Vec<T> {
    let Some(mut value) = read_json::<serde_json::Value>(path) else {
        return Vec::new();
    };
    let version = value
        .get("version")
        .and_then(|version| version.as_u64())
        .unwrap_or_default();
    if version > VERSION as u64 {
        log::warn!("{file_name} is version {version} but this build knows {VERSION}");
    }
    let Some(items) = value.get_mut("items") else {
        return Vec::new();
    };
    match serde_json::from_value(items.take()) {
        Ok(items) => items,
        Err(error) => {
            log::warn!("ignoring unreadable {file_name}: {error}");
            Vec::new()
        }
    }
}

#[derive(Clone)]
pub struct Store<T> {
    path: PathBuf,
    items: Arc<Mutex<Vec<T>>>,
    dirty: Arc<AtomicBool>,
    flush_scheduled: Arc<AtomicBool>,
}

impl<T> Store<T>
where
    T: Clone + Serialize + DeserializeOwned + Send + 'static,
{
    pub fn load(file_name: &str) -> Self {
        let path = dir()
            .map(|dir| dir.join(file_name))
            .unwrap_or_else(|| PathBuf::from(file_name));
        let items = load_items(file_name, &path);
        Self {
            path,
            items: Arc::new(Mutex::new(items)),
            dirty: Arc::new(AtomicBool::new(false)),
            flush_scheduled: Arc::new(AtomicBool::new(false)),
        }
    }

    /// A snapshot; the caller filters and sorts it as its page needs.
    pub fn items(&self) -> Vec<T> {
        self.items
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone()
    }

    pub fn find(&self, matches: impl Fn(&T) -> bool) -> Option<T> {
        self.items
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .iter()
            .find(|item| matches(item))
            .cloned()
    }

    /// Applies one edit under the lock. The closure returns its answer and
    /// whether the list changed, so an edit that changes nothing never writes.
    pub fn update<R>(&self, edit: impl FnOnce(&mut Vec<T>) -> (R, bool)) -> R {
        let mut items = self.items.lock().unwrap_or_else(|poison| poison.into_inner());
        let (result, changed) = edit(&mut items);
        drop(items);
        if changed {
            self.touch();
        }
        result
    }

    fn touch(&self) {
        self.dirty.store(true, Ordering::Relaxed);
        self.schedule();
    }

    /// One debounce timer per burst of edits, then a single atomic write.
    fn schedule(&self) {
        if self.flush_scheduled.swap(true, Ordering::SeqCst) {
            return;
        }
        let store = self.clone();
        crate::app::runtime().spawn(async move { store.run_flush().await });
    }

    async fn run_flush(self) {
        loop {
            tokio::time::sleep(FLUSH_DELAY).await;
            if !self.dirty.load(Ordering::Relaxed) {
                break;
            }
            self.flush();
        }
        self.flush_scheduled.store(false, Ordering::SeqCst);
        // An edit that landed after the last check still gets written.
        if self.dirty.load(Ordering::Relaxed) {
            self.schedule();
        }
    }

    fn flush(&self) {
        // Clear the flag before the snapshot is taken: an edit that lands while
        // the file is being written then sets it again and is written by the
        // next pass, instead of being marked clean without reaching disk.
        self.dirty.store(false, Ordering::Relaxed);
        let items = self.items();
        let file = File {
            version: VERSION,
            items,
        };
        if let Err(error) = write_json_atomic(&self.path, &file) {
            log::error!("could not write {}: {error}", self.path.display());
        }
    }
}
