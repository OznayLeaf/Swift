//! Native half of the `:engine` Android process.
//!
//! Android's `EngineService` (a thin Kotlin helper) loads `libnode.so` and this
//! library, then calls [`Java_cc_swift_EngineService_nativeStartEngine`] on a
//! background thread. This code only prepares the environment nodejs-mobile
//! needs (see EMBEDDING.md) and hands control to `node::Start`, which runs the
//! bundled CinePro forever.
//!
//! All engine logic — configuration, the token gate, provider registration —
//! lives in `engine/main.js`, not here.

use std::ffi::CString;
use std::os::raw::{c_char, c_int};

use jni::objects::{JObject, JString};
use jni::sys::{jboolean, jint, JNI_TRUE};
use jni::JNIEnv;

/// `node::Start(int, char**)` from libnode.so, called through its C++ mangled
/// symbol (verified with llvm-nm for both packaged ABIs).
extern "C" {
    #[link_name = "_ZN4node5StartEiPPc"]
    fn node_start(argc: c_int, argv: *mut *mut c_char) -> c_int;
}

fn take(env: &mut JNIEnv, value: &JString) -> String {
    env.get_string(value)
        .map(|s| s.into())
        .unwrap_or_default()
}

#[no_mangle]
pub extern "system" fn Java_cc_swift_EngineService_nativeStartEngine(
    mut env: JNIEnv,
    _this: JObject,
    port: jint,
    token: JString,
    tmdb_api_key: JString,
    files_dir: JString,
    cache_dir: JString,
) -> jboolean {
    let token = take(&mut env, &token);
    let tmdb_api_key = take(&mut env, &tmdb_api_key);
    // The service passes the directory that holds bundle.js (files/engine).
    let bundle_dir = take(&mut env, &files_dir);
    let cache_dir = take(&mut env, &cache_dir);
    let home_dir = std::path::Path::new(&bundle_dir)
        .parent()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|| bundle_dir.clone());

    android_logger::init_once(
        android_logger::Config::default()
            .with_max_level(log::LevelFilter::Info)
            .with_tag("SwiftEngine"),
    );

    // EMBEDDING.md: on Android there is no /tmp and HOME is unset, so os.tmpdir()
    // and os.homedir() fail unless we provide them before node boots.
    std::env::set_var("HOME", &home_dir);
    std::env::set_var("TMPDIR", &cache_dir);
    std::env::set_var("NODE_COMPILE_CACHE", format!("{cache_dir}/node-compile-cache"));
    std::env::set_var("NODE_COMPILE_CACHE_PORTABLE", "1");
    // V8 sizes its heap from device RAM; cap it so the engine stays inside the
    // Android per-process memory budget (architecture.md §12).
    std::env::set_var("NODE_OPTIONS", "--max-old-space-size-percentage=35");

    std::env::set_var("SWIFT_ENGINE_PORT", port.to_string());
    std::env::set_var("SWIFT_ENGINE_TOKEN", token);
    // One provider that never answers used to hold the whole resolve for 25 s.
    // Eight seconds keeps every responsive provider and makes Watch start fast.
    std::env::set_var("SWIFT_PROVIDER_TIMEOUT_MS", "8000");
    std::env::set_var("TMDB_API_KEY", tmdb_api_key);
    std::env::set_var("NODE_ENV", "production");
    std::env::set_var("CACHE_TYPE", "memory");

    let bundle = format!("{bundle_dir}/bundle.js");
    if !std::path::Path::new(&bundle).exists() {
        log::error!("engine bundle missing at {bundle}");
        return 0;
    }

    let args = [CString::new("node").unwrap(), CString::new(bundle).unwrap()];
    let mut argv: Vec<*mut c_char> = args.iter().map(|a| a.as_ptr() as *mut c_char).collect();

    log::info!("starting node on 127.0.0.1:{port}");
    // Blocks this thread for the lifetime of the engine.
    let code = unsafe { node_start(argv.len() as c_int, argv.as_mut_ptr()) };
    log::error!("node exited with code {code}");
    JNI_TRUE
}
