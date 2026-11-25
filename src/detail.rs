//! Detail screen (architecture.md §11, Phase 3).
//!
//! One overlay over the tabs. It loads the TMDb detail (with the age
//! certification from the appended release/rating block), the backdrop, the
//! Watch Later state, and — for TV — the episode list of the selected season.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::OnceLock;

use slint::{ComponentHandle, Image, Model, ModelRc, SharedString, VecModel, Weak};

use crate::models::MediaKind;
use crate::tmdb::{self, Detail};
use crate::{DetailData, EpisodeRow, MainWindow, SeasonChip};

/// Mirrors the UI's open state so the Android back handler can answer without
/// touching the event loop.
static OPEN: AtomicBool = AtomicBool::new(false);
/// Bumped on every open and close: a close that finishes after another title
/// was opened must not take the new page down with it.
static EPOCH: AtomicU64 = AtomicU64::new(0);
static UI: OnceLock<Weak<MainWindow>> = OnceLock::new();

#[derive(Default)]
struct State {
    detail: Option<Detail>,
    season: u16,
    /// The loaded season's episodes: (season, episode, title).
    episodes: Vec<(u16, u16, String)>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
}

pub fn is_open() -> bool {
    OPEN.load(Ordering::Relaxed)
}

/// Called from `MainActivity` on the system Back gesture. Returns true when the
/// detail screen consumed it.
pub fn handle_back() -> bool {
    if !is_open() {
        return false;
    }
    if let Some(ui) = UI.get() {
        close(ui);
    }
    true
}

pub fn start(ui: &MainWindow) {
    let _ = UI.set(ui.as_weak());
    let weak = ui.as_weak();

    ui.on_detail_close({
        let weak = weak.clone();
        move || close(&weak)
    });
    ui.on_detail_select_season({
        let weak = weak.clone();
        move |index| select_season(&weak, index)
    });
    ui.on_detail_toggle_saved({
        let weak = weak.clone();
        move || toggle_saved(&weak)
    });
    ui.on_detail_watch({
        let weak = weak.clone();
        move || watch(&weak, None)
    });
    ui.on_detail_episode_click({
        let weak = weak.clone();
        move |index| watch(&weak, Some(index as usize))
    });
}

fn set_toast(ui: &Weak<MainWindow>, message: &str) {
    let message: SharedString = message.into();
    let _ = ui.upgrade_in_event_loop(move |ui| {
        // Clear first: Slint runs `changed toast` only when the value differs,
        // so the same message twice would not restart its three-second life.
        ui.set_detail_toast(SharedString::new());
        ui.set_detail_toast(message);
    });
}

pub fn open(ui: &Weak<MainWindow>, id: u64, kind: MediaKind) {
    let Some(client) = crate::services::client() else {
        return;
    };

    OPEN.store(true, Ordering::Relaxed);
    let epoch = EPOCH.fetch_add(1, Ordering::Relaxed) + 1;
    STATE.with(|state| *state.borrow_mut() = State::default());

    // Warm the engine immediately, in parallel with the TMDb detail request:
    // the scrape is the slow half, and the user is reading the page while it
    // runs. Waiting for the detail response first cost that overlap.
    match kind {
        MediaKind::Movie => crate::player::prefetch(crate::player::Request::Movie { id }),
        MediaKind::Tv => crate::player::prefetch(crate::player::Request::Episode {
            id,
            season: 1,
            episode: 1,
        }),
    }

    // A show opens on its episode list; a film has only About.
    let start_tab = if kind == MediaKind::Tv { 1 } else { 0 };
    let weak = ui.clone();
    let _ = ui.upgrade_in_event_loop(move |ui| {
        ui.set_detail_open(true);
        ui.set_detail_start_tab(start_tab);
        ui.set_detail_loading(true);
        ui.set_detail_error(SharedString::new());
        ui.set_detail_seasons(ModelRc::new(VecModel::from(Vec::<SeasonChip>::new())));
        ui.set_detail_episodes(ModelRc::new(VecModel::from(Vec::<EpisodeRow>::new())));
        ui.set_detail_saved(false);
        ui.set_detail_toast(SharedString::new());
        ui.set_detail(DetailData {
            id: id as i32,
            kind: kind.code(),
            ..Default::default()
        });
    });

    crate::app::runtime().spawn(async move {
        match client.detail(id, kind).await {
            Ok(detail) => {
                let _ = weak.upgrade_in_event_loop(move |ui| {
                    // Another title (or a close) happened while this request was
                    // in flight: its page owns the screen now.
                    if EPOCH.load(Ordering::Relaxed) != epoch {
                        return;
                    }
                    apply_detail(&ui, detail, epoch);
                });
            }
            Err(error) => {
                log::warn!("detail {id} failed: {error}");
                let message: SharedString = error.user_message().into();
                let _ = weak.upgrade_in_event_loop(move |ui| {
                    if EPOCH.load(Ordering::Relaxed) != epoch {
                        return;
                    }
                    ui.set_detail_loading(false);
                    ui.set_detail_error(message);
                });
            }
        }
    });
}

