//! `watched.json` — what the user has finished.
//!
//! A title is watched once 90% of it has played. For a film that is the film;
//! for a show it is that one episode, so a season can be marked up episode by
//! episode. The store is separate from `progress.json` because the two answer
//! different questions: progress is where to resume, this is what is done.

use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

use super::list::Store as List;
use super::unix_now;
use crate::models::MediaKind;

const FILE_NAME: &str = "watched.json";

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

pub struct Store {
    list: List<Entry>,
}

impl Store {
    /// One exact play: the film, or one episode of a show.
    pub fn contains(
        &self,
        id: u64,
        kind: MediaKind,
        season: Option<u16>,
        episode: Option<u16>,
    ) -> bool {
        self.list
            .find(|item| {
                item.id == id
                    && item.kind == kind
                    && item.season == season
                    && item.episode == episode
            })
            .is_some()
    }

    /// Any finished episode: what a show's card asks before drawing its eye.
    pub fn has_title(&self, id: u64, kind: MediaKind) -> bool {
        self.list
            .find(|item| item.id == id && item.kind == kind)
            .is_some()
    }

    pub fn mark(&self, entry: Entry) {
        self.list.update(move |items| {
            let key = (entry.id, entry.kind, entry.season, entry.episode);
            if items
                .iter()
                .any(|item| (item.id, item.kind, item.season, item.episode) == key)
            {
                return ((), false);
            }
            let mut entry = entry;
            entry.watched_at = unix_now();
            log::info!("marked watched: {}", entry.name);
            items.insert(0, entry);
            ((), true)
        });
    }
}

static STORE: OnceLock<Store> = OnceLock::new();

pub fn store() -> &'static Store {
    STORE.get_or_init(|| {
        let store = Store {
            list: List::load(FILE_NAME),
        };
        log::info!("watched: {} finished titles", store.list.items().len());
        store
    })
}
