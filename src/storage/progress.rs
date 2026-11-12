//! `progress.json` — resume positions and Continue Watching (§10, Phase 5).
//!
//! One entry per title: for TV the latest episode replaces the previous one, so
//! a show appears once in Continue Watching and jumps to the next episode when
//! the current one finishes. Positions are saved at most every five seconds
//! while playing, plus on pause, close and backgrounding.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::{dir, read_json, unix_now, write_json_atomic};
use crate::models::MediaKind;

const VERSION: u32 = 1;
const FILE_NAME: &str = "progress.json";
const FLUSH_DELAY: Duration = Duration::from_millis(400);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Entry {
    pub id: u64,
    pub kind: MediaKind,
    pub name: String,
    #[serde(default)]
    pub poster_path: Option<String>,
    #[serde(default)]
    pub season: Option<u16>,
    #[serde(default)]
    pub episode: Option<u16>,
    #[serde(default)]
    pub episode_name: Option<String>,
    #[serde(default)]
    pub position_ms: u64,
    #[serde(default)]
    pub duration_ms: u64,
    #[serde(default)]
    pub updated_at: i64,
}

impl Entry {
    /// 0.0–1.0, 0 when the duration is unknown.
    pub fn fraction(&self) -> f32 {
        if self.duration_ms == 0 {
            0.0
        } else {
            (self.position_ms as f32 / self.duration_ms as f32).clamp(0.0, 1.0)
        }
    }

    pub fn remaining_ms(&self) -> u64 {
        self.duration_ms.saturating_sub(self.position_ms)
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
            .map(|file| file.items)
            .unwrap_or_default();
        log::info!("progress: {} titles to resume", items.len());
        Self {
            path,
            items: Mutex::new(items),
            dirty: AtomicBool::new(false),
            flush_scheduled: AtomicBool::new(false),
        }
    }

    /// Newest first.
    pub fn items(&self) -> Vec<Entry> {
        let mut items = self.items.lock().map(|i| i.clone()).unwrap_or_default();
        items.sort_by_key(|entry| std::cmp::Reverse(entry.updated_at));
        items
    }

    pub fn get(&self, id: u64, kind: MediaKind) -> Option<Entry> {
        self.items
            .lock()
            .ok()
            .and_then(|items| items.iter().find(|e| e.id == id && e.kind == kind).cloned())
    }

    /// Stores or replaces the entry for a title and moves it to the front.
    pub fn save(&self, entry: Entry) {
        let Ok(mut items) = self.items.lock() else {
            return;
        };
        items.retain(|item| !(item.id == entry.id && item.kind == entry.kind));
        let mut entry = entry;
        entry.updated_at = unix_now();
        items.insert(0, entry);
        drop(items);
        self.dirty.store(true, Ordering::Relaxed);
        schedule_flush();
    }

    pub fn remove(&self, id: u64, kind: MediaKind) {
        let Ok(mut items) = self.items.lock() else {
            return;
        };
        let before = items.len();
        items.retain(|item| !(item.id == id && item.kind == kind));
        let removed = items.len() != before;
        drop(items);
        if removed {
            self.dirty.store(true, Ordering::Relaxed);
            schedule_flush();
        }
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
