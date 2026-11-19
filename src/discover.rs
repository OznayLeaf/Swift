//! Discover: the filter sheet, the search field and the endless two-column
//! grid.
//!
//! One generation counter guards the whole page: a new search or filter set
//! bumps it, and a page that was already in flight is dropped instead of being
//! pasted under the new results. The state itself is a plain `Mutex` because
//! only strings and titles live in it; Slint models are built inside the UI
//! closures that need them.

use std::sync::{Mutex, OnceLock};

use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel, Weak};

use crate::cards;
use crate::models::{MediaKind, Title};
use crate::tmdb::{self, ListRequest};
use crate::{MainWindow, Poster};

const COLUMNS: usize = 2;
/// Cards per page: ten rows of two. Also the size the ranker trims to.
const PAGE_ITEMS: usize = 20;

pub const KINDS: &[&str] = &["All", "Movies", "Shows"];

/// Genre options. A kind the genre does not exist in is skipped rather than
/// queried with a wrong id.
pub const GENRES: &[(&str, Option<u32>, Option<u32>)] = &[
    ("Any", None, None),
    ("Action", Some(28), Some(10759)),
    ("Comedy", Some(35), Some(35)),
    ("Drama", Some(18), Some(18)),
    ("Crime", Some(80), Some(80)),
    ("Mystery", Some(9648), Some(9648)),
    ("Sci-Fi", Some(878), Some(10765)),
    ("Fantasy", Some(14), Some(10765)),
    ("Thriller", Some(53), None),
    ("Horror", Some(27), None),
    ("Romance", Some(10749), None),
    ("Animation", Some(16), Some(16)),
    ("Documentary", Some(99), Some(99)),
    ("Family", Some(10751), Some(10751)),
];

pub const YEARS: &[&str] = &[
    "Any", "2026", "2025", "2024", "2023", "2022", "2021", "2020", "2010s", "2000s", "1990s",
];

pub const RATINGS: &[&str] = &["Any", "6+", "7+", "8+"];

pub const SORTS: &[&str] = &["Popular", "Top rated", "Newest"];

#[derive(Clone, Copy, Default)]
struct Filters {
    kind: usize,
    genre: usize,
    year: usize,
    rating: usize,
    sort: usize,
}

impl Filters {
    fn active(&self) -> i32 {
        [self.kind, self.genre, self.year, self.rating, self.sort]
            .iter()
            .filter(|value| **value > 0)
            .count() as i32
    }

    fn min_rating(&self) -> f32 {
        match self.rating {
            1 => 6.0,
            2 => 7.0,
            3 => 8.0,
            _ => 0.0,
        }
    }
}

#[derive(Clone)]
struct Request {
    query: String,
    filters: Filters,
    page: u32,
    generation: u64,
    mature: bool,
}

struct State {
    /// Query and filters live here, not only in the UI, so a reload never has
    /// to read the component off the UI thread.
    query: String,
    filters: Filters,
    generation: u64,
    titles: Vec<Title>,
    page: u32,
    total_pages: u32,
    loading: bool,
    request: Option<Request>,
}

fn state() -> &'static Mutex<State> {
    static STATE: OnceLock<Mutex<State>> = OnceLock::new();
    STATE.get_or_init(|| {
        Mutex::new(State {
            query: String::new(),
            filters: Filters::default(),
            generation: 0,
            titles: Vec::new(),
            page: 0,
            total_pages: 0,
            loading: false,
            request: None,
        })
    })
}

fn lock() -> std::sync::MutexGuard<'static, State> {
    state().lock().unwrap_or_else(|poison| poison.into_inner())
}

fn labels(values: &[&str]) -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from(
        values
            .iter()
            .map(|value| SharedString::from(*value))
            .collect::<Vec<_>>(),
    ))
}

