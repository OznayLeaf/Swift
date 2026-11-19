# Swift: Architecture Spec (Rust + Slint, Android, embedded CinePro)

> Audience: an AI coding agent (OpenCode). Build in the phases at the bottom. Compile, run on a device and commit after every phase. Do not ask questions; decide, then record the decision in `NOTES.md`. Verify every crate, Slint, Android, Media3, nodejs-mobile, CinePro and OMSS API against current docs before using it. Do not rely on memory.

## 1. Product summary

Swift is a Netflix-style movie and TV app for Android, written in **Rust with Slint**.
- Catalog, posters, descriptions, ratings, certifications and episode lists come from **TMDb**.
- Stream links come from **CinePro Core running locally inside the app** (embedded Node.js).
- Playback uses a custom player built on **ExoPlayer (Media3)** with Slint-drawn controls.
- The UI is minimal and inspired by iOS 18, and must look **extremely polished**. **No liquid glass, no blur, no translucent surfaces.** Solid surfaces only.
- Core flow: tap a title, tap **Watch**, it plays. Nothing more.

### Non-goals
Accounts, cloud sync, downloads, casting, ads, analytics, any hosted backend. Kotlin/Java is allowed **only** for thin Android helpers (activity, ExoPlayer wrapper, engine service); all app logic and all UI are Rust and Slint.

### Distribution note
CinePro Core is a scraper under the PolyForm Noncommercial license and is intended for personal use. Swift is a **personal, sideloaded APK** (not a Play Store app). State this in the README. Do not add monetization.

## 2. Tech stack

| Concern | Choice |
|---|---|
| Language | Rust (stable), Android-first. Thin Kotlin helpers only where Android requires them |
| UI | Slint (Android backend via `android-activity`; verify the current backend, renderer options and Android limitations) |
| Async/network | `tokio`, `reqwest` (rustls, no OpenSSL), `serde`, `serde_json` |
| Images | `image` crate for decoding, in-memory LRU + disk cache |
| Player | ExoPlayer / Media3 (Kotlin helper), controlled from Rust over JNI |
| Local engine | **nodejs-mobile** (use the maintained fork with the Node 24 line, `digidem/nodejs-mobile`; verify the current release and read its `EMBEDDING.md` and `FAQ.md`) running **CinePro Core** in a separate Android process |
| JNI | `jni`, `ndk-context` |
| Errors/logging | `thiserror`, `tracing` (+ Android logcat subscriber) |
| Storage | JSON files in the app's private data dir |
| Build | Gradle Android project wrapping a Rust `cdylib`, built with `cargo-ndk`, plus a Node build step that bundles CinePro into `assets/` |

Use Gradle (not plain `cargo-apk`) because Media3 and nodejs-mobile are Android/Gradle dependencies and the Kotlin helper classes must be compiled into the APK. Record the exact build commands in `NOTES.md` and a `README` section.

## 3. Repository layout

```
swift/
├── android/                    # Gradle project (app module, Kotlin helpers, Media3 dep, libnode.so)
│   └── app/src/main/
│       ├── java/.../
│       │   ├── MainActivity.kt     # extends the android-activity base, owns the video SurfaceView
│       │   ├── PlayerBridge.kt     # ExoPlayer wrapper exposed to Rust via JNI
│       │   └── EngineService.kt    # service in the ":engine" process that starts Node + CinePro
│       ├── assets/engine/          # built CinePro bundle (generated, gitignored)
│       ├── jniLibs/                # libnode.so per ABI (from nodejs-mobile release)
│       └── res/xml/network_security_config.xml
├── engine/                     # Node-side build and wrapper
│   ├── package.json
│   ├── main.js                 # wrapper entry: config, token check, starts CinePro
│   ├── patches/                # minimal patches to CinePro (documented)
│   └── build.mjs               # patches, audits and bundles CinePro (esbuild)
├── src/
│   ├── lib.rs                  # android_main entry, app wiring
│   ├── app.rs                  # app state, navigation, event loop glue
│   ├── models.rs               # shared data types
│   ├── tmdb/                   # TMDb client + DTOs + mapping + defaults.rs (default token)
│   ├── engine/                 # starts/stops the engine service over JNI, health checks, EngineState
│   ├── cinepro/                # OMSS client for the local engine + adapter trait + DTOs
│   ├── storage/                # JSON stores (settings, watch_later, progress)
│   ├── filter.rs               # mature-content filter
│   ├── images.rs               # async image loader + caches
│   └── player/                 # Rust side of the player (JNI bridge, state, controller)
├── ui/
│   ├── theme.slint             # global design tokens
│   ├── components/             # PosterCard, Row, Hero, TabBar, Button, Sheet, Toast, Skeleton...
│   ├── pages/                  # movies, tv, discover, watch_later, settings, detail
│   ├── player.slint            # player overlay controls
│   └── main.slint
├── NOTES.md
└── architecture.md
```

