#![cfg(target_os = "android")]

//! Player (architecture.md §10).
//!
//! Rust decides *what* plays: it resolves sources through the engine, ranks
//! them, and falls back down the list when ExoPlayer rejects one. It also owns
//! the subtitle and quality choices, resume positions, progress saving and the
//! next-episode hand-off. Kotlin only owns the SurfaceView and the ExoPlayer
//! instance; it reports state back through one JNI callback.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use jni::objects::{JClass, JString};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel, Weak};

use crate::models::{MediaKind, StreamSource, SubtitleTrack};
use crate::storage::progress::{store as progress, Entry};
use crate::MainWindow;

mod bridge;
mod startup;

static OPEN: AtomicBool = AtomicBool::new(false);
/// Bumped on every open and every close. A resolve that finishes after the
/// player was closed — or after another title was opened — compares the epoch
/// it captured and drops its result, so nothing starts playing over the tabs.
static OPEN_EPOCH: AtomicU64 = AtomicU64::new(0);
static UI: OnceLock<Weak<MainWindow>> = OnceLock::new();
static SESSION: Mutex<Option<Session>> = Mutex::new(None);

/// `Auto` means uncapped: ExoPlayer's adaptive selector already picks for the
/// bandwidth. Capping here hid every rendition above the cap from the quality
/// menu, which is why 1080p never appeared (D52).
const AUTO_MAX_HEIGHT: u32 = 0;

/// Played past this and the title counts as watched (D53).
const WATCHED_FRACTION: f32 = 0.90;

/// What is playing, so progress and Next Episode can work.
#[derive(Debug, Clone)]
pub struct Target {
    pub kind: MediaKind,
    pub id: u64,
    pub name: String,
    pub poster_path: Option<String>,
    pub season: Option<u16>,
    pub episode: Option<u16>,
    pub episode_name: Option<String>,
    /// Next episode of the same show, when the detail screen knew it.
    pub next: Option<Box<Target>>,
    /// Opened by tapping a Continue Watching card: leaving the player returns
    /// to this title's detail page (D54).
    pub from_continue: bool,
}

impl Target {
    pub fn movie(id: u64, name: &str, poster_path: Option<String>) -> Self {
        Self {
            kind: MediaKind::Movie,
            id,
            name: name.to_string(),
            poster_path,
            season: None,
            episode: None,
            episode_name: None,
            next: None,
            from_continue: false,
        }
    }

    pub fn episode(
        id: u64,
        show: &str,
        poster_path: Option<String>,
        season: u16,
        episode: u16,
        episode_name: &str,
    ) -> Self {
        Self {
            kind: MediaKind::Tv,
            id,
            name: show.to_string(),
            poster_path,
            season: Some(season),
            episode: Some(episode),
            episode_name: Some(episode_name.to_string()),
            next: None,
            from_continue: false,
        }
    }

    /// The watched-store entry for exactly what played.
    fn watched_entry(&self) -> crate::storage::watched::Entry {
        crate::storage::watched::Entry {
            id: self.id,
            kind: self.kind,
            name: self.name.clone(),
            poster_path: self.poster_path.clone(),
            season: self.season,
            episode: self.episode,
            watched_at: 0,
        }
    }

    fn request(&self) -> Request {
        match (self.season, self.episode) {
            (Some(season), Some(episode)) => Request::Episode {
                id: self.id,
                season,
                episode,
            },
            _ => Request::Movie { id: self.id },
        }
    }

