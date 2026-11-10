#![cfg(target_os = "android")]

//! Supervises the embedded CinePro engine (architecture.md §8).
//!
//! The engine runs in its own Android process (`:engine`). Rust owns the launch
//! parameters (a free loopback port and a per-launch token); the activity pulls
//! them over JNI and starts `EngineService`. This module then health-checks the
//! engine and mirrors Android window insets into Slint's safe-area tokens.
//!
//! The Kotlin side never calls into the engine and Rust never calls into Kotlin
//! during normal operation, which keeps the JNI surface to two one-way calls.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::OnceLock;
use std::time::Duration;

use slint::ComponentHandle;
use tokio::sync::watch;

use crate::models::ResolvedMedia;
use crate::tmdb::DEFAULT_TMDB_V3_KEY;
use crate::{MainWindow, Theme};

use jni::objects::JObject;
use jni::sys::{jfloat, jstring, JNIEnv as RawEnv};

/// How long the UI waits for the engine before reporting failure.
const READY_TIMEOUT: Duration = Duration::from_secs(20);
const POLL_INTERVAL: Duration = Duration::from_millis(300);

#[derive(Debug, Clone)]
pub enum EngineState {
    Starting,
    Ready { port: u16 },
    Failed(String),
}

#[derive(Debug)]
pub struct LaunchConfig {
    pub port: u16,
    pub token: String,
    pub tmdb_v3_key: String,
}

static CONFIG: OnceLock<LaunchConfig> = OnceLock::new();

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .map(|addr| addr.port())
        .unwrap_or(47821)
}

/// 16 random bytes from /dev/urandom as hex. Not a substitute for TLS, but it
/// keeps other apps on the device from driving the engine.
fn launch_token() -> String {
    use std::io::Read;
    let mut bytes = [0u8; 16];
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        if f.read_exact(&mut bytes).is_ok() {
            return bytes.iter().map(|b| format!("{b:02x}")).collect();
        }
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    format!("{nanos:032x}")
}

/// Adopts an engine that is already running (its config is written by
/// `EngineService`), otherwise generates a fresh port and token.
fn engine_is_listening(port: u16) -> bool {
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(80)).is_ok()
}

fn config_from_hint(hint: &str) -> LaunchConfig {
    let parts: Vec<&str> = hint.trim().split('|').collect();
    if parts.len() == 3 {
        if let Ok(port) = parts[0].parse::<u16>() {
            // Only adopt the previous session's config when that engine is still
            // alive; otherwise this launch must get its own token.
            if port != 0 && !parts[1].is_empty() && engine_is_listening(port) {
                log::info!("reusing the running engine on port {port}");
                return LaunchConfig {
                    port,
                    token: parts[1].to_string(),
                    tmdb_v3_key: if parts[2].is_empty() {
                        DEFAULT_TMDB_V3_KEY.to_string()
                    } else {
                        parts[2].to_string()
                    },
                };
            }
        }
    }
    LaunchConfig {
        port: free_port(),
        token: launch_token(),
        tmdb_v3_key: DEFAULT_TMDB_V3_KEY.to_string(),
    }
}

pub fn launch_config() -> &'static LaunchConfig {
    CONFIG.get_or_init(|| LaunchConfig {
        port: free_port(),
        token: launch_token(),
        tmdb_v3_key: DEFAULT_TMDB_V3_KEY.to_string(),
    })
}

/// Called by `MainActivity.onCreate` before the service is started.
/// Returns `"<port>|<token>|<tmdb v3 key>"`.
#[no_mangle]
pub extern "system" fn Java_cc_swift_MainActivity_nativeEngineConfig(
    mut env: jni::JNIEnv,
    _this: JObject,
    hint: jni::objects::JString,
) -> jstring {
    let hint: String = env.get_string(&hint).map(|s| s.into()).unwrap_or_default();
    let config = CONFIG.get_or_init(|| config_from_hint(&hint));
    let payload = format!("{}|{}|{}", config.port, config.token, config.tmdb_v3_key);
    match env.new_string(payload) {
        Ok(string) => string.into_raw(),
        Err(error) => {
            log::error!("could not build the engine config string: {error}");
            std::ptr::null_mut()
        }
    }
}

// Window insets published by the activity as f32 bit patterns.
static INSET_TOP: AtomicU32 = AtomicU32::new(0);
static INSET_BOTTOM: AtomicU32 = AtomicU32::new(0);
static INSET_LEFT: AtomicU32 = AtomicU32::new(0);
static INSET_RIGHT: AtomicU32 = AtomicU32::new(0);

/// Called by `MainActivity` whenever the window insets change.
#[no_mangle]
pub extern "system" fn Java_cc_swift_MainActivity_nativeSetInsets(
    _env: RawEnv,
    _this: JObject,
    top: jfloat,
    bottom: jfloat,
    left: jfloat,
    right: jfloat,
) {
    INSET_TOP.store(top.to_bits(), Ordering::Relaxed);
    INSET_BOTTOM.store(bottom.to_bits(), Ordering::Relaxed);
    INSET_LEFT.store(left.to_bits(), Ordering::Relaxed);
    INSET_RIGHT.store(right.to_bits(), Ordering::Relaxed);
}

