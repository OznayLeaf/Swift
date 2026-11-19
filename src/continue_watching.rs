//! Continue Watching: the row right under the featured banner whenever there
//! is something to resume.
//!
//! Built from `progress.json`, tapping a card resumes the exact position, and
//! the row is rebuilt whenever playback ends. The first entry's sources are
//! warmed as soon as the row paints, because that card is the likeliest tap.

use std::sync::{Mutex, OnceLock};

use slint::{ComponentHandle, Image, Model, ModelRc, SharedString, VecModel, Weak};

use crate::storage::progress::{store, Entry};
use crate::{CatalogRow, MainWindow, Poster};

const ROW_LIMIT: usize = 14;
const HEADING: &str = "Continue Watching";

/// How much of a title has to play before it is worth resuming. The player
/// starts persisting at this point, so the row appears for anything that was
/// actually watched — ten seconds used to hide a short look completely (D67).
pub const MIN_RESUME_MS: u64 = 3_000;

fn rows() -> &'static Mutex<Vec<Entry>> {
    static ROWS: OnceLock<Mutex<Vec<Entry>>> = OnceLock::new();
    ROWS.get_or_init(|| Mutex::new(Vec::new()))
}

/// Entries worth showing: past the opening seconds, not yet finished.
fn resumable(entry: &Entry) -> bool {
    entry.position_ms >= MIN_RESUME_MS && entry.fraction() < 0.95 && entry.duration_ms > 0
}

pub fn start(ui: &MainWindow) {
    let weak = ui.as_weak();
    ui.on_home_continue_open(move |index| open(&weak, index.max(0) as usize));
}

pub fn refresh(ui: &Weak<MainWindow>) {
    let all = store().items();
    let entries: Vec<Entry> = all
        .iter()
        .filter(|entry| resumable(entry))
        .take(ROW_LIMIT)
        .cloned()
        .collect();
    log::info!(
        "continue watching: {} of {} entries",
        entries.len(),
        all.len()
    );

    let entries_for_ui = entries.clone();
    let ui_for_ui = ui.clone();
    let _ = ui.upgrade_in_event_loop(move |ui| {
        if let Ok(mut stored) = rows().lock() {
            *stored = entries_for_ui.clone();
        }
        let posters: Vec<Poster> = entries_for_ui
            .iter()
            .map(|entry| Poster {
                id: entry.id as i32,
                kind: entry.kind.code(),
                title: entry.name.as_str().into(),
                meta: meta_line(entry).into(),
                rating: SharedString::new(),
                tag: SharedString::new(),
                // Resume-only row: nothing in it has been finished.
                watched: false,
                poster: Image::default(),
            })
            .collect();
        ui.set_home_continue(CatalogRow {
            heading: HEADING.into(),
            items: ModelRc::new(VecModel::from(posters)),
        });
    });

    // Posters are patched in by id once they decode.
    if let Some(loader) = crate::services::loader() {
        for entry in &entries {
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
                    let row = ui.get_home_continue();
                    let Some(items) = row.items.as_any().downcast_ref::<VecModel<Poster>>() else {
                        return;
                    };
                    for index in 0..items.row_count() {
                        if let Some(mut poster) = items.row_data(index) {
                            if poster.id == id {
                                poster.poster = image.clone();
                                items.set_row_data(index, poster);
                            }
                        }
                    }
                });
            });
        }
    }

    // The likeliest next tap: warm its sources while the user is looking at the
    // row, so resuming starts at once.
    if let Some(first) = entries.first() {
        crate::player::prefetch_entry(first);
    }
}

/// "S1E2 · 41 min left", or just the remaining time for a movie.
fn meta_line(entry: &Entry) -> String {
    let minutes = entry.remaining_ms() / 60_000;
    let remaining = if minutes >= 60 {
        format!("{} h {} min left", minutes / 60, minutes % 60)
    } else {
        format!("{minutes} min left")
    };
    match (entry.season, entry.episode) {
        (Some(season), Some(episode)) => format!("S{season}E{episode} · {remaining}"),
        _ => remaining,
    }
}

fn open(ui: &Weak<MainWindow>, index: usize) {
    let entry = rows()
        .lock()
        .ok()
        .and_then(|rows| rows.get(index).cloned());
    let Some(entry) = entry else { return };
    log::info!(
        "resuming {} at {} ms ({}%)",
        entry.name,
        entry.position_ms,
        (entry.fraction() * 100.0) as u32
    );
    crate::player::open_entry(ui, entry);
}