fn apply_detail(ui: &MainWindow, detail: Detail, epoch: u64) {
    let saved = crate::storage::watch_later::store().contains(detail.id, detail.kind);
    let seasons: Vec<SeasonChip> = detail
        .seasons
        .iter()
        .map(|season| SeasonChip {
            number: season.number as i32,
            label: if season.name.is_empty() || season.name == format!("Season {}", season.number) {
                format!("Season {}", season.number).into()
            } else {
                season.name.as_str().into()
            },
        })
        .collect();
    let first_season = detail.seasons.first().map(|season| season.number).unwrap_or(1);

    ui.set_detail(detail_data(&detail, Image::default()));
    ui.set_detail_saved(saved);
    ui.set_detail_season(first_season as i32);
    ui.set_detail_seasons(ModelRc::new(VecModel::from(seasons)));
    ui.set_detail_episodes(ModelRc::new(VecModel::from(Vec::<EpisodeRow>::new())));
    ui.set_detail_loading(false);
    ui.set_detail_error(SharedString::new());

    let kind = detail.kind;
    STATE.with(|state| {
        let mut state = state.borrow_mut();
        state.detail = Some(detail.clone());
        state.season = first_season;
    });

    // The header shows the backdrop when TMDb has one; without artwork the
    // gradient alone is painted (D63).
    if let Some(path) = detail.backdrop_path.clone() {
        load_backdrop(ui, path, detail.id, epoch);
    }
    if kind == MediaKind::Tv {
        load_season(ui, first_season, epoch);
    } else {
        // Warm the engine while the detail screen is on screen, so tapping
        // Watch returns from the engine's cache instead of scraping again.
        crate::player::prefetch(crate::player::Request::Movie { id: detail.id });
    }
}

fn detail_data(detail: &Detail, backdrop: Image) -> DetailData {
    let mut meta: Vec<String> = Vec::new();
    if let Some(year) = detail.year {
        meta.push(year.to_string());
    }
    if detail.rating > 0.0 {
        meta.push(format!("{:.1}", detail.rating));
    }
    if let Some(runtime) = detail.runtime_min {
        meta.push(format_duration(runtime));
    }

    DetailData {
        id: detail.id as i32,
        kind: detail.kind.code(),
        title: detail.name.as_str().into(),
        meta: meta.join(" \u{b7} ").into(),
        released: format_date(detail.release_date.as_deref()).into(),
        certification: detail.certification.clone().unwrap_or_default().into(),
        overview: detail.overview.as_str().into(),
        genres: detail.genre_line().into(),
        backdrop,
        rating: if detail.rating > 0.0 {
            format!("{:.1}", detail.rating).into()
        } else {
            SharedString::new()
        },
    }
}

/// `2026-07-31` → `31 Jul 2026`. Anything unparseable is an empty string, so
/// the page shows a dash instead of a mangled date.
fn format_date(date: Option<&str>) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let Some(date) = date else {
        return String::new();
    };
    let mut parts = date.split('-');
    let (Some(year), Some(month), Some(day)) = (parts.next(), parts.next(), parts.next()) else {
        return String::new();
    };
    let (Ok(month), Ok(day)) = (month.parse::<usize>(), day.parse::<u32>()) else {
        return String::new();
    };
    let Some(name) = MONTHS.get(month.saturating_sub(1)) else {
        return String::new();
    };
    format!("{day} {name} {year}")
}

