//! `watch_later.json` — the saved list (architecture.md §6).
//!
//! Entries cache just enough title data to render the page offline: id, kind,
//! name, year, poster path and rating. Newest additions come first.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::{dir, read_json, unix_now, write_json_atomic};
use crate::models::{MediaKind, Title};

const VERSION: u32 = 1;
const FILE_NAME: &str = "watch_later.json";
const FLUSH_DELAY: Duration = Duration::from_millis(400);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Entry {
    pub id: u64,
    pub kind: MediaKind,
    pub name: String,
    #[serde(default)]
    pub year: Option<u16>,
    #[serde(default)]
    pub poster_path: Option<String>,
    #[serde(default)]
    pub rating: f32,
    #[serde(default)]
    pub added_at: i64,
}

impl Entry {
    pub fn from_title(title: &Title) -> Self {
        Self {
            id: title.id,
            kind: title.kind,
            name: title.name.clone(),
            year: title.year,
            poster_path: title.poster_path.clone(),
            rating: title.rating,
            added_at: unix_now(),
        }
    }

    pub fn to_title(&self) -> Title {
        Title {
            id: self.id,
            kind: self.kind,
            name: self.name.clone(),
            year: self.year,
            overview: String::new(),
            poster_path: self.poster_path.clone(),
            backdrop_path: None,
            rating: self.rating,
            popularity: 0.0,
            vote_count: 0,
            original_language: String::new(),
            genre_ids: Vec::new(),
            certification: None,
            release_date: None,
        }
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct File {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    items: Vec<Entry>,
}

pub struct Store {
    path: PathBuf,
    items: Mutex<Vec<Entry>>,
    dirty: AtomicBool,
    flush_scheduled: AtomicBool,
}

impl Store {
    fn load() -> Self {
        let path = dir()
            .map(|dir| dir.join(FILE_NAME))
            .unwrap_or_else(|| PathBuf::from(FILE_NAME));
        let items = read_json::<File>(&path)
            .map(|file| {
                if file.version > VERSION {
                    log::warn!(
                        "watch_later.json is version {} but this build knows {VERSION}",
                        file.version
                    );
                }
                file.items
            })
            .unwrap_or_default();
        log::info!("watch later: {} saved titles", items.len());
        Self {
            path,
            items: Mutex::new(items),
            dirty: AtomicBool::new(false),
            flush_scheduled: AtomicBool::new(false),
        }
    }

    pub fn items(&self) -> Vec<Entry> {
        self.items
            .lock()
            .map(|items| items.clone())
            .unwrap_or_default()
    }

    pub fn contains(&self, id: u64, kind: MediaKind) -> bool {
        self.items
            .lock()
            .map(|items| items.iter().any(|item| item.id == id && item.kind == kind))
            .unwrap_or(false)
    }

    /// Adds at the front. Returns false when it was already saved.
    pub fn add(&self, entry: Entry) -> bool {
        let Ok(mut items) = self.items.lock() else {
            return false;
        };
        if items.iter().any(|item| item.id == entry.id && item.kind == entry.kind) {
            return false;
        }
        items.insert(0, entry);
        drop(items);
        self.touch();
        true
    }

    /// Removes an entry and hands it back with its position, for Undo.
    pub fn remove(&self, id: u64, kind: MediaKind) -> Option<(usize, Entry)> {
        let Ok(mut items) = self.items.lock() else {
            return None;
        };
        let index = items
            .iter()
            .position(|item| item.id == id && item.kind == kind)?;
        let entry = items.remove(index);
        drop(items);
        self.touch();
        Some((index, entry))
    }

    pub fn restore(&self, index: usize, entry: Entry) {
        let Ok(mut items) = self.items.lock() else {
            return;
        };
        let index = index.min(items.len());
        items.insert(index, entry);
        drop(items);
        self.touch();
    }

    fn touch(&self) {
        self.dirty.store(true, Ordering::Relaxed);
        schedule_flush();
    }

    fn flush(&self) {
        let Ok(items) = self.items.lock() else { return };
        let file = File {
            version: VERSION,
            items: items.clone(),
        };
        drop(items);
        self.dirty.store(false, Ordering::Relaxed);
        match write_json_atomic(&self.path, &file) {
            Ok(()) => log::debug!("saved {} watch later entries", file.items.len()),
            Err(error) => log::error!("could not write {}: {error}", self.path.display()),
        }
    }
}

/// One debounce timer per burst of edits, then a single atomic write.
fn schedule_flush() {
    let store = store();
    if store.flush_scheduled.swap(true, Ordering::SeqCst) {
        return;
    }
    crate::app::runtime().spawn(async move {
        loop {
            tokio::time::sleep(FLUSH_DELAY).await;
            if !store.dirty.load(Ordering::Relaxed) {
                break;
            }
            store.flush();
        }
        store.flush_scheduled.store(false, Ordering::SeqCst);
        // An edit that landed after the last check still gets written.
        if store.dirty.load(Ordering::Relaxed) {
            schedule_flush();
        }
    });
}

static STORE: OnceLock<Store> = OnceLock::new();

pub fn store() -> &'static Store {
    STORE.get_or_init(Store::load)
}

impl Store {
    /// Writes immediately. Used on shutdown and by tests.
    pub fn flush_now(&self) {
        self.flush();
    }
}
