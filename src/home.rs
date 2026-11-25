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

use crate::cards;
use crate::models::{MediaKind, Title};
use crate::tmdb::{self, ListRequest};
use crate::{CatalogRow, HeroData, MainWindow, Poster};

const ROW_LIMIT: usize = 14;
const HERO_COUNT: usize = 5;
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

/// Votes a title needs before its rating is worth averaging (D69).
pub const MIN_VOTES: u32 = 150;
/// The all-time best rated list needs more: a 9.4 from forty votes heads it.
const TOP_RATED_VOTES: u32 = 300;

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
                .map(|title| (title.id, title.kind, title.name.clone(), title.poster_path.clone()))
        });
        if let Some((id, kind, name, poster)) = target {
            match kind {
                // A show has no single file to play: Watch has always opened its
                // first episode, which is the detail screen's job (season list,
                // episode picker), so the hero does the same instead of asking
                // the engine for a movie id that happens to exist on TMDb.
                MediaKind::Tv => crate::detail::open(&weak_for_hero, id, MediaKind::Tv),
                MediaKind::Movie => crate::player::open_movie(&weak_for_hero, id, &name, poster),
            }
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
    ui.on_hero_changed(move |index| {
        // The banner changes on its own every seven seconds as well as by
        // touch, so the slide number and its time are what attribute a change
        // to a swipe in a log.
        log::info!("hero slide {index}");
        if let Some(ui) = weak_for_backdrop.upgrade() {
            publish_backdrop(&ui);
        }
        // The hero is the likeliest Watch tap on this screen, and its id is
        // known the moment it slides in: resolving it now means the tap opens a
        // cache hit instead of waiting for a fresh scrape.
        let target = HERO.with(|hero| {
            let hero = hero.borrow();
            hero.get(index.max(0) as usize)
                .map(|title| (title.id, title.kind))
        });
        match target {
            Some((id, MediaKind::Movie)) => {
                crate::player::prefetch(crate::player::Request::Movie { id })
            }
            Some((id, MediaKind::Tv)) => crate::player::prefetch(crate::player::Request::Episode {
                id,
                season: 1,
                episode: 1,
            }),
            None => {}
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
        let kind = entry.kind.code();
        crate::app::runtime().spawn(async move {
            let Ok(decoded) = loader.load(&url, tmdb::POSTER_TARGET_WIDTH).await else {
                return;
            };
            let _ = weak.upgrade_in_event_loop(move |ui| {
                let image = decoded.to_slint_image();
                patch_poster(&ui, SAVED_HEADING, id, kind, image);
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
    let index = (ui.get_home_hero_index().max(0) as usize) % count;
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
        let rows = ui.get_home_rows();
        for index in 0..rows.row_count() {
            let Some(row) = rows.row_data(index) else { continue };
            crate::cards::sync_watched(&row.items);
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
    // A successful load (including a Retry) must take the offline banner down;
    // it used to stay up over a page that had just repopulated.
    ui.set_home_error(SharedString::new());
    ui.set_home_loading(false);
}

/// Fills in one card's artwork. TMDb ids are only unique per kind, so the
/// movie and the show that share a number must not swap pictures.
fn patch_poster(ui: &MainWindow, heading: &str, id: i32, kind: i32, image: Image) {
    let rows = ui.get_home_rows();
    for row_index in 0..rows.row_count() {
        let Some(row) = rows.row_data(row_index) else { continue };
        if row.heading.as_str() != heading {
            continue;
        }
        crate::cards::edit_cards(&row.items, id, Some(kind), |poster| {
            poster.poster = image.clone();
        });
    }
}

fn set_error(ui: &Weak<MainWindow>, message: &str) {
    let message: SharedString = message.into();
    let ui = ui.clone();
    let _ = ui.upgrade_in_event_loop(move |ui| ui.set_home_error(message));
}

/// Popular right now in one market. The quality floor and the release ceiling
/// are applied by TMDb, so the candidate pool is already clean before it is
/// ranked (D69, D70). The floor is the viewer's, so a stricter rating setting
/// also trims what TMDb sends back.
pub fn regional_popular(kind: MediaKind, region: &str, min_rating: f32) -> ListRequest {
    let mut params = market_params(kind, region, MIN_VOTES, min_rating);
    params.push(("sort_by".to_string(), "popularity.desc".to_string()));
    discover_request(kind, params)
}

/// TMDb's weekly trending list: what people are watching right now, across
/// every market. There is no region or rating parameter on this endpoint, so
/// the rating floor is applied by the ranker.
pub fn trending(kind: MediaKind) -> ListRequest {
    ListRequest {
        kind,
        path: format!("trending/{}/week", kind.label()),
        params: Vec::new(),
    }
}

/// The all-time best rated list in one market, behind the same floor.
pub fn top_rated(kind: MediaKind, region: &str, min_rating: f32) -> ListRequest {
    // The list is otherwise headed by a 9.4 from forty votes.
    let mut params = market_params(kind, region, TOP_RATED_VOTES, min_rating);
    params.push(("sort_by".to_string(), "vote_average.desc".to_string()));
    discover_request(kind, params)
}

/// The featured banner keeps the PG-13 / TV-14 cap on top of the market floor,
/// so the hero never headlines adult material whatever the mature filter says.
fn hero_request(kind: MediaKind, region: &str, min_rating: f32) -> ListRequest {
    let mut params = market_params(kind, region, MIN_VOTES, min_rating);
    params.push(("sort_by".to_string(), "popularity.desc".to_string()));
    params.extend(certificate_params(kind));
    discover_request(kind, params)
}

/// Every market request carries the same floor and release ceiling. TMDb wants
/// each parameter once, so the vote-count minimum is a value here rather than
/// something a caller appends again.
fn market_params(kind: MediaKind, region: &str, min_votes: u32, min_rating: f32) -> Vec<(String, String)> {
    vec![
        ("region".to_string(), region.to_string()),
        (release_ceiling(kind).to_string(), crate::tmdb::today()),
        (
            "vote_average.gte".to_string(),
            format!("{min_rating:.1}"),
        ),
        ("vote_count.gte".to_string(), min_votes.to_string()),
    ]
}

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
    // The viewer's ranking choices, read once: every shelf below is built from
    // the same snapshot, so one page can never mix two settings versions.
    let config = crate::recommend::Config::current();
    let markets = config.markets();

    // Featured slides.
    {
        let client = client.clone();
        let ui = ui.clone();
        let loader = loader.clone();
        let markets = markets.clone();
        crate::app::runtime().spawn(async move {
            let today = crate::tmdb::today();
            // Every market list at once: the banner only needs their first
            // rows, so waiting for them one after another wastes a second.
            let mut tasks = tokio::task::JoinSet::new();
            for (market, region) in markets.iter().enumerate() {
                for kind in [MediaKind::Movie, MediaKind::Tv] {
                    let client = client.clone();
                    let list = hero_request(kind, region, config.min_rating);
                    tasks.spawn(async move { (market, kind, client.page(&list, 1).await) });
                }
            }
            let mut pools: Vec<[Vec<Title>; 2]> = vec![[Vec::new(), Vec::new()]; markets.len()];
            while let Some(joined) = tasks.join_next().await {
                match joined {
                    Ok((market, kind, Ok((titles, _)))) => {
                        let bucket = usize::from(kind == MediaKind::Tv);
                        pools[market][bucket].extend(titles);
                    }
                    Ok((_, _, Err(error))) => log::warn!("featured row failed: {error}"),
                    Err(error) => log::warn!("featured task failed: {error}"),
                }
            }
            // Markets in preference order, so a title in two of them is the
            // leading market's copy and the banner keeps that order.
            let mut movies = Vec::new();
            let mut shows = Vec::new();
            for [market_movies, market_shows] in pools {
                movies.extend(market_movies);
                shows.extend(market_shows);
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
                    && title.rating >= config.min_rating
                    && (config.allow_anime || !crate::recommend::is_anime(title))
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
                    // The blur averages a 1080px buffer down and box-filters it:
                    // a few milliseconds each that used to run between two
                    // frames in the event loop. It touches only the decoded
                    // pixels, so it belongs on this worker thread.
                    let blur = decoded.blurred(BACKDROP_BLUR_WIDTH);
                    let _ = weak.upgrade_in_event_loop(move |ui| {
                        let image = decoded.to_slint_image();
                        let blur = blur.to_slint_image();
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

    // The two suggestion shelves: the same US-then-UK popular lists Discover's
    // default view asks for, so whichever page loads second is answered from
    // the cache instead of the network (D70).
    for (heading, kind) in [(MOVIES_HEADING, MediaKind::Movie), (TV_HEADING, MediaKind::Tv)] {
        let client = client.clone();
        let loader = loader.clone();
        let ui = ui.clone();
        let markets = markets.clone();
        crate::app::runtime().spawn(async move {
            let mut tasks = tokio::task::JoinSet::new();
            for (market, region) in markets.iter().enumerate() {
                let client = client.clone();
                let list = regional_popular(kind, region, config.min_rating);
                tasks.spawn(async move { (Some(market), client.page(&list, 1).await) });
            }
            // The weekly trending list is the "what everybody is watching"
            // feed; the shelf blends it with the market lists below.
            {
                let client = client.clone();
                let list = trending(kind);
                tasks.spawn(async move { (None, client.page(&list, 1).await) });
            }
            let mut pools: Vec<Vec<Title>> = vec![Vec::new(); markets.len()];
            let mut hot: Vec<Title> = Vec::new();
            let mut failure = None;
            while let Some(joined) = tasks.join_next().await {
                match joined {
                    Ok((Some(market), Ok((titles, _)))) => pools[market].extend(titles),
                    Ok((None, Ok((titles, _)))) => hot.extend(titles),
                    Ok((_, Err(error))) => {
                        log::warn!("{heading} failed: {error}");
                        failure = Some(error.user_message());
                    }
                    Err(error) => log::warn!("{heading} task failed: {error}"),
                }
            }
            if mature {
                pools = crate::mature::filter_pools(client.clone(), pools).await;
                hot = crate::mature::filter(client.clone(), hot).await;
            }
            if pools.iter().all(Vec::is_empty) && hot.is_empty() {
                if let Some(message) = failure {
                    set_error(&ui, &message);
                }
                return;
            }
            // The leading market's titles rank first, the rest fill what is
            // left (D70); trending titles carry their own small edge.
            let mut feeds: Vec<(Vec<Title>, f32)> = pools
                .into_iter()
                .enumerate()
                .map(|(index, pool)| {
                    (
                        pool,
                        if index == 0 {
                            crate::recommend::HOME_MARKET_BONUS
                        } else {
                            0.0
                        },
                    )
                })
                .collect();
            feeds.push((hot, crate::recommend::TRENDING_BONUS));
            let titles = crate::recommend::rank_feeds(feeds, ROW_LIMIT, &config);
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
        let kind = title.kind.code();
        crate::app::runtime().spawn(async move {
            let Ok(decoded) = loader.load(&url, tmdb::POSTER_TARGET_WIDTH).await else {
                return;
            };
            let _ = weak.upgrade_in_event_loop(move |ui| {
                let image = decoded.to_slint_image();
                patch_poster(&ui, heading, id, kind, image);
            });
        });
    }
}
