//! `watched.json` — what the user has finished.
//!
//! A title is watched once 90% of it has played. For a film that is the film;
//! for a show it is that one episode, so a season can be marked up episode by
//! episode. The store is separate from `progress.json` because the two answer
//! different questions: progress is where to resume, this is what is done.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::{dir, read_json, unix_now, write_json_atomic};
use crate::models::MediaKind;

const VERSION: u32 = 1;
const FILE_NAME: &str = "watched.json";
const FLUSH_DELAY: Duration = Duration::from_millis(400);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Entry {
    pub id: u64,
    pub kind: MediaKind,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub poster_path: Option<String>,
    #[serde(default)]
    pub season: Option<u16>,
    #[serde(default)]
    pub episode: Option<u16>,
    #[serde(default)]
    pub watched_at: i64,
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
            .map(|file| file.items)
            .unwrap_or_default();
        log::info!("watched: {} finished titles", items.len());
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

    /// One exact play: the film, or one episode of a show.
    pub fn contains(
        &self,
        id: u64,
        kind: MediaKind,
        season: Option<u16>,
        episode: Option<u16>,
    ) -> bool {
        self.items
            .lock()
            .map(|items| {
                items.iter().any(|item| {
                    item.id == id
                        && item.kind == kind
                        && item.season == season
                        && item.episode == episode
                })
            })
            .unwrap_or(false)
    }

    /// Any finished episode: what a show's card asks before drawing its eye.
    pub fn has_title(&self, id: u64, kind: MediaKind) -> bool {
        self.items
            .lock()
            .map(|items| items.iter().any(|item| item.id == id && item.kind == kind))
            .unwrap_or(false)
    }

    pub fn mark(&self, entry: Entry) {
        let Ok(mut items) = self.items.lock() else {
            return;
        };
        let key = (entry.id, entry.kind, entry.season, entry.episode);
        if items
            .iter()
            .any(|item| (item.id, item.kind, item.season, item.episode) == key)
        {
            return;
        }
        let mut entry = entry;
        entry.watched_at = unix_now();
        log::info!("marked watched: {}", entry.name);
        items.insert(0, entry);
        drop(items);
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
        if let Err(error) = write_json_atomic(&self.path, &file) {
            log::error!("could not write {}: {error}", self.path.display());
        }
    }

    pub fn flush_now(&self) {
        self.flush();
    }
}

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
        if store.dirty.load(Ordering::Relaxed) {
            schedule_flush();
        }
    });
}

static STORE: OnceLock<Store> = OnceLock::new();

pub fn store() -> &'static Store {
    STORE.get_or_init(Store::load)
}