    fn entry(&self, position_ms: u64, duration_ms: u64) -> Entry {
        Entry {
            id: self.id,
            kind: self.kind,
            name: self.name.clone(),
            poster_path: self.poster_path.clone(),
            season: self.season,
            episode: self.episode,
            episode_name: self.episode_name.clone(),
            position_ms,
            duration_ms,
            updated_at: 0,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub enum Request {
    Movie { id: u64 },
    Episode { id: u64, season: u16, episode: u16 },
}

struct Session {
    sources: Vec<StreamSource>,
    order: Vec<usize>,
    rank: usize,
    token: String,
    target: Target,
    subtitles: Vec<SubtitleTrack>,
    position: u64,
    duration: u64,
    playing: bool,
    saved_position: u64,
    /// Index into the subtitle menu (0 = Off).
    subtitle: usize,
    /// Index into the quality menu (0 = Auto).
    quality: usize,
    qualities: Vec<u32>,
    /// Target of the last seek and when it was issued. Ticks that still report
    /// the old position are ignored until the player catches up, which is what
    /// stopped the bar snapping to the end and back after a skip (D55).
    seek: Option<(u64, std::time::Instant)>,
}

// Event kinds, mirrored in PlayerBridge.kt.
const EVENT_READY: i32 = 0;
const EVENT_TICK: i32 = 1;
const EVENT_BUFFERING: i32 = 2;
const EVENT_PLAYING: i32 = 3;
const EVENT_ENDED: i32 = 4;
const EVENT_ERROR: i32 = 5;
/// The bridge reports the video's pixel size; the app drives picture size from
/// `aspect`, so nothing consumes it.
const EVENT_VIDEO_SIZE: i32 = 6;
const EVENT_TRACKS: i32 = 7;
const EVENT_CUES: i32 = 8;
const EVENT_AUDIO: i32 = 9;
/// The first frame is on screen: the end of the start-up measurement.
const EVENT_FIRST_FRAME: i32 = 10;

/// Language picked in the subtitle menu, remembered for the next episode
/// (empty = Off). Not persisted across launches.
static SUBTITLE_CHOICE: OnceLock<Mutex<String>> = OnceLock::new();

fn subtitle_choice() -> &'static Mutex<String> {
    SUBTITLE_CHOICE.get_or_init(|| Mutex::new(String::new()))
}

/// True once the remembered caption language has been seeded from Settings.
static CAPTION_SEEDED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The audio languages the current stream offers, in menu order.
fn audio_codes() -> &'static Mutex<Vec<String>> {
    static CODES: OnceLock<Mutex<Vec<String>>> = OnceLock::new();
    CODES.get_or_init(|| Mutex::new(Vec::new()))
}

/// Applies the caption language chosen in Settings to the titles opened next.
pub fn set_default_caption(language: &str) {
    CAPTION_SEEDED.store(true, Ordering::Relaxed);
    *subtitle_choice().lock().unwrap_or_else(|p| p.into_inner()) = language.to_string();
}

/// Menu index of `language` in `tracks`, or None when it is Off/absent.
fn subtitle_index(tracks: &[SubtitleTrack], language: &str) -> Option<usize> {
    if language.is_empty() {
        return None;
    }
    let mut index = 0;
    let mut seen: Vec<String> = Vec::new();
    for track in tracks {
        let code = if track.language.is_empty() {
            "und".to_string()
        } else {
            track.language.clone()
        };
        if seen.contains(&code) {
            continue;
        }
        seen.push(code.clone());
        index += 1;
        if code == language {
            return Some(index);
        }
    }
    None
}

pub fn is_open() -> bool {
    OPEN.load(Ordering::Relaxed)
}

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

    ui.on_player_close({
        let weak = weak.clone();
        move || close(&weak)
    });
    ui.on_player_toggle_play({
        let weak = weak.clone();
        move || toggle_play(&weak)
    });
    ui.on_player_seek({
        let weak = weak.clone();
        move |fraction| seek_fraction(&weak, fraction)
    });
    ui.on_player_skip({
        let weak = weak.clone();
        move |delta| skip(&weak, delta)
    });
    ui.on_player_toggle_lock({
        let weak = weak.clone();
        move || toggle_lock(&weak)
    });
    ui.on_player_cycle_aspect({
        let weak = weak.clone();
        move || cycle_aspect(&weak)
    });
    ui.on_player_toggle_controls({
        let weak = weak.clone();
        move || toggle_controls(&weak)
    });
    ui.on_player_open_menu({
        let weak = weak.clone();
        move |menu| {
            log::debug!("menu: {menu}");
            let _ = weak.upgrade_in_event_loop(move |ui| ui.set_player_menu(menu));
        }
    });
    ui.on_player_pick_subtitle({
        let weak = weak.clone();
        move |index| pick_subtitle(&weak, index)
    });
    let weak = ui.as_weak();
    ui.on_player_pick_audio({
        let weak = weak.clone();
        move |index| pick_audio(&weak, index)
    });

    ui.on_player_pick_quality({
        let weak = weak.clone();
        move |index| pick_quality(&weak, index)
    });
    ui.on_player_next({
        let weak = weak.clone();
        move || play_next(&weak)
    });
}

// ------------------------------------------------------------ opening ------

pub fn open_movie(ui: &Weak<MainWindow>, id: u64, title: &str, poster_path: Option<String>) {
    let target = Target::movie(id, title, poster_path);
    open_target(ui, target, 0);
}

/// Resumes from a Continue Watching entry at its exact saved position.
pub fn open_entry(ui: &Weak<MainWindow>, entry: Entry) {
    let target = Target {
        kind: entry.kind,
        id: entry.id,
        name: entry.name.clone(),
        poster_path: entry.poster_path.clone(),
        season: entry.season,
        episode: entry.episode,
        episode_name: entry.episode_name.clone(),
        next: None,
        from_continue: true,
    };
    open_target(ui, target, entry.position_ms);
}

/// `movie:<id>` / `tv:<id>:s<season>:e<episode>`, the same key the resolve
/// cache will use from S4 on.
fn target_key(target: &Target) -> String {
    match (target.season, target.episode) {
        (Some(season), Some(episode)) => format!("tv:{}:{season}:{episode}", target.id),
        _ => format!("movie:{}", target.id),
    }
}

