//! Android-owned directories, pushed in once by `MainActivity`.
//!
//! Rust cannot discover `Context.getFilesDir()` by itself, so the activity
//! passes both paths over JNI at start-up. Everything that touches disk waits
//! for them; they arrive before the UI event loop runs.

use std::path::PathBuf;
use std::sync::OnceLock;

use jni::objects::{JObject, JString};
use jni::JNIEnv;

#[derive(Debug, Clone)]
pub struct Paths {
    /// Private, persistent app data (`filesDir`).
    pub files: PathBuf,
    /// Private, evictable cache (`cacheDir`).
    pub cache: PathBuf,
}

static PATHS: OnceLock<Paths> = OnceLock::new();

pub fn install(files: PathBuf, cache: PathBuf) {
    if PATHS.set(Paths { files, cache }).is_err() {
        log::warn!("app paths were already installed; ignoring the second call");
    }
}

pub fn get() -> Option<&'static Paths> {
    PATHS.get()
}

/// Directory holding decoded-source bytes for posters and backdrops.
pub fn image_cache() -> Option<PathBuf> {
    get().map(|paths| paths.cache.join("images"))
}

/// Directory holding raw TMDb JSON responses (offline fallback).
pub fn catalog_cache() -> Option<PathBuf> {
    get().map(|paths| paths.cache.join("tmdb"))
}

fn read_string(env: &mut JNIEnv, value: &JString) -> String {
    env.get_string(value)
        .map(|s| s.into())
        .unwrap_or_default()
}

/// Called by `MainActivity.onCreate` before anything reads the filesystem.
#[no_mangle]
pub extern "system" fn Java_cc_swift_MainActivity_nativeSetPaths(
    mut env: JNIEnv,
    _this: JObject,
    files: JString,
    cache: JString,
) {
    let files = read_string(&mut env, &files);
    let cache = read_string(&mut env, &cache);
    log::info!("app paths: files={files} cache={cache}");
    install(PathBuf::from(files), PathBuf::from(cache));
}
