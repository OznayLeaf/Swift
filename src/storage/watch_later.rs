//! `watch_later.json` — the saved list (architecture.md §6).
//!
//! Entries cache just enough title data to render the page offline: id, kind,
//! name, year, poster path and rating. Newest additions come first.

use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

use super::list::Store as List;
use super::unix_now;
use crate::models::{MediaKind, Title};

const FILE_NAME: &str = "watch_later.json";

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

pub struct Store {
    list: List<Entry>,
}

impl Store {
    pub fn items(&self) -> Vec<Entry> {
        self.list.items()
    }

    pub fn contains(&self, id: u64, kind: MediaKind) -> bool {
        self.list
            .find(|item| item.id == id && item.kind == kind)
            .is_some()
    }

    /// Adds at the front. Returns false when it was already saved.
    pub fn add(&self, entry: Entry) -> bool {
        self.list.update(move |items| {
            if items
                .iter()
                .any(|item| item.id == entry.id && item.kind == entry.kind)
            {
                return (false, false);
            }
            items.insert(0, entry);
            (true, true)
        })
    }

    /// Removes an entry. True when there was one to remove.
    pub fn remove(&self, id: u64, kind: MediaKind) -> bool {
        self.list.update(|items| {
            let before = items.len();
            items.retain(|item| !(item.id == id && item.kind == kind));
            let removed = items.len() != before;
            (removed, removed)
        })
    }
}

static STORE: OnceLock<Store> = OnceLock::new();

pub fn store() -> &'static Store {
    STORE.get_or_init(|| {
        let store = Store {
            list: List::load(FILE_NAME),
        };
        log::info!("watch later: {} saved titles", store.list.items().len());
        store
    })
}