## 4. High-level design

```
 Slint UI  <--callbacks/properties-->  App (state + controller)
                                          |-- tmdb::Client        (catalog, certifications, discover, search)
                                          |-- cinepro::Provider   (stream resolution via the local engine)
                                          |-- engine::Engine      (start/stop/health of embedded CinePro)
                                          |-- storage::*          (settings, watch later, progress)
                                          |-- filter              (applies to every list)
                                          |-- images::Loader      (cached posters)
                                          '-- player::Controller  --JNI--> PlayerBridge (ExoPlayer)

 UI process (Rust + Slint)                 ":engine" process
 engine::Engine --JNI start--> EngineService --> libnode (Node 24) --> CinePro Core
        |                                                              listens on 127.0.0.1:<random port>
        '--------------- HTTP (loopback only, token required) ---------------'
```

Rules:
- **The UI thread never blocks.** All network, disk and engine work runs on a tokio runtime. Results return to the UI via `slint::invoke_from_event_loop` / `Weak::upgrade_in_event_loop`.
- UI state lives in Slint models. Domain state lives in Rust. Convert only at the boundary.
- Each external service sits behind a small trait (`CatalogSource`, `StreamProvider`) so it can be swapped or mocked.

## 5. Data models (`models.rs`)

```rust
enum MediaKind { Movie, Tv }

struct Title {
    id: u64,                 // TMDb id
    kind: MediaKind,
    name: String,
    year: Option<u16>,
    overview: String,
    poster_path: Option<String>,
    backdrop_path: Option<String>,
    rating: f32,             // TMDb vote_average
    certification: Option<String>, // "PG-13", "TV-MA", ...
    release_date: Option<String>,  // ISO; titles after today never reach a page
    genres: Vec<String>,
    runtime_min: Option<u32>,
}

struct EpisodeRef { season: u16, episode: u16 }

struct StreamSource {
    url: String,
    quality: String,         // "1080p", "720p", "auto"
    is_hls: bool,
    proxied: bool,           // true if the URL points at the local engine proxy
    headers: Vec<(String, String)>,   // required request headers, if any
}

struct SubtitleTrack { lang: String, label: String, url: String, format: String }

struct ResolvedMedia { sources: Vec<StreamSource>, subtitles: Vec<SubtitleTrack> }
```

Adjust the stream types to the real OMSS response shape after reading the spec. Do not force the response into these types if it differs; change the types.

## 6. Local storage (`storage/`)

All files are JSON in the app data dir. Write atomically (write temp file, then rename). Load once at startup, keep in memory, flush debounced. Include a `version` field in every file for future migrations.

- `settings.json`: `tmdb_credential_override` (optional), `mature_filter` (`off | moderate | strict`), `filter_pin_hash` (optional), `subtitle_lang`, `default_quality`, `theme` (`dark | light | system`).
- `watch_later.json`: ordered list of `{ id, kind, added_at }`. Cache minimal title info so the page renders offline.
- `progress.json`: map keyed by `movie:{id}` or `tv:{id}`, with `{ id, kind, season?, episode?, position_ms, duration_ms, updated_at, finished }` plus the title name and poster path for rendering Continue Watching offline. For TV, store only the latest episode per show.
- The TMDb credential override lives in `settings.json`; the default is the constant from section 7.

## 7. TMDb integration (`tmdb/`)

- **Key sourcing (decided):** the app uses this TMDb v4 read access token **by default, hardcoded as a constant** (`DEFAULT_TMDB_TOKEN` in a single Rust file, `src/tmdb/defaults.rs`). Use it with `Authorization: Bearer`.

```
eyJhbGciOiJIUzI1NiJ9.eyJhdWQiOiIwZGI2ZmViZjUzN2FkYWMyZDU5MGUwNzU3ZmNkZmI4OSIsIm5iZiI6MTc3MDExOTI1Ny43MTgwMDAyLCJzdWIiOiI2OTgxZTA1OTliODY1MWNmMDhlOTFhN2QiLCJzY29wZXMiOlsiYXBpX3JlYWQiXSwidmVyc2lvbiI6MX0.wM0R2hPneEqdEc8gLkwE2-MqlMVVXwR6-Zpw81Ol65I
```

  Because a default exists, the app opens straight to Movies with no setup screen. Settings can optionally override it with the user's own key or token (v4 token or v3 key, detected by shape), with a "Reset to default" action. There is no Setup screen.
