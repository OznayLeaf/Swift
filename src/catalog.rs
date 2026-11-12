//! Movies and TV catalog pages (architecture.md §14 Phase 2).
//!
//! Flow per page: paint whatever the disk cache has, then refresh every row in
//! parallel and republish as results land, loading posters behind them. The UI
//! thread only ever receives finished data; all I/O runs on the tokio runtime.

use std::cell::RefCell;
use std::sync::{Arc, OnceLock};

use slint::{ComponentHandle, Image, Model, ModelRc, SharedString, VecModel, Weak};
use tokio::sync::Semaphore;

use crate::images::Loader;
use crate::models::{MediaKind, Title};
use crate::tmdb::{self, Client, ListRequest};
use crate::{CatalogRow, HeroData, MainWindow, Poster};

/// Limit on simultaneous poster downloads: enough to fill a row fast without
/// starving the engine or the TMDb API.
const POSTER_CONCURRENCY: usize = 4;

/// Cards kept per shelf. TMDb returns 20; every extra card is a decoded poster
/// held for the life of the page, and 14 already scrolls past two screens.
const ROW_LIMIT: usize = 14;

struct RowSpec {
    heading: &'static str,
    request: ListRequest,
}

fn row_specs(kind: MediaKind) -> Vec<RowSpec> {
    let m = MediaKind::Movie;
    let tv = MediaKind::Tv;
    let discover = |genre: &'static str| {
        vec![
            ("with_genres".to_string(), genre.to_string()),
            ("sort_by".to_string(), "popularity.desc".to_string()),
        ]
    };
    match kind {
        MediaKind::Movie => vec![
            RowSpec {
                heading: "Trending This Week",
                request: ListRequest::new(m, "trending/movie/week", &[]),
            },
            RowSpec {
                heading: "Popular",
                request: ListRequest::new(m, "movie/popular", &[]),
            },
            RowSpec {
                heading: "Top Rated",
                request: ListRequest::new(m, "movie/top_rated", &[]),
            },
            RowSpec {
                heading: "Action",
                request: ListRequest {
                    kind: m,
                    path: "discover/movie".into(),
                    params: discover("28"),
                },
            },
            RowSpec {
                heading: "Comedy",
                request: ListRequest {
                    kind: m,
                    path: "discover/movie".into(),
                    params: discover("35"),
                },
            },
        ],
        MediaKind::Tv => vec![
            RowSpec {
                heading: "Trending This Week",
                request: ListRequest::new(tv, "trending/tv/week", &[]),
            },
            RowSpec {
                heading: "Popular",
                request: ListRequest::new(tv, "tv/popular", &[]),
            },
            RowSpec {
                heading: "Top Rated",
                request: ListRequest::new(tv, "tv/top_rated", &[]),
            },
            RowSpec {
                heading: "Drama",
                request: ListRequest {
                    kind: tv,
                    path: "discover/tv".into(),
                    params: discover("18"),
                },
            },
            RowSpec {
                heading: "Sci-Fi & Fantasy",
                request: ListRequest {
                    kind: tv,
                    path: "discover/tv".into(),
                    params: discover("10765"),
                },
            },
        ],
    }
}

// ---------------------------------------------------------------- UI models --
//
// These live on the UI thread only (Slint models are not `Send`), so the whole
// store is a thread-local touched exclusively from `invoke_from_event_loop`
// closures.

struct RowSlot {
    heading: SharedString,
    titles: Vec<Title>,
    items: ModelRc<Poster>,
}

struct PageModels {
    slots: Vec<Option<RowSlot>>,
    hero: Option<HeroData>,
    hero_title: Option<Title>,
    error: Option<SharedString>,
}

impl PageModels {
    fn new(row_count: usize) -> Self {
        Self {
            slots: (0..row_count).map(|_| None).collect(),
            hero: None,
            hero_title: None,
            error: None,
        }
    }

    fn slot(&self, index: usize) -> Option<&RowSlot> {
        self.slots.get(index).and_then(|slot| slot.as_ref())
    }

