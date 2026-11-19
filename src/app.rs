//! App wiring: owns the tokio runtime, starts the engine and the inset bridge.
//! The UI thread never blocks — all work happens on the runtime or a helper
//! thread and comes back through `invoke_from_event_loop`.

#![cfg(target_os = "android")]

use std::sync::OnceLock;

use slint::ComponentHandle;
use tokio::runtime::Runtime;

use crate::MainWindow;

static RUNTIME: OnceLock<Runtime> = OnceLock::new();
/// The live window, for the few JNI callbacks that only need to nudge it.
static UI: OnceLock<slint::Weak<MainWindow>> = OnceLock::new();

pub fn ui() -> Option<slint::Weak<MainWindow>> {
    UI.get().cloned()
}

pub fn runtime() -> &'static Runtime {
    RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .thread_name("swift-io")
            .build()
            .expect("failed to build the tokio runtime")
    })
}

pub fn start(ui: &MainWindow) {
    let _ = UI.set(ui.as_weak());
    crate::services::init();

    let weak = ui.as_weak();
    crate::engine::start(weak.clone());
    crate::engine::start_insets(weak.clone());
    crate::preferences::start(ui);
    crate::home::start(ui);
    crate::discover::start(ui);
    crate::detail::start(ui);
    crate::player::start(ui);
    // Continue Watching and the saved shelf are painted from disk immediately,
    // before the first network row lands.
    crate::continue_watching::start(ui);
    crate::continue_watching::refresh(&ui.as_weak());
    crate::library::start(ui);
}

/// Called by `MainActivity` once the window has settled (and on every resume).
///
/// Slint repaints only the parts that changed. If the surface was first shown
/// at a different geometry than it ends up with, the untouched regions keep the
/// frame painted for the old one, which showed up as garbled text and artwork
/// after a relaunch. Asking for a redraw repaints the whole surface (D67).
#[no_mangle]
pub extern "system" fn Java_cc_swift_MainActivity_nativeRepaint(
    _env: jni::JNIEnv,
    _class: jni::objects::JClass,
) {
    let Some(weak) = ui() else { return };
    let _ = weak.upgrade_in_event_loop(|ui| {
        ui.window().request_redraw();
    });
}
