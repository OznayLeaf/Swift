//! The Home page: the featured carousel and the suggestion shelves.
//!
//! Continue Watching owns its own row (`continue_watching.rs`) and the saved
//! titles come straight from the Watch Later store, so this module only has to
//! fetch the featured slides and the two suggestion shelves. TMDb's disk cache
//! answers instantly on a warm start, so the page paints before the network is
//! touched.
//!
//! Row taps are routed by heading, not index: rows appear as their answers land
//! and an index would then point at a different shelf.
//!
//! Slint models are not `Send`, so they live in a thread-local that is only
//! ever touched from closures running on the UI thread; plain `Title`s travel
//! between the network tasks and the UI.

use std::cell::RefCell;
use std::sync::Arc;

use slint::{ComponentHandle, Image, Model, ModelRc, SharedString, VecModel, Weak};
use tokio::sync::Semaphore;

use crate::cards;
use crate::models::{MediaKind, Title};
use crate::tmdb::{self, ListRequest};
use crate::{CatalogRow, HeroData, MainWindow, Poster};

const ROW_LIMIT: usize = 14;
const HERO_COUNT: usize = 5;
const POSTER_CONCURRENCY: usize = 8;
/// Width of the blurred app backdrop. Small enough that the box blur is free.
const BACKDROP_BLUR_WIDTH: u32 = 96;

const SAVED_HEADING: &str = "Your Saved";
const MOVIES_HEADING: &str = "Suggested Movies";
const TV_HEADING: &str = "Suggested TV Shows";

struct RowData {
    heading: &'static str,
    titles: Vec<Title>,
    items: ModelRc<Poster>,
}

impl RowData {
    fn fill(&mut self, titles: Vec<Title>) {
        let titles: Vec<Title> = titles.into_iter().take(ROW_LIMIT).collect();
        let items: Vec<Poster> = titles.iter().map(cards::shelf_poster).collect();
        self.titles = titles;
        self.items = ModelRc::new(VecModel::from(items));
    }
}

/// Certification ceiling applied to the featured banners. TMDb filters it
/// server-side, so paging stays consistent.
pub fn certificate_params(kind: MediaKind) -> Vec<(String, String)> {
    let ceiling = match kind {
        MediaKind::Movie => "PG-13",
        MediaKind::Tv => "TV-14",
    };
    vec![
        ("certification_country".to_string(), "US".to_string()),
        ("certification.lte".to_string(), ceiling.to_string()),
    ]
}

/// A discover request. The mature filter is not a TMDb parameter any more: it
/// reads IMDb's parents guide per title (`mature::filter`), which no list
/// endpoint can pre-apply.
pub fn discover_request(kind: MediaKind, params: Vec<(String, String)>) -> ListRequest {
    ListRequest {
        kind,
        path: match kind {
            MediaKind::Movie => "discover/movie".to_string(),
            MediaKind::Tv => "discover/tv".to_string(),
        },
        params,
    }
}

thread_local! {
    static HERO: RefCell<Vec<Title>> = const { RefCell::new(Vec::new()) };
    static ROWS: RefCell<Vec<RowData>> = RefCell::new(vec![
        RowData { heading: MOVIES_HEADING, titles: Vec::new(), items: ModelRc::new(VecModel::from(Vec::<Poster>::new())) },
        RowData { heading: TV_HEADING, titles: Vec::new(), items: ModelRc::new(VecModel::from(Vec::<Poster>::new())) },
        RowData { heading: SAVED_HEADING, titles: Vec::new(), items: ModelRc::new(VecModel::from(Vec::<Poster>::new())) },
    ]);
}