- The same token is passed to the embedded CinePro engine as `TMDB_API_KEY`. **Verify in the CinePro source whether it accepts a v4 read token or requires a v3 API key.** If it only accepts a v3 key, record that in `NOTES.md` and let the engine use a v3 key from a second constant (`DEFAULT_TMDB_V3_KEY`), while the app keeps using the token above.
- Endpoints (verify in docs): trending, popular, top rated, discover (movie and tv, by genre, year, sort), details, `release_dates` (movies) and `content_ratings` (TV) for certifications, TV season details, keywords, multi search, similar/recommendations.
- Always send `include_adult=false`.
- Request caching with a TTL (about 30 min for lists, 24 h for details). Retry with backoff on 429 and 5xx.
- Fetch certifications lazily and cache them. The filter depends on them.
- **Server-side pre-filtering when the filter is on:** where TMDb supports it (for example certification limits on movie discover and `without_keywords`/`without_genres`), use it to avoid fetching content that will be thrown away. The client-side filter in section 9 is still the source of truth.
- Timeouts: connect 5 s, total 20 s.

## 8. Embedded CinePro Core (`engine/`, `src/engine/`, `src/cinepro/`)

This is the highest-risk part of the project. **Do it first (Phase 1) and prove it on a real device before building anything else.**

### Read first
Read the CinePro Core repo and docs (`cinepro-org/core`, docs at `docs.cinepro.cc`) and the **OMSS spec** (`omss-spec`). Implement against the real endpoints and response schema. Record in `NOTES.md`: Node version required, dependencies (any native modules?), env vars, endpoints used, response shape, how proxied stream URLs work, and whether Redis is required or optional.