pub fn start(ui: &MainWindow) {
    ui.set_kind_labels(labels(KINDS));
    ui.set_genre_labels(labels(
        &GENRES.iter().map(|(name, _, _)| *name).collect::<Vec<_>>(),
    ));
    ui.set_year_labels(labels(YEARS));
    ui.set_rating_labels(labels(RATINGS));
    ui.set_sort_labels(labels(SORTS));

    let weak = ui.as_weak();
    ui.on_discover_query_edited({
        let weak = weak.clone();
        move |text| {
            let text = text.to_string();
            {
                let mut state = lock();
                state.generation += 1;
                state.query = text.clone();
            }
            if let Ok(mut latest) = pending().lock() {
                *latest = text.clone();
            }
            debounce(weak.clone(), text);
        }
    });

    let weak = ui.as_weak();
    ui.on_discover_more({
        let weak = weak.clone();
        move || {
            let next = {
                let mut state = lock();
                let next_page = state.page + 1;
                let generation = state.generation;
                log::info!(
                    "discover more: page {next_page} of {} (loading {})",
                    state.total_pages,
                    state.loading
                );
                if state.loading || state.page >= state.total_pages {
                    None
                } else if let Some(request) = state.request.as_ref() {
                    let mut request = request.clone();
                    request.page = next_page;
                    request.generation = generation;
                    state.loading = true;
                    Some(request)
                } else {
                    None
                }
            };
            if let Some(request) = next {
                // Tell the grid a page is on its way, so its timer waits for
                // this one instead of asking again every 400ms.
                let _ = weak.upgrade_in_event_loop(|ui| ui.set_discover_loading(true));
                spawn_page(weak.clone(), request);
            }
        }
    });

    let weak = ui.as_weak();
    ui.on_discover_open_filter({
        let weak = weak.clone();
        move || {
                let _ = weak.upgrade_in_event_loop(|ui| ui.set_discover_filter_open(true));
        }
    });
    let weak = ui.as_weak();
    ui.on_discover_close_filter({
        let weak = weak.clone();
        move || {
            let _ = weak.upgrade_in_event_loop(|ui| ui.set_discover_filter_open(false));
        }
    });

    // Filter pills only change the pending selection; the sheet's button
    // applies it, so paging never restarts while the user is still picking.
    let weak = ui.as_weak();
    ui.on_discover_set_filter(move |which, value| {
        {
            let mut state = lock();
            let value = value.max(0) as usize;
            match which {
                0 => state.filters.kind = value,
                1 => state.filters.genre = value,
                2 => state.filters.year = value,
                3 => state.filters.rating = value,
                _ => state.filters.sort = value,
            }
        }
        let _ = weak.upgrade_in_event_loop(move |ui| {
            let value = value.max(0);
            match which {
                0 => ui.set_discover_kind(value),
                1 => ui.set_discover_genre(value),
                2 => ui.set_discover_year(value),
                3 => ui.set_discover_rating(value),
                _ => ui.set_discover_sort(value),
            }
        });
    });

    let weak = ui.as_weak();
    ui.on_discover_apply({
        let weak = weak.clone();
        move || {
            let _ = weak.upgrade_in_event_loop(|ui| {
                ui.set_discover_filter_open(false);
                let count = lock().filters.active();
                ui.set_discover_filter_count(count);
            });
            reload(weak.clone());
        }
    });

    let weak = ui.as_weak();
    ui.on_discover_reset({
        let weak = weak.clone();
        move || {
            lock().filters = Filters::default();
            let _ = weak.upgrade_in_event_loop(|ui| {
                ui.set_discover_kind(0);
                ui.set_discover_genre(0);
                ui.set_discover_year(0);
                ui.set_discover_rating(0);
                ui.set_discover_sort(0);
                ui.set_discover_filter_count(0);
                ui.set_discover_filter_open(false);
            });
            reload(weak.clone());
        }
    });

    let weak = ui.as_weak();
    ui.on_discover_retry({
        let weak = weak.clone();
        move || reload(weak.clone())
    });

    let weak = ui.as_weak();
    ui.on_discover_open(move |row, col| {
        if row < 0 || col < 0 {
            return;
        }
        let index = row as usize * COLUMNS + col as usize;
        let target = lock()
            .titles
            .get(index)
            .map(|title| (title.id, title.kind));
        if let Some((id, kind)) = target {
            crate::detail::open(&weak, id, kind);
        }
    });

    reload(ui.as_weak());
}