    fn set_row(&mut self, index: usize, heading: SharedString, titles: &[Title]) {
        if index >= self.slots.len() {
            return;
        }
        let titles = trim(titles.to_vec());
        let items: Vec<Poster> = titles
            .iter()
            .map(|title| poster_of(title, Image::default()))
            .collect();
        self.slots[index] = Some(RowSlot {
            heading,
            titles,
            items: ModelRc::new(VecModel::from(items)),
        });
    }

    /// Rebuilds the outer row model. Poster models are reused, so images that
    /// arrive later still land in the right card.
    fn publish(&self, ui: &MainWindow, kind: MediaKind) {
        let rows: Vec<CatalogRow> = self
            .slots
            .iter()
            .flatten()
            .map(|slot| CatalogRow {
                heading: slot.heading.clone(),
                items: slot.items.clone(),
            })
            .collect();
        let model = ModelRc::new(VecModel::from(rows));
        match kind {
            MediaKind::Movie => ui.set_movies_rows(model),
            MediaKind::Tv => ui.set_tv_rows(model),
        }
    }
}

struct Pages {
    movies: PageModels,
    tv: PageModels,
}

impl Pages {
    fn page(&self, kind: MediaKind) -> &PageModels {
        match kind {
            MediaKind::Movie => &self.movies,
            MediaKind::Tv => &self.tv,
        }
    }

    fn page_mut(&mut self, kind: MediaKind) -> &mut PageModels {
        match kind {
            MediaKind::Movie => &mut self.movies,
            MediaKind::Tv => &mut self.tv,
        }
    }
}

thread_local! {
    static PAGES: RefCell<Pages> = RefCell::new(Pages {
        movies: PageModels::new(5),
        tv: PageModels::new(5),
    });
}

fn trim(mut titles: Vec<Title>) -> Vec<Title> {
    titles.truncate(ROW_LIMIT);
    titles
}

fn poster_of(title: &Title, image: Image) -> Poster {
    Poster {
        id: title.id as i32,
        kind: title.kind.code(),
        title: title.name.as_str().into(),
        meta: title.meta_line().into(),
        poster: image,
    }
}

// ------------------------------------------------------------------ wiring ---

static POSTER_PERMITS: OnceLock<Arc<Semaphore>> = OnceLock::new();

fn permits() -> &'static Arc<Semaphore> {
    POSTER_PERMITS.get_or_init(|| Arc::new(Semaphore::new(POSTER_CONCURRENCY)))
}

pub fn start(ui: &MainWindow) {
    crate::services::init();

    for kind in [MediaKind::Movie, MediaKind::Tv] {
        spawn_page(ui.as_weak(), kind);
    }

    // A card tap opens the detail screen (Phase 3).
    let weak = ui.as_weak();
    ui.on_open_title(move |kind, row, card| {
        let kind = MediaKind::from_code(kind);
        // Row 0 is Continue Watching: a tap resumes playback directly.
        if row == 0 {
            crate::continue_watching::open(&weak, kind, card.max(0) as usize);
            return;
        }

        let target = PAGES.with(|pages| {
            let pages = pages.borrow();
            let slot = pages.page(kind).slot(row as usize - 1)?;
            let title = slot.titles.get(card as usize)?;
            Some((title.id, title.kind))
        });
        if let Some((id, kind)) = target {
            crate::detail::open(&weak, id, kind);
        }
    });

    let weak = ui.as_weak();
    ui.on_movies_retry({
        let weak = weak.clone();
        move || {
            log::info!("movies retry requested");
            set_loading(&weak, MediaKind::Movie, true);
            set_error(&weak, MediaKind::Movie, None);
            spawn_page(weak.clone(), MediaKind::Movie);
        }
    });
    ui.on_tv_retry(move || {
        log::info!("tv retry requested");
        set_loading(&weak, MediaKind::Tv, true);
        set_error(&weak, MediaKind::Tv, None);
        spawn_page(weak.clone(), MediaKind::Tv);
    });
}

fn spawn_page(ui: Weak<MainWindow>, kind: MediaKind) {
    let (Some(client), Some(loader)) = (crate::services::client(), crate::services::loader()) else {
        log::warn!("catalog asked to load before the client was ready");
        return;
    };
    crate::app::runtime().spawn(async move {
        load_page(ui, client, loader, kind).await;
    });
}

