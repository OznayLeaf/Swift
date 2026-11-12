#![cfg(target_os = "android")]

//! Player (architecture.md §10).
//!
//! Rust decides *what* plays: it resolves sources through the engine, ranks
//! them, and falls back down the list when ExoPlayer rejects one. Kotlin only
//! owns the SurfaceView and the ExoPlayer instance; it reports state back
//! through one JNI callback. The controls are Slint and live on top of the
//! video (D27).

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use jni::objects::{JClass, JString};
use slint::{ComponentHandle, SharedString, Weak};

use crate::models::{ResolvedMedia, StreamSource};
use crate::MainWindow;

mod bridge;

static OPEN: AtomicBool = AtomicBool::new(false);
static UI: OnceLock<Weak<MainWindow>> = OnceLock::new();
static SESSION: Mutex<Option<Session>> = Mutex::new(None);

/// Asked for by the detail screen: either a movie or one episode.
#[derive(Debug, Clone, Copy)]
pub enum Request {
    Movie { id: u64 },
    Episode { id: u64, season: u16, episode: u16 },
}

struct Session {
    sources: Vec<StreamSource>,
    /// Source indices, best first.
    order: Vec<usize>,
    rank: usize,
    token: String,
    position: u64,
    duration: u64,
}

// Event kinds, mirrored in PlayerBridge.kt.
const EVENT_READY: i32 = 0;
const EVENT_TICK: i32 = 1;
const EVENT_BUFFERING: i32 = 2;
const EVENT_PLAYING: i32 = 3;
const EVENT_ENDED: i32 = 4;
const EVENT_ERROR: i32 = 5;

pub fn is_open() -> bool {
    OPEN.load(Ordering::Relaxed)
}

/// System Back closes the player first (architecture.md §11).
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
    ui.on_player_retry({
        let weak = weak.clone();
        move || retry(&weak)
    });
    ui.on_player_toggle_lock({
        let weak = weak.clone();
        move || toggle_lock(&weak)
    });
    ui.on_player_toggle_controls({
        let weak = weak.clone();
        move || toggle_controls(&weak)
    });
}

/// Opens the player and starts resolving. `title` is what the top bar shows.
pub fn open(ui: &Weak<MainWindow>, request: Request, title: String) {
    OPEN.store(true, Ordering::Relaxed);
    *SESSION.lock().unwrap_or_else(|poison| poison.into_inner()) = None;

    let title_text: SharedString = title.into();
    let _ = ui.upgrade_in_event_loop(move |ui| {
        ui.set_player_open(true);
        ui.set_player_title(title_text);
        ui.set_player_loading(true);
        ui.set_player_error(SharedString::new());
        ui.set_player_playing(false);
        ui.set_player_buffering(false);
        ui.set_player_controls(true);
        ui.set_player_progress(0.0);
        ui.set_player_duration(0.0);
        ui.set_player_time_label("0:00".into());
    });
    bridge::set_controls_visible(true);

    let weak = ui.clone();
    crate::app::runtime().spawn(async move {
        let provider = crate::cinepro::StreamProvider::new();
        let resolved = match request {
            Request::Movie { id } => provider.resolve_movie(id).await,
            Request::Episode { id, season, episode } => {
                provider.resolve_episode(id, season, episode).await
            }
        };

        match resolved {
            Ok(media) => {
                let order = rank_sources(&media.sources);
                let token = crate::engine::launch_config().token.clone();
                *SESSION.lock().unwrap_or_else(|poison| poison.into_inner()) =
                    Some(Session {
                        sources: media.sources,
                        order,
                        rank: 0,
                        token,
                        position: 0,
                        duration: 0,
                    });
                prepare_current(&weak, 0);
            }
            Err(error) => {
                log::warn!("could not resolve sources: {error:?}");
                fail(&weak, &error.message());
            }
        }
    });
}

/// Highest quality first, playable sources before the rest, HLS before
/// progressive at the same quality (it adapts and switches faster).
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

fn prepare_current(ui: &Weak<MainWindow>, start_ms: u64) {
    let (url, is_hls, token) = {
        let session = SESSION.lock().unwrap_or_else(|poison| poison.into_inner());
        let Some(session) = session.as_ref() else {
            return;
        };
        let Some(&index) = session.order.get(session.rank) else {
            return;
        };
        let source = &session.sources[index];
        (
            source.url.clone(),
            source.is_hls(),
            session.token.clone(),
        )
    };

    log::info!(
        "preparing {} source at {} ms",
        if is_hls { "HLS" } else { "progressive" },
        start_ms
    );
    bridge::prepare(&url, is_hls, start_ms, &token);
}