pub fn open_target(ui: &Weak<MainWindow>, target: Target, start_ms: u64) {
    // A trace still open here belongs to a title that never rendered (rapid
    // navigation or an abandoned resolve): close it before starting this one.
    startup::abandon("superseded by a new open");
    startup::begin(target_key(&target));
    OPEN.store(true, Ordering::Relaxed);
    let epoch = OPEN_EPOCH.fetch_add(1, Ordering::Relaxed) + 1;
    *SESSION.lock().unwrap_or_else(|p| p.into_inner()) = None;
    *FINISHED.lock().unwrap_or_else(|p| p.into_inner()) = None;
    CONTROLS_EPOCH.fetch_add(1, Ordering::Relaxed);
    // The app is portrait; watching is landscape. The activity stays alive
    // across the rotation (configChanges), so this is just a request.
    bridge::set_landscape(true);

    let label = match (target.season, target.episode) {
        (Some(season), Some(episode)) => match target.episode_name.as_deref() {
            Some(name) if !name.is_empty() => {
                format!("{}  \u{b7}  S{season}E{episode} \u{b7} {name}", target.name)
            }
            _ => format!("{}  \u{b7}  S{season}E{episode}", target.name),
        },
        _ => target.name.clone(),
    };

    let resume = start_ms;
    let has_next = target.next.is_some();
    let title: SharedString = label.into();
    let _ = ui.upgrade_in_event_loop(move |ui| {
        ui.set_player_open(true);
        ui.set_player_title(title);
        ui.set_player_loading(true);
        ui.set_player_error(SharedString::new());
        ui.set_player_playing(false);
        ui.set_player_buffering(false);
        ui.set_player_controls(true);
        ui.set_player_menu(0);
        ui.set_player_progress(0.0);
        ui.set_player_time_label(if resume > 0 {
            format!("Resuming at {}", clock(resume)).into()
        } else {
            "0:00".into()
        });
        ui.set_player_has_next(has_next);
        ui.set_player_caption(SharedString::new());
        ui.set_player_subtitle_labels(ModelRc::new(VecModel::from(Vec::<SharedString>::new())));
        ui.set_player_subtitle_label("Subtitles".into());
        ui.set_player_subtitle(0);
        ui.set_player_aspect(0);
        ui.set_player_quality_labels(ModelRc::new(VecModel::from(vec![
            SharedString::from("Auto"),
        ])));
        ui.set_player_quality(0);
        ui.set_player_audio_labels(ModelRc::new(VecModel::from(Vec::<SharedString>::new())));
        ui.set_player_audio(0);
    });
    audio_codes()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clear();
    bridge::set_controls_visible(true);
    // Every title opens fitted: centred and scaled until one edge touches.
    bridge::set_aspect_mode(0);

    let weak = ui.clone();
    crate::app::runtime().spawn(async move {
        let provider = crate::cinepro::StreamProvider::shared();
        let resolved = match target.request() {
            Request::Movie { id } => provider.resolve_movie(id).await,
            Request::Episode { id, season, episode } => {
                provider.resolve_episode(id, season, episode).await
            }
        };
        startup::mark("resolved");

        // Leaving the player while the engine was still resolving must not
        // start a session: the platform player would play with no page over it.
        if !is_open() || OPEN_EPOCH.load(Ordering::Relaxed) != epoch {
            log::info!("resolve finished after the player closed; dropping it");
            startup::abandon("player closed during resolve");
            return;
        }

        match resolved {
            Ok(media) => {
                let order = rank_sources(&media.sources);
                let token = crate::engine::launch_config().token.clone();
                let subtitles = media.subtitles.clone();
                let has_next = target.next.is_some();
                *SESSION.lock().unwrap_or_else(|p| p.into_inner()) = Some(Session {
                    sources: media.sources,
                    order,
                    rank: 0,
                    token,
                    target,
                    subtitles: subtitles.clone(),
                    position: start_ms,
                    duration: 0,
                    playing: false,
                    saved_position: start_ms,
                    subtitle: 0,
                    quality: 0,
                    qualities: Vec::new(),
                    seek: None,
                });

                let labels = subtitle_labels(&subtitles);
                if !CAPTION_SEEDED.swap(true, Ordering::Relaxed) {
                    *subtitle_choice().lock().unwrap_or_else(|p| p.into_inner()) =
                        crate::storage::settings::caption_language();
                }
                let remembered = subtitle_choice()
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .clone();
                let chosen = subtitle_index(&subtitles, &remembered);
                log::info!(
                    "subtitles at open: remembered {:?} -> menu index {:?} of {}",
                    remembered,
                    chosen,
                    labels.len()
                );
                let chosen_label: SharedString = chosen
                    .and_then(|index| labels.get(index).cloned())
                    .unwrap_or_else(|| "Subtitles".into());
                let subtitle_index = chosen.unwrap_or(0);
                {
                    let mut session = SESSION.lock().unwrap_or_else(|p| p.into_inner());
                    if let Some(session) = session.as_mut() {
                        session.subtitle = subtitle_index;
                    }
                }
                let ui_for_labels = weak.clone();
                let _ = ui_for_labels.upgrade_in_event_loop(move |ui| {
                    ui.set_player_subtitle_labels(ModelRc::new(VecModel::from(labels)));
                    ui.set_player_subtitle(subtitle_index as i32);
                    ui.set_player_subtitle_label(chosen_label);
                    ui.set_player_has_next(has_next);
                });

                prepare_current(start_ms);
            }
            Err(error) => {
                log::warn!("could not resolve sources: {error:?}");
                fail(&weak, &error.message());
            }
        }
    });
}