### How it runs
- CinePro Core is a TypeScript/Node app exposing an OMSS-compliant HTTP API. The app ships a Node runtime (nodejs-mobile, loaded in-process as `libnode.so`) and runs CinePro with it.
- **Separate process:** declare the small Kotlin `EngineService` with `android:process=":engine"`. The Rust app starts and stops it over JNI (via `src/engine/`). Node can only be started once per process and cannot be cleanly restarted, so a separate process lets the app restart the engine (for example when the TMDb key changes) by stopping that process, and keeps Node's memory out of the UI process.
- **Port:** the Rust app picks a free port and generates a random per-launch token, and passes both with the TMDb credential to the engine as env vars or arguments. CinePro binds to **`127.0.0.1` only**.
- **Token:** `engine/main.js` is a thin wrapper that rejects any request without the per-launch token header before it reaches CinePro, so other apps on the device cannot use the engine. The Rust client and the player (ExoPlayer data source factory) send the same header. If this breaks proxied stream URLs, fall back to loopback-only binding and record it.
- **Cleartext:** allow cleartext HTTP to `127.0.0.1` and `localhost` only, via `network_security_config.xml` (this governs ExoPlayer and other Java-side networking). Everything else is HTTPS only. Verify that `reqwest` can reach the loopback engine over HTTP from native code.
- **Start:** start the engine at app launch, in parallel with the first screen. `engine::Engine` exposes a `tokio::sync::watch` state (`Starting`, `Ready { port }`, `Failed(reason)`) that the UI observes. Health-check the engine (use the real health or root endpoint from the docs) until ready. The Watch button shows a short "Getting ready" state if tapped before ready, with a 15 s timeout and a retry.
- **Stop:** stop the engine after the app has been in the background for several minutes; start it again on return. Never run a foreground service just for the engine.
- **Environment:** follow `EMBEDDING.md` from nodejs-mobile for writable paths (`HOME`, temp dir under the app's private dir) and the thread stack size Node needs. No child processes are available, so CinePro must not depend on them.

### Building the bundle
- `engine/build.mjs` clones or vendors CinePro Core at a **pinned tag or commit**, installs its dependencies, applies the patches below, audits the result, and bundles everything into a single JS file with esbuild, written to `android/app/src/main/assets/engine/`. Wire this into Gradle so a normal build produces it.
- On first run and on every app update, extract the bundle to the app's private dir (compare a version hash).
- Do not fork CinePro. Every change lives in `engine/patches/` as a small patch file (or a build-time transform in `build.mjs`) with a one-line reason, applied at build time. The build **fails loudly** if a patch no longer applies after a CinePro update.

#### Mandatory patch 1: no Redis (Phase 1, before anything else runs)
The CinePro README advertises Redis caching, and Android has no Redis daemon. Confirm from the source exactly where Redis is used (cache, rate limiting, source state) and what the config switches are (including any in-memory or "no cache" mode the framework already offers; prefer a built-in switch over a code patch). Then guarantee the following, whichever way it is achieved:
- The engine starts and works with **no Redis server, no Redis URL and no Redis client connection attempt**. A connection error at startup or per request is a Phase 1 failure.
- Every use of Redis is replaced by an in-process implementation: a `Map`/`lru-cache` with TTLs for caching and stream-source state, and a simple in-memory counter (or removal) for rate limiting. Bound the cache (max entries and TTL) to respect the memory budget in section 12.
- The Redis client package is excluded from the bundle (esbuild `external`/alias to a stub) so it cannot be loaded by accident.
- State is per-process and lost when the engine stops; that is acceptable.

#### Mandatory rule 2: pure-JS runtime only
nodejs-mobile has no headless browser, no spawning of binaries, and loads only native addons that were built for Android. The engine must therefore run on pure JavaScript with HTTP via `fetch` (Node's built-in) or an equivalent pure-JS client, and JS-only crypto (`node:crypto` built-ins or pure-JS libraries). `build.mjs` enforces this with an **automatic audit step** that runs after install and before bundling:
- Scan the dependency tree and the CinePro source for: native addons (`*.node` files, `binding.gyp`, `node-gyp`, `prebuild`/`node-pre-gyp`, `bindings`), headless-browser or automation packages (`puppeteer`, `puppeteer-core`, `playwright`, `playwright-core`, `selenium-webdriver`, `chrome-aws-lambda`, and similar), and subprocess use (`child_process`, `spawn`, `exec`, `fork`, `worker_threads` that load native code, bundled ffmpeg/binaries).
- **Provider-level isolation:** CinePro auto-discovers providers. For each provider module, compute its transitive imports. If a provider needs anything on the list above, the build **automatically excludes that provider** from the bundle (so auto-discovery never loads it) and writes it to `engine/build-report.json` with the reason. The engine keeps working with the remaining providers.
- If a **core** (non-provider) dependency is native or browser-based, patch in a pure-JS replacement (or a stub where the feature is optional, for example optional integrations such as Stremio or MCP support), and record it in `NOTES.md`. If no replacement exists, that is a Phase 1 blocker: follow the fallback below.
- Fail the build if any `.node` file or banned import remains in the final bundle (a simple string/AST check on the output).
- Print the final provider list and count at build time and again in the engine log at startup. If the count of working providers falls below 5, flag it in `NOTES.md`, because source quality for users depends on it.
- **Do not rely on the audit alone.** At runtime wrap each provider call in a timeout and `try/catch` so one provider failing (for example a thrown error from an unsupported API) never crashes the engine or the sources request. The engine must stay up after an uncaught exception or unhandled rejection from a provider (global handlers log and continue).

#### Mandatory rule 3: HLS proxy rewriting (see also section 10)
Streams are frequently served through a local proxy so required headers (`Referer`, `User-Agent`, `Origin`, cookies) reach the origin. A proxy that returns an `.m3u8` unchanged breaks playback, because relative or absolute child URLs (variant playlists, `.ts`/`.m4s` segments, keys, init segments, subtitles) bypass the proxy and lose the headers. Requirements for the engine side:
- **First check what CinePro and OMSS already do.** Read how CinePro's proxy handles `.m3u8` responses and record the finding in `NOTES.md`. Do not assume it rewrites manifests, and do not assume it does not.
- If it does not rewrite correctly, add the rewriting to the proxy route (as a patch, or in the `engine/main.js` wrapper in front of it). Specification:
  - Detect playlists by `Content-Type` (`application/vnd.apple.mpegurl`, `application/x-mpegURL`) **and** by URL/body sniffing (`#EXTM3U`), because many origins send the wrong content type or disguise playlists as `.txt`, `.jpg` or similar.
  - Parse line by line. Rewrite **every URI**: segment lines, variant stream lines under `#EXT-X-STREAM-INF`, and URI attributes in `#EXT-X-MEDIA` (audio and subtitle renditions), `#EXT-X-I-FRAME-STREAM-INF`, `#EXT-X-KEY`, `#EXT-X-SESSION-KEY`, `#EXT-X-MAP` (init segments), `#EXT-X-PART`, `#EXT-X-PRELOAD-HINT` and `#EXT-X-RENDITION-REPORT`.
  - Resolve each URI against the **final** playlist URL (after redirects) with standard relative-URL resolution (`new URL(uri, base)`), handling relative, root-relative, protocol-relative and absolute forms. Then rewrite to the local proxy URL form so the **next request also goes through the proxy**, carrying the original headers or a reference to them.
  - **Recursion:** child playlists returned by the proxy are rewritten the same way, so the whole tree (master, variants, media playlists, segments) stays behind the proxy at any depth.
  - Preserve everything else byte-for-byte: tags, comments, `#EXT-X-BYTERANGE`, discontinuity and date-range lines, line endings.
  - Forward `Range` requests and return correct `206`/`Content-Range`, `Content-Length`, `Accept-Ranges` for segment and MP4 requests, so seeking works. Stream segment bodies (do not buffer whole files in memory).
  - Subtitles: rewrite WebVTT/SRT URLs the same way, and fix `Content-Type` for subtitle files so Media3 can parse them.
  - Rewritten URLs and proxy routes require the per-launch token (a header added only for loopback requests, or a token query parameter on the rewritten URLs; pick one, and record it). The proxy must never act as an open proxy: refuse requests without the token, and refuse targets that are loopback, private or link-local addresses (SSRF guard).
- **Preferred shortcut when possible:** if the OMSS response tells the player exactly which headers a source needs and the source works with plain HTTP requests, skip the proxy and let ExoPlayer send those headers directly (section 10). Use the proxy only for sources that need it.

#### If a patch or audit cannot be satisfied
Record the exact reason in `NOTES.md` and follow the fallback at the end of this section.

### Client (`src/cinepro/`)
```rust
trait StreamProvider {
    async fn resolve_movie(&self, tmdb_id: u64) -> Result<ResolvedMedia>;
    async fn resolve_episode(&self, tmdb_id: u64, s: u16, e: u16) -> Result<ResolvedMedia>;
}
```
- Waits for `EngineState::Ready`, then calls the local OMSS API.
- Resolve on tap of **Watch**, with a loading state on the button. Rank sources by the user's default quality and fall back to the next source on failure.
- Keep the whole response available to the player so the Subtitles and Quality menus work without another call.
- Timeouts: connect 5 s, total 30 s (scraping is slower than a plain API; tune after testing).
- Streams may be proxied through the local engine. ExoPlayer will then read from `127.0.0.1`. The client records per source whether it is direct or proxied (`proxied` on `StreamSource`), and the player uses the matching data source behaviour from section 10. Confirm seeking, quality switching and subtitles work through the proxy (see the proxy test list in section 10).

### Fallback if embedding fails
If CinePro cannot run under nodejs-mobile (unsupported APIs, native modules, memory), record exactly why in `NOTES.md`, then implement the 2-3 most reliable providers natively in Rust behind `StreamProvider`. Only do this if the spike in Phase 1 fails.

## 9. Content filter (`filter.rs`)

Goal: block movies and TV shows with sexual content rated **Mild or higher**. Always on by default.

TMDb has **no per-category severity data**, so the filter approximates it. Say so honestly in the UI with one line under the toggle.

- Modes: `off`, `moderate` (blocks R, NC-17, TV-MA, and keyword hits), `strict` (allows only G, PG, TV-Y, TV-Y7, TV-G, TV-PG, and blocks keyword hits).
- Keyword blocklist: nudity, sex, erotic, sexual content, and similar, matched against TMDb keywords and genres. One constant, easy to extend.
- **Fail closed:** when the filter is on, titles with unknown certification are hidden.
- One entry point, `filter::allow(&Title) -> bool`, applied to every list: rows, hero, Discover, search, Watch Later, Continue Watching, "more like this", and direct opens (a blocked title opened from a stale link shows a "Not available" state).
- Re-applies immediately when the setting changes, with no restart (changing the setting re-runs the filter over every list model).
- **Optional PIN:** the user can set a 4-digit PIN. When set, turning the filter off or lowering its level requires the PIN.

## 10. Player architecture (ExoPlayer / Media3)

### Why this shape
Slint cannot render video. ExoPlayer renders into an Android `SurfaceView`. Slint draws the controls on top.

### Android side (`PlayerBridge.kt`)
Wraps `ExoPlayer` with a small API, called from Rust via JNI:

`prepare(url, headers, isHls, startMs)`, `play()`, `pause()`, `seekTo(ms)`, `release()`, `setSubtitleTrack(index | off)`, `setMaxVideoHeight(px | auto)`, `getState()` (position, duration, buffering, playing, ended), `addExternalSubtitle(url, lang, mime)`.

Details:
- Use `HlsMediaSource` for HLS and a progressive source for MP4. Pass required headers (including the engine token for local URLs) through the `DataSource.Factory`.
- Side-load subtitles from CinePro as `MediaItem.SubtitleConfiguration`. Prefer `TrackSelectionParameters` for language and quality switching.
- **Quality switching:** for HLS, constrain `setMaxVideoSize` or select a track override. Position is preserved. Switching must feel instant, with no restart from zero.
- Hardware decoding by default, with a tuned `LoadControl` (small start buffer for fast first frame, larger buffer once playing).
- Emit state to Rust through a JNI callback (position tick about every 250 ms, plus events for ready, buffering, ended, error).

### Rendering and layering (decide in Phase 4, record in NOTES.md)
- **Preferred:** a `SurfaceView` placed behind the Slint surface, with the Slint window transparent on the player screen so the video shows through. Slint controls are drawn on top. Verify the chosen Slint renderer supports a transparent clear colour on Android. Test on a real device.
- **Fallback** if the overlay is unreliable: a dedicated `PlayerActivity` that owns the `SurfaceView` and a native View-based control layer that mirrors the same design. Rust still controls it over the same JNI API and receives the same events.

### Rust side (`player/`)
- `Controller` owns the JNI handle and exposes an async-friendly API plus a state stream.
- A `PlayerState` struct is pushed to Slint properties: `playing`, `position`, `duration`, `buffering`, `controls_visible`, `qualities`, `selected_quality`, `subtitles`, `selected_subtitle`, `has_next_episode`.
- Avoid leaking JNI global references; release the player and its surface fully on exit.

### Streams, headers and the local proxy
- **Direct sources:** when a source needs headers, pass them through the `DataSource.Factory` (default request properties on the HTTP data source) so ExoPlayer sends them for the manifest **and for every child request**. ExoPlayer resolves relative URLs itself, so no proxy is needed. Use the OkHttp or default HTTP data source (verify the current Media3 class names).
- **Proxied sources:** the manifest and every child URL must already point at the local proxy (the engine rewrites them, section 8 rule 3). Add the per-launch token **only to requests whose host is `127.0.0.1`** (use a `ResolvingDataSource` or a custom factory in `PlayerBridge`), never to third-party hosts.
- **Player-side safety net:** if ExoPlayer reports a playlist/parsing/404 error on a proxied source, treat it as a failed source and fall back to the next ranked source automatically (and, if available, to a direct version of the same source) before showing an error.
- Cleartext HTTP to `127.0.0.1` is allowed by the network security config (section 8). Everything else stays HTTPS.
- Handle HTTP errors from the proxy (`403`, `404`, `5xx`) distinctly in logs so engine problems are not mistaken for network problems.

**Proxy acceptance tests (Phase 4, on a real device).** For at least one HLS source and one MP4 source, verify and record in `NOTES.md`:
1. Master playlist with several variants loads and plays.
2. Variant playlists and every segment are fetched **through the proxy** (check the engine log: no request to the origin from ExoPlayer directly for proxied sources).
3. Seeking forward and backward works (Range handling).
4. Quality switching mid-stream keeps position and continues without errors.
5. External and in-manifest subtitles load.
6. Encrypted (`#EXT-X-KEY`) and `#EXT-X-MAP` streams play if the source provides them.
7. A 10-minute playback has no growth in engine memory beyond the budget.

### Player UI
- Auto-hiding controls: back, play/pause, seek bar with time, skip -10 / +10, **Subtitles**, **Quality**, **Next Episode** (TV only), orientation lock.
- **Subtitles** opens a small solid sheet: Off, English, other languages. Selecting English applies instantly.
- **Quality** opens a small solid sheet: Auto, 1080p, 720p, etc. Applies instantly while keeping position.
- Tap to show or hide controls. Double-tap sides to skip. Drag the seek bar with a time preview. Gentle fade/scale motion for controls.
- Landscape, immersive full screen, keep screen on while playing (via the Kotlin helper). Handle audio focus, headphones unplugged (pause), and backgrounding (pause and save progress).
- Optional: Picture-in-Picture.

### Progress and Continue Watching
- Save progress every 5 s and on pause, exit and backgrounding.
- Resume at exactly `positionMs`. If the saved position is within 10 s of the start, start at 0.
- Mark **finished** at 95%. Remove it from Continue Watching. For TV, advance to the next episode so the show reappears at the next one.
- Next episode: button in the controls, offered automatically near the end. Pre-resolve the next episode via CinePro while the current one is finishing, to minimize the gap.

## 11. UI and design system

### Principles
iOS 18 feel: clean, calm, generous whitespace, large bold titles, rounded cards, subtle motion. One accent color. **No glass, no blur, no translucent surfaces, no heavy shadows.** The only permitted gradient use is fading a backdrop image into the solid background color; that is an image treatment, not a translucent surface. Text always sits on solid color.

"Extremely nice" is an acceptance criterion, not decoration. Concretely: consistent spacing, pixel-aligned rows, no layout shift when images load (reserve aspect ratio, show skeletons), smooth 60/120 fps scrolling, tasteful press feedback, fade/slide transitions from poster to detail, haptic ticks on key actions, and designed empty, loading and error states for every screen.

### Tokens (`ui/theme.slint`, a global)
- Colors: background, surface, surface-elevated, separator, text-primary, text-secondary, accent (iOS blue), destructive. Dark and light palettes, switched by a theme property (including follow-system).
- Radii: card 14, sheet 22, button 14, pill 999.
- Spacing scale: 4, 8, 12, 16, 24, 32.
- Typography: Inter (bundled) or the system sans. Large title 34 bold, title 22 semibold, body 16, caption 13.
- Motion: 150-250 ms ease-out for presses and sheet transitions, using Slint animations. Honor reduced motion if available.
- Edge-to-edge with correct safe-area insets (status bar, gesture bar, cutouts), handled via Android window insets passed into Slint. The system Back button/gesture is handled (back from detail, close sheets, exit player). The app has its own look; no system dynamic colour.
- **Slint on Android checks (Phase 1):** verify text input and the soft keyboard (needed for Discover search), IME insets, scrolling inertia and performance on a mid-range device, and font rendering. Record limitations and workarounds in `NOTES.md`.

### Navigation
Solid bottom tab bar, five tabs with simple line icons: **Movies, TV Shows, Discover, Watch Later, Settings**. The detail screen is a pushed page or full-height sheet. The player is full screen.

### Pages
1. **Movies:** a large **hero** (featured title with backdrop, Watch and Watch Later), then `Continue Watching` **always the first row below it** (hidden only when empty), then Trending, Popular, Top Rated, a few genre rows. Pull to refresh.
2. **TV Shows:** same structure. Continue Watching entries show `S2 · E4`.
3. **Discover:** a search field at the top (live results as you type, debounced), and below it browsing: genre chips, Movies/TV toggle, sort (popular, rating, newest), year. Results as a poster grid. Includes a "Surprise me" pick as an optional touch.
4. **Watch Later:** poster grid, tap to open, long-press or swipe to remove (with Undo toast). Empty state with a short hint.
5. **Settings:** TMDb API key (masked, edit), engine status (Ready / Starting / Failed) with a **Restart engine** button, Block mature content (mode + PIN + one-line limitation note), default subtitle language, default quality, theme, clear image cache, clear watch history, About (versions, personal-use note).

### Detail screen
Backdrop (fading into the background), title, year, **age rating badge**, TMDb rating, description, runtime and genres. Exactly **two buttons**:
- **Watch:** resolves via CinePro, opens the player. With saved progress it reads "Resume" plus time remaining, still the same single button.
- **Watch Later:** toggles membership and shows its state.

For TV: season picker and episode list (title, still, runtime, progress bar). Tapping an episode plays it. Optional "More like this" row below.

### First run
The default token is built in, so the app opens straight to Movies while the engine warms up. No onboarding.

### Loading and errors
Skeletons for rows, hero and posters. Inline retry states for network failure. A solid toast for non-blocking messages.

## 12. Performance requirements

- Cold start to the first rendered page under 1.5 s on a mid-range device (use cached rows immediately, refresh in the background). **The engine starts in parallel and must never block the first frame.**
- Scroll at the display refresh rate. Decode and resize images off the UI thread, and downscale posters to display size before handing them to Slint. Use virtualised/lazy rendering for long rows and grids; avoid creating thousands of Slint elements.
- Memory-bounded image cache (LRU) plus disk cache. Prefetch just beyond the visible area of a row.
- Release builds: `opt-level` tuned for size/speed, LTO, stripped, per-ABI APK (at least arm64-v8a).
- Engine memory budget: target under about 150 MB for the `:engine` process; record the measured number in `NOTES.md`.
- Time to first frame in the player is as low as the network allows. Resolve the stream while the player screen is already animating in.
- Release the player and its surface fully on exit. Avoid leaking JNI global references.

## 13. Error handling

One `Error` enum per module with `thiserror`, mapped to a small set of user-facing messages: no network, bad API key, **engine not ready / failed to start**, no streams found, playback error. Every user-facing error has a retry or fix action (for engine failures, "Restart engine"). Never panic on bad network data. Forward engine stdout/stderr to `tracing` for debugging.

## 14. Build phases (do in order)

**Phase 1: Skeleton + engine spike.** Gradle + cargo-ndk build working. The Slint app launches on a real device with the theme tokens, tab bar and five empty pages (Movies, TV Shows, Discover, Watch Later, Settings), edge-to-edge, with the Slint-on-Android checks from section 11. Build the `engine/` bundle, embed nodejs-mobile, start CinePro in the `:engine` process from Rust, health-check it, and fetch real sources for one known TMDb id. The Redis removal and the native/browser audit from section 8 are **part of this phase**. *Done when:* the APK installs on a real device, tabs navigate, the engine starts with no Redis present and no `libnode.so` crash, `engine/build-report.json` lists the active and excluded providers, and logcat shows CinePro returning stream sources with no server involved. If the engine fails, follow the fallback in section 8 before continuing.

**Phase 2: Catalog.** TMDb client, Movies and TV pages with hero and real rows, image loader with caches, skeletons. *Done when:* both pages scroll smoothly with real data and survive no-network.

**Phase 3: Detail and local data.** Detail screen (rating, description, badge, two buttons), Watch Later page, JSON storage layer, TV season and episode list. *Done when:* titles can be added or removed from Watch Later and persist across restarts.

**Phase 4: Streaming and player.** `StreamProvider` over the local engine, `PlayerBridge`, JNI controller, the layering approach, the basic player UI (play, pause, seek, back, skip), HLS proxy rewriting and the proxy acceptance tests from section 10. *Done when:* tapping Watch plays a movie and a TV episode, including an HLS stream that needs headers, and all proxy tests pass.

**Phase 5: Player features and Continue Watching.** Subtitles menu, Quality menu, Next Episode, progress saving, Continue Watching rows on Movies and TV pages, resume at the exact position. *Done when:* quitting mid-movie and reopening resumes at the same second from Continue Watching.

**Phase 6: Discover, filter, settings, polish.** Discover with search and browse, mature-content filter with modes and optional PIN, full Settings page, error states, engine lifecycle (background stop and restart), performance pass (release build), light theme. *Done when:* every acceptance criterion in section 15 passes.

## 15. Acceptance criteria

- Movies, TV Shows, Discover (with working search), Watch Later and Settings all work.
- Continue Watching is the first row under the hero on Movies and TV pages when entries exist, and resumes at the exact saved position.
- Detail screen shows age rating, description, rating, and exactly two buttons (Watch, Watch Later).
- Subtitles menu switches to English instantly. Quality menu switches instantly. Next Episode works for TV.
- The engine runs with no Redis, contains no native addons or browser automation, and survives provider failures without crashing.
- Proxied HLS streams play, seek, switch quality and show subtitles, with every manifest URI and segment routed back through the tokenized local proxy.
- **CinePro runs entirely on the device.** With no server, no PC, no Docker and no manual setup beyond (optionally) pasting a TMDb key, tapping Watch plays a stream.
- The engine listens on loopback only, requires the per-launch token, and the app never exposes it to the network.
- The mature-content filter hides matching titles everywhere (including Discover and search), applies instantly, and fails closed on unknown ratings.
- No blur, glass or translucent surfaces anywhere in the UI.
- The app uses the hardcoded default TMDb token out of the box, and it is overridable (with reset-to-default) in Settings.
- No UI-thread blocking. No crashes on network loss, bad keys, engine failure or failed streams.
- A release APK builds, installs and runs on a mid-range device with smooth scrolling.
- All app logic and UI are Rust and Slint; Kotlin exists only as thin helpers (activity, `PlayerBridge`, `EngineService`).

## 16. Agent freedom

You may add small features that fit the product (haptics, PiP, "more like this", "Surprise me") as long as they never reduce simplicity or speed. Keep the Watch flow at two taps. Log every decision and deviation in `NOTES.md`.
