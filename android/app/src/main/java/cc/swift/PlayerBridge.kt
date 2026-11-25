package cc.swift

import android.app.Activity
import android.content.Context
import android.content.pm.ActivityInfo
import android.graphics.Color
import android.media.MediaCodecList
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
import androidx.media3.common.TrackGroup
import androidx.media3.common.TrackSelectionOverride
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
import androidx.media3.exoplayer.mediacodec.MediaCodecRenderer
import androidx.media3.exoplayer.source.MergingMediaSource
import androidx.media3.exoplayer.source.ProgressiveMediaSource
import androidx.media3.exoplayer.source.SingleSampleMediaSource
import androidx.media3.exoplayer.text.TextOutput
import androidx.media3.exoplayer.text.TextRenderer
import androidx.media3.exoplayer.util.EventLogger
import org.json.JSONArray
import org.json.JSONObject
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
    // A progressive file gets a little longer to produce its first frame than a
    // playlist does, because a resume seek into a multi-gigabyte file has to
    // read a real range first. Past these, the source is treated as stalled and
    // Rust moves to the next ranked one instead of leaving a spinner forever.
    private const val PROGRESSIVE_FIRST_FRAME_MS = 7_500L
    private const val HLS_FIRST_FRAME_MS = 7_500L
    private const val REBUFFER_MS = 15_000L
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
    private const val EVENT_TEXT = 11
    private const val EVENT_CUES = 8
    private const val EVENT_AUDIO = 9
    private const val EVENT_FIRST_FRAME = 10

    private val handler = Handler(Looper.getMainLooper())
    private val REQUESTS = AtomicLong(0)

    // Audio codecs this device can actually decode. A file carrying only
    // E-AC-3 played a silent picture while the menu still offered the track,
    // because Media3 cannot initialise a decoder the device does not have.
    private val decodableAudioMimes: Set<String> by lazy {
        val mimes = HashSet<String>()
        for (info in MediaCodecList(MediaCodecList.ALL_CODECS).codecInfos) {
            if (info.isEncoder) continue
            for (type in info.supportedTypes) if (type.startsWith("audio/")) mimes.add(type)
        }
        mimes
    }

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
    private var stallGuard: Runnable? = null
    private var firstFrameAt = 0L
    private var videoWidth = 0
    private var videoHeight = 0
    // Every audio track of the current stream, in the order the Audio menu
    // lists them. A menu pick is an index into this list; the group/track pair
    // is what actually switches the sound. Rebuilt whenever tracks change.
    private val audioTracks = mutableListOf<Pair<TrackGroup, Int>>()
    // A preference set before the player exists must still take effect, and it
    // must be in place *before* prepare(): a file whose default track is AC-3
    // would otherwise fail to initialise its decoder before the preference was
    // ever applied, even though the same file carries an AAC track.
    private var pendingAudioLanguages: List<String> = emptyList()
    // One codec rescue per prepared source, so a file with no usable audio at
    // all reports the error instead of looping.
    private var audioFallbackTried = false
    // Set when the source has no audio track this device can decode at all
    // (E-AC-3/AC-3 remuxes on a phone without those decoders). The picture then
    // plays without sound instead of the whole source being refused.
    private var audioDisabled = false
    private var locked = false
    private var controlsVisible = true
    // 0 = fit (contain), 1 = crop (cover), 2 = stretch.
    private var aspectMode = 0

    // The control bars and the caption strip are Slint overlays drawn on top of
    // the picture, so the surface reserves none of them.

    fun attach(activity: Activity) {
        this.activity = activity
    }

    /**
     * Decoders this device really has, named the way the engine names codecs:
     * `{"video":["avc","hevc"],"audio":["aac","opus"]}`. Rust ranks the
     * scraped sources with it, so an HEVC-only 1080p list on a device without
     * HEVC is not tried first (and does not spend its twelve-second first-frame
     * guard) when a playable H.264 source is right behind it.
     */
    fun codecSupport(): String {
        val video = sortedSetOf<String>()
        val audio = sortedSetOf<String>()
        for (info in MediaCodecList(MediaCodecList.ALL_CODECS).codecInfos) {
            if (info.isEncoder) continue
            for (type in info.supportedTypes) {
                when (type) {
                    "video/avc" -> video.add("avc")
                    "video/hevc" -> video.add("hevc")
                    "video/av01" -> video.add("av1")
                    "video/x-vnd.on2.vp9" -> video.add("vp9")
                    "audio/mp4a-latm" -> audio.add("aac")
                    "audio/ac3" -> audio.add("ac3")
                    "audio/eac3", "audio/eac3-joc" -> audio.add("eac3")
                    "audio/vnd.dts", "audio/vnd.dts.hd" -> audio.add("dts")
                    "audio/true-hd" -> audio.add("truehd")
                    "audio/opus" -> audio.add("opus")
                    "audio/flac" -> audio.add("flac")
                    "audio/mpeg" -> audio.add("mp3")
                    "audio/vorbis" -> audio.add("vorbis")
                }
            }
        }
        return JSONObject().put("video", JSONArray(video)).put("audio", JSONArray(audio)).toString()
    }

    /** Called from Rust on a worker thread; everything here hops to the main thread. */
    fun prepare(
        url: String,
        isHls: Boolean,
        startMs: Long,
        token: String,
        subtitlesJson: String,
        traceId: Long,
        headersJson: String,
    ) {
        handler.post {
            prepareInternal(url, isHls, startMs, token, subtitlesJson, traceId, headersJson)
        }
    }

    /**
     * Headers a source's CDN insists on (VidLink serves its 1080p files only to
     * requests carrying its Referer). Empty or unreadable JSON means none.
     */
    private fun requestedHeaders(json: String): Map<String, String> {
        if (json.isBlank()) return emptyMap()
        return try {
            val parsed = JSONObject(json)
            val out = HashMap<String, String>()
            for (key in parsed.keys()) {
                val value = parsed.optString(key)
                if (value.isNotEmpty()) out[key] = value
            }
            out
        } catch (_: Exception) {
            emptyMap()
        }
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
     * Preferred audio languages, best first (comma-separated), e.g.
     * `"de,en"`: the title's original language and then the English fallback.
     * Empty clears the preference and lets the stream keep its default audio.
     * The selector falls back to the stream's own default when none of these
     * languages exists, so a title carried only in Hindi still plays.
     */
    fun setAudioLanguage(language: String) {
        val codes = language.split(',').map { it.trim() }.filter { it.isNotEmpty() }
        handler.post {
            pendingAudioLanguages = codes
            applyPreferredAudio(player)
        }
    }

    private fun applyPreferredAudio(target: ExoPlayer?) {
        val p = target ?: return
        val builder = p.trackSelectionParameters.buildUpon()
        if (pendingAudioLanguages.isEmpty()) {
            builder.setPreferredAudioLanguage(null)
        } else {
            builder.setPreferredAudioLanguages(*pendingAudioLanguages.toTypedArray())
        }
        p.trackSelectionParameters = builder.build()
    }

    /**
     * Switches the playing audio to the track the Audio menu lists at `index`.
     * A language preference alone cannot choose between two tracks of the same
     * language, and cannot switch at all when every track reports `und`, so the
     * pick is applied as an explicit selection override on that exact track.
     */
    fun selectAudio(index: Int) {
        handler.post {
            val p = player ?: return@post
            val (group, trackIndex) = audioTracks.getOrNull(index) ?: return@post
            p.trackSelectionParameters = p.trackSelectionParameters.buildUpon()
                .addOverride(TrackSelectionOverride(group, trackIndex))
                .build()
            Log.i(TAG, "audio selected index=$index language=${group.getFormat(trackIndex).language}")
        }
    }

    /**
     * Watching is widescreen: entering the player forces landscape and leaving
     * it pins the app back to portrait (the manifest default). Rotation is
     * otherwise off, so no other screen can turn sideways. The activity survives
     * the rotation (configChanges), so the Slint page and the engine are
     * untouched.
     */
    fun setPlayerLandscape(on: Boolean) {
        handler.post {
            val current = activity ?: return@post
            current.requestedOrientation = if (on) {
                ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE
            } else {
                ActivityInfo.SCREEN_ORIENTATION_PORTRAIT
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
                else ActivityInfo.SCREEN_ORIENTATION_PORTRAIT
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

    /** Re-run the surface sizing after the window geometry changed (rotation,
     *  insets, cutout). Without this the surface keeps its old rectangle and
     *  the picture can end up stretched or cut off while paused. */
    fun relayout() {
        handler.post { activity?.let { layoutSurface(it) } }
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
            // The ticker otherwise keeps waking the app four times a second
            // for as long as it sits in the background. Pausing reports the
            // position through `onIsPlayingChanged`, which is what saves it.
            stopTicker()
        }
    }

    private fun prepareInternal(
        url: String,
        isHls: Boolean,
        startMs: Long,
        token: String,
        subtitlesJson: String,
        traceId: Long,
        headersJson: String,
    ) {
        val current = activity ?: run {
            emit(EVENT_ERROR, 0, 0, "no activity")
            return
        }
        // S1: where the prepare time goes, step by step.
        val tEntry = SystemClock.elapsedRealtime()
        releaseInternal()
        val tRelease = SystemClock.elapsedRealtime()

        val sourceHeaders = requestedHeaders(headersJson)
        val httpFactory = DefaultHttpDataSource.Factory()
            .setAllowCrossProtocolRedirects(true)
            .setUserAgent(USER_AGENT)
            .setConnectTimeoutMs(15_000)
            .setReadTimeoutMs(20_000)
            .apply {
                if (sourceHeaders.isNotEmpty()) setDefaultRequestProperties(sourceHeaders)
            }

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
            init {
                // Let Media3 try another decoder/software fallback before giving
                // up on a track. Without this a single unsupported audio codec
                // failed the whole source even when a usable decoder existed.
                setEnableDecoderFallback(true)
            }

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
                    Player.STATE_READY -> {
                        // The picture arrived: a later rebuffer arms its own
                        // guard, and the first-frame one is no longer needed.
                        if (firstFrameAt != 0L) disarmStallGuard()
                        // What is really coming out of the speakers, not what a
                        // menu tick says: this is the line that proves an audio
                        // switch took effect.
                        Log.i(TAG, "ready: playing audio=${selectedAudioSummary(exo)}")
                        // The settled audio state: at READY an unselected audio
                        // group means this device cannot decode any of the
                        // file's audio codecs, and Rust can move to a source
                        // whose audio does play instead of showing a silent
                        // 1080p picture.
                        audioReport(exo.currentTracks)?.let { report ->
                            // Nothing selected here means every track the
                            // default pick touched failed to open. Take a
                            // decodable one now rather than playing silence.
                            // Skip that when audio was disabled on purpose:
                            // re-selecting an undecodable track would fail the
                            // source again.
                            if (!audioDisabled && report.optInt("selected", -1) < 0) {
                                selectDecodableAudio(exo)
                            }
                            report.put("ready", true)
                            emit(EVENT_AUDIO, 0, 0, report.toString())
                        }
                        emit(
                            EVENT_READY,
                            exo.duration.coerceAtLeast(0),
                            exo.currentPosition.coerceAtLeast(0),
                            "",
                        )
                    }
                    Player.STATE_BUFFERING -> {
                        // Covers a stall before playback and one mid-episode.
                        armStallGuard(REBUFFER_MS, "rebuffering", exo) {
                            exo.playbackState == Player.STATE_BUFFERING && exo.playWhenReady
                        }
                        emit(EVENT_BUFFERING, 1, 0, "")
                    }
                    Player.STATE_ENDED -> {
                        emit(EVENT_ENDED, exo.currentPosition, exo.duration, "")
                        stopTicker()
                    }
                    else -> {}
                }
            }

            override fun onRenderedFirstFrame() {
                firstFrameAt = SystemClock.elapsedRealtime()
                disarmStallGuard()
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
                // The file may still be perfectly watchable through another of
                // its audio tracks: this device has no AC-3 decoder, but the
                // same Matroska carries AAC. One retry with a decodable track
                // instead of abandoning a working 1080p source.
                if (rescueAudioCodec(error, exo)) return
                if (disableUnsupportedAudio(error, exo)) return
                disarmStallGuard()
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

                // Every audio track, one menu row each: language, the label the
                // container carries, codec and channel layout, plus whether
                // this device has a decoder for it. Rust builds the menu from
                // this list, dropping tracks it could only play in silence.
                // Collapsing by language used to hide real choices: a file with
                // a 5.1 and a stereo English mix, or several tracks the
                // container leaves untagged, showed a single row.
                audioTracks.clear()
                val report = audioReport(tracks)
                if (report != null) {
                    emit(EVENT_AUDIO, 0, 0, report.toString())
                }

                // Subtitle languages carried by the stream itself (in-manifest
                // or embedded text tracks). Rust merges them into the Subtitles
                // menu, which otherwise only lists side-loaded files.
                val text = mutableListOf<String>()
                for (group in tracks.groups) {
                    if (group.type != C.TRACK_TYPE_TEXT) continue
                    for (index in 0 until group.length) {
                        val code = group.getTrackFormat(index).language ?: continue
                        if (code == "und" || text.contains(code)) continue
                        text.add(code)
                    }
                }
                if (text.isNotEmpty()) {
                    Log.i(TAG, "text tracks: ${text.joinToString(",")}")
                    emit(EVENT_TEXT, 0, 0, text.joinToString(","))
                }
            }
        })

        player = exo
        // Before prepare: the first track selection is the one that can fail on
        // a codec the device lacks.
        applyPreferredAudio(exo)
        audioFallbackTried = false
        audioDisabled = false
        showImmersive(current)
        firstFrameAt = 0L

        exo.setMediaSource(mediaSource)
        if (startMs > 0) exo.seekTo(startMs)
        exo.prepare()
        exo.playWhenReady = true
        armStallGuard(
            if (isHls) HLS_FIRST_FRAME_MS else PROGRESSIVE_FIRST_FRAME_MS,
            "no first frame",
            exo,
        ) { firstFrameAt == 0L }
        val tStart = SystemClock.elapsedRealtime()
        Log.i(
            TAG,
            "prepare trace=$traceId steps release=${tRelease - tEntry}ms " +
                "factories=${tFactories - tRelease}ms player=${tPlayer - tFactories}ms " +
                "source=${tSource - tPlayer}ms surface=${tSurface - tSource}ms " +
                "start=${tStart - tSurface}ms subtitles=${subtitles.size}",
        )
    }

    /** mime type of the codec whose initialisation failed, if any. */
    private fun decoderMime(error: Throwable?): String? {
        var cause: Throwable? = error
        while (cause != null) {
            if (cause is MediaCodecRenderer.DecoderInitializationException) return cause.mimeType
            cause = cause.cause
        }
        return null
    }

    /**
     * Re-opens the same source on a different audio track when the device has no
     * decoder for the one the file chose first. Returns true when a retry was
     * started, so the caller does not report the error and drop the source.
     */
    private fun rescueAudioCodec(error: PlaybackException, exo: ExoPlayer): Boolean {
        val mime = decoderMime(error)
        Log.w(TAG, "audio rescue: failed mime=$mime tried=$audioFallbackTried tracks=${audioTracks.size}")
        if (audioFallbackTried) return false
        if (mime == null || !mime.startsWith("audio/")) return false
        val candidates = audioTracks.indices.filter { at ->
            val (group, index) = audioTracks[at]
            val candidate = group.getFormat(index).sampleMimeType
            // Only a codec this device really has a decoder for is worth a
            // retry; the old list included E-AC-3/AC-3, which is exactly what
            // the failing device cannot initialise.
            candidate != null && candidate != mime && candidate in decodableAudioMimes
        }
        if (candidates.isEmpty()) return false
        // The wanted language first, then whatever decodes.
        fun languageRank(at: Int): Int {
            val language = audioTracks[at].first.getFormat(audioTracks[at].second).language
            val rank = pendingAudioLanguages.indexOf(language)
            return if (rank < 0) Int.MAX_VALUE else rank
        }
        val alternative = candidates.minByOrNull { languageRank(it) } ?: return false
        val (group, index) = audioTracks[alternative]
        audioFallbackTried = true
        val position = exo.currentPosition.coerceAtLeast(0)
        exo.trackSelectionParameters = exo.trackSelectionParameters.buildUpon()
            .addOverride(TrackSelectionOverride(group, index))
            .build()
        Log.w(
            TAG,
            "no decoder for $mime; retrying audio track $alternative " +
                "(${group.getFormat(index).sampleMimeType}) at ${position}ms",
        )
        exo.prepare()
        if (position > 0) exo.seekTo(position)
        exo.playWhenReady = true
        return true
    }

    /**
     * The file's only audio cannot be decoded on this device. Watching the
     * picture silently is better than refusing a 1080p source outright, so the
     * audio track type is disabled and the same item is re-prepared at the
     * current position. Runs at most once per source.
     */
    private fun disableUnsupportedAudio(error: PlaybackException, exo: ExoPlayer): Boolean {
        if (audioDisabled) return false
        val mime = decoderMime(error) ?: return false
        if (!mime.startsWith("audio/")) return false
        audioDisabled = true
        val position = exo.currentPosition.coerceAtLeast(0)
        Log.w(TAG, "no $mime decoder on this device; playing without sound at ${position}ms")
        exo.trackSelectionParameters = exo.trackSelectionParameters.buildUpon()
            .setTrackTypeDisabled(C.TRACK_TYPE_AUDIO, true)
            .build()
        exo.prepare()
        if (position > 0) exo.seekTo(position)
        exo.playWhenReady = true
        return true
    }

    /**
     * The audio menu as JSON, and the source of truth for `audioTracks`: one
     * entry per real track, in the order the player enumerates them.
     */
    private fun audioReport(tracks: Tracks): JSONObject? {
        audioTracks.clear()
        if (audioDisabled) {
            // No audio can be decoded: report an empty menu so Rust neither
            // offers silent rows nor tries another source because of it.
            return JSONObject().put("selected", -1).put("tracks", JSONArray())
        }
        val described = JSONArray()
        var selectedAudio = -1
        for (group in tracks.groups) {
            if (group.type != C.TRACK_TYPE_AUDIO) continue
            for (index in 0 until group.length) {
                val format = group.getTrackFormat(index)
                val menuIndex = audioTracks.size
                audioTracks.add(group.mediaTrackGroup to index)
                val selected = group.isTrackSelected(index)
                if (selected) selectedAudio = menuIndex
                // A codec the device has no decoder for would be a menu row
                // that plays silence; Rust keeps those out of the menu.
                val decodable = format.sampleMimeType?.let { it in decodableAudioMimes } ?: true
                described.put(
                    JSONObject()
                        .put("index", menuIndex)
                        .put("language", format.language ?: "und")
                        .put("label", format.label?.toString() ?: "")
                        .put("codec", codecName(format.sampleMimeType))
                        .put("channels", format.channelCount)
                        .put("bitrate", format.bitrate)
                        .put("decodable", decodable)
                        .put("selected", selected),
                )
            }
        }
        if (described.length() == 0) return null
        Log.i(
            TAG,
            "audio tracks: " +
                (0 until described.length()).joinToString(", ") { at ->
                    val entry = described.getJSONObject(at)
                    val mark = if (entry.optBoolean("decodable", true)) "" else "!"
                    "${entry.optString("language")}(${entry.optString("codec")})$mark"
                } +
                " selected=$selectedAudio",
        )
        return JSONObject().put("selected", selectedAudio).put("tracks", described)
    }

    /**
     * Selects the first audio track this device can decode. Only used when
     * Media3 reports no selected audio at READY: that is the silent-picture
     * case, and a track the device has a decoder for is strictly better there.
     */
    private fun selectDecodableAudio(exo: ExoPlayer): Boolean {
        val choice = audioTracks.indices.firstOrNull { at ->
            val (group, index) = audioTracks[at]
            val mime = group.getFormat(index).sampleMimeType
            mime == null || mime in decodableAudioMimes
        } ?: return false
        val (group, index) = audioTracks[choice]
        exo.trackSelectionParameters = exo.trackSelectionParameters.buildUpon()
            .addOverride(TrackSelectionOverride(group, index))
            .build()
        Log.w(
            TAG,
            "no audio track selected; taking decodable track $choice (${group.getFormat(index).sampleMimeType})",
        )
        return true
    }

    /** Language and codec of the audio tracks that are actually selected. */
    private fun selectedAudioSummary(player: Player): String =
        player.currentTracks.groups
            .filter { it.type == C.TRACK_TYPE_AUDIO }
            .flatMap { group ->
                (0 until group.length)
                    .filter { group.isTrackSelected(it) }
                    .map { index ->
                        val format = group.getTrackFormat(index)
                        "${format.language ?: "und"}/${codecName(format.sampleMimeType)}"
                    }
            }
            .joinToString(",")
            .ifEmpty { "none" }

    /** "audio/eac3" → "E-AC-3": the menu names the codec, the way a player should. */
    private fun codecName(mime: String?): String = when (mime) {
        null -> ""
        "audio/mp4a-latm" -> "AAC"
        "audio/ac3" -> "AC-3"
        "audio/eac3" -> "E-AC-3"
        "audio/eac3-joc" -> "E-AC-3 JOC"
        "audio/vnd.dts" -> "DTS"
        "audio/vnd.dts.hd" -> "DTS-HD"
        "audio/true-hd" -> "TrueHD"
        "audio/opus" -> "Opus"
        "audio/flac" -> "FLAC"
        "audio/mpeg" -> "MP3"
        "audio/vnd.wave" -> "WAV"
        else -> mime.removePrefix("audio/").uppercase()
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
        // Start tiny and centred, never full-screen: a SurfaceView created at
        // MATCH_PARENT renders the first frames stretched across the whole
        // window before layoutSurface has had a chance to size it, which is
        // what looked like the picture being scaled up and cut off. The surface
        // still exists (so ExoPlayer can decode), but it covers one pixel until
        // layoutSurface replaces these parameters with the real rectangle.
        root.addView(
            view,
            0,
            FrameLayout.LayoutParams(1, 1, Gravity.CENTER),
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
            // Size is not known yet; keep the surface at one pixel so nothing
            // is rendered stretched across the window while we wait.
            val params = view.layoutParams as? FrameLayout.LayoutParams
            if (params != null && (params.width != 1 || params.height != 1)) {
                params.width = 1
                params.height = 1
                view.layoutParams = params
            }
            return
        }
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

    /**
     * Media3 has no start-up timeout: a request that is accepted but never
     * delivers bytes leaves the player buffering for as long as the app is
     * open. The guard turns that silence into a player error, which Rust
     * already answers by preparing the next ranked source at the same position.
     */
    private fun armStallGuard(
        afterMs: Long,
        reason: String,
        expected: ExoPlayer,
        stillStalled: () -> Boolean,
    ) {
        disarmStallGuard()
        val runnable = Runnable {
            if (player !== expected || !stillStalled()) return@Runnable
            Log.w(
                TAG,
                "stalled ($reason) after ${afterMs}ms state=${expected.playbackState}; " +
                    "asking Rust for the next source",
            )
            stopTicker()
            emit(EVENT_ERROR, 0, 0, "STALLED: $reason")
        }
        stallGuard = runnable
        handler.postDelayed(runnable, afterMs)
    }

    private fun disarmStallGuard() {
        stallGuard?.let { handler.removeCallbacks(it) }
        stallGuard = null
    }

    private fun releaseInternal() {
        stopTicker()
        disarmStallGuard()
        firstFrameAt = 0L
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
        audioTracks.clear()
        if (locked) {
            activity?.requestedOrientation = ActivityInfo.SCREEN_ORIENTATION_PORTRAIT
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
