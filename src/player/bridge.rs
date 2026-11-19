//! Rust → Kotlin calls on the `cc.swift.PlayerBridge` object (architecture.md §10).
//!
//! JNI's `FindClass` cannot see app classes from a native-attached thread, so
//! the activity hands the object over once at start-up and Rust keeps a global
//! reference to it. Every call is fire-and-forget: `PlayerBridge` hops to the
//! main thread itself.

use std::sync::OnceLock;

use jni::objects::{GlobalRef, JObject, JValue};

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

fn call(method: &str, signature: &str, args: &[JValue]) {
    let Some(instance) = INSTANCE.get() else {
        log::warn!("player bridge not initialised yet; dropping {method}");
        return;
    };

    let context = ndk_context::android_context();
    let Ok(vm) = (unsafe { jni::JavaVM::from_raw(context.vm().cast()) }) else {
        log::error!("could not obtain the JavaVM for the player bridge");
        return;
    };
    let Ok(mut env) = vm.attach_current_thread() else {
        log::error!("could not attach to the JVM for the player bridge");
        return;
    };

    if let Err(error) = env.call_method(instance.as_obj(), method, signature, args) {
        log::error!("player bridge call {method} failed: {error}");
        if env.exception_check().unwrap_or(false) {
            let _ = env.exception_describe();
            let _ = env.exception_clear();
        }
    }
}

pub fn prepare(url: &str, is_hls: bool, start_ms: u64, token: &str, subtitles_json: &str) {
    let Some(instance) = INSTANCE.get() else { return };
    let context = ndk_context::android_context();
    let Ok(vm) = (unsafe { jni::JavaVM::from_raw(context.vm().cast()) }) else {
        return;
    };
    let Ok(mut env) = vm.attach_current_thread() else {
        return;
    };
    let (Ok(url), Ok(token), Ok(subtitles)) = (
        env.new_string(url),
        env.new_string(token),
        env.new_string(subtitles_json),
    ) else {
        log::error!("could not allocate the player strings");
        return;
    };
    let args = [
        JValue::Object(&url),
        JValue::Bool(is_hls as u8),
        JValue::Long(start_ms as i64),
        JValue::Object(&token),
        JValue::Object(&subtitles),
    ];
    if let Err(error) = env.call_method(
        instance.as_obj(),
        "prepare",
        "(Ljava/lang/String;ZJLjava/lang/String;Ljava/lang/String;)V",
        &args,
    ) {
        log::error!("player bridge prepare failed: {error}");
        if env.exception_check().unwrap_or(false) {
            let _ = env.exception_describe();
            let _ = env.exception_clear();
        }
    }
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
    let Some(instance) = INSTANCE.get() else { return };
    let context = ndk_context::android_context();
    let Ok(vm) = (unsafe { jni::JavaVM::from_raw(context.vm().cast()) }) else {
        return;
    };
    let Ok(mut env) = vm.attach_current_thread() else {
        return;
    };
    let Ok(language) = env.new_string(language) else {
        return;
    };
    if let Err(error) = env.call_method(
        instance.as_obj(),
        "setSubtitleLanguage",
        "(Ljava/lang/String;)V",
        &[JValue::Object(&language)],
    ) {
        log::error!("player bridge setSubtitleLanguage failed: {error}");
        if env.exception_check().unwrap_or(false) {
            let _ = env.exception_describe();
            let _ = env.exception_clear();
        }
    }
}

/// Empty clears the preference and lets the stream keep its default audio.
pub fn set_audio_language(language: &str) {
    let Some(instance) = INSTANCE.get() else { return };
    let context = ndk_context::android_context();
    let Ok(vm) = (unsafe { jni::JavaVM::from_raw(context.vm().cast()) }) else {
        return;
    };
    let Ok(mut env) = vm.attach_current_thread() else {
        return;
    };
    let Ok(language) = env.new_string(language) else {
        return;
    };
    if let Err(error) = env.call_method(
        instance.as_obj(),
        "setAudioLanguage",
        "(Ljava/lang/String;)V",
        &[JValue::Object(&language)],
    ) {
        log::error!("player bridge setAudioLanguage failed: {error}");
        if env.exception_check().unwrap_or(false) {
            let _ = env.exception_describe();
            let _ = env.exception_clear();
        }
    }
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
