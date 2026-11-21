package cc.swift

import android.app.Activity
import android.content.Context
import android.content.pm.ActivityInfo
import android.graphics.Color
import android.net.Uri
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.util.Log
import android.view.Gravity
import android.view.Surface
import android.view.SurfaceView
import android.view.View
import android.view.WindowInsets
import android.view.WindowInsetsController
import android.view.WindowManager
import android.widget.FrameLayout
import androidx.media3.common.AudioAttributes
import androidx.media3.common.C
import androidx.media3.common.text.Cue
import androidx.media3.common.text.CueGroup
import androidx.media3.common.MediaItem
import androidx.media3.common.PlaybackException
import androidx.media3.common.Player
import androidx.media3.common.Tracks
import androidx.media3.common.VideoSize
import androidx.media3.common.util.UnstableApi
import androidx.media3.datasource.DataSource
import androidx.media3.datasource.DataSpec
import androidx.media3.datasource.DefaultHttpDataSource
import androidx.media3.datasource.ResolvingDataSource
import androidx.media3.datasource.TransferListener
import androidx.media3.datasource.cache.CacheDataSource
import androidx.media3.datasource.cache.LeastRecentlyUsedCacheEvictor
import androidx.media3.datasource.cache.SimpleCache
import androidx.media3.exoplayer.DefaultLoadControl
import androidx.media3.exoplayer.DefaultRenderersFactory
import androidx.media3.exoplayer.Renderer
import androidx.media3.exoplayer.ExoPlayer
import androidx.media3.exoplayer.hls.HlsMediaSource
import androidx.media3.exoplayer.source.MergingMediaSource
import androidx.media3.exoplayer.source.ProgressiveMediaSource
import androidx.media3.exoplayer.source.SingleSampleMediaSource
import androidx.media3.exoplayer.text.TextOutput
import androidx.media3.exoplayer.text.TextRenderer
import androidx.media3.exoplayer.util.EventLogger
import org.json.JSONArray
import java.io.File
import java.io.IOException
import java.util.concurrent.atomic.AtomicLong