fn format_duration(minutes: u32) -> String {
    let hours = minutes / 60;
    let rest = minutes % 60;
    if hours == 0 {
        format!("{rest} min")
    } else if rest == 0 {
        format!("{hours} h")
    } else {
        format!("{hours} h {rest} min")
    }
}

/// Loads the backdrop that fills the top of the page.
fn load_backdrop(ui: &MainWindow, path: String, id: u64, epoch: u64) {
    let Some(loader) = crate::services::loader() else {
        return;
    };
    let weak = ui.as_weak();
    let url = tmdb::image_url(tmdb::BACKDROP_SIZE, &path);
    crate::app::runtime().spawn(async move {
        match loader.load(&url, tmdb::BACKDROP_TARGET_WIDTH).await {
            Ok(decoded) => {
                let _ = weak.upgrade_in_event_loop(move |ui| {
                    if EPOCH.load(Ordering::Relaxed) != epoch {
                        return;
                    }
                    // A `slint::Image` is not `Send`, so it is converted here,
                    // on the UI thread, after the await.
                    let image = decoded.to_slint_image();
                    STATE.with(|state| {
                        let state = state.borrow();
                        let Some(detail) = state.detail.as_ref() else {
                            return;
                        };
                        // The overlay may already show another title: never paint
                        // this artwork onto it.
                        if detail.id != id {
                            return;
                        }
                        ui.set_detail(detail_data(detail, image));
                    });
                });
            }
            Err(error) => log::debug!("detail backdrop failed: {error}"),
        }
    });
}

/// `number` is the season the chip showed, not its position in the row: the
/// chips are not guaranteed to start at 1 (specials come first), and reading it
/// as an index opened the season after the one tapped (D61).
fn select_season(ui: &Weak<MainWindow>, number: i32) {
    let season = STATE.with(|state| {
        let state = state.borrow();
        state.detail.as_ref().and_then(|detail| {
            detail
                .seasons
                .iter()
                .find(|season| season.number as i32 == number)
                .map(|season| season.number)
        })
    });
    let Some(season) = season else { return };
    STATE.with(|state| state.borrow_mut().season = season);

    let _ = ui.upgrade_in_event_loop(move |ui| {
        ui.set_detail_season(season as i32);
        ui.set_detail_episodes(ModelRc::new(VecModel::from(Vec::<EpisodeRow>::new())));
    });
    if let Some(ui) = ui.upgrade() {
        load_season(&ui, season, EPOCH.load(Ordering::Relaxed));
    }
}

