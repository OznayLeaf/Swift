//! Dismissing the Android soft keyboard.
//!
//! Slint's `TextInput.clear-focus()` moves focus but does not tell the IME to
//! close, so after Enter the keyboard stayed over the results. The activity owns
//! the window, so it owns the fix; this module reaches it with the JNI handle
//! `ndk-context` already gives the app.

/// Hides the soft keyboard (and clears the decor view's focus).
///
/// A no-op off Android: the module still compiles for the host so the rest of
/// the crate can call it unconditionally.
pub fn hide() {
    #[cfg(target_os = "android")]
    {
        use jni::objects::JObject;

        let context = ndk_context::android_context();
        // Both casts are the JNI handles `ndk-context` received from the
        // activity; they live for the whole process.
        let Ok(vm) = (unsafe { jni::JavaVM::from_raw(context.vm().cast()) }) else {
            return;
        };
        let Ok(mut env) = vm.attach_current_thread() else {
            return;
        };
        let activity = unsafe { JObject::from_raw(context.context().cast()) };
        if env
            .call_method(&activity, "hideKeyboard", "()V", &[])
            .is_err()
        {
            // A missing method must not leave a pending exception behind: the
            // next JNI call on this thread would then fail for an unrelated
            // reason.
            let _ = env.exception_clear();
        }
    }
}
