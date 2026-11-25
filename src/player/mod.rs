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

use crate::models::{MediaKind, ResolvedMedia, StreamSource, SubtitleTrack};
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

fn decodable_by_default() -> bool {
    true
}

#[derive(Debug, Clone, Default, serde::Deserialize)]
struct AudioTrack {
    /// Position in the menu: the bridge's own track order.
    #[serde(default)]
    index: usize,
    #[serde(default)]
    language: String,
    #[serde(default)]
    label: String,
    #[serde(default)]
    codec: String,
    /// Media3 reports -1 when the stream does not say; kept signed so the
    /// report is readable instead of failing to parse.
    #[serde(default)]
    channels: i32,
    #[serde(default)]
    selected: bool,
    /// False when the bridge's decoder list has no entry for the track's
    /// codec. Such a track cannot be heard on this device, so the menu does
    /// not offer it and the source ranking avoids it.
    #[serde(default = "decodable_by_default")]
    decodable: bool,
}

#[derive(Debug, Default, serde::Deserialize)]
struct AudioPayload {
    #[serde(default)]
    selected: i64,
    #[serde(default)]
    tracks: Vec<AudioTrack>,
    /// The report comes from STATE_READY: selection is settled, so `selected`
    /// below zero really means "no audio track this device can decode".
    #[serde(default)]
    ready: bool,
}

struct Session {
    sources: Vec<StreamSource>,
    order: Vec<usize>,
    rank: usize,
    token: String,
    target: Target,
    /// The title's own language from TMDb. The audio preference is built from
    /// it, so a dub never wins just because it is first in the file.
    original_language: String,
    /// Audio tracks the bridge last reported, in the player's own order.
    audio_tracks: Vec<AudioTrack>,
    /// Menu row → index in `audio_tracks`. Only tracks this device can decode
    /// are listed, so the menu's count is the number of tracks that can be
    /// heard rather than the number the container carries.
    audio_menu: Vec<usize>,
    /// Source ranks already left behind because their audio was unusable. The
    /// retry walks forward through every remaining source that declares a
    /// wanted language instead of giving up after one switch; the list is what
    /// keeps that walk from ever going backwards or repeating a source.
    audio_tried: Vec<usize>,
    /// The (source rank, menu index) this session has already asked the player
    /// to switch to, so a track report does not trigger the same request again
    /// and turn into a loop. `None` means nothing was forced yet.
    audio_forced: Option<(usize, usize)>,
    subtitles: Vec<SubtitleTrack>,
    position: u64,
    duration: u64,
    playing: bool,
    saved_position: u64,
    /// Index into the subtitle menu (0 = Off).
    subtitle: usize,
    /// Index into the quality menu (0 = Auto).
    quality: usize,
    /// The height the player may not exceed, in lines. 0 is Auto (no cap); it
    /// starts from the saved preference and any pick in the menu replaces it
    /// for this session.
    cap: u32,
    /// The Quality menu: one step per source in ranked order, plus any
    /// rendition the playing stream offers by itself.
    quality_steps: Vec<QualityStep>,
    /// Target of the last seek and when it was issued. Ticks that still report
    /// the old position are ignored until the player catches up, which is what
    /// stopped the bar snapping to the end and back after a skip (D55).
    seek: Option<(u64, std::time::Instant)>,
}

/// One row of the Quality menu: a height, and the source that has to be
/// playing for it to be reached. `None` means the step is a cap on the current
/// stream (Auto, or a rendition the playing manifest offers by itself).
#[derive(Debug, Clone, Copy)]
struct QualityStep {
    height: u32,
    rank: Option<usize>,
}

/// Decoders the device reported, named the way the engine names codecs
/// (`avc`, `hevc`, `aac`, `eac3`, …). Empty lists mean "not known", which
/// keeps the ranking exactly as it was before the list existed.
#[derive(Debug, Default)]
struct DeviceCodecs {
    video: std::collections::HashSet<String>,
    audio: std::collections::HashSet<String>,
}

fn device_codecs() -> &'static DeviceCodecs {
    static CODECS: OnceLock<DeviceCodecs> = OnceLock::new();
    CODECS.get_or_init(|| {
        let Some(text) = bridge::codec_support() else {
            return DeviceCodecs::default();
        };
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
            log::warn!("unreadable decoder report: {text}");
            return DeviceCodecs::default();
        };
        let list = |key: &str| -> std::collections::HashSet<String> {
            value
                .get(key)
                .and_then(|value| value.as_array())
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|item| item.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default()
        };
        let codecs = DeviceCodecs {
            video: list("video"),
            audio: list("audio"),
        };
        let mut video: Vec<&str> = codecs.video.iter().map(String::as_str).collect();
        let mut audio: Vec<&str> = codecs.audio.iter().map(String::as_str).collect();
        video.sort_unstable();
        audio.sort_unstable();
        log::info!(
            "device decoders: video={} audio={}",
            video.join(","),
            audio.join(",")
        );
        codecs
    })
}

