//! App wiring: owns the tokio runtime, starts the engine and the inset bridge.
//! The UI thread never blocks — all work happens on the runtime or a helper
//! thread and comes back through `invoke_from_event_loop`.

#![cfg(target_os = "android")]

use std::sync::OnceLock;

use slint::ComponentHandle;
use tokio::runtime::Runtime;

use crate::MainWindow;

static RUNTIME: OnceLock<Runtime> = OnceLock::new();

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