fn load_season(ui: &MainWindow, season: u16, epoch: u64) {
    let (Some(client), Some(loader)) = (crate::services::client(), crate::services::loader()) else {
        return;
    };
    let Some(tv_id) = STATE.with(|state| state.borrow().detail.as_ref().map(|detail| detail.id))
    else {
        return;
    };

    let weak = ui.as_weak();
    crate::app::runtime().spawn(async move {
        match client.season(tv_id, season).await {
            Ok(episodes) => {
                // Keyed by episode number, not row index: the season can
                // change while these stills are in flight.
                let posters: Vec<(u16, String)> = episodes
                    .iter()
                    .filter_map(|episode| {
                        episode
                            .still_path
                            .clone()
                            .map(|path| (episode.number, path))
                    })
                    .collect();

                // `EpisodeRow` holds an image, which is not `Send`: build the
                // rows inside the event loop from plain episode data.
                if let Some(first) = episodes.first() {
                    crate::player::prefetch(crate::player::Request::Episode {
                        id: tv_id,
                        season,
                        episode: first.number,
                    });
                }

                let _ = weak.upgrade_in_event_loop(move |ui| {
                    if EPOCH.load(Ordering::Relaxed) != epoch {
                        return;
                    }
                    // Another season may have been picked while this request was
                    // in flight. Applying it anyway would show one season's
                    // episodes under another season's chip, and Watch would
                    // then play the wrong episode.
                    let current = STATE.with(|state| state.borrow().season);
                    if current != season {
                        return;
                    }
                    // STATE is thread-local: it must be written here, on the
                    // event loop thread, not on the resolving worker.
                    let entries: Vec<(u16, u16, String)> = episodes
                        .iter()
                        .map(|episode| (season, episode.number, episode.name.clone()))
                        .collect();
                    STATE.with(|state| state.borrow_mut().episodes = entries);

                    let watched = crate::storage::watched::store();
                    let rows: Vec<EpisodeRow> = episodes
                        .iter()
                        .map(|episode| EpisodeRow {
                            number: episode.number as i32,
                            title: episode_title(episode.number, &episode.name).into(),
                            meta: episode_meta(episode).into(),
                            still: Image::default(),
                            watched: watched.contains(
                                tv_id,
                                MediaKind::Tv,
                                Some(season),
                                Some(episode.number),
                            ),
                        })
                        .collect();
                    ui.set_detail_episodes(ModelRc::new(VecModel::from(rows)));
                });

                for (number, path) in posters {
                    let url = tmdb::image_url("w300", &path);
                    let weak = weak.clone();
                    let loader = loader.clone();
                    crate::app::runtime().spawn(async move {
                        let Ok(decoded) = loader.load(&url, 300).await else {
                            return;
                        };
                        let _ = weak.upgrade_in_event_loop(move |ui| {
                            if EPOCH.load(Ordering::Relaxed) != epoch {
                                return;
                            }
                            // Episode numbers repeat across seasons, so a still
                            // for the season that is no longer on screen would
                            // otherwise land on the new season's row with the
                            // same number.
                            if STATE.with(|state| state.borrow().season) != season {
                                return;
                            }
                            let image = decoded.to_slint_image();
                            let model = ui.get_detail_episodes();
                            // A different season may be on screen by now, so
                            // patch the row that is still this episode instead
                            // of whichever row happens to sit at the old index.
                            if let Some(model) =
                                model.as_any().downcast_ref::<VecModel<EpisodeRow>>()
                            {
                                for index in 0..model.row_count() {
                                    let Some(mut row) = model.row_data(index) else {
                                        continue;
                                    };
                                    if row.number == number as i32 {
                                        row.still = image;
                                        model.set_row_data(index, row);
                                        break;
                                    }
                                }
                            }
                        });
                    });
                }
            }
            Err(error) => log::warn!("season {season} failed: {error}"),
        }
    });
}

/// Watch button (`index` = None) or a tapped episode row (`index` = Some).
/// For TV the button plays the first episode of the season on screen.
fn watch(ui: &Weak<MainWindow>, index: Option<usize>) {
    let (detail, episodes) = STATE.with(|state| {
        let state = state.borrow();
        (state.detail.clone(), state.episodes.clone())
    });
    let Some(detail) = detail else { return };
    log::info!(
        "watch tapped: index={index:?}, {} episodes loaded, kind={:?}",
        episodes.len(),
        detail.kind
    );

    if detail.kind == MediaKind::Movie {
        // Resume where this movie was left, if it was started.
        if let Some(entry) = crate::storage::progress::store().get(detail.id, detail.kind) {
            if entry.fraction() > 0.0 && entry.fraction() < 0.95 {
                crate::player::open_entry(ui, entry);
                return;
            }
        }
        crate::player::open_movie(
            ui,
            detail.id,
            &detail.name,
            detail.poster_path.clone(),
        );
        return;
    }

    let position = index.unwrap_or(0);
    let Some((season, episode, _)) = episodes.get(position).cloned() else {
        set_toast(ui, "This season has no episodes yet");
        return;
    };
    // Resume this exact episode when it was left part-way through. The store
    // keeps one entry per show (the latest episode), so it only applies when
    // the season and episode match the row that was tapped.
    if let Some(entry) = crate::storage::progress::store().get(detail.id, MediaKind::Tv) {
        if entry.season == Some(season)
            && entry.episode == Some(episode)
            && entry.fraction() > 0.0
            && entry.fraction() < 0.95
        {
            log::info!(
                "resuming S{season}E{episode} at {} ms",
                entry.position_ms
            );
            crate::player::open_entry(ui, entry);
            return;
        }
    }
    let Some(target) = episode_target(&detail, &episodes, position) else {
        set_toast(ui, "This season has no episodes yet");
        return;
    };
    crate::player::open_target(ui, target, 0);
}