pub fn start(ui: &MainWindow) {
    crate::services::init();

    let weak = ui.as_weak();
    ui.on_home_retry({
        let weak = weak.clone();
        move || {
            log::info!("home retry requested");
            reload(&weak);
        }
    });

    let weak_for_open = weak.clone();
    ui.on_home_open(move |heading, card| {
        let target = ROWS.with(|rows| {
            let rows = rows.borrow();
            let row = rows.iter().find(|row| row.heading == heading.as_str())?;
            let title = row.titles.get(card as usize)?;
            Some((title.id, title.kind))
        });
        if let Some((id, kind)) = target {
            crate::detail::open(&weak_for_open, id, kind);
        }
    });

    let weak_for_hero = weak.clone();
    ui.on_home_hero_watch(move || {
        let index = weak_for_hero
            .upgrade()
            .map(|ui| ui.get_home_hero_index().max(0) as usize)
            .unwrap_or(0);
        let target = HERO.with(|hero| {
            let hero = hero.borrow();
            hero.get(index)
                .map(|title| (title.id, title.name.clone(), title.poster_path.clone()))
        });
        if let Some((id, name, poster)) = target {
            crate::player::open_movie(&weak_for_hero, id, &name, poster);
        }
    });

    let weak_for_hero_open = weak.clone();
    ui.on_home_hero_open(move || {
        let index = weak_for_hero_open
            .upgrade()
            .map(|ui| ui.get_home_hero_index().max(0) as usize)
            .unwrap_or(0);
        let target = HERO.with(|hero| {
            let hero = hero.borrow();
            hero.get(index).map(|title| (title.id, title.kind))
        });
        if let Some((id, kind)) = target {
            crate::detail::open(&weak_for_hero_open, id, kind);
        }
    });

    // The banner rotates on its own (and the backdrops land later), so the app
    // backdrop follows whichever slide Home is actually showing.
    let weak_for_backdrop = weak.clone();
    ui.on_hero_changed(move |_index| {
        if let Some(ui) = weak_for_backdrop.upgrade() {
            publish_backdrop(&ui);
        }
    });

    let weak_for_search = weak.clone();
    ui.on_home_search(move || {
        let _ = weak_for_search.upgrade_in_event_loop(|ui| {
            ui.set_current_tab(1);
        });
    });

    refresh_saved(&weak);
    load(weak);
}

/// Rebuilds the saved shelf from the store.
pub fn refresh_saved(ui: &Weak<MainWindow>) {
    let entries = crate::storage::watch_later::store().items();

    let entries_for_ui = entries.clone();
    let ui_for_ui = ui.clone();
    let _ = ui.upgrade_in_event_loop(move |ui| {
        let titles: Vec<Title> = entries_for_ui.iter().map(|entry| entry.to_title()).collect();
        ROWS.with(|rows| {
            if let Some(row) = rows.borrow_mut().iter_mut().find(|row| row.heading == SAVED_HEADING) {
                row.fill(titles);
            }
        });
        publish(&ui);
    });

    let Some(loader) = crate::services::loader() else {
        return;
    };
    for entry in entries {
        let Some(path) = entry.poster_path.clone() else {
            continue;
        };
        let url = tmdb::image_url(tmdb::POSTER_SIZE, &path);
        let weak = ui.clone();
        let loader = loader.clone();
        let id = entry.id as i32;
        crate::app::runtime().spawn(async move {
            let Ok(decoded) = loader.load(&url, tmdb::POSTER_TARGET_WIDTH).await else {
                return;
            };
            let _ = weak.upgrade_in_event_loop(move |ui| {
                let image = decoded.to_slint_image();
                patch_poster(&ui, SAVED_HEADING, id, image);
            });
        });
    }
}

/// Sets the window backdrop from the featured slide Home is showing. A no-op
/// while that slide has no blurred artwork yet. UI thread only.
pub fn publish_backdrop(ui: &MainWindow) {
    let hero = ui.get_home_hero();
    let count = hero.row_count();
    if count == 0 {
        return;
    }
    let index = (ui.get_home_hero_index().max(0) as usize) % count as usize;
    if let Some(slide) = hero.row_data(index) {
        let next = slide.blur.clone();
        // `backdrop` is what the window paints and `backdrop-prev` is what it
        // fades out from; the window animates the crossfade (D51).
        let current = ui.get_backdrop();
        if current.size().width > 0 {
            ui.set_backdrop_prev(current);
        }
        ui.set_backdrop(next);
    }
}

/// Re-reads the watched store onto the cards already on screen, so a finished
/// episode grows its eye without the page reloading its artwork.
pub fn refresh_marks(ui: &Weak<MainWindow>) {
    let ui = ui.clone();
    let _ = ui.upgrade_in_event_loop(|ui| {
        let store = crate::storage::watched::store();
        let rows = ui.get_home_rows();
        for index in 0..rows.row_count() {
            let Some(row) = rows.row_data(index) else { continue };
            let Some(items) = row.items.as_any().downcast_ref::<VecModel<Poster>>() else {
                continue;
            };
            for card in 0..items.row_count() {
                if let Some(mut poster) = items.row_data(card) {
                    let watched = store.has_title(
                        poster.id.max(0) as u64,
                        MediaKind::from_code(poster.kind),
                    );
                    if poster.watched != watched {
                        poster.watched = watched;
                        items.set_row_data(card, poster);
                    }
                }
            }
        }
    });
}

/// Publishes the shelf models from the thread-local state. UI thread only.
fn publish(ui: &MainWindow) {
    let rows: Vec<CatalogRow> = ROWS.with(|rows| {
        rows.borrow()
            .iter()
            .filter(|row| !row.titles.is_empty())
            .map(|row| CatalogRow {
                heading: SharedString::from(row.heading),
                items: row.items.clone(),
            })
            .collect()
    });
    ui.set_home_rows(ModelRc::new(VecModel::from(rows)));
    ui.set_home_loading(false);
}