/// Whether the device says it can decode this source's video. An unknown
/// codec (the provider did not say) never counts against a source.
fn video_playable(source: &StreamSource) -> bool {
    let codecs = device_codecs();
    source.codec.is_empty() || codecs.video.is_empty() || codecs.video.contains(&source.codec)
}

/// Same for the sound, from the codecs the engine read out of the file. A
/// source whose only audio is E-AC-3 on a device with no E-AC-3 decoder would
/// play a silent picture, so it ranks below one that can be heard.
fn audio_playable(source: &StreamSource) -> bool {
    let codecs = device_codecs();
    source.audio_codecs.is_empty()
        || codecs.audio.is_empty()
        || source
            .audio_codecs
            .iter()
            .any(|codec| codecs.audio.contains(codec))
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
/// The subtitle languages the stream itself carries, e.g. `"en,de"`.
const EVENT_TEXT: i32 = 11;

/// Language picked in the subtitle menu, remembered for the next episode
/// (empty = Off). Not persisted across launches.
static SUBTITLE_CHOICE: OnceLock<Mutex<String>> = OnceLock::new();

fn subtitle_choice() -> &'static Mutex<String> {
    SUBTITLE_CHOICE.get_or_init(|| Mutex::new(String::new()))
}

/// True once the remembered caption language has been seeded from Settings.
static CAPTION_SEEDED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The audio language the viewer picked for one title (`key` → code). Keyed by
/// title rather than global so switching source, falling back or resuming the
/// same title keeps the sound that was chosen, while another title starts from
/// its own original language instead of inheriting a dub preference.
fn audio_choice() -> &'static Mutex<(String, String)> {
    static CHOICE: OnceLock<Mutex<(String, String)>> = OnceLock::new();
    CHOICE.get_or_init(|| Mutex::new((String::new(), String::new())))
}

fn chosen_audio(key: &str) -> String {
    let choice = audio_choice().lock().unwrap_or_else(|p| p.into_inner());
    if choice.0 == key {
        choice.1.clone()
    } else {
        String::new()
    }
}

fn remember_audio(key: &str, code: &str) {
    *audio_choice().lock().unwrap_or_else(|p| p.into_inner()) = (key.to_string(), code.to_string());
}

