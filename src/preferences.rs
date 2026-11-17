//! The Settings screen: it reads and writes `storage::settings` and pushes the
//! two things that change other pages (the mature filter and the animation
//! switch) to the places that use them.

use slint::{ComponentHandle, ModelRc, SharedString, VecModel, Weak};

use crate::storage::settings;
use crate::MainWindow;

pub fn start(ui: &MainWindow) {
    let audio = settings::audio_options();
    let caption = settings::caption_options();
    ui.set_audio_labels(labels(&audio));
    ui.set_caption_labels(labels(&caption));

    let current = settings::get();
    ui.set_block_mature(current.block_mature);
    ui.set_autoplay(current.autoplay);
    ui.set_animations_on(current.animations);
    ui.set_animations(current.animations);
    ui.set_audio_choice(settings::index_of(&audio, &current.audio_language) as i32);
    ui.set_caption_choice(settings::index_of(&caption, &current.caption_language) as i32);

    let weak = ui.as_weak();
    ui.on_settings_mature(move |value| {
        log::info!("mature content filter: {value}");
        settings::update(|settings| settings.block_mature = value);
        let _ = weak.upgrade_in_event_loop(move |ui| ui.set_block_mature(value));
        // Both pages filter server-side, so they have to ask again.
        if let Some(ui) = weak.upgrade() {
            crate::home::reload(&ui.as_weak());
        }
        crate::discover::refresh(&weak);
    });

    let weak = ui.as_weak();
    ui.on_settings_autoplay(move |value| {
        settings::update(|settings| settings.autoplay = value);
        let _ = weak.upgrade_in_event_loop(move |ui| ui.set_autoplay(value));
    });

    let weak = ui.as_weak();
    ui.on_settings_animations(move |value| {
        settings::update(|settings| settings.animations = value);
        let _ = weak.upgrade_in_event_loop(move |ui| {
            ui.set_animations_on(value);
            ui.set_animations(value);
        });
    });

    let weak = ui.as_weak();
    ui.on_settings_open_picker(move |which| {
        let _ = weak.upgrade_in_event_loop(move |ui| ui.set_settings_picker(which));
    });
    let weak = ui.as_weak();
    ui.on_settings_close_picker(move || {
        let _ = weak.upgrade_in_event_loop(|ui| ui.set_settings_picker(0));
    });

    let weak = ui.as_weak();
    ui.on_settings_pick(move |index| {
        let which = weak
            .upgrade()
            .map(|ui| ui.get_settings_picker())
            .unwrap_or(0);
        let index = index.max(0) as usize;
        if which == 1 {
            let audio = settings::audio_options();
            let code = settings::code_at(&audio, index);
            log::info!("audio language set to {code:?}");
            settings::update(|settings| settings.audio_language = code);
            let _ = weak.upgrade_in_event_loop(move |ui| {
                ui.set_audio_choice(index as i32);
                ui.set_settings_picker(0);
            });
        } else if which == 2 {
            let caption = settings::caption_options();
            let code = settings::code_at(&caption, index);
            log::info!("caption language set to {code:?}");
            settings::update(|settings| settings.caption_language = code.clone());
            crate::player::set_default_caption(&code);
            let _ = weak.upgrade_in_event_loop(move |ui| {
                ui.set_caption_choice(index as i32);
                ui.set_settings_picker(0);
            });
        }
    });
}

fn labels(options: &[(String, String)]) -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from(
        options
            .iter()
            .map(|(_, name)| SharedString::from(name.as_str()))
            .collect::<Vec<_>>(),
    ))
}

/// Keeps the engine line on the Settings page current; the engine owns the
/// values, this only forwards them.
pub fn engine_status(ui: &Weak<MainWindow>, status: &str, detail: &str) {
    let status: SharedString = status.into();
    let detail: SharedString = detail.into();
    let ui = ui.clone();
    let _ = ui.upgrade_in_event_loop(move |ui| {
        ui.set_engine_status(status);
        ui.set_engine_detail(detail);
    });
}
