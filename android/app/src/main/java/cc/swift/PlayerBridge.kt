package cc.swift

import android.app.Activity
import android.content.pm.ActivityInfo
import android.content.res.Configuration
import android.graphics.Color
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.util.Log
import android.view.Gravity
import android.view.SurfaceView
import android.view.View
import android.view.WindowInsets
import android.view.WindowInsetsController
import android.view.WindowManager
import android.widget.FrameLayout
import androidx.media3.common.AudioAttributes
import androidx.media3.common.C
import androidx.media3.common.MediaItem
import androidx.media3.common.PlaybackException
import androidx.media3.common.Player
import androidx.media3.common.VideoSize
import androidx.media3.common.util.UnstableApi
import androidx.media3.datasource.DefaultHttpDataSource
import androidx.media3.datasource.ResolvingDataSource
import androidx.media3.exoplayer.DefaultLoadControl
import androidx.media3.exoplayer.ExoPlayer
import androidx.media3.exoplayer.hls.HlsMediaSource
import androidx.media3.exoplayer.source.ProgressiveMediaSource

/**
 * Thin Android helper (architecture.md §3, §10): the only place that touches
 * ExoPlayer. Rust owns every decision — which source to play, when to fall back
 * to the next one, what the UI shows — and calls in over JNI. This class only
 * keeps a SurfaceView, drives the player and reports state back through one
 * native callback.
 *
 * The per-launch engine token is attached **only** to loopback requests, so a
 * direct third-party stream never sees it (D8).
 */
@UnstableApi
object PlayerBridge {
    private const val TAG = "SwiftPlayer"
    private const val TICK_MS = 250L
    private const val USER_AGENT =
        "Mozilla/5.0 (Linux; Android 14; Swift) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0 Mobile Safari/537.36"

    // Event kinds shared with src/player/bridge.rs.
    private const val EVENT_READY = 0
    private const val EVENT_TICK = 1
    private const val EVENT_BUFFERING = 2
    private const val EVENT_PLAYING = 3
    private const val EVENT_ENDED = 4
    private const val EVENT_ERROR = 5
    private const val EVENT_VIDEO_SIZE = 6

    private val handler = Handler(Looper.getMainLooper())
    private var activity: Activity? = null
    private var player: ExoPlayer? = null
    private var surfaceView: SurfaceView? = null
    private var ticker: Runnable? = null
    private var videoWidth = 0
    private var videoHeight = 0
    private var locked = false
    private var controlsVisible = true

    // Reserved control bars on the Slint player page, in dp. Both sides agree on
    // these numbers: Slint lays the bars out, Kotlin keeps the video out of them.
    private const val TOP_BAR_DP = 56f
    private const val BOTTOM_BAR_DP = 104f

    
    fun attach(activity: Activity) {
        this.activity = activity
    }

    /** Called from Rust on a worker thread; everything here hops to the main thread. */
    
    fun prepare(url: String, isHls: Boolean, startMs: Long, token: String) {
        handler.post { prepareInternal(url, isHls, startMs, token) }
    }

    
        // Block bodies, so the JNI signature stays `()V` for every call from Rust.
    fun play() {
        handler.post { player?.play() }
    }

    fun pause() {
        handler.post { player?.pause() }
    }

    fun seekTo(ms: Long) {
        handler.post {
            player?.let { if (it.isCommandAvailable(Player.COMMAND_SEEK_IN_CURRENT_MEDIA_ITEM)) it.seekTo(ms) }
        }
    }

    /** 0 = Auto. Constrains the video track height without restarting playback. */
    
    fun setMaxVideoHeight(height: Int) {
        handler.post {
            val p = player ?: return@post
            val maxHeight = if (height <= 0) Int.MAX_VALUE else height
            p.trackSelectionParameters = p.trackSelectionParameters.buildUpon()
                .setMaxVideoSize(Int.MAX_VALUE, maxHeight)
                .build()
        }
    }

    /** Locks to the orientation the device is in now, or releases the lock. */
    
    fun setOrientationLocked(shouldLock: Boolean) {
        handler.post {
            val current = activity ?: return@post
            locked = shouldLock
            current.requestedOrientation = if (!shouldLock) {
                ActivityInfo.SCREEN_ORIENTATION_UNSPECIFIED
            } else {
                val landscape =
                    current.resources.configuration.orientation == Configuration.ORIENTATION_LANDSCAPE
                if (landscape) ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE
                else ActivityInfo.SCREEN_ORIENTATION_SENSOR_PORTRAIT
            }
        }
    }

    
        fun release() {
        handler.post { releaseInternal() }
    }