/// Resolve a source ahead of time so tapping Watch is instant. The engine
/// caches the response for an hour, so the prefetch is free once it lands.
/// Warms the engine for a Continue Watching entry, so resuming skips the scrape.
pub fn prefetch_entry(entry: &Entry) {
    match (entry.season, entry.episode) {
        (Some(season), Some(episode)) => prefetch(Request::Episode {
            id: entry.id,
            season,
            episode,
        }),
        _ => prefetch(Request::Movie { id: entry.id }),
    }
}

pub fn prefetch(request: Request) {
    let key = match request {
        Request::Movie { id } => format!("movie:{id}"),
        Request::Episode { id, season, episode } => format!("tv:{id}:{season}:{episode}"),
    };
    static SEEN: OnceLock<Mutex<Vec<String>>> = OnceLock::new();
    let seen = SEEN.get_or_init(|| Mutex::new(Vec::new()));
    {
        let mut seen = seen.lock().unwrap_or_else(|p| p.into_inner());
        if seen.iter().any(|entry| entry == &key) {
            return;
        }
        seen.push(key.clone());
        if seen.len() > 40 {
            seen.remove(0);
        }
    }

    crate::app::runtime().spawn(async move {
        let provider = crate::cinepro::StreamProvider::shared();
        let started = std::time::Instant::now();
        let result = match request {
            Request::Movie { id } => provider.resolve_movie(id).await,
            Request::Episode { id, season, episode } => {
                provider.resolve_episode(id, season, episode).await
            }
        };
        match result {
            Ok(media) => log::info!(
                "prefetched {key}: {} sources in {} ms",
                media.sources.len(),
                started.elapsed().as_millis()
            ),
            Err(error) => log::debug!("prefetch {key} failed: {error:?}"),
        }
    });
}

fn subtitle_labels(tracks: &[SubtitleTrack]) -> Vec<SharedString> {
    let mut labels: Vec<SharedString> = vec!["Off".into()];
    let mut seen: Vec<String> = Vec::new();
    for track in tracks {
        let language = if track.language.is_empty() {
            "und".to_string()
        } else {
            track.language.clone()
        };
        if seen.contains(&language) {
            continue;
        }
        seen.push(language);
        let label = if track.label.is_empty() {
            language_name(&track.language)
        } else {
            track.label.clone()
        };
        labels.push(label.into());
    }
    labels
}

fn language_name(code: &str) -> String {
    match code {
        "en" | "eng" => "English".into(),
        "es" | "spa" => "Spanish".into(),
        "fr" | "fre" | "fra" => "French".into(),
        "de" | "ger" | "deu" => "German".into(),
        "it" | "ita" => "Italian".into(),
        "pt" | "por" => "Portuguese".into(),
        "ar" | "ara" => "Arabic".into(),
        "hi" | "hin" => "Hindi".into(),
        "ja" | "jpn" => "Japanese".into(),
        "ko" | "kor" => "Korean".into(),
        "ru" | "rus" => "Russian".into(),
        "zh" | "chi" | "zho" => "Chinese".into(),
        other => other.to_uppercase(),
    }
}

fn rank_sources(sources: &[StreamSource]) -> Vec<usize> {
    let mut order: Vec<usize> = (0..sources.len()).collect();
    order.sort_by_key(|&index| {
        let source = &sources[index];
        let score = quality_score(&source.quality);
        let playable = if source.streamable { 1 } else { 0 };
        let hls = if source.is_hls() { 1 } else { 0 };
        std::cmp::Reverse((playable, score, hls))
    });
    order
}

fn quality_score(quality: &str) -> u32 {
    let digits: String = quality.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().unwrap_or(0)
}

// ---------------------------------------------------------- preparing ------