/// Re-runs the current query, e.g. after the mature filter changed.
pub fn refresh(ui: &Weak<MainWindow>) {
    reload(ui.clone());
}

/// The text of the latest keystroke; a debounce task only fires for this one.
fn pending() -> &'static Mutex<String> {
    static PENDING: OnceLock<Mutex<String>> = OnceLock::new();
    PENDING.get_or_init(|| Mutex::new(String::new()))
}

/// A short pause after the last keystroke, so a query is fetched once.
fn debounce(ui: Weak<MainWindow>, text: String) {
    crate::app::runtime().spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(320)).await;
        let latest = pending()
            .lock()
            .map(|value| value.clone())
            .unwrap_or_default();
        if latest == text {
            reload(ui);
        }
    });
}

fn reload(ui: Weak<MainWindow>) {
    let mature = crate::storage::settings::block_mature();

    let request = {
        let mut state = lock();
        let query = state.query.clone();
        let filters = state.filters;
        log::info!("discover reload: query {query:?} filters {}", filters.active());
        state.generation += 1;
        state.page = 0;
        state.total_pages = 1;
        state.titles.clear();
        state.loading = true;
        let request = Request {
            query,
            filters,
            page: 1,
            generation: state.generation,
            mature,
        };
        state.request = Some(request.clone());
        request
    };

    let ui_for_ui = ui.clone();
    let _ = ui_for_ui.upgrade_in_event_loop(|ui| {
        ui.set_discover_rows(ModelRc::new(VecModel::from(Vec::<ModelRc<Poster>>::new())));
        ui.set_discover_loading(true);
        ui.set_discover_error(SharedString::new());
        ui.set_discover_has_more(false);
    });

    crate::app::runtime().spawn(async move {
        fetch_page(ui, request).await;
    });
}

fn spawn_page(ui: Weak<MainWindow>, request: Request) {
    crate::app::runtime().spawn(async move {
        fetch_page(ui, request).await;
    });
}

fn stale(generation: u64) -> bool {
    lock().generation != generation
}

async fn fetch_page(ui: Weak<MainWindow>, request: Request) {
    let Some(client) = crate::services::client() else {
        return;
    };
    if stale(request.generation) {
        return;
    }

    let result = fetch(client.clone(), &request).await;
    if stale(request.generation) {
        return;
    }

    match result {
        Ok((titles, total_pages)) => {
            let first_page = request.page <= 1;
            {
                let mut state = lock();
                state.page = request.page;
                state.total_pages = total_pages;
                state.loading = false;
                state.titles.extend(titles.clone());
            }

            let titles_for_ui = titles.clone();
            let weak = ui.clone();
            let has_more = request.page < total_pages;
            log::info!(
                "discover page {}: {} titles, {} pages, has_more {}",
                request.page,
                titles_for_ui.len(),
                total_pages,
                has_more
            );
            let _ = ui.upgrade_in_event_loop(move |ui| {
                let posters: Vec<Poster> = titles_for_ui.iter().map(cards::grid_poster).collect();
                if first_page {
                    ui.set_discover_rows(chunk(posters));
                } else {
                    append_rows(&ui, posters);
                }
                ui.set_discover_loading(false);
                ui.set_discover_has_more(has_more);
                ui.set_discover_error(SharedString::new());
            });
            load_posters(weak, titles);
        }
        Err(error) => {
            log::warn!("discover failed: {error}");
            lock().loading = false;
            let message: SharedString = error.user_message().into();
            let _ = ui.upgrade_in_event_loop(move |ui| {
                ui.set_discover_loading(false);
                ui.set_discover_has_more(false);
                ui.set_discover_error(message);
            });
        }
    }
}

fn chunk(posters: Vec<Poster>) -> ModelRc<ModelRc<Poster>> {
    let rows: Vec<ModelRc<Poster>> = posters
        .chunks(COLUMNS)
        .map(|cells| ModelRc::new(VecModel::from(cells.to_vec())))
        .collect();
    ModelRc::new(VecModel::from(rows))
}