/// The player's target for one episode, with the rest of the season chained
/// behind it. The player only knows the single target it was handed, so a
/// one-hop chain left every episode after the first hand-off without a Next
/// button: advancing once consumed the only "next" there was.
fn episode_target(
    detail: &Detail,
    episodes: &[(u16, u16, String)],
    position: usize,
) -> Option<crate::player::Target> {
    let (season, episode, name) = episodes.get(position)?.clone();
    let mut target = crate::player::Target::episode(
        detail.id,
        &detail.name,
        detail.poster_path.clone(),
        season,
        episode,
        &name,
    );
    target.next = episode_target(detail, episodes, position + 1).map(Box::new);
    Some(target)
}

/// "Pilot (1)": the row shows the episode's name with its number, because TMDb
/// names alone ("Pilot", "Chapter One") repeat across a show and give no clue
/// where in the season the row sits. A nameless episode still gets a label.
fn episode_title(number: u16, name: &str) -> String {
    let name = name.trim();
    if name.is_empty() {
        format!("Episode {number}")
    } else {
        format!("{name} ({number})")
    }
}

fn episode_meta(episode: &tmdb::Episode) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(runtime) = episode.runtime {
        parts.push(format!("{runtime} min"));
    }
    if let Some(date) = episode.air_date.as_deref() {
        parts.push(date.to_string());
    }
    parts.join(" \u{b7} ")
}

fn close(ui: &Weak<MainWindow>) {
    OPEN.store(false, Ordering::Relaxed);
    let epoch = EPOCH.fetch_add(1, Ordering::Relaxed) + 1;
    // The page fades and lifts away first, then it is taken down, so Back does
    // not cut the screen off mid-frame. The delay matches the page's own fade.
    let weak = ui.clone();
    let _ = ui.upgrade_in_event_loop(|ui| ui.set_detail_closing(true));
    crate::app::runtime().spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(180)).await;
        let _ = weak.upgrade_in_event_loop(move |ui| {
            // Another title was opened while this one was animating out; that
            // page owns the state now.
            if EPOCH.load(Ordering::Relaxed) != epoch {
                return;
            }
            STATE.with(|state| *state.borrow_mut() = State::default());
            ui.set_detail_closing(false);
            ui.set_detail_open(false);
            ui.set_detail_toast(SharedString::new());
        });
    });
}

fn toggle_saved(ui: &Weak<MainWindow>) {
    let detail = STATE.with(|state| state.borrow().detail.clone());
    let Some(detail) = detail else { return };

    let title = detail.to_title();
    let saved = crate::library::toggle(ui, &title);
    let message: SharedString = if saved {
        "Saved to Watch Later".into()
    } else {
        "Removed from Watch Later".into()
    };
    let _ = ui.upgrade_in_event_loop(move |ui| {
        ui.set_detail_saved(saved);
        // Same reason as `set_toast`: clear, then set, so the toast restarts.
        ui.set_detail_toast(SharedString::new());
        ui.set_detail_toast(message);
    });
}

/// Called by `MainActivity` for the system Back gesture. Returns 1 when the
/// detail screen consumed the event, 0 when the activity should handle it.
#[no_mangle]
pub extern "system" fn Java_cc_swift_MainActivity_nativeHandleBack(
    _env: jni::JNIEnv,
    _this: jni::objects::JObject,
) -> jni::sys::jboolean {
    // Hardware Back reaches both `onKeyUp` and `onBackPressed` on some API
    // levels; one press must only close one screen.
    static LAST_BACK: std::sync::Mutex<Option<std::time::Instant>> =
        std::sync::Mutex::new(None);
    {
        let mut last = LAST_BACK.lock().unwrap_or_else(|poison| poison.into_inner());
        if let Some(at) = *last {
            if at.elapsed() < std::time::Duration::from_millis(350) {
                return 1;
            }
        }
        *last = Some(std::time::Instant::now());
    }

    // The player sits above the detail screen, so it gets Back first.
    if crate::player::handle_back() || handle_back() {
        1
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::episode_title;

    #[test]
    fn episode_rows_show_the_number_after_the_name() {
        assert_eq!(episode_title(1, "Pilot"), "Pilot (1)");
        assert_eq!(episode_title(12, "  Chapter One "), "Chapter One (12)");
        // TMDb sometimes ships an episode with no name at all.
        assert_eq!(episode_title(4, ""), "Episode 4");
        assert_eq!(episode_title(4, "   "), "Episode 4");
    }
}