fn prepare_current(start_ms: u64) {
    if !is_open() {
        return;
    }
    let payload = {
        let session = SESSION.lock().unwrap_or_else(|p| p.into_inner());
        let Some(session) = session.as_ref() else { return };
        let Some(&index) = session.order.get(session.rank) else { return };
        let source = &session.sources[index];
        let subtitles = serde_json::json!(session
            .subtitles
            .iter()
            .map(|track| serde_json::json!({
                "url": track.url,
                "language": track.language,
                "label": track.label,
            }))
            .collect::<Vec<_>>())
        .to_string();
        (source.url.clone(), source.is_hls(), session.token.clone(), subtitles)
    };

    log::info!(
        "preparing {} source at {} ms",
        if payload.1 { "HLS" } else { "progressive" },
        start_ms
    );
    startup::mark("prepare");
    bridge::prepare(
        &payload.0,
        payload.1,
        start_ms,
        &payload.2,
        &payload.3,
        startup::current(),
    );
    bridge::set_max_video_height(AUTO_MAX_HEIGHT);
    // A track is auto-selected while the menu says Off unless we say otherwise,
    // and the language picked for the previous episode carries over.
    let language = subtitle_choice()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone();
    bridge::set_subtitle_language(&language);
    // English by default: every source this app resolves carries Italian audio
    // first, so the preference is what makes playback start in English when the
    // stream has it at all.
    let audio = crate::storage::settings::audio_language();
    bridge::set_audio_language(&audio);
}

fn prepare_next_rank(reason: &str) {
    let position = {
        let mut session = SESSION.lock().unwrap_or_else(|p| p.into_inner());
        let Some(session) = session.as_mut() else { return };
        session.rank += 1;
        if session.rank >= session.order.len() {
            None
        } else {
            Some(session.position)
        }
    };
    match position {
        Some(position) => {
            log::warn!("source failed ({reason}); falling back to the next ranked source");
            prepare_current(position);
        }
        None => {
            log::error!("every source failed; last error: {reason}");
            if let Some(ui) = UI.get() {
                fail(ui, &format!("Playback failed: {reason}"));
            }
        }
    }
}

fn fail(ui: &Weak<MainWindow>, message: &str) {
    let message: SharedString = message.into();
    let _ = ui.upgrade_in_event_loop(move |ui| {
        ui.set_player_loading(false);
        ui.set_player_playing(false);
        ui.set_player_buffering(false);
        ui.set_player_controls(true);
        ui.set_player_error(message);
    });
}

// ------------------------------------------------------------ progress ------

/// Title whose progress entry was already dropped, so parking at the end of a
/// finished film does not rewrite the store every few seconds.
static FINISHED: Mutex<Option<(u64, MediaKind)>> = Mutex::new(None);

fn save_progress(force: bool) {
    let snapshot = {
        let session = SESSION.lock().unwrap_or_else(|p| p.into_inner());
        let Some(session) = session.as_ref() else { return };
        if session.duration == 0 {
            return;
        }
        if !force && session.position.abs_diff(session.saved_position) < 5_000 {
            return;
        }
        Some((
            session.target.clone(),
            session.position,
            session.duration,
        ))
    };
    let Some((target, position, duration)) = snapshot else { return };

    {
        let mut session = SESSION.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(session) = session.as_mut() {
            session.saved_position = position;
        }
    }

    let fraction = position as f32 / duration as f32;
    let key = (target.id, target.kind);
    let mut finished = FINISHED.lock().unwrap_or_else(|p| p.into_inner());
    if fraction >= WATCHED_FRACTION {
        if *finished != Some(key) {
            // 90% is "watched": the resume entry goes, the eye arrives.
            progress().remove(target.id, target.kind);
            crate::storage::watched::store().mark(target.watched_entry());
            log::info!("finished {} at {}%", target.name, (fraction * 100.0) as u32);
            *finished = Some(key);
        }
    } else if position >= crate::continue_watching::MIN_RESUME_MS {
        *finished = None;
        progress().save(target.entry(position, duration));
    }
}

fn refresh_rows() {
    if let Some(ui) = UI.get() {
        crate::continue_watching::refresh(ui);
    }
}

// ------------------------------------------------------------- events ------

fn set_progress(ui: &MainWindow, position_ms: u64, duration_ms: u64) {
    let duration = duration_ms as f32 / 1000.0;
    let position = position_ms as f32 / 1000.0;
    ui.set_player_progress(if duration > 0.0 {
        (position / duration).clamp(0.0, 1.0)
    } else {
        0.0
    });
    ui.set_player_time_label(format!("{} / {}", clock(position_ms), clock(duration_ms)).into());
}