fn append_rows(ui: &MainWindow, mut posters: Vec<Poster>) {
    let outer = ui.get_discover_rows();
    let Some(model) = outer.as_any().downcast_ref::<VecModel<ModelRc<Poster>>>() else {
        ui.set_discover_rows(chunk(posters));
        return;
    };

    // Filtering makes a page return an odd number of titles most of the time
    // (19, 17, 13 …), so the previous page can end with a half-empty row.
    // Chunking each page on its own then leaves the same blank cell in the
    // right column at every page boundary, which reads as a hole that repeats
    // down the grid. The new page fills any half row first (D68).
    if !posters.is_empty() {
        if let Some(row) = model
            .row_count()
            .checked_sub(1)
            .and_then(|last| model.row_data(last))
        {
            if let Some(cells) = row.as_any().downcast_ref::<VecModel<Poster>>() {
                while cells.row_count() < COLUMNS && !posters.is_empty() {
                    cells.push(posters.remove(0));
                }
            }
        }
    }

    for cells in posters.chunks(COLUMNS) {
        model.push(ModelRc::new(VecModel::from(cells.to_vec())));
    }
    // Repaint the whole grid once the page has landed: the appended rows are
    // above the fold, where a partly painted region would otherwise linger.
    ui.window().request_redraw();
}