    /**
     * The video rect depends on whether the bars are up: with the controls
     * hidden the surface fills the window, so tapping the video is a real
     * "cinema mode" rather than an overlay over a frozen picture.
     */
    fun setControlsVisible(visible: Boolean) {
        Log.i(TAG, "controls visible=$visible")
        handler.post {
            controlsVisible = visible
            activity?.let { layoutSurface(it) }
        }
    }

    /** Called by the activity when the app goes to the background. */
    fun onActivityStop() {
        handler.post {
            player?.let {
                if (it.isPlaying) it.pause()
            }
        }
    }

    private fun prepareInternal(url: String, isHls: Boolean, startMs: Long, token: String) {
        val current = activity ?: run {
            emit(EVENT_ERROR, 0, 0, "no activity")
            return
        }
        releaseInternal()

        val httpFactory = DefaultHttpDataSource.Factory()
            .setAllowCrossProtocolRedirects(true)
            .setUserAgent(USER_AGENT)
            .setConnectTimeoutMs(15_000)
            .setReadTimeoutMs(20_000)

        // The engine token belongs to loopback requests only (architecture.md §10).
        val dataSourceFactory = ResolvingDataSource.Factory(httpFactory) { spec ->
            val host = spec.uri.host
            if (host == "127.0.0.1" || host == "localhost") {
                spec.withRequestHeaders(mapOf("X-Swift-Token" to token))
            } else {
                spec
            }
        }

        // Small start buffer for a fast first frame, larger once playing.
        val loadControl = DefaultLoadControl.Builder()
            .setBufferDurationsMs(12_000, 60_000, 1_000, 3_000)
            .build()

        val exo = ExoPlayer.Builder(current)
            .setLoadControl(loadControl)
            .setSeekBackIncrementMs(10_000)
            .setSeekForwardIncrementMs(10_000)
            .build()

        exo.setAudioAttributes(
            AudioAttributes.Builder()
                .setUsage(C.USAGE_MEDIA)
                .setContentType(C.AUDIO_CONTENT_TYPE_MOVIE)
                .build(),
            true,
        )

        val item = MediaItem.fromUri(url)
        val mediaSource = if (isHls) {
            HlsMediaSource.Factory(dataSourceFactory).createMediaSource(item)
        } else {
            ProgressiveMediaSource.Factory(dataSourceFactory).createMediaSource(item)
        }

        val surface = ensureSurface(current)
        exo.setVideoSurfaceView(surface)

        exo.addListener(object : Player.Listener {
            override fun onPlaybackStateChanged(state: Int) {
                when (state) {
                    Player.STATE_READY -> {
                        if (exo.playbackState == Player.STATE_READY) {
                            emit(EVENT_READY, exo.duration.coerceAtLeast(0), 0, "")
                        }
                    }
                    Player.STATE_BUFFERING -> emit(EVENT_BUFFERING, 1, 0, "")
                    Player.STATE_ENDED -> {
                        emit(EVENT_ENDED, exo.currentPosition, exo.duration, "")
                        stopTicker()
                    }
                    else -> {}
                }
            }

            override fun onRenderedFirstFrame() {
                Log.i(TAG, "first frame rendered (${videoWidth}x${videoHeight})")
            }

            override fun onIsPlayingChanged(isPlaying: Boolean) {
                emit(EVENT_PLAYING, if (isPlaying) 1 else 0, 0, "")
                if (isPlaying) {
                    startTicker(current)
                    current.window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
                } else {
                    current.window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
                }
            }

            override fun onPlayerError(error: PlaybackException) {
                Log.w(TAG, "player error ${error.errorCodeName}: ${error.message}", error)
                stopTicker()
                emit(
                    EVENT_ERROR,
                    error.errorCode.toLong(),
                    0,
                    "${error.errorCodeName}: ${error.message ?: "playback failed"}",
                )
            }

            override fun onVideoSizeChanged(size: VideoSize) {
                videoWidth = size.width
                videoHeight = size.height
                emit(EVENT_VIDEO_SIZE, size.width.toLong(), size.height.toLong(), "")
                layoutSurface(current)
            }
        })

        player = exo
        showImmersive(current)

        exo.setMediaSource(mediaSource)
        if (startMs > 0) exo.seekTo(startMs)
        exo.prepare()
        exo.playWhenReady = true
    }