fn clock(ms: u64) -> String {
    let total = ms / 1000;
    let (hours, minutes, seconds) = (total / 3600, (total % 3600) / 60, total % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

fn handle_event(ui: &MainWindow, kind: i32, a: u64, b: u64, message: String) {
    if kind != EVENT_TICK {
        log::info!("player event kind={kind} open={}", is_open());
    }
    if !is_open() {
        return;
    }
    let weak = ui.as_weak();

    match kind {
        // The first frame is the end of the measurement: one line with every
        // stage on it, so a run is attributable from the log alone.
        EVENT_FIRST_FRAME => startup::finish("frame"),
        EVENT_READY => {
            startup::mark("ready");
            // `b` is where playback actually is: on a seek-induced READY this
            // is the seek target, so the bar no longer jumps to the end.
            {
                let mut session = SESSION.lock().unwrap_or_else(|p| p.into_inner());
                if let Some(session) = session.as_mut() {
                    session.duration = a;
                    if b > 0 {
                        session.position = b;
                    }
                    session.seek = None;
                }
            }
            ui.set_player_loading(false);
            ui.set_player_error(SharedString::new());
            ui.set_player_buffering(false);
            set_progress(ui, if b > 0 { b.min(a.max(1)) } else { 0 }, a);
            set_controls(ui, true);
            bridge::play();
        }
        EVENT_TICK => {
            let (playing, settled) = {
                let mut session = SESSION.lock().unwrap_or_else(|p| p.into_inner());
                match session.as_mut() {
                    Some(session) => {
                        session.position = a;
                        if b > 0 {
                            session.duration = b;
                        }
                        // A tick that arrives mid-seek still describes the old
                        // position: skip the bar until the player is near the
                        // target, or the seek has clearly been handled.
                        let settled = match session.seek {
                            Some((target, at)) => {
                                let near = a.abs_diff(target) < 1_500;
                                let old = at.elapsed() > std::time::Duration::from_millis(1_200);
                                if near || old {
                                    session.seek = None;
                                    true
                                } else {
                                    false
                                }
                            }
                            None => true,
                        };
                        (session.playing, settled)
                    }
                    None => return,
                }
            };
            if settled {
                set_progress(ui, a, b);
            }
            if playing {
                save_progress(false);
            }
        }
        EVENT_BUFFERING => {
            ui.set_player_buffering(a == 1);
        }
        EVENT_PLAYING => {
            let playing = a == 1;
            {
                let mut session = SESSION.lock().unwrap_or_else(|p| p.into_inner());
                if let Some(session) = session.as_mut() {
                    session.playing = playing;
                }
            }
            ui.set_player_playing(playing);
            if playing {
                ui.set_player_buffering(false);
                if ui.get_player_controls() {
                    set_controls(ui, true);
                }
            } else {
                // Paused: this is a natural moment to persist the position.
                save_progress(true);
            }
        }
        EVENT_ENDED => {
            ui.set_player_playing(false);
            ui.set_player_controls(true);
            save_progress(true);
            if crate::storage::settings::autoplay() {
                play_next(&weak);
            } else {
                log::info!("autoplay off: staying on the finished episode");
            }
        }
        EVENT_ERROR => {
            log::warn!("player error {a}: {message}");
            ui.set_player_buffering(false);
            prepare_next_rank(&message);
        }
        EVENT_TRACKS => {
            apply_tracks(ui, &message);
        }
        EVENT_AUDIO => {
            apply_audio(ui, &message);
        }
        EVENT_CUES => {
            // Captions are drawn by Slint in a solid strip under the picture,
            // the only region the video surface does not cover (D34).
            ui.set_player_caption(message.as_str().into());
        }
        EVENT_VIDEO_SIZE => {}
        _ => {}
    }
}

/// `"1080,720,480|720"` — the heights the stream offers and the one in use.
fn apply_tracks(ui: &MainWindow, payload: &str) {
    let (list, _selected) = payload.split_once('|').unwrap_or((payload, ""));
    let mut heights: Vec<u32> = list
        .split(',')
        .filter_map(|value| value.trim().parse::<u32>().ok())
        .filter(|height| *height > 0)
        .collect();
    heights.sort_unstable_by(|a, b| b.cmp(a));
    heights.dedup();

    {
        let mut session = SESSION.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(session) = session.as_mut() {
            session.qualities = heights.clone();
        }
    }

    let mut labels: Vec<SharedString> = vec!["Auto".into()];
    labels.extend(heights.iter().map(|h| format!("{h}p").into()));
    ui.set_player_quality_labels(ModelRc::new(VecModel::from(labels)));
}

/// `"0|en,it"` — the language the stream picked, then everything it carries.
fn apply_audio(ui: &MainWindow, payload: &str) {
    let (selected, list) = payload.split_once('|').unwrap_or((payload, ""));
    let codes: Vec<String> = list
        .split(',')
        .map(|code| code.trim().to_string())
        .filter(|code| !code.is_empty())
        .collect();
    if codes.is_empty() {
        return;
    }
    let labels: Vec<SharedString> = codes
        .iter()
        .map(|code| {
            if code == "und" {
                "Original".to_string().into()
            } else {
                format!("{} ({code})", language_name(code)).into()
            }
        })
        .collect();
    let index = selected.trim().parse::<usize>().unwrap_or(0);
    log::info!("audio tracks: {} ({})", codes.join(","), index);
    *audio_codes().lock().unwrap_or_else(|p| p.into_inner()) = codes;
    let count = labels.len();
    ui.set_player_audio_labels(ModelRc::new(VecModel::from(labels)));
    ui.set_player_audio(index.min(count.saturating_sub(1)) as i32);
}

fn pick_audio(ui: &Weak<MainWindow>, index: i32) {
    let code = audio_codes()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .get(index.max(0) as usize)
        .cloned()
        .unwrap_or_default();
    log::info!("audio: {code}");
    bridge::set_audio_language(&code);
    let _ = ui.upgrade_in_event_loop(move |ui| {
        ui.set_player_audio(index.max(0));
        ui.set_player_menu(0);
    });
}

// ------------------------------------------------------------ actions ------

fn toggle_play(_ui: &Weak<MainWindow>) {
    let playing = UI
        .get()
        .and_then(|weak| weak.upgrade())
        .map(|ui| ui.get_player_playing())
        .unwrap_or(false);
    if playing {
        bridge::pause();
    } else {
        bridge::play();
    }
}

fn seek_fraction(ui: &Weak<MainWindow>, fraction: f32) {
    let duration = SESSION
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .as_ref()
        .map(|session| session.duration)
        .unwrap_or(0);
    if duration == 0 {
        return;
    }
    let target = (fraction.clamp(0.0, 1.0) as f64 * duration as f64) as u64;
    log::info!("seek to {target} ms ({:.0}%)", fraction * 100.0);
    commit_seek(ui, target, duration);
}

fn skip(ui: &Weak<MainWindow>, delta: i32) {
    let (position, duration) = {
        let session = SESSION.lock().unwrap_or_else(|p| p.into_inner());
        match session.as_ref() {
            Some(session) => (session.position, session.duration),
            None => return,
        }
    };
    let target = if delta < 0 {
        position.saturating_sub(delta.unsigned_abs() as u64)
    } else {
        position.saturating_add(delta as u64)
    };
    let target = if duration > 0 { target.min(duration) } else { target };
    commit_seek(ui, target, duration);
}

/// Moves the bar to the target at once and asks the player to follow, so the
/// two agree from the first frame of the seek.
fn commit_seek(ui: &Weak<MainWindow>, target: u64, duration: u64) {
    {
        let mut session = SESSION.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(session) = session.as_mut() {
            session.position = target;
            session.saved_position = target;
            session.seek = Some((target, std::time::Instant::now()));
        }
    }
    if let Some(window) = ui.upgrade() {
        set_progress(&window, target, duration.max(1));
    }
    bridge::seek_to(target);
}

fn pick_subtitle(ui: &Weak<MainWindow>, index: i32) {
    let (language, label) = {
        let mut session = SESSION.lock().unwrap_or_else(|p| p.into_inner());
        let Some(session) = session.as_mut() else { return };
        if index <= 0 {
            session.subtitle = 0;
            (String::new(), "Off".to_string())
        } else {
            let mut seen: Vec<String> = Vec::new();
            let mut chosen: Option<(String, String)> = None;
            for track in &session.subtitles {
                let language = if track.language.is_empty() {
                    "und".to_string()
                } else {
                    track.language.clone()
                };
                if seen.contains(&language) {
                    continue;
                }
                seen.push(language.clone());
                if seen.len() == index as usize {
                    let label = if track.label.is_empty() {
                        language_name(&track.language)
                    } else {
                        track.label.clone()
                    };
                    chosen = Some((language, label));
                    break;
                }
            }
            match chosen {
                Some(value) => {
                    session.subtitle = index as usize;
                    value
                }
                None => return,
            }
        }
    };

    log::info!("subtitles: {label}");
    *subtitle_choice().lock().unwrap_or_else(|p| p.into_inner()) = language.clone();
    bridge::set_subtitle_language(&language);
    let index = index.max(0);
    let label: SharedString = label.into();
    let _ = ui.upgrade_in_event_loop(move |ui| {
        ui.set_player_subtitle(index);
        ui.set_player_subtitle_label(label);
        ui.set_player_menu(0);
    });
}

fn pick_quality(ui: &Weak<MainWindow>, index: i32) {
    let height = {
        let mut session = SESSION.lock().unwrap_or_else(|p| p.into_inner());
        let Some(session) = session.as_mut() else { return };
        let height = if index <= 0 {
            0
        } else {
            session
                .qualities
                .get(index as usize - 1)
                .copied()
                .unwrap_or(0)
        };
        session.quality = index.max(0) as usize;
        height
    };

    let cap = if height == 0 { AUTO_MAX_HEIGHT } else { height };
    log::info!("quality: {cap}p cap");
    bridge::set_max_video_height(cap);
    let index = index.max(0);
    let _ = ui.upgrade_in_event_loop(move |ui| {
        ui.set_player_quality(index);
        ui.set_player_menu(0);
    });
}

/// Closes the current episode (marking it finished) and starts the next one.
fn play_next(ui: &Weak<MainWindow>) {
    let next = {
        let session = SESSION.lock().unwrap_or_else(|p| p.into_inner());
        session.as_ref().and_then(|session| session.target.next.clone())
    };
    let Some(next) = next else {
        log::info!("no next episode");
        return;
    };
    log::info!(
        "advancing to S{}E{}",
        next.season.unwrap_or(0),
        next.episode.unwrap_or(0)
    );
    open_target(ui, *next, 0);
}

/// Bumped on every controls change, so a stale auto-hide task does nothing.
static CONTROLS_EPOCH: AtomicU64 = AtomicU64::new(0);

fn set_controls(ui: &MainWindow, visible: bool) {
    ui.set_player_controls(visible);
    bridge::set_controls_visible(visible);
    CONTROLS_EPOCH.fetch_add(1, Ordering::Relaxed);
    if !visible {
        return;
    }

    let epoch = CONTROLS_EPOCH.load(Ordering::Relaxed);
    let weak = ui.as_weak();
    crate::app::runtime().spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(4)).await;
        if CONTROLS_EPOCH.load(Ordering::Relaxed) != epoch {
            return;
        }
        let _ = weak.upgrade_in_event_loop(move |ui| {
            // Never hide the bars while a menu is open.
            if is_open() && ui.get_player_playing() && ui.get_player_menu() == 0 {
                ui.set_player_controls(false);
                bridge::set_controls_visible(false);
                CONTROLS_EPOCH.fetch_add(1, Ordering::Relaxed);
            }
        });
    });
}

