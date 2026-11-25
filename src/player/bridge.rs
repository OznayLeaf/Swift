//! Rust → Kotlin calls on the `cc.swift.PlayerBridge` object (architecture.md §10).
//!
//! JNI's `FindClass` cannot see app classes from a native-attached thread, so
//! the activity hands the object over once at start-up and Rust keeps a global
//! reference to it. Every call is fire-and-forget: `PlayerBridge` hops to the
//! main thread itself.

use std::sync::OnceLock;

use jni::objects::{GlobalRef, JObject, JString, JValue};

static INSTANCE: OnceLock<GlobalRef> = OnceLock::new();

/// Called once from `MainActivity.onCreate`.
pub fn init(env: &mut jni::JNIEnv, instance: JObject) {
    match env.new_global_ref(instance) {
        Ok(reference) => {
            let _ = INSTANCE.set(reference);
        }
        Err(error) => log::error!("could not hold the player bridge: {error}"),
    }
}

/// Attaches to the JVM and runs one call against the bridge object, describing
/// any exception Kotlin threw. Every bridge function goes through here, so the
/// attach/exception handling exists once.
fn with_bridge(
    what: &str,
    body: impl FnOnce(&mut jni::JNIEnv, &JObject) -> jni::errors::Result<()>,
) {
    let Some(instance) = INSTANCE.get() else {
        log::warn!("player bridge not initialised yet; dropping {what}");
        return;
    };

    let context = ndk_context::android_context();
    let Ok(vm) = (unsafe { jni::JavaVM::from_raw(context.vm().cast()) }) else {
        log::error!("could not obtain the JavaVM for {what}");
        return;
    };
    let Ok(mut env) = vm.attach_current_thread() else {
        log::error!("could not attach to the JVM for {what}");
        return;
    };

    if let Err(error) = body(&mut env, instance.as_obj()) {
        log::error!("player bridge {what} failed: {error}");
        if env.exception_check().unwrap_or(false) {
            let _ = env.exception_describe();
            let _ = env.exception_clear();
        }
    }
}

fn call(method: &str, signature: &str, args: &[JValue]) {
    with_bridge(method, |env, instance| {
        env.call_method(instance, method, signature, args).map(|_| ())
    });
}

pub fn prepare(
    url: &str,
    is_hls: bool,
    start_ms: u64,
    token: &str,
    subtitles_json: &str,
    trace_id: u64,
    headers_json: &str,
) {
    with_bridge("prepare", |env, instance| {
        let (url, token, subtitles, headers) = (
            env.new_string(url)?,
            env.new_string(token)?,
            env.new_string(subtitles_json)?,
            env.new_string(headers_json)?,
        );
        env.call_method(
            instance,
            "prepare",
            "(Ljava/lang/String;ZJLjava/lang/String;Ljava/lang/String;JLjava/lang/String;)V",
            &[
                JValue::Object(&url),
                JValue::Bool(is_hls as u8),
                JValue::Long(start_ms as i64),
                JValue::Object(&token),
                JValue::Object(&subtitles),
                JValue::Long(trace_id as i64),
                JValue::Object(&headers),
            ],
        )
        .map(|_| ())
    });
}

/// The device's decoder list as JSON (`{"video":["avc"],"audio":["aac"]}`),
/// or None when the bridge is not up yet. Rust ranks sources with it: a title
/// whose only 1080p files are HEVC should not cost a fallback on a device that
/// has no HEVC decoder when a playable H.264 source is also in the list.
pub fn codec_support() -> Option<String> {
    let instance = INSTANCE.get()?;
    let context = ndk_context::android_context();
    let vm = (unsafe { jni::JavaVM::from_raw(context.vm().cast()) }).ok()?;
    let mut env = vm.attach_current_thread().ok()?;
    let value = match env.call_method(
        instance.as_obj(),
        "codecSupport",
        "()Ljava/lang/String;",
        &[],
    ) {
        Ok(value) => value,
        Err(error) => {
            log::error!("player bridge codecSupport failed: {error}");
            if env.exception_check().unwrap_or(false) {
                let _ = env.exception_clear();
            }
            return None;
        }
    };
    let object = value.l().ok()?;
    let text: String = env.get_string(&JString::from(object)).ok()?.into();
    Some(text)
}

pub fn play() {
    call("play", "()V", &[]);
}

pub fn pause() {
    call("pause", "()V", &[]);
}

pub fn seek_to(ms: u64) {
    call("seekTo", "(J)V", &[JValue::Long(ms as i64)]);
}

pub fn set_max_video_height(height: u32) {
    call("setMaxVideoHeight", "(I)V", &[JValue::Int(height as i32)]);
}

pub fn set_subtitle_language(language: &str) {
    with_bridge("setSubtitleLanguage", |env, instance| {
        let language = env.new_string(language)?;
        env.call_method(
            instance,
            "setSubtitleLanguage",
            "(Ljava/lang/String;)V",
            &[JValue::Object(&language)],
        )
        .map(|_| ())
    });
}

/// Switches to one already-discovered audio track. Unlike the preference below
/// this is an exact track, so two tracks in the same language (a 5.1 and a
/// stereo mix, or two `und` tracks) can be told apart.
pub fn select_audio(index: usize) {
    call("selectAudio", "(I)V", &[JValue::Int(index as i32)]);
}

/// Comma-separated preference order, best first; empty clears the preference
/// and lets the stream keep its default audio.
pub fn set_audio_language(language: &str) {
    with_bridge("setAudioLanguage", |env, instance| {
        let language = env.new_string(language)?;
        env.call_method(
            instance,
            "setAudioLanguage",
            "(Ljava/lang/String;)V",
            &[JValue::Object(&language)],
        )
        .map(|_| ())
    });
}

pub fn set_controls_visible(visible: bool) {
    call("setControlsVisible", "(Z)V", &[JValue::Bool(visible as u8)]);
}

/// 0 = fit, 1 = crop, 2 = stretch. Kotlin resizes the video surface.
pub fn set_aspect_mode(mode: u32) {
    call("setAspectMode", "(I)V", &[JValue::Int(mode as i32)]);
}

pub fn set_orientation_locked(locked: bool) {
    call("setOrientationLocked", "(Z)V", &[JValue::Bool(locked as u8)]);
}

/// Widescreen while the player is up, whatever the device is doing.
pub fn set_landscape(on: bool) {
    call("setPlayerLandscape", "(Z)V", &[JValue::Bool(on as u8)]);
}

pub fn release() {
    call("release", "()V", &[]);
}