/**
 * Thin Android helper (architecture.md §3, §10): the only place that touches
 * ExoPlayer. Rust owns every decision — which source plays, which subtitle is
 * on, how the picture is capped, when to advance to the next episode — and
 * calls in over JNI. This class keeps the SurfaceView, drives the player and
 * reports state back through one native callback.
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

    // Event kinds shared with src/player/mod.rs.
    private const val EVENT_READY = 0
    private const val EVENT_TICK = 1
    private const val EVENT_BUFFERING = 2
    private const val EVENT_PLAYING = 3
    private const val EVENT_ENDED = 4
    private const val EVENT_ERROR = 5
    private const val EVENT_VIDEO_SIZE = 6
    private const val EVENT_TRACKS = 7
    private const val EVENT_CUES = 8
    private const val EVENT_AUDIO = 9
    private const val EVENT_FIRST_FRAME = 10

    private val handler = Handler(Looper.getMainLooper())
    private val REQUESTS = AtomicLong(0)

    // One SimpleCache per process, opened lazily and kept: it must never be
    // opened twice for the same directory.
    private var cache: SimpleCache? = null

    private fun streamCache(context: Context): SimpleCache = cache ?: SimpleCache(
        File(context.cacheDir, "streams"),
        LeastRecentlyUsedCacheEvictor(256L * 1024 * 1024),
    ).also { cache = it }

    private var activity: Activity? = null
    private var player: ExoPlayer? = null
    // The picture is a SurfaceView layer above the window; captions therefore
    // travel to Slint as text and are drawn in a solid strip below the picture
    // (D34).
    private var surfaceView: SurfaceView? = null
    private var ticker: Runnable? = null
    private var videoWidth = 0
    private var videoHeight = 0
    private var locked = false
    private var controlsVisible = true
    // 0 = fit (contain), 1 = crop (cover), 2 = stretch.
    private var aspectMode = 0

    // The control bars and the caption strip are Slint overlays drawn on top of
    // the picture, so the surface reserves none of them.

    fun attach(activity: Activity) {
        this.activity = activity
    }

    /** Called from Rust on a worker thread; everything here hops to the main thread. */
    fun prepare(
        url: String,
        isHls: Boolean,
        startMs: Long,
        token: String,
        subtitlesJson: String,
        traceId: Long,
    ) {
        handler.post { prepareInternal(url, isHls, startMs, token, subtitlesJson, traceId) }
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

    /** Empty string turns subtitles off; otherwise the preferred language. */
    fun setSubtitleLanguage(language: String) {
        handler.post {
            val p = player ?: return@post
            val builder = p.trackSelectionParameters.buildUpon()
            if (language.isEmpty()) {
                builder.setTrackTypeDisabled(C.TRACK_TYPE_TEXT, true)
            } else {
                builder.setTrackTypeDisabled(C.TRACK_TYPE_TEXT, false)
                    .setPreferredTextLanguage(language)
                    .setSelectUndeterminedTextLanguage(true)
            }
            p.trackSelectionParameters = builder.build()
        }
    }

    /**
     * Preferred audio language, e.g. "en". Empty clears the preference. Applied
     * on top of whatever the stream chose, so it costs nothing when the stream
     * carries only one language.
     */
    fun setAudioLanguage(language: String) {
        handler.post {
            val p = player ?: return@post
            p.trackSelectionParameters = p.trackSelectionParameters.buildUpon()
                .setPreferredAudioLanguage(language.ifEmpty { null })
                .build()
        }
    }

    /**
     * Watching is widescreen: entering the player forces landscape and leaving
     * it hands the orientation back to the system. The activity survives the
     * rotation (configChanges), so the Slint page and the engine are untouched.
     */
    fun setPlayerLandscape(on: Boolean) {
        handler.post {
            val current = activity ?: return@post
            current.requestedOrientation = if (on) {
                ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE
            } else {
                ActivityInfo.SCREEN_ORIENTATION_UNSPECIFIED
            }
        }
    }

    /** 0 = fit, 1 = crop, 2 = stretch. Recuts the surface; playback is untouched. */
    fun setAspectMode(mode: Int) {
        handler.post {
            aspectMode = mode.coerceIn(0, 2)
            activity?.let { layoutSurface(it) }
        }
    }

    fun setOrientationLocked(shouldLock: Boolean) {
        handler.post {
            val current = activity ?: return@post
            locked = shouldLock
            // The activity handles configChanges, so resources.configuration can
            // still describe the portrait window the player was opened from: two
            // lock taps in a row read "portrait" there and pinned the player to
            // portrait. The display's rotation is always current, and it also
            // carries which side to pin, which SENSOR_LANDSCAPE threw away.
            val rotation = current.window?.decorView?.display?.rotation
            current.requestedOrientation = if (!shouldLock) {
                if (player != null) ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE
                else ActivityInfo.SCREEN_ORIENTATION_UNSPECIFIED
            } else when (rotation) {
                Surface.ROTATION_90 -> ActivityInfo.SCREEN_ORIENTATION_LANDSCAPE
                Surface.ROTATION_270 -> ActivityInfo.SCREEN_ORIENTATION_REVERSE_LANDSCAPE
                Surface.ROTATION_180 -> ActivityInfo.SCREEN_ORIENTATION_REVERSE_PORTRAIT
                else -> ActivityInfo.SCREEN_ORIENTATION_PORTRAIT
            }
        }
    }

    /**
     * The video rect depends on whether the bars are up: with the controls
     * hidden the surface fills the window, so tapping the video is a real
     * "cinema mode" rather than an overlay over a frozen picture.
     */
    fun setControlsVisible(visible: Boolean) {
        handler.post {
            controlsVisible = visible
            activity?.let { layoutSurface(it) }
        }
    }

    fun release() {
        handler.post { releaseInternal() }
    }

    /** Called by the activity when the app goes to the background. */
    fun onActivityStop() {
        handler.post {
            player?.let {
                if (it.isPlaying) it.pause()
            }
        }
    }

    private fun prepareInternal(
        url: String,
        isHls: Boolean,
        startMs: Long,
        token: String,
        subtitlesJson: String,
        traceId: Long,
    ) {
        val current = activity ?: run {
            emit(EVENT_ERROR, 0, 0, "no activity")
            return
        }
        // S1: where the prepare time goes, step by step.
        val tEntry = SystemClock.elapsedRealtime()
        releaseInternal()
        val tRelease = SystemClock.elapsedRealtime()

        val httpFactory = DefaultHttpDataSource.Factory()
            .setAllowCrossProtocolRedirects(true)
            .setUserAgent(USER_AGENT)
            .setConnectTimeoutMs(15_000)
            .setReadTimeoutMs(20_000)

        // The engine token belongs to loopback requests only (architecture.md §10).
        val resolving = ResolvingDataSource.Factory(httpFactory) { spec ->
            val host = spec.uri.host
            if (host == "127.0.0.1" || host == "localhost") {
                spec.withRequestHeaders(mapOf("X-Swift-Token" to token))
            } else {
                spec
            }
        }

        // Segments already watched are served from disk, so resuming, scrubbing
        // back and reopening an episode cost no network at all (D66). The URLs
        // are stable, so the cache keys are too. The logger sits *below* the
        // cache: a line means real network, so a request the cache satisfied
        // simply has none.
        val dataSourceFactory = CacheDataSource.Factory()
            .setCache(streamCache(current))
            .setUpstreamDataSourceFactory(LoggingDataSource.Factory(resolving, traceId))
            .setFlags(CacheDataSource.FLAG_IGNORE_CACHE_ON_ERROR)

        // Fast first frame, then keep a deep cushion: playback starts after
        // under a second of video but keeps a full minute ahead, so a slow
        // moment further in does not turn into a spinner.
        val loadControl = DefaultLoadControl.Builder()
            .setBufferDurationsMs(10_000, 60_000, 800, 1_600)
            .setPrioritizeTimeOverSizeThresholds(true)
            .build()

        // Media3 1.11 disables the legacy text path, which is the only one that
        // parses side-loaded WebVTT samples into cues (D34).
        val renderersFactory = object : DefaultRenderersFactory(current) {
            override fun buildTextRenderers(
                context: Context,
                output: TextOutput,
                outputLooper: Looper,
                extensionRendererMode: Int,
                out: ArrayList<Renderer>,
            ) {
                val renderer = TextRenderer(output, outputLooper)
                renderer.experimentalSetLegacyDecodingEnabled(true)
                out.add(renderer)
            }
        }

        val tFactories = SystemClock.elapsedRealtime()
        val exo = ExoPlayer.Builder(current)
            .setRenderersFactory(renderersFactory)
            .setLoadControl(loadControl)
            .setSeekBackIncrementMs(10_000)
            .setSeekForwardIncrementMs(10_000)
            .build()
        val tPlayer = SystemClock.elapsedRealtime()

        // S1 only: Media3's own request/state timings under the SwiftPlayer tag,
        // so a stall can be placed on a specific load.
        exo.addAnalyticsListener(EventLogger())

        exo.setAudioAttributes(
            AudioAttributes.Builder()
                .setUsage(C.USAGE_MEDIA)
                .setContentType(C.AUDIO_CONTENT_TYPE_MOVIE)
                .build(),
            true,
        )

        val item = MediaItem.Builder().setUri(url).build()
        val subtitles = parseSubtitles(subtitlesJson)

        val picture = if (isHls) {
            HlsMediaSource.Factory(dataSourceFactory).createMediaSource(item)
        } else {
            ProgressiveMediaSource.Factory(dataSourceFactory).createMediaSource(item)
        }

        // Side-loaded WebVTT tracks: an HLS source does not pick up the item's
        // subtitle configurations, so they are merged in explicitly (D34).
        val tracks = subtitles.map {
            SingleSampleMediaSource.Factory(dataSourceFactory)
                .createMediaSource(it, C.TIME_UNSET)
        }
        val mediaSource = if (tracks.isEmpty()) {
            picture
        } else {
            MergingMediaSource(picture, *tracks.toTypedArray())
        }

        val tSource = SystemClock.elapsedRealtime()
        val surface = ensureSurface(current)
        exo.setVideoSurfaceView(surface)
        val tSurface = SystemClock.elapsedRealtime()

        exo.addListener(object : Player.Listener {
            override fun onPlaybackStateChanged(state: Int) {
                when (state) {
                    // Duration and position together: after a seek the bar
                    // must show the seek target, never the media length.
                    Player.STATE_READY -> emit(
                        EVENT_READY,
                        exo.duration.coerceAtLeast(0),
                        exo.currentPosition.coerceAtLeast(0),
                        "",
                    )
                    Player.STATE_BUFFERING -> emit(EVENT_BUFFERING, 1, 0, "")
                    Player.STATE_ENDED -> {
                        emit(EVENT_ENDED, exo.currentPosition, exo.duration, "")
                        stopTicker()
                    }
                    else -> {}
                }
            }

            override fun onRenderedFirstFrame() {
                Log.i(TAG, "first frame rendered (${videoWidth}x${videoHeight}) trace=$traceId")
                emit(EVENT_FIRST_FRAME, 0, 0, "")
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

            override fun onCues(cueGroup: CueGroup) {
                // Slint draws the caption text: it owns the only visible layer
                // outside the video rectangle (D34).
                val text = captionText(cueGroup.cues)
                if (text.isNotEmpty()) Log.i(TAG, "cues: ${text.take(60)}")
                emit(EVENT_CUES, 0, 0, text)
            }

            override fun onVideoSizeChanged(size: VideoSize) {
                videoWidth = size.width
                videoHeight = size.height
                emit(EVENT_VIDEO_SIZE, size.width.toLong(), size.height.toLong(), "")
                layoutSurface(current)
            }

            override fun onTracksChanged(tracks: Tracks) {
                // Report the video heights the stream offers, best first, plus
                // the one currently selected, e.g. "1080,720,480|720".
                val heights = sortedSetOf<Int>()
                var selected = 0
                for (group in tracks.groups) {
                    if (group.type != C.TRACK_TYPE_VIDEO) continue
                    for (index in 0 until group.length) {
                        val format = group.getTrackFormat(index)
                        if (format.height > 0) heights.add(format.height)
                        if (group.isTrackSelected(index)) selected = format.height
                    }
                }
                val list = heights.sortedDescending().joinToString(",")
                val textGroups = tracks.groups.count {
                    it.type == C.TRACK_TYPE_TEXT && it.isSelected
                }
                Log.i(TAG, "tracks: video=$list selected=$selected textGroups=$textGroups")
                emit(EVENT_TRACKS, 0, 0, "$list|$selected")

                // Audio languages in group order, plus the one in use, so Rust
                // can build the Audio menu and mark the current track.
                val audio = mutableListOf<String>()
                var selectedAudio = 0
                for (group in tracks.groups) {
                    if (group.type != C.TRACK_TYPE_AUDIO) continue
                    for (index in 0 until group.length) {
                        val format = group.getTrackFormat(index)
                        val code = format.language ?: "und"
                        if (!audio.contains(code)) audio.add(code)
                        if (group.isTrackSelected(index)) {
                            selectedAudio = audio.indexOf(code).coerceAtLeast(0)
                        }
                    }
                }
                if (audio.isNotEmpty()) {
                    emit(EVENT_AUDIO, 0, 0, "$selectedAudio|${audio.joinToString(",")}")
                }
            }
        })

        player = exo
        showImmersive(current)

        exo.setMediaSource(mediaSource)
        if (startMs > 0) exo.seekTo(startMs)
        exo.prepare()
        exo.playWhenReady = true
        val tStart = SystemClock.elapsedRealtime()
        Log.i(
            TAG,
            "prepare trace=$traceId steps release=${tRelease - tEntry}ms " +
                "factories=${tFactories - tRelease}ms player=${tPlayer - tFactories}ms " +
                "source=${tSource - tPlayer}ms surface=${tSurface - tSource}ms " +
                "start=${tStart - tSurface}ms subtitles=${subtitles.size}",
        )
    }

    private fun parseSubtitles(json: String): List<MediaItem.SubtitleConfiguration> {
        if (json.isBlank()) return emptyList()
        return try {
            val array = JSONArray(json)
            (0 until array.length()).mapNotNull { index ->
                val entry = array.getJSONObject(index)
                val url = entry.optString("url")
                if (url.isBlank()) return@mapNotNull null
                val language = entry.optString("language").ifBlank { "und" }
                val label = entry.optString("label").ifBlank { language }
                val mime = when {
                    url.contains(".srt", true) -> "application/x-subrip"
                    url.contains(".vtt", true) -> "text/vtt"
                    else -> "text/vtt"
                }
                MediaItem.SubtitleConfiguration.Builder(android.net.Uri.parse(url))
                    .setMimeType(mime)
                    .setLanguage(language)
                    .setLabel(label)
                    .setSelectionFlags(C.SELECTION_FLAG_DEFAULT)
                    .build()
            }
        } catch (error: Exception) {
            Log.w(TAG, "could not parse subtitle list", error)
            emptyList()
        }
    }

    private fun ensureSurface(activity: Activity): SurfaceView {
        surfaceView?.let { return it }
        val view = SurfaceView(activity)
        // Below the Slint surface, at the bottom of the hierarchy: the player
        // page is transparent there, so the picture shows through it while every
        // control, sheet and caption is drawn on top of the video (D59).
        view.setZOrderMediaOverlay(false)
        view.setZOrderOnTop(false)
        view.setBackgroundColor(Color.TRANSPARENT)
        view.holder.setFormat(android.graphics.PixelFormat.TRANSLUCENT)
        val root = activity.window.decorView as FrameLayout
        root.addView(
            view,
            0,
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

    /** Plain text of the cues currently on screen, one per line. */
    private fun captionText(cues: List<Cue>): String =
        cues.mapNotNull { it.text?.toString()?.trim() }
            .filter { it.isNotEmpty() }
            .joinToString(" ")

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
        // The picture fills the whole window: the bars and the caption strip are
        // drawn over it, so nothing is reserved for them and there is no black
        // strip along the bottom edge. Only the system insets are kept clear.
        val topPx = insets?.top ?: 0
        val bottomPx = insets?.bottom ?: 0
        val availableWidth = containerWidth
        val availableHeight = (containerHeight - topPx - bottomPx).coerceAtLeast(1)

        // Fit is the default: centred, scaled until one edge touches, never
        // cropped. Crop fills the window and lets the long edge run past it;
        // stretch fills it and ignores the aspect ratio.
        val width: Int
        val height: Int
        when (aspectMode) {
            1 -> {
                val scale = maxOf(
                    availableWidth.toFloat() / videoWidth,
                    availableHeight.toFloat() / videoHeight,
                )
                width = (videoWidth * scale).toInt().coerceAtLeast(1)
                height = (videoHeight * scale).toInt().coerceAtLeast(1)
            }
            2 -> {
                width = availableWidth
                height = availableHeight
            }
            else -> {
                val scale = minOf(
                    availableWidth.toFloat() / videoWidth,
                    availableHeight.toFloat() / videoHeight,
                )
                width = (videoWidth * scale).toInt().coerceAtLeast(1)
                height = (videoHeight * scale).toInt().coerceAtLeast(1)
            }
        }
        val params = FrameLayout.LayoutParams(
            width,
            height,
            Gravity.CENTER_HORIZONTAL or Gravity.TOP,
        )
        params.topMargin = topPx + (availableHeight - height) / 2
        view.visibility = View.VISIBLE

        // The playback ticker calls this four times a second, and assigning
        // LayoutParams always requests a layout pass even when the rectangle
        // is unchanged, so an identical frame is skipped.
        val current = view.layoutParams as? FrameLayout.LayoutParams
        if (current != null &&
            current.width == params.width &&
            current.height == params.height &&
            current.topMargin == params.topMargin &&
            current.gravity == params.gravity
        ) {
            return
        }
        view.layoutParams = params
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

    /**
     * S1 instrumentation: logs every request that actually reaches the network
     * (it sits below the cache, so a cache hit produces no line). The URI is
     * reduced to scheme, host and path: the query carries provider URLs and
     * signed parameters and must never be written to a log.
     */
    private class LoggingDataSource(
        private val upstream: DataSource,
        private val traceId: Long,
    ) : DataSource {
        private var uri = ""
        private var requestId = 0L
        private var startedAt = 0L
        private var bytes = 0L

        override fun addTransferListener(transferListener: TransferListener) {
            upstream.addTransferListener(transferListener)
        }

        override fun open(dataSpec: DataSpec): Long {
            requestId = REQUESTS.incrementAndGet()
            uri = describe(dataSpec.uri)
            startedAt = SystemClock.elapsedRealtime()
            bytes = 0
            Log.i(
                TAG,
                "net-open id=$requestId trace=$traceId $uri position=${dataSpec.position} " +
                    "length=${dataSpec.length}",
            )
            return try {
                upstream.open(dataSpec)
            } catch (error: IOException) {
                Log.w(
                    TAG,
                    "net id=$requestId trace=$traceId $uri bytes=0 ms=0 error=${error.javaClass.simpleName}",
                )
                throw error
            }
        }

        override fun read(buffer: ByteArray, offset: Int, length: Int): Int {
            val count = upstream.read(buffer, offset, length)
            if (count > 0) bytes += count
            return count
        }

        override fun close() {
            Log.i(
                TAG,
                "net id=$requestId trace=$traceId $uri bytes=$bytes ms=${SystemClock.elapsedRealtime() - startedAt}",
            )
            upstream.close()
        }

        override fun getUri(): Uri? = upstream.uri

        override fun getResponseHeaders(): Map<String, List<String>> = upstream.responseHeaders

        class Factory(
            private val upstream: DataSource.Factory,
            private val traceId: Long,
        ) : DataSource.Factory {
            override fun createDataSource(): DataSource =
                LoggingDataSource(upstream.createDataSource(), traceId)
        }
    }

    private fun emit(kind: Int, a: Long, b: Long, text: String) {
        nativeEvent(kind, a, b, text)
    }

    /** Implemented in Rust (src/player/mod.rs). */
    @JvmStatic
    private external fun nativeEvent(kind: Int, a: Long, b: Long, text: String)
}

/** Scheme, host and path only: never the query, which carries provider URLs. */
private fun describe(uri: Uri): String =
    "${uri.scheme}://${uri.host ?: "-"}${uri.path ?: "/"}"