fn toggle_controls(ui: &Weak<MainWindow>) {
    if let Some(window) = ui.upgrade() {
        // A tap closes an open menu first.
        if window.get_player_menu() != 0 {
            window.set_player_menu(0);
            return;
        }
        let visible = !window.get_player_controls();
        log::info!("controls {}", if visible { "shown" } else { "hidden" });
        set_controls(&window, visible);
    }
}

fn toggle_lock(ui: &Weak<MainWindow>) {
    let locked = UI
        .get()
        .and_then(|weak| weak.upgrade())
        .map(|ui| ui.get_player_locked())
        .unwrap_or(false);
    let next = !locked;
    bridge::set_orientation_locked(next);
    let _ = ui.upgrade_in_event_loop(move |ui| ui.set_player_locked(next));
}

/// Fit → crop → stretch → fit. Kotlin owns the surface rectangle; Rust only
/// decides which of the three it should be, and mirrors it for the glyph.
fn cycle_aspect(ui: &Weak<MainWindow>) {
    let current = UI
        .get()
        .and_then(|weak| weak.upgrade())
        .map(|ui| ui.get_player_aspect())
        .unwrap_or(0);
    let next = (current + 1) % 3;
    bridge::set_aspect_mode(next as u32);
    log::info!(
        "picture size {}",
        match next {
            1 => "crop",
            2 => "stretch",
            _ => "fit",
        }
    );
    let _ = ui.upgrade_in_event_loop(move |ui| ui.set_player_aspect(next));
}