fn current_insets() -> (f32, f32, f32, f32) {
    (
        f32::from_bits(INSET_TOP.load(Ordering::Relaxed)),
        f32::from_bits(INSET_BOTTOM.load(Ordering::Relaxed)),
        f32::from_bits(INSET_LEFT.load(Ordering::Relaxed)),
        f32::from_bits(INSET_RIGHT.load(Ordering::Relaxed)),
    )
}

#[derive(Debug, Clone)]
pub struct Engine {
    pub port: u16,
    pub token: String,
    pub state: watch::Receiver<EngineState>,
}

impl Engine {
    pub fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }
}

fn set_status(ui: &slint::Weak<MainWindow>, status: &str, detail: &str) {
    let status: slint::SharedString = status.into();
    let detail: slint::SharedString = detail.into();
    let _ = ui.upgrade_in_event_loop(move |ui| {
        ui.set_engine_status(status);
        ui.set_engine_detail(detail);
    });
}

/// Watches the engine until it is ready, then proves it can resolve a stream.
/// Returns the handle for later phases.
pub fn start(ui: slint::Weak<MainWindow>) -> Engine {
    let config = launch_config();
    let port = config.port;
    let token = config.token.clone();
    let (tx, rx) = watch::channel(EngineState::Starting);

    let engine = Engine {
        port,
        token: token.clone(),
        state: rx,
    };

    let base = engine.base_url();
    let ui_for_task = ui.clone();

    crate::app::runtime().spawn(async move {
        set_status(&ui_for_task, "Starting", "");

        let client = match reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
        {
            Ok(client) => client,
            Err(error) => {
                let _ = tx.send(EngineState::Failed(error.to_string()));
                set_status(&ui_for_task, "Failed", "HTTP client error");
                return;
            }
        };

        let deadline = std::time::Instant::now() + READY_TIMEOUT;
        let health_url = format!("{base}/v1/health");

        loop {
            match client
                .get(&health_url)
                .header("X-Swift-Token", &token)
                .send()
                .await
            {
                Ok(response) if response.status().is_success() => {
                    let body = response.text().await.unwrap_or_default();
                    let providers = body
                        .split("Running with ")
                        .nth(1)
                        .and_then(|rest| rest.split(' ').next())
                        .unwrap_or("?")
                        .to_string();
                    log::info!("engine ready on {base} with {providers} providers");
                    let _ = tx.send(EngineState::Ready { port });
                    set_status(&ui_for_task, "Ready", &format!("{providers} providers"));
                    probe_sources(&client, &base, &token).await;
                    return;
                }
                Ok(response) => log::warn!("engine health returned HTTP {}", response.status()),
                Err(error) => log::debug!("engine not ready yet: {error}"),
            }

            if std::time::Instant::now() >= deadline {
                let message = format!("engine did not become ready within {READY_TIMEOUT:?}");
                log::error!("{message}");
                let _ = tx.send(EngineState::Failed(message));
                set_status(&ui_for_task, "Failed", "did not start");
                return;
            }

            tokio::time::sleep(POLL_INTERVAL).await;
        }
    });

    engine
}

/// Phase 1 acceptance: prove real sources come back from the on-device engine.
async fn probe_sources(client: &reqwest::Client, base: &str, token: &str) {
    let url = format!("{base}/v1/movies/550");
    match client
        .get(&url)
        .header("X-Swift-Token", token)
        .send()
        .await
    {
        Ok(response) if response.status().is_success() => {
            match response.json::<ResolvedMedia>().await {
                Ok(media) => {
                    log::info!(
                        "engine returned {} sources and {} subtitles for TMDb 550 (responseId {})",
                        media.sources.len(),
                        media.subtitles.len(),
                        media.response_id
                    );
                    for source in media.sources.iter().take(5) {
                        log::info!(
                            "  source provider={} quality={} type={} proxied={} url={}",
                            source
                                .provider
                                .as_ref()
                                .map(|p| p.name.as_str())
                                .unwrap_or("?"),
                            source.quality,
                            source.kind,
                            source.proxied(),
                            source.url
                        );
                    }
                }
                Err(error) => log::error!("could not parse the OMSS response: {error}"),
            }
        }
        Ok(response) => log::error!("sources request failed with HTTP {}", response.status()),
        Err(error) => log::error!("sources request failed: {error}"),
    }
}

/// Pushes Android window insets into Slint so edge-to-edge content stays clear
/// of the status bar, gesture bar and cutouts (§11).
pub fn start_insets(ui: slint::Weak<MainWindow>) {
    std::thread::spawn(move || {
        let mut last = (f32::NAN, f32::NAN, f32::NAN, f32::NAN);
        loop {
            let insets = current_insets();
            if insets != last {
                last = insets;
                log::info!("safe-area insets: top={} bottom={}", insets.0, insets.1);
                let (top, bottom, left, right) = insets;
                let _ = ui.upgrade_in_event_loop(move |ui| {
                    let theme = ui.global::<Theme>();
                    theme.set_safe_top(top);
                    theme.set_safe_bottom(bottom);
                    theme.set_safe_left(left);
                    theme.set_safe_right(right);
                });
            }
            std::thread::sleep(Duration::from_millis(300));
        }
    });
}
