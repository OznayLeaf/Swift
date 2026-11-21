//! Startup trace (S1 instrumentation, architecture.md §10).
//!
//! One trace per tap, carried through the layers: the tap itself, the source
//! resolve, the hand-off to Kotlin, `STATE_READY` and the first rendered frame.
//! Every mark is the elapsed time since the tap, so the deltas are the costs of
//! the stages between them, and the whole run is summarised in one log line:
//!
//! ```text
//! startup id=7 key=movie:123 resolved=8500ms prepare=8501ms ready=10400ms frame=11300ms
//! ```
//!
//! Kotlin logs its own half under the same id (`trace=`), which is how the
//! player's per-request times are joined to the Rust stages. Nothing here
//! influences behaviour: marks are only timestamps.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Instant;

struct Trace {
    id: u64,
    key: String,
    started: Instant,
    marks: Vec<(&'static str, u128)>,
}

static TRACE: Mutex<Option<Trace>> = Mutex::new(None);
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// Starts a trace for a tap on `key` (`movie:<id>` / `tv:<id>:s<e>`).
pub fn begin(key: String) -> u64 {
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let mut trace = TRACE.lock().unwrap_or_else(|p| p.into_inner());
    *trace = Some(Trace {
        id,
        key: key.clone(),
        started: Instant::now(),
        marks: Vec::new(),
    });
    log::info!("startup id={id} key={key} tap=0ms");
    id
}

/// The id of the tap in flight, or 0 before the first one.
pub fn current() -> u64 {
    TRACE
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .as_ref()
        .map_or(0, |trace| trace.id)
}

/// Records `label` at the current elapsed time.
pub fn mark(label: &'static str) {
    let mut trace = TRACE.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(trace) = trace.as_mut() {
        let elapsed = trace.started.elapsed().as_millis();
        trace.marks.push((label, elapsed));
        log::info!("startup id={} {label}={elapsed}ms", trace.id);
    }
}

/// Records the closing mark and prints the whole run as one line.
pub fn finish(label: &'static str) {
    let Some(trace) = TRACE.lock().unwrap_or_else(|p| p.into_inner()).take() else {
        return;
    };
    let elapsed = trace.started.elapsed().as_millis();
    let marks = trace
        .marks
        .iter()
        .map(|(name, at)| format!("{name}={at}ms"))
        .collect::<Vec<_>>()
        .join(" ");
    log::info!(
        "startup id={} key={} {} {label}={elapsed}ms",
        trace.id,
        trace.key,
        marks
    );
}

/// Drops the trace without a summary: the player closed, or another title was
/// opened before this one ever rendered a frame.
pub fn abandon(reason: &str) {
    let Some(trace) = TRACE.lock().unwrap_or_else(|p| p.into_inner()).take() else {
        return;
    };
    log::info!(
        "startup id={} key={} abandoned after {}ms ({reason})",
        trace.id,
        trace.key,
        trace.started.elapsed().as_millis()
    );
}