    private fun ensureSurface(activity: Activity): SurfaceView {
        surfaceView?.let { return it }
        val view = SurfaceView(activity)
        // Above the Slint window: the window is opaque, so a surface behind it
        // would never be visible. The Slint player page keeps solid bars free
        // of the video instead of drawing controls on top of it (D27).
        view.setZOrderMediaOverlay(false)
        view.setZOrderOnTop(true)
        view.setBackgroundColor(Color.BLACK)
        view.holder.setFormat(android.graphics.PixelFormat.OPAQUE)
        // Taps on the picture toggle the controls; Slint cannot see them.
        val root = activity.window.decorView as FrameLayout
        root.addView(
            view,
            FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.MATCH_PARENT,
                Gravity.CENTER,
            ),
        )
        // Visible from the start: a SurfaceView only gets a surface while it is
        // visible, and the video renderer waits for one.
        view.visibility = View.VISIBLE
        surfaceView = view
        return view
    }

    /**
     * Fits the video rectangle into the window, so letterboxing is exact and
     * no frame is ever stretched.
     */
    private fun layoutSurface(activity: Activity) {
        val view = surfaceView ?: return
        val parent = view.parent as? View ?: return
        val containerWidth = parent.width
        val containerHeight = parent.height
        if (containerWidth <= 0 || containerHeight <= 0 || videoWidth <= 0 || videoHeight <= 0) {
            // Size is not known yet; keep the view visible so it owns a surface.
            return
        }
        val density = activity.resources.displayMetrics.density
        val insets = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            activity.windowManager.currentWindowMetrics.windowInsets
                .getInsets(WindowInsets.Type.systemBars() or WindowInsets.Type.displayCutout())
        } else {
            null
        }
        val topPx = if (controlsVisible) ((TOP_BAR_DP * density).toInt() + (insets?.top ?: 0)) else 0
        val bottomPx =
            if (controlsVisible) ((BOTTOM_BAR_DP * density).toInt() + (insets?.bottom ?: 0)) else 0
        val availableWidth = containerWidth
        val availableHeight = (containerHeight - topPx - bottomPx).coerceAtLeast(1)

        val scale = minOf(
            availableWidth.toFloat() / videoWidth,
            availableHeight.toFloat() / videoHeight,
        )
        val width = (videoWidth * scale).toInt().coerceAtLeast(1)
        val height = (videoHeight * scale).toInt().coerceAtLeast(1)
        val params = FrameLayout.LayoutParams(
            width,
            height,
            Gravity.CENTER_HORIZONTAL or Gravity.TOP,
        )
        params.topMargin = topPx + (availableHeight - height) / 2
        view.layoutParams = params
        view.visibility = View.VISIBLE
    }

    private fun startTicker(activity: Activity) {
        stopTicker()
        val runnable = object : Runnable {
            override fun run() {
                val p = player ?: return
                emit(EVENT_TICK, p.currentPosition, p.duration, "")
                layoutSurface(activity)
                handler.postDelayed(this, TICK_MS)
            }
        }
        ticker = runnable
        handler.postDelayed(runnable, TICK_MS)
    }

    private fun stopTicker() {
        ticker?.let { handler.removeCallbacks(it) }
        ticker = null
    }

    private fun releaseInternal() {
        stopTicker()
        player?.let {
            it.setVideoSurfaceView(null)
            it.release()
        }
        player = null
        activity?.let {
            it.window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
            hideImmersive(it)
        }
        surfaceView?.let { view ->
            (view.parent as? FrameLayout)?.removeView(view)
        }
        surfaceView = null
        videoWidth = 0
        videoHeight = 0
        if (locked) {
            activity?.requestedOrientation = ActivityInfo.SCREEN_ORIENTATION_UNSPECIFIED
            locked = false
        }
    }

    private fun showImmersive(activity: Activity) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            activity.window.insetsController?.let { controller ->
                controller.hide(WindowInsets.Type.systemBars())
                controller.systemBarsBehavior =
                    WindowInsetsController.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
            }
        } else {
            @Suppress("DEPRECATION")
            activity.window.decorView.systemUiVisibility =
                View.SYSTEM_UI_FLAG_FULLSCREEN or
                View.SYSTEM_UI_FLAG_HIDE_NAVIGATION or
                View.SYSTEM_UI_FLAG_IMMERSIVE_STICKY or
                View.SYSTEM_UI_FLAG_LAYOUT_STABLE
        }
    }

    private fun hideImmersive(activity: Activity) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            activity.window.insetsController?.show(WindowInsets.Type.systemBars())
        } else {
            @Suppress("DEPRECATION")
            activity.window.decorView.systemUiVisibility = 0
        }
    }

    private fun emit(kind: Int, a: Long, b: Long, text: String) {
        nativeEvent(kind, a, b, text)
    }

    /** Implemented in Rust (src/player/mod.rs). */
    
    @JvmStatic
    private external fun nativeEvent(kind: Int, a: Long, b: Long, text: String)

}