fn patch_poster(ui: &MainWindow, heading: &str, id: i32, image: Image) {
    let rows = ui.get_home_rows();
    for row_index in 0..rows.row_count() {
        let Some(row) = rows.row_data(row_index) else { continue };
        if row.heading.as_str() != heading {
            continue;
        }
        let Some(items) = row.items.as_any().downcast_ref::<VecModel<Poster>>() else {
            continue;
        };
        for card in 0..items.row_count() {
            if let Some(mut poster) = items.row_data(card) {
                if poster.id == id {
                    poster.poster = image.clone();
                    items.set_row_data(card, poster);
                }
            }
        }
    }
}

fn set_error(ui: &Weak<MainWindow>, message: &str) {
    let message: SharedString = message.into();
    let ui = ui.clone();
    let _ = ui.upgrade_in_event_loop(move |ui| ui.set_home_error(message));
}

/// The featured slides: popularity-ranked, always capped at PG-13 / TV-14 so
/// The TMDb parameter that caps a list at titles already out.
fn release_ceiling(kind: MediaKind) -> &'static str {
    match kind {
        MediaKind::Movie => "primary_release_date.lte",
        MediaKind::Tv => "first_air_date.lte",
    }
}

/// Re-asks TMDb for every shelf, e.g. after the mature filter changed.
pub fn reload(ui: &Weak<MainWindow>) {
    load(ui.clone());
}