/// The audio languages to ask the player for, best first. The title's own
/// language leads (an English title should sound English even when the file
/// lists Hindi first), an explicit menu pick outranks it, and English is the
/// last fallback. A stream carrying none of these still plays its default.
fn audio_preference(original: &str, key: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut push = |code: &str| {
        if let Some(code) = crate::languages::normalize(code) {
            if !out.contains(&code) {
                out.push(code);
            }
        }
    };
    let chosen = chosen_audio(key);
    if !chosen.is_empty() {
        push(&chosen);
    }
    push(original);
    if chosen.is_empty() {
        push(&crate::storage::settings::audio_language());
    }
    push("en");
    out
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
        let code = subtitle_code(track);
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

    bridge::set_controls_visible(true);
    // Every title opens fitted: centred and scaled until one edge touches.
    bridge::set_aspect_mode(0);

    // Advancing from one episode to the next left the previous one playing
    // under the spinner until the new source had resolved. Pausing here stops
    // the sound and the picture the instant Next is pressed; the bridge is
    // released again by the next prepare.
    bridge::pause();

    let weak = ui.clone();
    crate::app::runtime().spawn(async move {
        let provider = crate::cinepro::StreamProvider::shared();
        // Resolve with retries: a transient empty answer (provider blip) used
        // to strand the user on "No sources" even though the title had worked a
        // minute earlier. `StreamProvider::get` turns an empty list into
        // `ProviderError::Empty`, so both shapes count as "try again".
        let no_sources = |result: &Result<ResolvedMedia, crate::cinepro::ProviderError>| {
            match result {
                Err(crate::cinepro::ProviderError::Empty) => true,
                Ok(media) => media.sources.is_empty(),
                _ => false,
            }
        };
        let mut resolved = match target.request() {
            Request::Movie { id } => provider.resolve_movie(id).await,
            Request::Episode { id, season, episode } => {
                provider.resolve_episode(id, season, episode).await
            }
        };
        // One retry only: an empty answer is the engine's complete scrape
        // finding nothing, and a second retry only doubled the wait before the
        // "no sources" answer. A single retry still catches a transient blip.
        let mut attempt = 0;
        while attempt < 1 && no_sources(&resolved) {
            attempt += 1;
            log::warn!("resolve returned no sources; retrying");
            tokio::time::sleep(std::time::Duration::from_millis(600)).await;
            if !is_open() || OPEN_EPOCH.load(Ordering::Relaxed) != epoch {
                return;
            }
            resolved = match target.request() {
                Request::Movie { id } => provider.resolve_movie(id).await,
                Request::Episode { id, season, episode } => {
                    provider.resolve_episode(id, season, episode).await
                }
            };
        }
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
                let key = target_key(&target);
                let preferred = audio_preference(&media.original_language, &key);
                let token = crate::engine::launch_config().token.clone();
                let order = rank_sources(&media.sources, &preferred, &token).await;
                log::info!(
                    "ranked {} sources (original audio {:?}): {}",
                    media.sources.len(),
                    media.original_language,
                    order
                        .iter()
                        .map(|&index| {
                            let source = &media.sources[index];
                            format!(
                                "{} {} {} aud={} {}",
                                source.quality,
                                if source.is_hls() { "HLS" } else { "file" },
                                host_of(&source.url),
                                if source.audio.is_empty() {
                                    "?".to_string()
                                } else {
                                    source.audio.join("+")
                                },
                                if source.codec.is_empty() {
                                    "?"
                                } else {
                                    source.codec.as_str()
                                }
                            )
                        })
                        .collect::<Vec<_>>()
                        .join(", ")
                );
                let subtitles = media.subtitles.clone();
                let has_next = target.next.is_some();
                *SESSION.lock().unwrap_or_else(|p| p.into_inner()) = Some(Session {
                    sources: media.sources,
                    order,
                    rank: 0,
                    token,
                    target,
                    original_language: media.original_language.clone(),
                    audio_tracks: Vec::new(),
                    audio_menu: Vec::new(),
                    audio_tried: Vec::new(),
                    audio_forced: None,
                    subtitles: subtitles.clone(),
                    position: start_ms,
                    duration: 0,
                    playing: false,
                    saved_position: start_ms,
                    subtitle: 0,
                    quality: 0,
                    cap: crate::storage::settings::default_quality(),
                    quality_steps: Vec::new(),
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
                // The quality menu is known before playback starts: every
                // scraped source's height, so the menu lists the whole title's
                // ladder from the first frame instead of only the stream that
                // happened to start.
                let (quality_labels, quality_selected) = {
                    let mut session = SESSION.lock().unwrap_or_else(|p| p.into_inner());
                    match session.as_mut() {
                        Some(session) => {
                            let steps = quality_steps(session, &[]);
                            let labels = quality_labels(session, &steps);
                            let selected = if session.cap > 0 {
                                steps
                                    .iter()
                                    .position(|step| step.height <= session.cap)
                                    .map(|index| index + 1)
                                    .unwrap_or(0)
                            } else {
                                0
                            };
                            session.quality_steps = steps;
                            (labels, selected)
                        }
                        None => (Vec::new(), 0),
                    }
                };
                let ui_for_labels = weak.clone();
                let _ = ui_for_labels.upgrade_in_event_loop(move |ui| {
                    ui.set_player_subtitle_labels(ModelRc::new(VecModel::from(labels)));
                    ui.set_player_subtitle(subtitle_index as i32);
                    ui.set_player_subtitle_label(chosen_label);
                    ui.set_player_has_next(has_next);
                    ui.set_player_quality_labels(ModelRc::new(VecModel::from(quality_labels)));
                    ui.set_player_quality(quality_selected as i32);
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
            Err(error) => {
                log::debug!("prefetch {key} failed: {error:?}");
                // A failed prefetch must not stay "seen": the next time this
                // title is shown it deserves another try.
                if let Ok(mut seen) = SEEN.get_or_init(|| Mutex::new(Vec::new())).lock() {
                    seen.retain(|entry| entry != &key);
                }
            }
        }
    });
}

fn subtitle_labels(tracks: &[SubtitleTrack]) -> Vec<SharedString> {
    let mut labels: Vec<SharedString> = vec!["Off".into()];
    let mut seen: Vec<String> = Vec::new();
    for track in tracks {
        let code = subtitle_code(track);
        if seen.contains(&code) {
            continue;
        }
        seen.push(code.clone());
        labels.push(subtitle_label(track, &code).into());
    }
    labels
}

fn language_name(code: &str) -> String {
    crate::languages::display_name(code)
}

/// The language a subtitle track really is. The engine's subtitle list often
/// carries only a display label and no `language`, and treating every one of
/// those as "und" collapsed the whole list into a single menu entry, hiding
/// every subtitle but the first (and making a pick select nothing). The label
/// is the fallback, so English/German/Greek stay three separate choices.
fn subtitle_code(track: &SubtitleTrack) -> String {
    crate::languages::normalize(&track.language)
        .or_else(|| crate::languages::code_for_name(&track.label).map(str::to_string))
        .unwrap_or_else(|| "und".to_string())
}

/// What the Subtitles menu calls a track: the provider's label when it has one,
/// otherwise the language name.
fn subtitle_label(track: &SubtitleTrack, code: &str) -> String {
    let clean = crate::languages::strip_qualifier(&track.label);
    if !clean.is_empty() {
        clean.to_string()
    } else if code == "und" {
        "Subtitles".to_string()
    } else {
        language_name(code)
    }
}

fn primary_score(source: &StreamSource, preferred: &[String]) -> (i32, i32, i32, u32, i32, i32, i32) {
    let score = quality_score(&source.quality);
    let playable = if source.streamable { 1 } else { 0 };
    let audio = if source.audio.iter().any(|code| {
        crate::languages::normalize(code)
            .map(|code| preferred.contains(&code))
            .unwrap_or(false)
    }) {
        1
    } else {
        0
    };
    let video = if video_playable(source) { 1 } else { 0 };
    let sound = if audio_playable(source) { 1 } else { 0 };
    let codec = match source.codec.as_str() {
        "hevc" | "av1" => 0,
        _ => 1,
    };
    let hls = if source.is_hls() { 1 } else { 0 };
    (playable, video, sound, score, audio, codec, hls)
}

async fn rank_sources(sources: &[StreamSource], preferred: &[String], token: &str) -> Vec<usize> {
    // One source: nothing to probe and nothing to reorder.
    if sources.len() < 2 {
        return (0..sources.len()).collect();
    }
    // Probe each source for time-to-first-byte so the fastest (nearest) server
    // is tried first and dead ones fall to the back. Probes run in parallel
    // with a short cap so a single slow host cannot stall the whole open.
    // Mozilla roots, not the Android platform verifier: reqwest's default rustls
    // setup panics on Android (rustls-platform-verifier needs JVM glue).
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let provider = std::sync::Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let tls = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map(|b| b.with_root_certificates(roots).with_no_client_auth())
        .ok();
    let mut builder = reqwest::Client::builder()
        .timeout(std::time::Duration::from_millis(450))
        .connect_timeout(std::time::Duration::from_millis(300));
    if let Some(tls) = tls {
        builder = builder.use_preconfigured_tls(tls);
    }
    let client = builder.build().unwrap_or_else(|_| reqwest::Client::new());
    let mut latencies = vec![u128::MAX; sources.len()];
    let mut set = tokio::task::JoinSet::new();
    for (i, source) in sources.iter().enumerate() {
        let client = client.clone();
        let url = source.url.clone();
        let headers = source.headers.clone();
        let token = token.to_string();
        set.spawn(async move {
            let start = std::time::Instant::now();
            let mut req = client.get(&url);
            for (k, v) in &headers {
                req = req.header(k, v);
            }
            // Proxy URLs sit behind the engine's token gate; without the token
            // the probe gets 403, no source looks faster than another, and the
            // ranking silently ignored latency.
            let loopback = url.starts_with("http://127.0.0.1")
                || url.starts_with("http://localhost");
            if loopback && !token.is_empty() {
                req = req.header("X-Swift-Token", token);
            }
            req = req.header("Range", "bytes=0-0");
            let result = tokio::time::timeout(
                std::time::Duration::from_millis(450),
                req.send(),
            )
            .await;
            match result {
                Ok(Ok(resp)) => {
                    let status = resp.status().as_u16();
                    if status == 200 || status == 206 || status == 302 || status == 301 {
                        Some((i, start.elapsed().as_millis()))
                    } else {
                        None
                    }
                }
                _ => None,
            }
        });
    }
    while let Some(joined) = set.join_next().await {
        if let Ok(Some((i, ms))) = joined {
            latencies[i] = ms;
        }
    }

    let mut order: Vec<usize> = (0..sources.len()).collect();
    order.sort_by(|&a, &b| {
        let pa = primary_score(&sources[a], preferred);
        let pb = primary_score(&sources[b], preferred);
        // Higher primary score first; then lower latency; then original index.
        pb.cmp(&pa)
            .then(latencies[a].cmp(&latencies[b]))
            .then(a.cmp(&b))
    });
    order
}

/// Host of a stream URL: the log line names the backend that really served the
/// source, which an aggregate list of URLs otherwise hides.
fn host_of(url: &str) -> &str {
    url.split("//")
        .nth(1)
        .and_then(|rest| rest.split('/').next())
        .unwrap_or("-")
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
        // The language is sent as the normalised code, and the label as the
        // text to show: Kotlin then assigns each side-loaded track the same
        // language the menu picked, so `setPreferredTextLanguage` finds it.
        let subtitles = serde_json::json!(session
            .subtitles
            .iter()
            .map(|track| {
                let code = subtitle_code(track);
                serde_json::json!({
                    "url": track.url,
                    "language": code,
                    "label": subtitle_label(track, &code),
                })
            })
            .collect::<Vec<_>>())
        .to_string();
        (
            source.url.clone(),
            source.is_hls(),
            session.token.clone(),
            subtitles,
            session.cap,
            format!(
                "{} {} from {}",
                if source.quality.is_empty() {
                    "unknown"
                } else {
                    source.quality.as_str()
                },
                if source.is_hls() { "HLS" } else { "progressive" },
                host_of(&source.url)
            ),
            serde_json::to_string(&source.headers).unwrap_or_default(),
        )
    };

    log::info!("preparing {} source at {} ms", payload.5, start_ms);
    // Before prepare, not after: the player's first track selection is what can
    // fail on a codec the device lacks, and a file whose default track is AC-3
    // would die there even when it also carries AAC.
    let preferred = {
        let session = SESSION.lock().unwrap_or_else(|p| p.into_inner());
        match session.as_ref() {
            Some(session) => audio_preference(
                &session.original_language,
                &target_key(&session.target),
            ),
            None => return,
        }
    };
    log::info!("audio preference: {}", preferred.join(","));
    bridge::set_audio_language(&preferred.join(","));
    startup::mark("prepare");
    bridge::prepare(
        &payload.0,
        payload.1,
        start_ms,
        &payload.2,
        &payload.3,
        startup::current(),
        &payload.6,
    );
    bridge::set_max_video_height(payload.4);
    // A track is auto-selected while the menu says Off unless we say otherwise,
    // and the language picked for the previous episode carries over.
    let language = subtitle_choice()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone();
    bridge::set_subtitle_language(&language);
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
            // Stay on the player page and say so, instead of closing the player
            // under the user (which read as a crash). The error page has its own
            // Back button, and system Back still closes the player.
            if let Some(ui) = UI.get() {
                fail(ui, "This title isn't available right now.");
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
        EVENT_TEXT => {
            apply_text_tracks(ui, &message);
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

/// Every quality the title can play, best first: one step per ranked source
/// (so an extra provider at the same height is its own choice instead of
/// vanishing into a duplicate row), plus any rendition the playing stream
/// offers by itself.
fn quality_steps(session: &Session, live: &[u32]) -> Vec<QualityStep> {
    let mut steps: Vec<QualityStep> = Vec::new();
    for (position, &index) in session.order.iter().enumerate() {
        let source = &session.sources[index];
        let height = source_height(source);
        if height > 0 {
            steps.push(QualityStep {
                height,
                rank: Some(position),
            });
        }
    }
    for height in live {
        if !steps.iter().any(|step| step.height == *height) {
            steps.push(QualityStep {
                height: *height,
                rank: None,
            });
        }
    }
    steps.sort_by(|a, b| b.height.cmp(&a.height));
    steps
}

/// The height a source really shows: the engine's own reading first, then the
/// best rendition its manifest declares.
fn source_height(source: &StreamSource) -> u32 {
    let own = quality_score(&source.quality);
    if own > 0 {
        own
    } else {
        source.heights.first().copied().unwrap_or(0)
    }
}

/// Menu rows. Two sources at the same height are two steps, numbered S1, S2,
/// ... so the user can tell them apart without a host name.
fn quality_labels(_session: &Session, steps: &[QualityStep]) -> Vec<SharedString> {
    let mut labels: Vec<SharedString> = vec!["Auto".into()];
    for (i, step) in steps.iter().enumerate() {
        let same_height = steps
            .iter()
            .filter(|other| other.height == step.height)
            .count();
        let mut label = format!("{}p", step.height);
        if same_height > 1 {
            // Sequential number among the steps of this height, in menu order.
            let n = steps[..=i]
                .iter()
                .filter(|other| other.height == step.height)
                .count();
            label.push_str(&format!(" S{}", n));
        }
        labels.push(label.into());
    }
    labels
}

/// `"1080,720,480|720"` — the heights the stream offers and the one in use.
fn apply_tracks(ui: &MainWindow, payload: &str) {
    let (list, _selected) = payload.split_once('|').unwrap_or((payload, ""));
    let live: Vec<u32> = list
        .split(',')
        .filter_map(|value| value.trim().parse::<u32>().ok())
        .filter(|height| *height > 0)
        .collect();

    let (labels, selected) = {
        let mut session = SESSION.lock().unwrap_or_else(|p| p.into_inner());
        let Some(session) = session.as_mut() else { return };
        let steps = quality_steps(session, &live);
        let labels = quality_labels(session, &steps);
        // The saved cap decides what the menu starts on: the best step it
        // allows. A pick in the menu has already set `quality` and wins over it.
        let selected = if session.quality > 0 && session.quality <= steps.len() {
            session.quality
        } else if session.cap > 0 {
            steps
                .iter()
                .position(|step| step.height <= session.cap)
                .map(|index| index + 1)
                .unwrap_or(0)
        } else {
            0
        };
        session.quality_steps = steps;
        (labels, selected)
    };

    ui.set_player_quality_labels(ModelRc::new(VecModel::from(labels)));
    ui.set_player_quality(selected as i32);
}

/// `"en,de"` — the text tracks baked into the stream. The engine's subtitle
/// list only knows side-loaded files, so without this an HLS stream whose
/// subtitles are in the manifest offered no subtitle menu at all.
fn apply_text_tracks(ui: &MainWindow, payload: &str) {
    let codes: Vec<String> = payload
        .split(',')
        .filter_map(crate::languages::normalize)
        .collect();
    if codes.is_empty() {
        return;
    }

    let (labels, index) = {
        let mut session = SESSION.lock().unwrap_or_else(|p| p.into_inner());
        let Some(session) = session.as_mut() else { return };
        for code in codes {
            if session
                .subtitles
                .iter()
                .any(|track| subtitle_code(track) == code)
            {
                continue;
            }
            log::info!("embedded subtitle track: {code}");
            // No URL: the track is already inside the stream, so choosing it
            // only needs the language preference. An empty URL keeps it out of
            // the side-loaded list.
            session.subtitles.push(SubtitleTrack {
                url: String::new(),
                language: code,
                label: String::new(),
            });
        }
        let remembered = subtitle_choice()
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        let index = subtitle_index(&session.subtitles, &remembered).unwrap_or(0);
        session.subtitle = index;
        (subtitle_labels(&session.subtitles), index)
    };

    ui.set_player_subtitle_labels(ModelRc::new(VecModel::from(labels)));
    ui.set_player_subtitle(index as i32);
}

/// What the Audio menu calls one track: a short language name (`"Eng"`,
/// `"Hin"`), and `"Track 2"` when the container does not say. Two tracks in
/// one language are numbered by the caller, so the menu stays readable.
fn audio_label(track: &AudioTrack, position: usize) -> String {
    let code = crate::languages::normalize(&track.language).unwrap_or_else(|| "und".into());
    if code == "und" {
        format!("Track {}", position + 1)
    } else {
        crate::languages::short_name(&code)
    }
}

/// `{"selected":0,"tracks":[{index,language,label,codec,channels,selected}]}` —
/// every audio track the stream really has, exactly as the bridge enumerates
/// them. One menu row per track: the old payload was a list of language codes,
/// deduplicated, so three `und` tracks collapsed into one and the menu could
/// not select any of them.
fn apply_audio(ui: &MainWindow, payload: &str) {
    let Ok(payload) = serde_json::from_str::<AudioPayload>(payload) else {
        log::warn!("unreadable audio track report: {payload}");
        return;
    };
    if payload.tracks.is_empty() {
        // A source without audio (or one whose only audio this device cannot
        // decode and the player muted): the next report fills the menu again,
        // and a stale row must not select a track of the previous source.
        {
            let mut session = SESSION.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(session) = session.as_mut() {
                session.audio_menu.clear();
                session.audio_tracks.clear();
            }
        }
        ui.set_player_audio_labels(ModelRc::new(VecModel::from(Vec::<SharedString>::new())));
        ui.set_player_audio(0);
        return;
    }

    let (labels, selected, preferred, retry, force, has_decodable) = {
        let mut session = SESSION.lock().unwrap_or_else(|p| p.into_inner());
        let Some(session) = session.as_mut() else { return };
        let preferred = audio_preference(
            &session.original_language,
            &target_key(&session.target),
        );
        let rank = session.rank;

        // Only tracks this device can decode are offered. A menu row that plays
        // silence is worse than a shorter menu, and the count then matches what
        // can actually be heard — a title whose five audio tracks are all
        // E-AC-3 on a device without an E-AC-3 decoder listed five and played
        // none of them.
        let mut menu: Vec<usize> = (0..payload.tracks.len())
            .filter(|&index| payload.tracks[index].decodable)
            .collect();
        if menu.is_empty() {
            menu = (0..payload.tracks.len()).collect();
        }

        let mut labels: Vec<SharedString> = Vec::new();
        let mut used: Vec<String> = Vec::new();
        for &position in &menu {
            let mut label = audio_label(&payload.tracks[position], position);
            if used.contains(&label) {
                let mut n = 2;
                while used.contains(&format!("{label} ({n})")) {
                    n += 1;
                }
                label = format!("{label} ({n})");
            }
            used.push(label.clone());
            labels.push(label.into());
        }

        // The track the preference asks for, in preference order. Media3's own
        // pick is reported in `selected`, but it is not always available or
        // correct, and it is the reason an English title started in Hindi: the
        // first track of the container won. Selecting the wanted track
        // explicitly leaves no room for that.
        let desired = preferred
            .iter()
            .find_map(|code| {
                menu.iter().copied().find(|&index| {
                    crate::languages::normalize(&payload.tracks[index].language).as_deref()
                        == Some(code.as_str())
                })
            })
            .or_else(|| menu.first().copied());
        let reported = if payload.selected >= 0 {
            menu.iter()
                .position(|&index| index == payload.selected as usize)
        } else {
            None
        };
        let selected = reported.unwrap_or_else(|| {
            desired
                .and_then(|index| menu.iter().position(|&row| row == index))
                .unwrap_or(0)
        });
        // Media3's own pick may already be a wanted language (it honoured the
        // preference); switching to a different track of the same language
        // would only make the renderer re-initialise for nothing. A selected
        // track the device cannot decode does not count as preferred: it is
        // the silent case this selection exists to fix.
        // -1 means Media3 has no track selected at all: that is not a
        // preferred pick, so the wanted track still has to be forced.
        let selected_is_preferred = (payload.selected >= 0)
            .then(|| payload.tracks.get(payload.selected as usize))
            .flatten()
            .filter(|track| track.decodable)
            .and_then(|track| crate::languages::normalize(&track.language))
            .map(|code| preferred.contains(&code))
            .unwrap_or(false);
        let force = match desired {
            Some(index)
                if !selected_is_preferred
                    && payload.selected != index as i64
                    && session.audio_forced != Some((rank, index)) =>
            {
                session.audio_forced = Some((rank, index));
                Some(index)
            }
            _ => None,
        };
        session.audio_tracks = payload.tracks.clone();
        session.audio_menu = menu.clone();

        // The source carries none of the languages this viewer wants. Another
        // source may declare one (the engine reads container tags and manifest
        // renditions), so that source is tried instead of silently playing a
        // dub. Only once: a loop between sources would never settle.
        let matched = payload.tracks.iter().any(|track| {
            track.decodable
                && crate::languages::normalize(&track.language)
                    .map(|code| preferred.contains(&code))
                    .unwrap_or(false)
        });
        let has_decodable = payload.tracks.iter().any(|track| track.decodable);
        let known = payload
            .tracks
            .iter()
            .filter_map(|track| crate::languages::normalize(&track.language))
            .any(|code| code != "und");
        // An unselected audio group at READY is a file whose every audio codec
        // this device lacks (AC-3/E-AC-3 are missing on many devices): a silent
        // 1080p picture is not a usable source when another one has sound.
        let unmatched = !matched || (payload.ready && !has_decodable);
        let mut retry = None;
        if unmatched && (known || payload.ready) {
            // Nothing decodable at all: any source that declares audio is worth
            // a try, whatever language it is in. That is the case where the
            // picture plays silently, and silence is worse than a dub.
            let want_any = payload.ready && !has_decodable;
            for position in session.rank + 1..session.order.len() {
                if session.audio_tried.contains(&position) {
                    continue;
                }
                let source = &session.sources[session.order[position]];
                let declares = source.audio.iter().any(|code| {
                    crate::languages::normalize(code)
                        .map(|code| preferred.contains(&code))
                        .unwrap_or(false)
                });
                if (declares || (want_any && !source.audio.is_empty()))
                    && audio_playable(source)
                {
                    retry = Some((position, session.position));
                    break;
                }
            }
        }
        if let Some((position, _)) = retry {
            session.audio_tried.push(position);
            session.rank = position;
        }
        (labels, selected, preferred, retry, force, has_decodable)
    };

    log::info!(
        "audio tracks: {} selected={} preferred={}",
        payload
            .tracks
            .iter()
            .map(|track| {
                let code = crate::languages::normalize(&track.language)
                    .unwrap_or_else(|| "und".into());
                let codec = if track.codec.is_empty() {
                    String::new()
                } else {
                    format!("/{}", track.codec)
                };
                // `!` marks a track this device cannot decode: it is in the
                // container but not in the menu.
                let mark = if track.decodable { "" } else { "!" };
                format!("{code}{codec}{mark}")
            })
            .collect::<Vec<_>>()
            .join(","),
        selected,
        preferred.join(",")
    );
    let count = labels.len();
    ui.set_player_audio_labels(ModelRc::new(VecModel::from(labels)));
    ui.set_player_audio(selected.min(count.saturating_sub(1)) as i32);

    if let Some(index) = force {
        log::info!("selecting audio track {index} for preference {}", preferred.join(","));
        bridge::select_audio(index);
    }
    if payload.ready && !has_decodable {
        log::warn!("no audio track of this source could be decoded");
    }
    if let Some((_, position)) = retry {
        log::warn!(
            "this source has no {} audio; trying the next source that declares it",
            preferred.join(",")
        );
        prepare_current(position);
    }
}

fn pick_audio(ui: &Weak<MainWindow>, index: i32) {
    let index = index.max(0) as usize;
    let (code, label, key, position) = {
        let session = SESSION.lock().unwrap_or_else(|p| p.into_inner());
        let Some(session) = session.as_ref() else { return };
        // The menu only lists tracks this device can decode, so its rows are
        // not the player's track indices.
        let Some(&position) = session.audio_menu.get(index) else {
            return;
        };
        let Some(track) = session.audio_tracks.get(position) else {
            return;
        };
        (
            crate::languages::normalize(&track.language).unwrap_or_default(),
            audio_label(track, position),
            target_key(&session.target),
            position,
        )
    };
    // The pick is remembered per title and applied again when a source falls
    // back, so the sound does not change under the viewer mid-episode.
    if !code.is_empty() {
        remember_audio(&key, &code);
    }
    // A manual pick outranks the preference for this source: remember it so the
    // track report that follows does not select something else.
    {
        let mut session = SESSION.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(session) = session.as_mut() {
            let rank = session.rank;
            session.audio_forced = Some((rank, position));
        }
    }
    log::info!("audio: {label}");
    // An exact track selection, not a language preference: this is what makes
    // the sound change rather than just the tick in the menu.
    bridge::select_audio(position);
    let index = index as i32;
    let _ = ui.upgrade_in_event_loop(move |ui| {
        ui.set_player_audio(index);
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
                let code = subtitle_code(track);
                if seen.contains(&code) {
                    continue;
                }
                seen.push(code.clone());
                if seen.len() == index as usize {
                    chosen = Some((code.clone(), subtitle_label(track, &code)));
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
    let (step, current_rank, start_ms) = {
        let mut session = SESSION.lock().unwrap_or_else(|p| p.into_inner());
        let Some(session) = session.as_mut() else { return };
        // Row 0 is Auto; every other row is a source (or a rendition of the
        // stream that is playing), so choosing it can switch source as well as
        // cap the picture. That is what makes an extra 1080p provider an extra
        // quality step rather than a hidden duplicate.
        let step = if index <= 0 {
            QualityStep {
                height: 0,
                rank: None,
            }
        } else {
            session
                .quality_steps
                .get(index as usize - 1)
                .copied()
                .unwrap_or(QualityStep {
                    height: 0,
                    rank: None,
                })
        };
        session.quality = index.max(0) as usize;
        session.cap = step.height;
        (step, session.rank, session.position)
    };

    let switching = step.rank.filter(|position| *position != current_rank);
    match switching {
        Some(position) => {
            log::info!("quality: {}p is another source; switching to it", step.height);
            {
                let mut session = SESSION.lock().unwrap_or_else(|p| p.into_inner());
                if let Some(session) = session.as_mut() {
                    session.rank = position;
                }
            }
            prepare_current(start_ms);
        }
        None => {
            let cap = if step.height == 0 {
                AUTO_MAX_HEIGHT
            } else {
                step.height
            };
            log::info!("quality: {cap}p cap");
            bridge::set_max_video_height(cap);
        }
    }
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
    // The finished episode's position belongs to Continue Watching before the
    // session is replaced by the next one.
    save_progress(true);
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
