//! Continue Watching (§10, §15): the first row under the hero on Movies and TV
//! whenever there is something to resume.
//!
//! The row is built from `progress.json`, tapping a card resumes the exact
//! position in the player (two taps from launch: tab, card), and the rows are
//! rebuilt whenever playback ends.

use std::cell::RefCell;

use slint::{Image, Model, ModelRc, SharedString, VecModel, Weak};

use crate::models::MediaKind;
use crate::storage::progress::{store, Entry};
use crate::{CatalogRow, MainWindow, Poster};

const ROW_LIMIT: usize = 14;

thread_local! {
    /// Poster index → entry, per page, for tap routing.
    static ROWS: RefCell<(Vec<Entry>, Vec<Entry>)> = const { RefCell::new((Vec::new(), Vec::new())) };
}

fn buckets<'a>(rows: &'a (Vec<Entry>, Vec<Entry>), kind: MediaKind) -> &'a Vec<Entry> {
    match kind {
        MediaKind::Movie => &rows.0,
        MediaKind::Tv => &rows.1,
    }
}

/// Entries worth showing: past the opening seconds, not yet finished.
fn resumable(entry: &Entry) -> bool {
    entry.position_ms >= 10_000 && entry.fraction() < 0.95 && entry.duration_ms > 0
}

pub fn refresh(ui: &Weak<MainWindow>) {
    let entries: Vec<Entry> = store()
        .items()
        .into_iter()
        .filter(resumable)
        .take(ROW_LIMIT)
        .collect();
    let movies: Vec<Entry> = entries.iter().filter(|e| e.kind == MediaKind::Movie).cloned().collect();
    let tv: Vec<Entry> = entries.iter().filter(|e| e.kind == MediaKind::Tv).cloned().collect();

    ROWS.with(|rows| *rows.borrow_mut() = (movies.clone(), tv.clone()));

    // `slint::Image` is not `Send`: the plain entries travel and the models are
    // built on the UI thread.
    let movies_for_ui = movies.clone();
    let tv_for_ui = tv.clone();
    let _ = ui.upgrade_in_event_loop(move |ui| {
        let heading = "Continue Watching";
        ui.set_movies_continue_rows(build(heading, posters_of(&movies_for_ui)));
        ui.set_tv_continue_rows(build(heading, posters_of(&tv_for_ui)));
    });

    load_posters(ui, &movies, MediaKind::Movie);
    load_posters(ui, &tv, MediaKind::Tv);

    // The likeliest next tap: warm its sources while the user is looking at the
    // row, so resuming starts at once (D33).
    if let Some(first) = entries.first() {
        crate::player::prefetch_entry(first);
    }
}

fn posters_of(entries: &[Entry]) -> Vec<Poster> {
    entries
        .iter()
        .map(|entry| Poster {
            id: entry.id as i32,
            kind: entry.kind.code(),
            title: entry.name.as_str().into(),
            meta: meta_line(entry).into(),
            poster: Image::default(),
        })
        .collect()
}

// The posters are loaded after the models exist, so they patch by title id.
fn load_posters(ui: &Weak<MainWindow>, entries: &[Entry], kind: MediaKind) {
    let Some(loader) = crate::services::loader() else {
        return;
    };
    for entry in entries {
        let Some(path) = entry.poster_path.clone() else { continue };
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
                let model = match kind {
                    MediaKind::Movie => ui.get_movies_continue_rows(),
                    MediaKind::Tv => ui.get_tv_continue_rows(),
                };
                let Some(row) = model.row_data(0) else { return };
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

fn build(heading: &str, posters: Vec<Poster>) -> ModelRc<CatalogRow> {
    if posters.is_empty() {
        return ModelRc::new(VecModel::from(Vec::<CatalogRow>::new()));
    }
    let row = CatalogRow {
        heading: SharedString::from(heading),
        items: ModelRc::new(VecModel::from(posters)),
    };
    ModelRc::new(VecModel::from(vec![row]))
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
        (Some(season), Some(episode)) => format!("S{season}E{episode} \u{b7} {remaining}"),
        _ => remaining,
    }
}

/// Called when a card in the Continue Watching row is tapped.
pub fn open(ui: &Weak<MainWindow>, kind: MediaKind, card: usize) {
    let entry = ROWS.with(|rows| buckets(&rows.borrow(), kind).get(card).cloned());
    let Some(entry) = entry else { return };
    log::info!(
        "resuming {} at {} ms ({}%)",
        entry.name,
        entry.position_ms,
        (entry.fraction() * 100.0) as u32
    );
    crate::player::open_entry(ui, entry);
}
