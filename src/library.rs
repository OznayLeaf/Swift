//! Watch Later: the saved shelf on Home, plus the toggle the detail screen
//! uses.
//!
//! The shelf model itself lives in `home.rs`, so saving a title and finishing
//! one playback both end in the same place.

use slint::{ComponentHandle, Weak};

use crate::models::Title;
use crate::storage::watch_later::{Entry, store};
use crate::MainWindow;

pub fn start(ui: &MainWindow) {
    crate::home::refresh_saved(&ui.as_weak());
}

/// Adds the entry to (or removes it from) the saved shelf.
pub fn toggle(ui: &Weak<MainWindow>, title: &Title) -> bool {
    let store = store();
    let saved = if store.contains(title.id, title.kind) {
        store.remove(title.id, title.kind);
        log::info!("removed {} from saved titles", title.name);
        false
    } else {
        store.add(Entry::from_title(title));
        log::info!("saved {}", title.name);
        true
    };
    crate::home::refresh_saved(ui);
    saved
}