fn load(ui: Weak<MainWindow>) {
    let (Some(client), Some(loader)) = (crate::services::client(), crate::services::loader()) else {
        log::warn!("home asked to load before the client was ready");
        return;
    };
    let mature = crate::storage::settings::block_mature();

    // Featured slides.
    {
        let client = client.clone();
        let ui = ui.clone();
        let loader = loader.clone();
        crate::app::runtime().spawn(async move {
            let today = crate::tmdb::today();
            let mut movies: Vec<Title> = Vec::new();
            let mut shows: Vec<Title> = Vec::new();
            for region in ["US", "GB"] {
                for (bucket, kind) in [(0u8, MediaKind::Movie), (1u8, MediaKind::Tv)] {
                    let mut params = vec![
                        ("sort_by".to_string(), "popularity.desc".to_string()),
                        ("region".to_string(), region.to_string()),
                    ];
                    params.extend(certificate_params(kind));
                    params.push((
                        match kind {
                            MediaKind::Movie => "primary_release_date.lte",
                            MediaKind::Tv => "first_air_date.lte",
                        }
                        .to_string(),
                        today.clone(),
                    ));
                    params.push((
                        "vote_average.gte".to_string(),
                        format!("{:.1}", crate::recommend::MIN_RATING),
                    ));
                    params.push(("vote_count.gte".to_string(), "150".to_string()));
                    let list = discover_request(kind, params);
                    match client.fetch(&list).await {
                        Ok(titles) => {
                            if bucket == 0 {
                                movies.extend(titles);
                            } else {
                                shows.extend(titles);
                            }
                        }
                        Err(error) => log::warn!("featured row failed: {error}"),
                    }
                }
            }
            // Drop duplicates that appear in both markets.
            let mut seen = std::collections::HashSet::new();
            movies.retain(|title| seen.insert((title.id, title.kind)));
            let mut seen = std::collections::HashSet::new();
            shows.retain(|title| seen.insert((title.id, title.kind)));
            let mut slides: Vec<Title> = Vec::new();
            for index in 0..movies.len().max(shows.len()) {
                if let Some(title) = movies.get(index) {
                    slides.push(title.clone());
                }
                if let Some(title) = shows.get(index) {
                    slides.push(title.clone());
                }
            }
            slides.retain(|title| {
                title.backdrop_path.is_some()
                    && title.is_released(&today)
                    && title.rating >= crate::recommend::MIN_RATING
                    && !crate::recommend::is_anime(title)
            });
            slides.truncate(HERO_COUNT);
            if slides.is_empty() {
                return;
            }

            let slides_for_ui = slides.clone();
            let ui_for_ui = ui.clone();
            let _ = ui.upgrade_in_event_loop(move |ui| {
                let models: Vec<HeroData> = slides_for_ui
                    .iter()
                    .map(|title| HeroData {
                        id: title.id as i32,
                        kind: title.kind.code(),
                        title: title.name.as_str().into(),
                        meta: title.meta_line().into(),
                        overview: title.overview.as_str().into(),
                        backdrop: Image::default(),
                        blur: Image::default(),
                    })
                    .collect();
                HERO.with(|hero| *hero.borrow_mut() = slides_for_ui.clone());
                ui.set_home_hero(ModelRc::new(VecModel::from(models)));
                ui.set_home_hero_index(0);
                ui.set_home_loading(false);
            });

            // Backdrops, one request each.
            for title in slides {
                let Some(path) = title.backdrop_path.clone() else {
                    continue;
                };
                let url = tmdb::image_url(tmdb::BACKDROP_SIZE, &path);
                let weak = ui_for_ui.clone();
                let loader = loader.clone();
                let id = title.id as i32;
                crate::app::runtime().spawn(async move {
                    let Ok(decoded) = loader.load(&url, tmdb::BACKDROP_TARGET_WIDTH).await else {
                        return;
                    };
                    let _ = weak.upgrade_in_event_loop(move |ui| {
                        let image = decoded.to_slint_image();
                        let blur = decoded.blurred(BACKDROP_BLUR_WIDTH).to_slint_image();
                        let hero = ui.get_home_hero();
                        let Some(model) = hero.as_any().downcast_ref::<VecModel<HeroData>>() else {
                            return;
                        };
                        for index in 0..model.row_count() {
                            if let Some(mut slide) = model.row_data(index) {
                                if slide.id == id {
                                    slide.backdrop = image.clone();
                                    slide.blur = blur.clone();
                                    model.set_row_data(index, slide);
                                }
                            }
                        }
                        publish_backdrop(&ui);
                    });
                });
            }
        });
    }

    // The two suggestion shelves. Popularity in the US and the UK, not the
    // global trending list, so the page reflects the viewer's market (D70).
    for (heading, kind_label) in [(MOVIES_HEADING, "movie"), (TV_HEADING, "tv")] {
        let client = client.clone();
        let loader = loader.clone();
        let ui = ui.clone();
        let mature = mature;
        crate::app::runtime().spawn(async move {
            let kind = if kind_label == "movie" {
                MediaKind::Movie
            } else {
                MediaKind::Tv
            };
            let mut tasks = tokio::task::JoinSet::new();
            for region in ["US", "GB"] {
                let client = client.clone();
                let region = region.to_string();
                let kind = kind;
                let path = format!("{kind_label}/popular");
                let mut params = vec![("region".to_string(), region)];
                params.push((
                    "vote_average.gte".to_string(),
                    format!("{:.1}", crate::recommend::MIN_RATING),
                ));
                params.push(("vote_count.gte".to_string(), "150".to_string()));
                let list = ListRequest { kind, path, params };
                tasks.spawn(async move { client.fetch(&list).await });
            }
            let mut titles: Vec<Title> = Vec::new();
            while let Some(joined) = tasks.join_next().await {
                match joined {
                    Ok(Ok(fetched)) => titles.extend(fetched),
                    Ok(Err(error)) => log::warn!("{heading} failed: {error}"),
                    Err(error) => log::warn!("{heading} task failed: {error}"),
                }
            }
            if mature {
                titles = crate::mature::filter(client.clone(), titles).await;
            }
            titles = crate::recommend::shelf_titles(titles);
            let titles_for_ui = titles.clone();
            let ui_for_ui = ui.clone();
            let _ = ui.upgrade_in_event_loop(move |ui| {
                ROWS.with(|rows| {
                    if let Some(row) = rows.borrow_mut().iter_mut().find(|r| r.heading == heading)
                    {
                        row.fill(titles_for_ui);
                    }
                });
                publish(&ui);
            });
            load_posters(ui_for_ui, loader, heading, titles);
        });
    }
}

fn load_posters(
    ui: Weak<MainWindow>,
    loader: Arc<crate::images::Loader>,
    heading: &'static str,
    titles: Vec<Title>,
) {
    for title in titles {
        let Some(path) = title.poster_path.clone() else {
            continue;
        };
        let url = tmdb::image_url(tmdb::POSTER_SIZE, &path);
        let weak = ui.clone();
        let loader = loader.clone();
        let id = title.id as i32;
        crate::app::runtime().spawn(async move {
            let Ok(_permit) = permits().acquire().await else {
                return;
            };
            let Ok(decoded) = loader.load(&url, tmdb::POSTER_TARGET_WIDTH).await else {
                return;
            };
            let _ = weak.upgrade_in_event_loop(move |ui| {
                let image = decoded.to_slint_image();
                patch_poster(&ui, heading, id, image);
            });
        });
    }
}

fn permits() -> &'static Arc<Semaphore> {
    static PERMITS: std::sync::OnceLock<Arc<Semaphore>> = std::sync::OnceLock::new();
    PERMITS.get_or_init(|| Arc::new(Semaphore::new(POSTER_CONCURRENCY)))
}