fn set_loading(ui: &Weak<MainWindow>, kind: MediaKind, loading: bool) {
    let ui = ui.clone();
    let _ = ui.upgrade_in_event_loop(move |ui| match kind {
        MediaKind::Movie => ui.set_movies_loading(loading),
        MediaKind::Tv => ui.set_tv_loading(loading),
    });
}

fn set_error(ui: &Weak<MainWindow>, kind: MediaKind, message: Option<String>) {
    let message: SharedString = message.unwrap_or_default().into();
    let ui = ui.clone();
    let _ = ui.upgrade_in_event_loop(move |ui| {
        PAGES.with(|pages| pages.borrow_mut().page_mut(kind).error = Some(message.clone()));
        match kind {
            MediaKind::Movie => ui.set_movies_error(message),
            MediaKind::Tv => ui.set_tv_error(message),
        }
    });
}

// --------------------------------------------------------------- loading -----

async fn load_page(ui: Weak<MainWindow>, client: Arc<Client>, loader: Arc<Loader>, kind: MediaKind) {
    let specs = row_specs(kind);

    // 1. Cached rows first: the first frame shows the last known catalog.
    let mut painted = false;
    for (index, spec) in specs.iter().enumerate() {
        let cached = client
            .cached_fresh(&spec.request)
            .or_else(|| client.cached_any(&spec.request));
        if let Some(titles) = cached.filter(|titles| !titles.is_empty()) {
            painted = true;
            apply_row(&ui, &loader, kind, index, spec.heading, titles);
        }
    }
    if painted {
        set_loading(&ui, kind, false);
    }

    // 2. Refresh every row in parallel; publish as each answer arrives.
    let (tx, mut rx) = tokio::sync::mpsc::channel(specs.len());
    for (index, spec) in specs.iter().enumerate() {
        let client = client.clone();
        let request = spec.request.clone();
        let heading = spec.heading;
        let tx = tx.clone();
        let ui = ui.clone();
        let loader = loader.clone();
        crate::app::runtime().spawn(async move {
            let result = client.fetch(&request).await;
            if let Ok(titles) = result.as_ref() {
                if !titles.is_empty() {
                    apply_row(&ui, &loader, kind, index, heading, titles.clone());
                }
            }
            let _ = tx.send((index, result.map(|_| ()))).await;
        });
    }
    drop(tx);

    let mut failure: Option<tmdb::Error> = None;
    let mut failed = 0usize;
    while let Some((index, result)) = rx.recv().await {
        if let Err(error) = result {
            log::warn!("row {index} failed: {error}");
            failed += 1;
            failure = Some(error);
        }
    }

    set_loading(&ui, kind, false);
    // Every row failing means the network is down: say so and keep the retry,
    // but leave any cached rows on screen. A single flaky row is not worth a
    // banner.
    if failed == specs.len() {
        if failure.is_some() {
            let message = if painted {
                "You're offline. Showing saved titles.".to_string()
            } else {
                "You're offline. Check your connection and try again.".to_string()
            };
            set_error(&ui, kind, Some(message));
        }
    } else {
        set_error(&ui, kind, None);
    }
}

fn apply_row(
    ui: &Weak<MainWindow>,
    loader: &Arc<Loader>,
    kind: MediaKind,
    index: usize,
    heading: &'static str,
    titles: Vec<Title>,
) {
    let heading: SharedString = heading.into();
    let ui_for_ui = ui.clone();
    let loader = loader.clone();
    let titles_for_ui = trim(titles);

    let _ = ui.upgrade_in_event_loop(move |ui| {
        let backdrop = PAGES.with(|pages| {
            let mut pages = pages.borrow_mut();
            let page = pages.page_mut(kind);
            page.set_row(index, heading, &titles_for_ui);
            page.publish(&ui, kind);
            if index == 0 && set_hero(&ui, kind, page) {
                page.hero_title
                    .as_ref()
                    .and_then(|title| title.backdrop_path.clone())
            } else {
                None
            }
        });
        spawn_poster_loads(&ui_for_ui, loader.clone(), kind, index, titles_for_ui);
        if let Some(path) = backdrop {
            spawn_backdrop_load(&ui_for_ui, loader, kind, path);
        }
    });
}