fn prepare_next_rank(ui: &Weak<MainWindow>, reason: &str) {
    let position = {
        let mut session = SESSION.lock().unwrap_or_else(|poison| poison.into_inner());
        let Some(session) = session.as_mut() else {
            return;
        };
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
            prepare_current(ui, position);
        }
        None => {
            log::error!("every source failed; last error: {reason}");
            fail(ui, &format!("Playback failed: {reason}"));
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

fn set_progress(ui: &MainWindow, position_ms: u64, duration_ms: u64) {
    let duration = if duration_ms == 0 {
        0.0
    } else {
        duration_ms as f32 / 1000.0
    };
    let position = position_ms as f32 / 1000.0;
    ui.set_player_duration(duration);
    ui.set_player_progress(if duration > 0.0 {
        (position / duration).clamp(0.0, 1.0)
    } else {
        0.0
    });
    ui.set_player_time_label(
        format!(
            "{} / {}",
            clock(position_ms),
            clock(duration_ms)
        )
        .into(),
    );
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
    if !is_open() {
        return;
    }
    let weak = ui.as_weak();

    match kind {
        EVENT_READY => {
            {
                let mut session = SESSION.lock().unwrap_or_else(|poison| poison.into_inner());
                if let Some(session) = session.as_mut() {
                    session.duration = a;
                }
            }
            ui.set_player_loading(false);
            ui.set_player_error(SharedString::new());
            ui.set_player_buffering(false);
            set_progress(ui, 0, a);
            // Arm the auto-hide: controls drop away once playback is steady.
            set_controls(ui, true);
            bridge::play();
        }
        EVENT_TICK => {
            {
                let mut session = SESSION.lock().unwrap_or_else(|poison| poison.into_inner());
                if let Some(session) = session.as_mut() {
                    session.position = a;
                    session.duration = b;
                }
            }
            set_progress(ui, a, b);
        }
        EVENT_BUFFERING => {
            ui.set_player_buffering(a == 1);
        }
        EVENT_PLAYING => {
            ui.set_player_playing(a == 1);
            if a == 1 {
                ui.set_player_buffering(false);
                // Re-arm whenever playback resumes after a pause.
                if ui.get_player_controls() {
                    set_controls(ui, true);
                }
            }
        }
        EVENT_ENDED => {
            ui.set_player_playing(false);
            ui.set_player_controls(true);
        }
        EVENT_ERROR => {
            log::warn!("player error {a}: {message}");
            ui.set_player_buffering(false);
            prepare_next_rank(&weak, &message);
        }
        _ => {}
    }
}

fn toggle_play(ui: &Weak<MainWindow>) {
    let playing = SESSION
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .as_ref()
        .map(|session| session.position > 0)
        .unwrap_or(false);
    let _ = playing;
    // The event stream is the source of truth; ask Kotlin and let the
    // PLAYING event update the UI.
    let playing_now = UI
        .get()
        .and_then(|weak| weak.upgrade())
        .map(|ui| ui.get_player_playing())
        .unwrap_or(false);
    if playing_now {
        bridge::pause();
    } else {
        bridge::play();
    }
    let _ = ui;
}

fn seek_fraction(ui: &Weak<MainWindow>, fraction: f32) {
    let duration = SESSION
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .as_ref()
        .map(|session| session.duration)
        .unwrap_or(0);
    if duration == 0 {
        return;
    }
    let target = (fraction.clamp(0.0, 1.0) as f64 * duration as f64) as u64;
    log::info!("seek to {target} ms ({:.0}% of {duration} ms)", fraction * 100.0);
    bridge::seek_to(target);
    let _ = ui;
}

fn skip(ui: &Weak<MainWindow>, delta: i32) {
    let (position, duration) = {
        let session = SESSION.lock().unwrap_or_else(|poison| poison.into_inner());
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
    log::info!("skip {delta} ms from {position} -> {target}");
    bridge::seek_to(target);
    let _ = ui;
}

fn retry(ui: &Weak<MainWindow>) {
    *SESSION.lock().unwrap_or_else(|poison| poison.into_inner()) = None;
    OPEN.store(false, Ordering::Relaxed);
    let _ = ui.upgrade_in_event_loop(|ui| {
        ui.set_player_open(false);
    });
    log::info!("retry requested; close the player and tap Watch again");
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

    // Controls hide themselves after four seconds of playback (§10).
    let epoch = CONTROLS_EPOCH.load(Ordering::Relaxed);
    let weak = ui.as_weak();
    crate::app::runtime().spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(4)).await;
        if CONTROLS_EPOCH.load(Ordering::Relaxed) != epoch {
            return;
        }
        let _ = weak.upgrade_in_event_loop(move |ui| {
            if is_open() && ui.get_player_playing() {
                ui.set_player_controls(false);
                bridge::set_controls_visible(false);
                CONTROLS_EPOCH.fetch_add(1, Ordering::Relaxed);
            }
        });
    });
}

fn toggle_controls(ui: &Weak<MainWindow>) {
    if let Some(window) = ui.upgrade() {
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

fn close(ui: &Weak<MainWindow>) {
    OPEN.store(false, Ordering::Relaxed);
    *SESSION.lock().unwrap_or_else(|poison| poison.into_inner()) = None;
    CONTROLS_EPOCH.fetch_add(1, Ordering::Relaxed);
    bridge::release();
    let _ = ui.upgrade_in_event_loop(|ui| {
        ui.set_player_open(false);
        ui.set_player_playing(false);
        ui.set_player_loading(false);
        ui.set_player_error(SharedString::new());
    });
}

/// Called once by `MainActivity.onCreate` with the `PlayerBridge` object, so
/// native threads can reach it without `FindClass` (which only sees the
/// bootstrap loader).
#[no_mangle]
pub extern "system" fn Java_cc_swift_MainActivity_nativeInitPlayer(
    mut env: jni::JNIEnv,
    _this: jni::objects::JObject,
    bridge: jni::objects::JObject,
) {
    bridge::init(&mut env, bridge);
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
    let Some(ui) = UI.get().cloned() else {
        return;
    };
    let _ = ui.upgrade_in_event_loop(move |ui| {
        handle_event(&ui, kind, a.max(0) as u64, b.max(0) as u64, message);
    });
}

/// Sources for the current session, kept for the Phase 5 menus.
#[allow(dead_code)]
pub fn current_media() -> Option<ResolvedMedia> {
    SESSION
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .as_ref()
        .map(|session| ResolvedMedia {
            response_id: String::new(),
            sources: session.sources.clone(),
            subtitles: Vec::new(),
        })
}
