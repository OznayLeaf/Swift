use slint::ComponentHandle;

slint::include_modules!();

#[cfg(target_os = "android")]
#[no_mangle]
fn android_main(app: slint::android::AndroidApp) {
    slint::android::init(app).expect("failed to initialise the Slint Android backend");

    let ui = MainWindow::new().expect("failed to create the main window");
    ui.run().expect("UI event loop failed");
}