/// Returns true when a hero was created by this call.
fn set_hero(ui: &MainWindow, kind: MediaKind, page: &mut PageModels) -> bool {
    if page.hero.is_some() {
        return false;
    }
    let Some(title) = page
        .slot(0)
        .and_then(|slot| slot.titles.iter().find(|t| t.backdrop_path.is_some()))
        .cloned()
    else {
        return false;
    };

    let hero = HeroData {
        id: title.id as i32,
        kind: title.kind.code(),
        title: title.name.as_str().into(),
        meta: title.meta_line().into(),
        overview: title.overview.as_str().into(),
        backdrop: Image::default(),
    };
    match kind {
        MediaKind::Movie => ui.set_movies_hero(hero.clone()),
        MediaKind::Tv => ui.set_tv_hero(hero.clone()),
    }
    let hero_id = title.id;
    page.hero = Some(hero);
    page.hero_title = Some(title);

    // The hero is the likeliest first Watch tap: resolve its sources while the
    // catalog is still painting, so playback does not wait for the scrape.
    if kind == MediaKind::Movie {
        crate::player::prefetch(crate::player::Request::Movie { id: hero_id });
    }
    true
}

/// Loads every poster in a row, four at a time, and drops each one into the
/// matching card as it finishes.
fn spawn_poster_loads(
    ui: &Weak<MainWindow>,
    loader: Arc<Loader>,
    kind: MediaKind,
    row: usize,
    titles: Vec<Title>,
) {
    for (index, title) in titles.into_iter().enumerate() {
        let Some(path) = title.poster_path.clone() else {
            continue;
        };
        let url = tmdb::image_url(tmdb::POSTER_SIZE, &path);
        let weak = ui.clone();
        let loader = loader.clone();
        crate::app::runtime().spawn(async move {
            let Ok(_permit) = permits().acquire().await else {
                return;
            };
            match loader.load(&url, tmdb::POSTER_TARGET_WIDTH).await {
                Ok(decoded) => {
                    // `slint::Image` is not `Send`, so the pixels travel and the
                    // image is built on the UI thread.
                    let _ = weak.upgrade_in_event_loop(move |_ui| {
                        let image = decoded.to_slint_image();
                        PAGES.with(|pages| {
                            let pages = pages.borrow();
                            let Some(slot) = pages.page(kind).slot(row) else {
                                return;
                            };
                            let Some(model) = slot.items.as_any().downcast_ref::<VecModel<Poster>>()
                            else {
                                return;
                            };
                            if let Some(mut poster) = model.row_data(index) {
                                poster.poster = image;
                                model.set_row_data(index, poster);
                            }
                        });
                    });
                }
                Err(error) => log::debug!("poster {url} failed: {error}"),
            }
        });
    }

}

/// Loads the hero backdrop (a wide image, needed once per page).
fn spawn_backdrop_load(ui: &Weak<MainWindow>, loader: Arc<Loader>, kind: MediaKind, path: String) {
    let url = tmdb::image_url(tmdb::BACKDROP_SIZE, &path);
    let weak = ui.clone();
    crate::app::runtime().spawn(async move {
        match loader.load(&url, tmdb::BACKDROP_TARGET_WIDTH).await {
            Ok(decoded) => {
                let _ = weak.upgrade_in_event_loop(move |ui| {
                    let image = decoded.to_slint_image();
                    PAGES.with(|pages| {
                        let mut pages = pages.borrow_mut();
                        let page = pages.page_mut(kind);
                        let Some(hero) = page.hero.as_mut() else {
                            return;
                        };
                        hero.backdrop = image;
                        let hero = hero.clone();
                        match kind {
                            MediaKind::Movie => ui.set_movies_hero(hero),
                            MediaKind::Tv => ui.set_tv_hero(hero),
                        }
                    });
                });
            }
            Err(error) => log::debug!("backdrop {url} failed: {error}"),
        }
    });
}
