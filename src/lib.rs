slint::include_modules!();

mod app;
mod cards;
mod cinepro;
mod continue_watching;
mod detail;
mod discover;
mod engine;
mod home;
mod images;
mod keyboard;
mod languages;
mod library;
mod mature;
mod models;
mod parental;
mod paths;
mod player;
mod preferences;
mod recommend;
mod services;
mod storage;
mod tmdb;

#[cfg(target_os = "android")]
#[no_mangle]
fn android_main(app: slint::android::AndroidApp) {
    android_logger::init_once(
        android_logger::Config::default()
            .with_max_level(log::LevelFilter::Info)
            .with_tag("Swift"),
    );

    slint::android::init(app).expect("failed to initialise the Slint Android backend");

    let ui = MainWindow::new().expect("failed to create the main window");
    app::start(&ui);
    ui.run().expect("UI event loop failed");
}