async fn fetch(
    client: std::sync::Arc<tmdb::Client>,
    request: &Request,
) -> Result<(Vec<Title>, u32), tmdb::Error> {
    let filters = request.filters;
    if !request.query.trim().is_empty() {
        let list = ListRequest {
            kind: MediaKind::Movie,
            path: "search/multi".to_string(),
            params: vec![("query".to_string(), request.query.trim().to_string())],
        };
        let (titles, total_pages) = client.page(&list, request.page).await?;
        // Search has no server-side filter of any kind, so the parents-guide
        // lookup and the ranking both run here.
        let titles = if request.mature {
            crate::mature::filter(client.clone(), titles).await
        } else {
            titles
        };
        let filtered: Vec<Title> = titles
            .into_iter()
            .filter(|title| matches_kind(filters.kind, title.kind))
            .filter(|title| matches_year(filters.year, title.year))
            .filter(|title| title.rating >= filters.min_rating())
            .collect();
        return Ok((crate::recommend::rank(filtered, PAGE_ITEMS), total_pages));
    }

    // Nothing chosen at all: a popularity sort in the US and the UK, because
    // the viewer's demographic is American/British and the old global trending
    // list leaned heavily on other markets. One TMDb page per region and kind
    // feeds one page on screen, as everywhere else here.
    let default_view = filters.kind == 0
        && filters.genre == 0
        && filters.year == 0
        && filters.rating == 0
        && filters.sort == 0;
    if default_view {
        let today = crate::tmdb::today();
        let mut tasks = tokio::task::JoinSet::new();
        for region in ["US", "GB"] {
            for kind in [MediaKind::Movie, MediaKind::Tv] {
                let client = client.clone();
                let mut params = vec![
                    ("sort_by".to_string(), "popularity.desc".to_string()),
                    ("region".to_string(), region.to_string()),
                ];
                params.extend(crate::home::certificate_params(kind));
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
                let list = crate::home::discover_request(kind, params);
                let page = request.page;
                tasks.spawn(async move { client.page(&list, page).await });
            }
        }
        // The first page also draws on the all-time top rated lists in both
        // markets, so it is genuinely "best rated" as well as popular.
        if request.page <= 1 {
            for region in ["US", "GB"] {
                for kind in [MediaKind::Movie, MediaKind::Tv] {
                    let client = client.clone();
                    let mut params = vec![("region".to_string(), region.to_string())];
                    params.extend(crate::home::certificate_params(kind));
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
                    let list = crate::home::discover_request(kind, params);
                    tasks.spawn(async move { client.page(&list, 1).await });
                }
            }
        }
        let mut merged: Vec<Title> = Vec::new();
        let mut total = 0u32;
        while let Some(joined) = tasks.join_next().await {
            match joined {
                Ok(Ok((titles, count))) => {
                    total = total.max(count);
                    merged.extend(titles);
                }
                Ok(Err(error)) => log::warn!("discover failed: {error}"),
                Err(error) => log::warn!("discover task failed: {error}"),
            }
        }
        if !merged.is_empty() {
            let merged = if request.mature {
                crate::mature::filter(client.clone(), merged).await
            } else {
                merged
            };
            let pages = total.max(1);
            return Ok((crate::recommend::rank(merged, PAGE_ITEMS), pages));
        }
    }

    let mut kinds: Vec<MediaKind> = Vec::new();
    match filters.kind {
        1 => kinds.push(MediaKind::Movie),
        2 => kinds.push(MediaKind::Tv),
        _ => {
            kinds.push(MediaKind::Movie);
            kinds.push(MediaKind::Tv);
        }
    }

    let mut pages: Vec<u32> = Vec::new();
    let mut results: Vec<Vec<Title>> = Vec::new();
    for kind in kinds {
        let genre = GENRES
            .get(filters.genre)
            .copied()
            .unwrap_or(("Any", None, None));
        let genre_id = match kind {
            MediaKind::Movie => genre.1,
            MediaKind::Tv => genre.2,
        };
        // A genre this kind does not carry: nothing to show for it.
        if filters.genre > 0 && genre_id.is_none() {
            continue;
        }
        let params = discover_params(kind, filters, genre_id);
        let list = crate::home::discover_request(kind, params);

        // Two TMDb pages feed one page on screen, so the ranker has twice the
        // candidates to choose from and the grid still advances a page at a
        // time.
        let first = request.page.saturating_mul(2).saturating_sub(1).max(1);
        let mut tasks = tokio::task::JoinSet::new();
        for page in [first, first + 1] {
            let client = client.clone();
            let list = list.clone();
            tasks.spawn(async move { client.page(&list, page).await });
        }

        let mut merged: Vec<Title> = Vec::new();
        let mut total = 0u32;
        while let Some(joined) = tasks.join_next().await {
            match joined {
                Ok(Ok((titles, count))) => {
                    total = total.max(count);
                    merged.extend(titles);
                }
                Ok(Err(error)) => log::warn!("discover {kind:?} failed: {error}"),
                Err(error) => log::warn!("discover {kind:?} task failed: {error}"),
            }
        }
        if merged.is_empty() {
            continue;
        }
        pages.push(total);
        results.push(merged);
    }

    if results.is_empty() {
        return Err(tmdb::Error::Status(502));
    }

    // Interleave so "All" never shows twenty movies before the first show.
    let mut merged: Vec<Title> = Vec::new();
    let longest = results.iter().map(|titles| titles.len()).max().unwrap_or(0);
    for index in 0..longest {
        for list in &results {
            if let Some(title) = list.get(index) {
                merged.push(title.clone());
            }
        }
    }

    let merged = if request.mature {
        crate::mature::filter(client.clone(), merged).await
    } else {
        merged
    };

    // Two TMDb pages were consumed for every one shown.
    let total_pages = pages.into_iter().min().unwrap_or(1).div_ceil(2).max(1);
    Ok((crate::recommend::rank(merged, PAGE_ITEMS), total_pages))
}

/// Re-reads the watched store onto the cards on screen, so a finished title
/// grows its eye without the grid reloading.
pub fn refresh_marks(ui: &Weak<MainWindow>) {
    let ui = ui.clone();
    let _ = ui.upgrade_in_event_loop(|ui| {
        let store = crate::storage::watched::store();
        let rows = ui.get_discover_rows();
        for index in 0..rows.row_count() {
            let Some(cells) = rows.row_data(index) else {
                continue;
            };
            let Some(model) = cells.as_any().downcast_ref::<VecModel<Poster>>() else {
                continue;
            };
            for column in 0..model.row_count() {
                if let Some(mut poster) = model.row_data(column) {
                    let watched = store.has_title(
                        poster.id.max(0) as u64,
                        MediaKind::from_code(poster.kind),
                    );
                    if poster.watched != watched {
                        poster.watched = watched;
                        model.set_row_data(column, poster);
                    }
                }
            }
        }
    });
}

