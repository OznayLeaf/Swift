package cc.swift

import android.app.NativeActivity
import android.content.Intent
import android.content.res.Configuration
import android.os.Build
import android.os.Bundle
import android.util.Log
import android.view.KeyEvent
import android.view.WindowInsets
import android.view.inputmethod.InputMethodManager

/**
 * Thin Android helper (architecture.md §3): the activity that hosts the Rust +
 * Slint surface. Slint's android-activity backend requires NativeActivity or a
 * subclass; `android.app.lib_name` in the manifest points at libswift.so.
 *
 * All app logic and UI live in Rust/Slint. This class only does Android-only
 * plumbing: it reports window insets for the Slint safe areas, and starts the
 * engine service in its own process with the launch config Rust generated.
 */
class MainActivity : NativeActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)

        // Rust needs somewhere to cache catalog JSON and poster images.
        nativeSetPaths(filesDir.absolutePath, cacheDir.absolutePath)

        // The window stays opaque: the player's SurfaceView is composited above
        // it and the Slint player page reserves solid bars around the video
        // (D27).
        PlayerBridge.attach(this)
        // Native threads cannot FindClass app classes, so the bridge hands
        // itself (and its class) to Rust once.
        nativeInitPlayer(PlayerBridge)

        startEngineService()

        // A live path for insets (rotation, cutout changes) …
        window.decorView.setOnApplyWindowInsetsListener { _, insets ->
            publishInsets(insets)
            PlayerBridge.relayout()
            insets
        }
        window.decorView.requestApplyInsets()

        // … plus an initial read straight from the window metrics, because a
        // native surface often has its insets dispatched before this listener
        // is attached.
        publishMetricsInsets()
    }

    override fun onResume() {
        super.onResume()
        publishMetricsInsets()
        // Repaint the whole surface once the window has its final size, and
        // again after the first frames have landed. Slint repaints only what
        // changed, so a frame painted for a stale surface geometry would
        // otherwise stay on screen as garbled text and artwork.
        window.decorView.postDelayed({ nativeRepaint() }, 120)
        window.decorView.postDelayed({ nativeRepaint() }, 900)
        PlayerBridge.relayout()
    }

    override fun onStop() {
        // Never keep decoding in the background (architecture.md §10).
        PlayerBridge.onActivityStop()
        super.onStop()
    }

    /**
     * The activity survives a rotation (`configChanges`), and the window does
     * not hand its insets to the view again afterwards. The safe-area tokens
     * therefore kept the portrait values while the player was in landscape, and
     * its title and back button sat about 25 dp too low. Read them again once
     * the new geometry is in place, and recut the video surface for it.
     */
    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        settleInsets()
    }

    /**
     * Re-publishes the window insets until the new geometry has settled.
     *
     * One read is not enough on the way out of the player: for the first frames
     * the window still describes the immersive landscape window with its status
     * bar hidden, and a single read caught that state, published a zero
     * `safe-top` and nothing corrected it — the title sat under the status bar
     * until the next launch. In portrait `currentWindowMetrics` is used because
     * it is a fresh query and the window covers the whole display, so the
     * display's insets are exactly the ones to keep clear. In landscape
     * `rootWindowInsets` is the window's own: `currentWindowMetrics` describes
     * the display and would inset a window that already sits clear of the
     * cutout a second time (D141).
     */
    private fun settleInsets() {
        val view = window.decorView
        for (delay in INSET_SETTLE_DELAYS) {
            view.postDelayed({
                val portrait =
                    resources.configuration.orientation == Configuration.ORIENTATION_PORTRAIT
                if (portrait) {
                    publishMetricsInsets()
                } else {
                    view.rootWindowInsets?.let { publishInsets(it) }
                }
                PlayerBridge.relayout()
            }, delay)
        }
    }

    /**
     * The system Back button/gesture belongs to the app while an overlay (the
     * detail screen) is open; Rust decides and reports whether it consumed it.
     */
    override fun onKeyUp(keyCode: Int, event: KeyEvent?): Boolean {
        if (keyCode == KeyEvent.KEYCODE_BACK && nativeHandleBack()) {
            return true
        }
        return super.onKeyUp(keyCode, event)
    }

    @Suppress("DEPRECATION")
    override fun onBackPressed() {
        // Gesture navigation routes Back here on this API level.
        if (!nativeHandleBack()) {
            super.onBackPressed()
        }
    }

    /**
     * Dismisses the soft keyboard. Slint's clear-focus() alone does not hide the
     * IME on Android, so pressing Enter used to leave the keyboard covering the
     * results the user had just asked for. Called from Rust on the UI thread.
     */
    fun hideKeyboard() {
        val view = window.decorView
        view.post {
            getSystemService(InputMethodManager::class.java)
                ?.hideSoftInputFromWindow(view.windowToken, 0)
            view.clearFocus()
        }
    }

    override fun onDestroy() {
        // A finished activity means the user left the app: tear the engine down
        // so the next launch starts a fresh Node runtime with a fresh token.
        // Rotation does not recreate this activity (see configChanges).
        if (isFinishing) {
            PlayerBridge.release()
            stopService(Intent(this, EngineService::class.java))
        }
        super.onDestroy()
    }

    /** Rust owns the port, the per-launch token and the TMDb key. */
    private fun startEngineService() {
        // If an engine from an earlier UI process is still running, its config
        // is on disk; hand it to Rust so the token matches.
        val hint = runCatching { java.io.File(filesDir, "engine/running.txt").readText().trim() }
            .getOrNull()
            .orEmpty()
        val config = nativeEngineConfig(hint)
        if (config.isNullOrEmpty()) {
            Log.e(TAG, "engine config unavailable; engine not started")
            return
        }
        val parts = config.split('|')
        if (parts.size != 3) {
            Log.e(TAG, "malformed engine config")
            return
        }
        val intent = Intent(this, EngineService::class.java).apply {
            putExtra(EngineService.EXTRA_PORT, parts[0].toInt())
            putExtra(EngineService.EXTRA_TOKEN, parts[1])
            putExtra(EngineService.EXTRA_TMDB_API_KEY, parts[2])
        }
        startService(intent)
        Log.i(TAG, "engine service requested on port ${parts[0]}")
    }

    private fun publishMetricsInsets() {
        val density = resources.displayMetrics.density
        val px = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            val bars = windowManager.currentWindowMetrics.windowInsets
                .getInsets(WindowInsets.Type.systemBars() or WindowInsets.Type.displayCutout())
            intArrayOf(bars.top, bars.bottom, bars.left, bars.right)
        } else {
            val statusBar = resources.getIdentifier("status_bar_height", "dimen", "android")
            val top = if (statusBar > 0) resources.getDimensionPixelSize(statusBar) else 0
            intArrayOf(top, 0, 0, 0)
        }
        nativeSetInsets(px[0] / density, px[1] / density, px[2] / density, px[3] / density)
    }

    private fun publishInsets(insets: WindowInsets) {
        val density = resources.displayMetrics.density
        val (topPx, bottomPx, leftPx, rightPx) = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            val bars = insets.getInsets(WindowInsets.Type.systemBars() or WindowInsets.Type.displayCutout())
            intArrayOf(bars.top, bars.bottom, bars.left, bars.right)
        } else {
            @Suppress("DEPRECATION")
            intArrayOf(
                insets.systemWindowInsetTop,
                insets.systemWindowInsetBottom,
                insets.systemWindowInsetLeft,
                insets.systemWindowInsetRight,
            )
        }
        nativeSetInsets(topPx / density, bottomPx / density, leftPx / density, rightPx / density)
    }

    /** Implemented in Rust (src/engine/mod.rs); returns "port|token|tmdbKey". */
    private external fun nativeEngineConfig(runningHint: String): String?

    /** Implemented in Rust; dp values for the Slint safe-area tokens. */
    private external fun nativeSetInsets(top: Float, bottom: Float, left: Float, right: Float)

    /** Implemented in Rust (src/paths.rs); private app directories. */
    private external fun nativeSetPaths(filesDir: String, cacheDir: String)

    /** Implemented in Rust (src/detail.rs); true when an overlay closed. */
    private external fun nativeHandleBack(): Boolean

    /** Implemented in Rust (src/player/mod.rs); keeps the player bridge reachable. */
    private external fun nativeInitPlayer(bridge: PlayerBridge)

    /** Implemented in Rust (src/app.rs); repaints the whole Slint surface. */
    private external fun nativeRepaint()

    companion object {
        private const val TAG = "Swift"

        /**
         * Settle points for the inset re-read after a rotation. The status bar
         * comes back and the window resizes within the first few hundred
         * milliseconds; the last read is the one that counts.
         */
        private val INSET_SETTLE_DELAYS = longArrayOf(0, 150, 400, 900, 1600)

        init {
            // NativeActivity loads android.app.lib_name during its own start-up;
            // load it here so the JNI calls in onCreate always resolve.
            System.loadLibrary("swift")
        }
    }
}
