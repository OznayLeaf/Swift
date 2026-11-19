//! `progress.json` — resume positions and Continue Watching (§10, Phase 5).
//!
//! One entry per title: for TV the latest episode replaces the previous one, so
//! a show appears once in Continue Watching and jumps to the next episode when
//! the current one finishes. Positions are saved at most every five seconds
//! while playing, plus on pause, close and backgrounding.

use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

use super::list::Store as List;
use super::unix_now;
use crate::models::MediaKind;

const FILE_NAME: &str = "progress.json";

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

pub struct Store {
    list: List<Entry>,
}

impl Store {
    /// Newest first.
    pub fn items(&self) -> Vec<Entry> {
        let mut items = self.list.items();
        items.sort_by_key(|entry| std::cmp::Reverse(entry.updated_at));
        items
    }

    pub fn get(&self, id: u64, kind: MediaKind) -> Option<Entry> {
        self.list.find(|entry| entry.id == id && entry.kind == kind)
    }

    /// Stores or replaces the entry for a title and moves it to the front.
    pub fn save(&self, entry: Entry) {
        self.list.update(move |items| {
            items.retain(|item| !(item.id == entry.id && item.kind == entry.kind));
            let mut entry = entry;
            entry.updated_at = unix_now();
            items.insert(0, entry);
            ((), true)
        });
    }

    pub fn remove(&self, id: u64, kind: MediaKind) {
        self.list.update(|items| {
            let before = items.len();
            items.retain(|item| !(item.id == id && item.kind == kind));
            let removed = items.len() != before;
            ((), removed)
        });
    }
}

static STORE: OnceLock<Store> = OnceLock::new();

pub fn store() -> &'static Store {
    STORE.get_or_init(|| {
        let store = Store {
            list: List::load(FILE_NAME),
        };
        log::info!("progress: {} titles to resume", store.list.items().len());
        store
    })
}
