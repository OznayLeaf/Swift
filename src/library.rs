//! Watch Later (architecture.md §6, §11): the page model, add/remove with
//! Undo, and the bridge the detail screen uses to toggle a title.

use std::cell::RefCell;

use slint::{ComponentHandle, Image, Model, ModelRc, SharedString, VecModel, Weak};

use crate::models::{MediaKind, Title};
use crate::storage::watch_later::{Entry, store};
use crate::{MainWindow, Poster};

/// Posters per row in the Watch Later grid (§11 poster grid).
const COLUMNS: i32 = 3;

thread_local! {
    /// Order of the grid, so a tap can be mapped back to an entry.
    static ORDER: RefCell<Vec<(u64, MediaKind)>> = const { RefCell::new(Vec::new()) };
    /// The most recent removal, kept for Undo.
    static LAST_REMOVED: RefCell<Option<(usize, Entry)>> = const { RefCell::new(None) };
}

pub fn start(ui: &MainWindow) {
    let weak = ui.as_weak();
    ui.on_watch_later_open({
        let weak = weak.clone();
        move |row, col| {
            let index = (row.max(0) * COLUMNS + col.max(0)) as usize;
            let target = ORDER.with(|order| order.borrow().get(index).copied());
            if let Some((id, kind)) = target {
                crate::detail::open(&weak, id, kind);
            }
        }
    });
    ui.on_watch_later_remove(move |id, kind| remove(&weak, id as u64, MediaKind::from_code(kind)));

    let weak = ui.as_weak();
    ui.on_watch_later_undo(move || undo(&weak));

    refresh(&ui.as_weak());
}

/// Rebuilds the grid from the store. Called at start and after every change.
pub fn refresh(ui: &Weak<MainWindow>) {
    let entries = store().items();
    ORDER.with(|order| {
        *order.borrow_mut() = entries
            .iter()
            .map(|entry| (entry.id, entry.kind))
            .collect();
    });

    // Slint models are not `Send`, so the plain entries travel and the models
    // are built on the UI thread.
    let _ = ui.upgrade_in_event_loop(move |ui| {
        let posters: Vec<Poster> = entries
            .iter()
            .map(|entry| Poster {
                id: entry.id as i32,
                kind: entry.kind.code(),
                title: entry.name.as_str().into(),
                meta: entry.to_title().meta_line().into(),
                poster: Image::default(),
            })
            .collect();

        // A grid: the page renders `[[Poster]]`, three per row.
        let rows: Vec<ModelRc<Poster>> = posters
            .chunks(COLUMNS as usize)
            .map(|chunk| ModelRc::new(VecModel::from(chunk.to_vec())))
            .collect();
        ui.set_watch_later_rows(ModelRc::new(VecModel::from(rows)));
        ui.set_watch_later_empty(entries.is_empty());
        load_posters(&ui.as_weak(), &entries);
    });
}

fn load_posters(ui: &Weak<MainWindow>, entries: &[Entry]) {
    let Some(loader) = crate::services::loader() else {
        return;
    };
    for (index, entry) in entries.iter().enumerate() {
        let Some(path) = entry.poster_path.clone() else {
            continue;
        };
        let url = crate::tmdb::image_url(crate::tmdb::POSTER_SIZE, &path);
        let weak = ui.clone();
        let loader = loader.clone();
        let id = entry.id as i32;
        crate::app::runtime().spawn(async move {
            let Ok(decoded) = loader.load(&url, crate::tmdb::POSTER_TARGET_WIDTH).await else {
                return;
            };
            let _ = weak.upgrade_in_event_loop(move |ui| {
                let image = decoded.to_slint_image();
                let rows = ui.get_watch_later_rows();
                let Some(outer) = rows.as_any().downcast_ref::<VecModel<ModelRc<Poster>>>() else {
                    return;
                };
                let (row, col) = (index / COLUMNS as usize, index % COLUMNS as usize);
                let Some(cells) = outer.row_data(row) else { return };
                let Some(model) = cells.as_any().downcast_ref::<VecModel<Poster>>() else {
                    return;
                };
                if let Some(mut poster) = model.row_data(col) {
                    // The list may have changed while the image was loading.
                    if poster.id == id {
                        poster.poster = image;
                        model.set_row_data(col, poster);
                    }
                }
            });
        });
    }
}

/// Adds or removes a title. Returns whether it is saved afterwards.
pub fn toggle(ui: &Weak<MainWindow>, title: &Title) -> bool {
    let store = store();
    let saved = if store.contains(title.id, title.kind) {
        store.remove(title.id, title.kind);
        false
    } else {
        store.add(Entry::from_title(title));
        true
    };
    refresh(ui);
    saved
}

fn remove(ui: &Weak<MainWindow>, id: u64, kind: MediaKind) {
    let removed = store().remove(id, kind);
    let Some((index, entry)) = removed else {
        log::warn!("watch later remove: {id} not found");
        return;
    };
    log::info!("removed {} from watch later", entry.name);
    let label: SharedString = format!("Removed \u{201c}{}\u{201d}", entry.name).into();
    LAST_REMOVED.with(|last| *last.borrow_mut() = Some((index, entry)));

    refresh(ui);
    let weak = ui.clone();
    let _ = ui.upgrade_in_event_loop(move |ui| {
        ui.set_watch_later_undo_label(label);
        ui.set_watch_later_undo_visible(true);
        let _ = weak;
    });
}

fn undo(ui: &Weak<MainWindow>) {
    let previous = LAST_REMOVED.with(|last| last.borrow_mut().take());
    let Some((index, entry)) = previous else {
        log::info!("undo tapped with nothing to restore");
        return;
    };
    log::info!("restoring {} at {index}", entry.name);
    store().restore(index, entry);
    refresh(ui);
    let _ = ui.upgrade_in_event_loop(|ui| {
        ui.set_watch_later_undo_visible(false);
    });
}

/// Hides the Undo toast once its timer expires.
pub fn dismiss_undo(ui: &Weak<MainWindow>) {
    let _ = ui.upgrade_in_event_loop(|ui| {
        ui.set_watch_later_undo_visible(false);
    });
}