fn close(ui: &Weak<MainWindow>) {
    // Persist before tearing the player down: this is the "exit" save.
    save_progress(true);
    let target = SESSION
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .as_ref()
        .map(|session| session.target.clone());
    OPEN.store(false, Ordering::Relaxed);
    OPEN_EPOCH.fetch_add(1, Ordering::Relaxed);
    startup::abandon("player closed");
    *SESSION.lock().unwrap_or_else(|p| p.into_inner()) = None;
    CONTROLS_EPOCH.fetch_add(1, Ordering::Relaxed);
    bridge::release();
    bridge::set_landscape(false);
    let _ = ui.upgrade_in_event_loop(|ui| {
        ui.set_player_open(false);
        ui.set_player_playing(false);
        ui.set_player_loading(false);
        ui.set_player_error(SharedString::new());
        ui.set_player_menu(0);
        ui.set_player_caption(SharedString::new());
    });
    refresh_rows();
    crate::home::refresh_marks(ui);
    crate::discover::refresh_marks(ui);

    // Resuming from Continue Watching lands back on the title's detail page, so
    // Back leads into the app instead of all the way out of the player.
    if let Some(target) = target {
        if target.from_continue {
            crate::detail::open(ui, target.id, target.kind);
        }
    }
}

// --------------------------------------------------------------- JNI ------

/// Called once by `MainActivity.onCreate` with the `PlayerBridge` object.
#[no_mangle]
pub extern "system" fn Java_cc_swift_MainActivity_nativeInitPlayer(
    mut env: jni::JNIEnv,
    _this: jni::objects::JObject,
    bridge_object: jni::objects::JObject,
) {
    bridge::init(&mut env, bridge_object);
}

/// Called by `PlayerBridge` for every player event.
#[no_mangle]
pub extern "system" fn Java_cc_swift_PlayerBridge_nativeEvent(
    mut env: jni::JNIEnv,
    _class: JClass,
    kind: jni::sys::jint,
    a: jni::sys::jlong,
    b: jni::sys::jlong,
    text: JString,
) {
    let message: String = env.get_string(&text).map(|s| s.into()).unwrap_or_default();
    let Some(ui) = UI.get().cloned() else { return };
    let _ = ui.upgrade_in_event_loop(move |ui| {
        handle_event(&ui, kind, a.max(0) as u64, b.max(0) as u64, message);
    });
}
