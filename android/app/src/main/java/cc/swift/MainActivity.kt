package cc.swift

import android.app.NativeActivity
import android.os.Bundle

/**
 * Thin Android helper (architecture.md §3): the activity that hosts the Rust +
 * Slint surface. Slint's android-activity backend requires NativeActivity or a
 * subclass; `android.app.lib_name` in the manifest points at libswift.so.
 *
 * All app logic and UI live in Rust/Slint. This class only does Android-only
 * plumbing (window insets and, later, hosting the ExoPlayer SurfaceView).
 */
class MainActivity : NativeActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
    }
}
