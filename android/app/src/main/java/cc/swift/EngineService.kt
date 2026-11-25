package cc.swift

import android.app.Service
import android.content.Intent
import android.os.IBinder
import android.util.Log
import java.io.File
import java.security.MessageDigest

/**
 * Thin Android helper (architecture.md §3, §8): hosts the embedded Node.js
 * runtime and CinePro Core in the dedicated ":engine" process.
 *
 * Node can only be started once per process and cannot be restarted cleanly, so
 * running it in its own process means the app can restart the engine by
 * stopping this process. All engine behaviour lives in engine/main.js and in
 * the Rust cdylib; this class only does Android plumbing: load the libraries,
 * stage the JS bundle from assets, and hand the config to Rust.
 */
class EngineService : Service() {
    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (intent == null) {
            stopSelf()
            return START_NOT_STICKY
        }

        // Node can only be started once per process; a second node::Start in
        // this process would corrupt the runtime. The activity stops the
        // service when it finishes, so a fresh process starts on the next run.
        val requestedPort = intent.getIntExtra(EXTRA_PORT, 0)
        if (started) {
            if (requestedPort == runningPort) {
                // Same session re-requesting the engine it already has.
                Log.i(TAG, "engine already running on port $requestedPort")
            } else {
                // A different port means a new session that wants a fresh token,
                // but Node cannot restart in this process: end the process so
                // the next request starts cleanly.
                Log.w(TAG, "engine restart requested; ending this process")
                android.os.Process.killProcess(android.os.Process.myPid())
            }
            return START_NOT_STICKY
        }

        val port = intent.getIntExtra(EXTRA_PORT, 0)
        val token = intent.getStringExtra(EXTRA_TOKEN).orEmpty()
        val tmdbApiKey = intent.getStringExtra(EXTRA_TMDB_API_KEY).orEmpty()

        if (port == 0 || token.isEmpty() || tmdbApiKey.isEmpty()) {
            Log.e(TAG, "engine start requested without port/token/TMDb key")
            stopSelf()
            return START_NOT_STICKY
        }

        // Only a request that got this far counts as a start: a malformed one
        // must not leave the service thinking Node is already running.
        started = true
        runningPort = port

        // Publish this session's config so a restarted UI process reuses the
        // token of the engine that is already running (app-private directory).
        runCatching {
            File(filesDir, "engine/running.txt").writeText("$port|$token|$tmdbApiKey")
        }

        val bundleDir = try {
            stageBundle()
        } catch (error: Exception) {
            Log.e(TAG, "could not stage the engine bundle", error)
            stopSelf()
            return START_NOT_STICKY
        }

        Thread({
            try {
                nativeStartEngine(
                    port,
                    token,
                    tmdbApiKey,
                    bundleDir.absolutePath,
                    cacheDir.absolutePath,
                )
            } catch (error: Throwable) {
                Log.e(TAG, "engine process failed", error)
            }
        }, "swift-engine-node").start()

        return START_NOT_STICKY
    }

    /**
     * The user closed Swift from Recents. Nothing may keep the engine (and with
     * it the whole Node runtime) alive in the background, and Node cannot be
     * stopped once started, so the ":engine" process has to end. Deleting the
     * running config also means the next launch starts a fresh session instead
     * of reusing a token that belongs to a dead process.
     */
    override fun onTaskRemoved(rootIntent: Intent?) {
        super.onTaskRemoved(rootIntent)
        Log.i(TAG, "task removed; ending the engine process")
        runCatching { File(filesDir, "engine/running.txt").delete() }
        stopSelf()
        android.os.Process.killProcess(android.os.Process.myPid())
    }

    /**
     * Copies assets/engine/{bundle.js,bundle.sha256} into files/engine/ when the
     * hash changed (first run or an app update), so the engine always runs the
     * bundle that shipped with this APK.
     */
    private fun stageBundle(): File {
        val dir = File(filesDir, "engine")
        if (!dir.exists() && !dir.mkdirs()) {
            throw IllegalStateException("cannot create ${dir.absolutePath}")
        }

        val expected = assets.open("engine/bundle.sha256").use { it.readBytes() }
            .toString(Charsets.UTF_8).trim()
        val stamp = File(dir, "bundle.sha256")
        val current = if (stamp.exists()) stamp.readText().trim() else ""

        if (current != expected) {
            val bytes = assets.open("engine/bundle.js").use { it.readBytes() }
            val digest = MessageDigest.getInstance("SHA-256").digest(bytes)
                .joinToString("") { "%02x".format(it) }
            if (digest != expected) {
                throw IllegalStateException("engine bundle checksum mismatch (assets are corrupt)")
            }
            File(dir, "bundle.js").writeBytes(bytes)
            stamp.writeText("$expected\n")
            Log.i(TAG, "staged engine bundle ${expected.take(16)}…")
        }

        return dir
    }

    private external fun nativeStartEngine(
        port: Int,
        token: String,
        tmdbApiKey: String,
        filesDir: String,
        cacheDir: String,
    ): Boolean

    companion object {
        private const val TAG = "SwiftEngine"

        @Volatile
        private var started = false

        @Volatile
        private var runningPort = 0
        const val EXTRA_PORT = "port"
        const val EXTRA_TOKEN = "token"
        const val EXTRA_TMDB_API_KEY = "tmdbApiKey"

        init {
            // libnode.so must be loaded before the library that links against it.
            System.loadLibrary("node")
            System.loadLibrary("swift_engine_host")
        }
    }
}