fn discover_params(
    kind: MediaKind,
    filters: Filters,
    genre_id: Option<u32>,
) -> Vec<(String, String)> {
    let mut params: Vec<(String, String)> = Vec::new();
    let (newest, year_key) = match kind {
        MediaKind::Movie => ("primary_release_date.desc", "primary_release_year"),
        MediaKind::Tv => ("first_air_date.desc", "first_air_date_year"),
    };
    match filters.sort {
        1 => {
            params.push(("sort_by".into(), "vote_average.desc".into()));
            params.push(("vote_count.gte".into(), "300".into()));
        }
        2 => params.push(("sort_by".into(), newest.into())),
        _ => params.push(("sort_by".into(), "popularity.desc".into())),
    }

    // Nothing under seven stars, ever: the rating pills can raise the bar but
    // never lower it (D69).
    let floor = filters.min_rating().max(crate::recommend::MIN_RATING);
    params.push(("vote_average.gte".into(), format!("{floor:.1}")));
    // A 7.0 from five votes is noise, so the pool needs a real audience.
    params.push(("vote_count.gte".into(), "150".into()));

    // Nothing unreleased. TMDb's popularity lists happily lead with films that
    // open next year, so the ceiling goes on every query that does not already
    // pin a year (D67).
    if filters.year == 0 {
        let key = match kind {
            MediaKind::Movie => "primary_release_date.lte",
            MediaKind::Tv => "first_air_date.lte",
        };
        params.push((key.into(), crate::tmdb::today()));
    }

    if let Some(genre) = genre_id {
        params.push(("with_genres".into(), genre.to_string()));
    }

    match filters.year {
        0 => {}
        1..=7 => {
            let year = 2027u32.saturating_sub(filters.year as u32);
            params.push((year_key.to_string(), year.to_string()));
        }
        decade => {
            let start = match decade {
                8 => 2010,
                9 => 2000,
                _ => 1990,
            };
            let prefix = match kind {
                MediaKind::Movie => "primary_release_date",
                MediaKind::Tv => "first_air_date",
            };
            params.push((format!("{prefix}.gte"), format!("{start}-01-01")));
            params.push((format!("{prefix}.lte"), format!("{}-12-31", start + 9)));
        }
    }
    params
}

fn matches_kind(filter: usize, kind: MediaKind) -> bool {
    match filter {
        1 => kind == MediaKind::Movie,
        2 => kind == MediaKind::Tv,
        _ => true,
    }
}

fn matches_year(filter: usize, year: Option<u16>) -> bool {
    if filter == 0 {
        return true;
    }
    let Some(year) = year else { return false };
    match filter {
        1..=7 => year as u32 == 2027u32.saturating_sub(filter as u32),
        8 => (2010..2020).contains(&year),
        9 => (2000..2010).contains(&year),
        _ => (1990..2000).contains(&year),
    }
}

fn load_posters(ui: Weak<MainWindow>, titles: Vec<Title>) {
    let Some(loader) = crate::services::loader() else {
        return;
    };
    for title in titles {
        let Some(path) = title.poster_path.clone() else {
            continue;
        };
        let url = tmdb::image_url(tmdb::POSTER_SIZE, &path);
        let weak = ui.clone();
        let loader = loader.clone();
        let id = title.id as i32;
        crate::app::runtime().spawn(async move {
            let Ok(decoded) = loader.load(&url, tmdb::POSTER_TARGET_WIDTH).await else {
                return;
            };
            let _ = weak.upgrade_in_event_loop(move |ui| {
                let image = decoded.to_slint_image();
                let rows = ui.get_discover_rows();
                for row in 0..rows.row_count() {
                    let Some(cells) = rows.row_data(row) else { continue };
                    let Some(model) = cells.as_any().downcast_ref::<VecModel<Poster>>() else {
                        continue;
                    };
                    for col in 0..model.row_count() {
                        if let Some(mut poster) = model.row_data(col) {
                            if poster.id == id {
                                poster.poster = image.clone();
                                model.set_row_data(col, poster);
                            }
                        }
                    }
                }
            });
        });
    }
}
