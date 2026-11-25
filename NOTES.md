# Swift — engineering notes

Running log for Phase 1 (Skeleton + engine spike). Decisions are numbered and
kept current; the findings sections record what was measured, not assumed.

## Machine / toolchain (measured 2026-11-10)

| Thing | Value |
|---|---|
| OS / shell | Windows, commands run through Git Bash |
| Rust | 1.98.1 (msvc, default) and 1.99.1 (`stable-x86_64-pc-windows-gnu`) |
| Host linker | **No MSVC linker installed** (VS 2022 folder empty). `cargo install` failed with `link: extra operand` because Git Bash's `/usr/bin/link.exe` shadowed MSVC `link.exe`. |
| Chosen host toolchain | `stable-x86_64-pc-windows-gnu` via `rust-toolchain.toml` (MSYS2 gcc 16.1.0) |
| Android targets | `aarch64-linux-android`, `x86_64-linux-android` |
| cargo-ndk | 4.1.2 (installed with the GNU toolchain) |
| JDK | OpenJDK 17.0.19 (Microsoft) |
| Node/npm | v24.18.0 / 11.16.0 |
| Android SDK | `C:/Android-SDK`: platforms 34 + 36, build-tools 34.0.0 + 36.1.0, NDK 26.1.10909125 |
| adb | 37.0.0 at `C:/Android-SDK/platform-tools/adb.exe` (not on PATH) |
| Gradle | not installed; wrapper 8.13 generated, distribution downloaded to `.tools/` (gitignored) |
| AGP / Kotlin | AGP 8.13.2, Kotlin 2.1.20 |
| Test device | AVD `DutchReaderTest`, Android 14, **x86_64**, 1080x2400, density 2.625 |

## Decisions

- **D1** — Project pinned to the GNU host toolchain: no MSVC linker exists, and Android targets only need the host toolchain for build scripts.
- **D2** — Slint 1.18.1, feature `backend-android-activity-06`; `MainActivity` extends `android.app.NativeActivity` (that backend requires it).
- **D3** — Gradle (not `xbuild`/`cargo-apk`) as the spec mandates, because Media3, Kotlin helpers and `libnode.so` must ship in one APK.
- **D4** — The x86_64 emulator is the Phase 1 test device; the digidem runtime publishes x86_64 `libnode.so`, so the spike is testable without a physical device.
- **D5** — The `:engine` process boots Node from a **separate Rust cdylib** (`engine-host/`), not C++ and not Kotlin. `node::Start` is called through its mangled symbol `_ZN4node5StartEiPPc` (verified present in both packaged ABIs). Kotlin's `EngineService` only loads libraries, stages the bundle from assets and calls one native function — so all engine logic stays in Rust/JS.
- **D6** — **No Redis patch needed**: CinePro reads `CACHE_TYPE` and defaults to `memory`. `ioredis` is only constructed when `type === 'redis'`. We force `CACHE_TYPE=memory` *and* alias `ioredis` to a throwing stub so the package cannot reach the bundle.
- **D7** — The engine is **not** run through CinePro's `src/server.ts` (it calls `main()` on import and uses runtime directory discovery, which a single-file bundle cannot do). `engine/main.js` reproduces its config exactly and registers the audited providers from a generated barrel. This is a wrapper, not a fork: no CinePro source file is modified.
- **D8** — Proxy token is a **header only** (`X-Swift-Token`), never a query parameter, so it cannot leak into manifest URLs, logs or `Referer`. ExoPlayer will add it only for `127.0.0.1` requests (Phase 4). A query-parameter fallback is unnecessary because the app controls every request to the proxy.
- **D9** — The engine's public port is a **token gate in front of** CinePro's internal port (chosen by Node itself). CinePro is told `publicUrl = http://127.0.0.1:<gate>`, so every proxy URL it generates points at the gate.
- **D10** — The TMDb **v3** key the engine needs is derived from the v4 token's `aud` claim (§7 permits a second constant). Verified: `GET /3/movie/550?api_key=<aud>` returns HTTP 200.
- **D11** — Engine memory: `NODE_OPTIONS=--max-old-space-size-percentage=35` rather than an absolute cap, because device RAM varies widely (EMBEDDING.md recommendation).
- **D21** — **The detail screen is an in-window overlay**, not a second Activity: one `DetailPage` above the tab bar, so navigation state, the engine and the image cache stay in one place. The Android Back button/gesture is routed to Rust over JNI (`nativeHandleBack`); Rust answers from an atomic `OPEN` flag and closes the overlay from the event loop. `MainActivity` overrides both `onKeyUp` and the deprecated `onBackPressed`, because gesture navigation takes the latter path.
- **D22** — **Certifications come from the appended blocks** (`release_dates` for movies, `content_ratings` for TV) in one request instead of a second call. Ranking: US theatrical > US digital/physical > any US entry > any country, and TV uses the US rating first. When TMDb has nothing, `certification` is `None` — the Phase 6 filter treats that as "unknown" and fails closed.
- **D23** — **Storage is one JSON file per concern, versioned and atomically replaced.** `watch_later.json` = `{version, items:[{id, kind, name, year, poster_path, rating, added_at}]}`; entries carry just enough to render the grid offline. Mutations keep the file in memory and flush on a 400 ms debounce (one timer per burst). A corrupt file is logged and ignored rather than crashing the app.
- **D24** — **Season 0 (Specials) is hidden.** It is not part of the normal watch flow and would sit in front of Season 1.
- **D25** — **Long-press removal** is a 500 ms `Timer` inside `PosterCard`, with a flag that suppresses the following click so a hold never opens the detail. The Undo toast lives in `main.slint`, not on the page: the page's layout slot ends at the tab bar, so a page-level toast would be drawn underneath it.
- **D26** — **No progress bars or playback in Phase 3.** Episode rows show title, still, runtime and air date; the progress bar needs real progress data (Phase 5). The Watch button exists, logs the intent, and never fakes a player.
- **D13** — **Three cache layers, cached-first rendering.** `tmdb::Client` keeps a memory map (30 min TTL), a disk copy of every raw response under `cache/tmdb/<hash>.json` (also 30 min TTL), and falls back to *any* age when the network fails. A page paints the disk copy first, then refreshes every row in parallel and republishes as answers arrive (§12 wants the first frame fast, §14 wants offline survival).
- **D14** — **TLS uses bundled Mozilla roots**, not the platform verifier. `reqwest` 0.13 defaults to `rustls-platform-verifier`, which on Android panics ("Expect rustls-platform-verifier to be initialized") unless a JVM context is handed to it — extra Kotlin glue and a second `jni` version. Instead the client is built with `use_preconfigured_tls(rustls::ClientConfig)` over `webpki_roots`. Only TMDb and its image CDN are reached from Rust; ExoPlayer does its own TLS in Phase 4.
- **D15** — **Images: disk cache of encoded bytes, decode off-thread, Slint image built on the UI thread.** `slint::Image` is `!Send`, so the worker returns raw RGBA and the event-loop closure wraps it. No decoded cache in Rust: the Slint models own each poster, so a second copy would only double memory.
- **D16** — **Row models are stable `ModelRc<Poster>` handles.** A poster arrives later and is written with `set_row_data(index, …)`. The outer `[CatalogRow]` model is rebuilt on every publish; inner models are reused, so an image never lands in the wrong card or gets lost.
- **D17** — **14 cards per shelf, posters decoded at 360 px wide.** TMDb returns 20; each extra card is a decoded image held for the life of the page. 14 already scrolls past two screens, and 360 px covers the 132 dp card at ~2.7× density. This cut UI PSS from 216 MB to 170 MB with both pages visited.
- **D18** — **Offline is explicit.** If every row's refresh fails the page shows "You're offline…" with a **Retry** that re-runs the load; cached rows stay visible. A single flaky row is only logged. Messages differ for "nothing cached" vs "showing saved titles".
- **D19** — **Edge padding (user request):** page titles sit at `safe-top + 24 dp`, and the tab bar at `safe-bottom + 8 dp` above the gesture bar. Scrollable pages end with 32 dp of breathing room.
- **D20** — **Pull-to-refresh is not in Phase 2.** Cached-first paint plus the Retry banner cover refresh; a gesture would need its own overscroll handling and is deferred to Phase 6 polish.
- **D12** — Safe-area insets are read in `MainActivity` (a thin helper) into `@JvmField` floats and polled by Rust every 500 ms, then pushed into Slint's `Theme` tokens. Polling was chosen over `PollEvent` because the insets also change on cutout/rotation without a content-rect event.

## Findings: Slint on Android

- Latest crate at time of writing: **slint 1.18.1**. Android backend = `backend-android-activity-06`, built on `android-activity` 0.6.
- The APK's activity **must be `android.app.NativeActivity` or a subclass**, with `<meta-data android:name="android.app.lib_name" android:value="swift"/>` pointing at `libswift.so`.
- The cdylib exports both `android_main` and `ANativeActivity_onCreate` (checked with `llvm-nm -D`).
- Slint's Android build script (`i-slint-backend-android-activity`) compiles and dexes a Java helper at build time and **panics with "No Android platforms found"** unless it can locate `android.jar`. Fixed by exporting `ANDROID_JAR`, `ANDROID_BUILD_TOOLS_VERSION`, `ANDROID_HOME`/`ANDROID_SDK_ROOT` for the cargo invocation (Gradle does this). JDK 17 is correct; JDK 21 breaks D8.
- Language differences found while writing the UI (already 1.18, not 0.x):
  - `Path.viewbox-width/height` take **plain numbers**, not lengths.
  - `Path` has **no** `horizontal-alignment`/`vertical-alignment`; center with layout or `x:`/`y:` expressions.
  - A component property named `commands` collides with `Path.commands` ("Cannot override property").
  - `@children` may appear **once** per element tree.
  - `TextInput` has **no** `placeholder-text`/`placeholder-color` (those belong to the `LineEdit` widget). Draw a `Text` behind it, or use `LineEdit`.
- Renderer: default (Skia/GL) works on the emulator; solid colours render correctly, no transparency tricks used.

## Findings: CinePro Core

- Repo `github.com/cinepro-org/core`, docs `docs.cinepro.cc`, spec `github.com/omss-spec/omss-spec` (**OMSS v1.1, Final, released 2026-06-15**).
- Pinned: tag `main-ecbc12d` = commit `ecbc12d8bd971642cd4135ea8bc96824a8b6f789` (2026-05-19).
- `package.json`: `@omss/framework ^1.1.19` (resolved **1.1.22**), `cheerio`, `crypto-js`, `dotenv`. Dev: tsx/typescript. **No native modules anywhere.**
- Framework deps: `fastify` 5.7, `@fastify/cors`, `ioredis`, `dotenv`. Node engine `>=18`; README says Node 20+.
- **Redis**: optional. `CACHE_TYPE` = `memory` (default) | `redis`. `createCacheService` returns `MemoryCacheService` (a `Map` with TTLs and a 60 s sweeper) unless `type === 'redis'`. No rate limiter and no other Redis use in the codebase. → nothing to patch; see D6.
- Env vars: `PORT`, `HOST`, `PUBLIC_URL`, `NODE_ENV`, `CORS_ORIGIN`, `TMDB_API_KEY`, `TMDB_CACHE_TTL`, `CACHE_TYPE`, `REDIS_HOST/PORT/PASSWORD`, `STREMIO_ADDON`, `MCP_ENABLED`.
- Endpoints: `GET /`, `/v1`, `/v1/health`, `/v1/movies/:id`, `/v1/tv/:id/seasons/:s/episodes/:e`, `/v1/refresh/:responseId`, `/v1/proxy?data=<urlencoded JSON {url,headers}>`. (Stremio/MCP routes only when enabled — both off.)
- **TMDb key format**: `TMDBService` calls `https://api.themoviedb.org/3/...?api_key=<key>` — a **v3 key only**; a v4 bearer token would 401. Handled via D10.
- Response shape (real, from `/v1/movies/550`): `{ responseId, expiresAt, sources[], subtitles[], diagnostics[] }`. Note **`responseId`**, not the spec's `id`. Source: `{ url, type: "hls"|"mp4"|..., quality: "1080p"|"Auto", streamable, audioTracks: [{...}], provider: {id,name} }`. Quality is the provider's raw string, *not* the OMSS `FHD`/`HD` enum. `models.rs` follows the real shape.
- **Providers**: 14 modules in `src/providers/`, all pure JS/TS, auto-discovered at runtime by scanning the directory (`registry.discoverProviders`). All 14 pass the audit. Health reported "Running with 12 provider(s)" because `getEnabledProviders()` filters two disabled-by-default providers.
- Framework does **not** implement OMSS's `?platform=native` (no occurrence of `platform` in the package), so every source URL is a proxy URL. The "skip the proxy, pass headers" shortcut from §8/§10 is therefore unavailable with this version — recorded for Phase 4.
- `src/server.ts` ends with `main().catch(() => process.exit(1))`, which hides startup errors. Not patched (we don't run it); the wrapper logs instead.
- Startup errors that would have been silent now surface through `engine/main.js`.

### CinePro proxy: what it does, and the patch

The framework's `ProxyService` **does** rewrite HLS manifests, but four gaps broke the app's requirements:

1. **Detection** — only by `Content-Type` or an `.m3u8/.mpd` URL suffix; a playlist served as `text/plain` or `/x.jpg` was returned unrewritten. → body is now sniffed for `#EXTM3U`.
2. **Base URL** — child URIs were resolved against the *requested* URL, not the post-redirect `response.url`. → rewritten against `response.url`.
3. **Content-Length** — the rewritten body changed length but upstream `Content-Length` was forwarded (truncation/hang). → now reports the actual body length.
4. **SSRF** — the proxy would fetch any URL, including loopback/private. → `assertPublicTarget` refuses `localhost`, `::1`, `0.0.0.0`, `127/8`, `10/8`, `172.16/12`, `192.168/16`, `169.254/16`.

Applied as a build-time transform (`engine/patches/framework-proxy.mjs`) with **anchored, unique** string replacements; the build fails loudly if an anchor disappears on a CinePro/framework update. Verified end to end on desktop: master playlist 200 with `application/vnd.apple.mpegurl`, `Content-Length` == body length, and **every** URI (variants, `#EXT-X-MEDIA` audio, `#EXT-X-MEDIA` subtitles) rewritten to `/v1/proxy?data=...`; request without the token → **403**.

## Findings: nodejs-mobile

- Fork `digidem/nodejs-mobile`, release **v24.20.0-0** (Node 24.20.0, V8 13.6). Downloads: `nodejs-mobile-android-<ver>.zip` containing `bin/{arm64-v8a,armeabi-v7a,x86_64}/libnode.so` and `include/node`.
- Built with NDK r27d; **minSdk 24**; 16 KB page size supported.
- `EMBEDDING.md` requirements, all implemented:
  - `TMPDIR` must point at `cacheDir` (Android has no `/tmp`; `os.tmpdir()` otherwise returns `/tmp` and `ENOENT`).
  - `HOME` → `filesDir` (npm-ish code calls `os.homedir()` unconditionally).
  - `NODE_COMPILE_CACHE` + `NODE_COMPILE_CACHE_PORTABLE=1` in the cache dir.
  - Cap the heap via `NODE_OPTIONS` (`--max-old-space-size-percentage`), because V8 sizes old space from device RAM and exceeding the cgroup limit kills the whole app.
  - Two Node instances per process are impossible → separate `:engine` process, as the spec requires.
- `node::Start(int, char**)` is exported as `_ZN4node5StartEiPPc` in x86_64 and arm64-v8a; called from Rust with `#[link_name]` + `-lnode` (see D5).

## Build commands (exact)

Environment for every cargo-ndk invocation:

```bash
export ANDROID_HOME=C:/Android-SDK
export ANDROID_JAR=C:/Android-SDK/platforms/android-36/android.jar
export ANDROID_BUILD_TOOLS_VERSION=36.1.0
export ANDROID_NDK_HOME=C:/Android-SDK/ndk/26.1.10909125
export ANDROID_NDK_ROOT=$ANDROID_NDK_HOME
```

Engine bundle (also run by Gradle):

```bash
node engine/fetch-nodejs-mobile.mjs   # downloads the pinned runtime once
cd engine && npm install && node build.mjs
```

Rust:

```bash
cargo ndk -t x86_64 -o android/app/src/main/jniLibs build --release
(cd engine-host && cargo ndk -t x86_64 -o ../android/app/src/main/jniLibs build --release)
```

APK (debug, emulator ABI only):

```bash
cd android && ./gradlew :app:assembleDebug -PrustAbis=x86_64
adb install -r app/build/outputs/apk/debug/app-debug.apk
adb shell am start -n cc.swift/.MainActivity
adb logcat -s Swift SwiftEngine
```

`-PrustAbis=arm64-v8a,x86_64` (default) builds both packaged ABIs.

## Desktop spike results (before the Android embedding)

Bundle run under desktop Node 24 with `SWIFT_ENGINE_PORT=18080`:

- token gate: `/v1/health` → **403** without `X-Swift-Token`, **200** with it;
- `[Cache] Using in-memory cache` in the log — no Redis client, no connection attempt;
- `GET /v1/movies/550` → **200** in ~23 s, **1 source** (VixSrc, `1080p`, `hls`) and **32 subtitles**, plus per-provider `PROVIDER_ERROR` diagnostics which did not fail the request;
- proxied master playlist: correct content type, matching `Content-Length`, every child URI rewritten.

## Failures and how they were resolved

| Failure | Cause | Resolution |
|---|---|---|
| `cargo install cargo-ndk` → `link: extra operand` | Git Bash `link.exe` shadowed the (missing) MSVC linker | installed with the GNU toolchain; project pinned to it (D1) |
| Slint build script: `No Android platforms found` | `android-build` crate could not find `android.jar` | export `ANDROID_JAR` + build-tools version (Gradle sets them) |
| Gradle: `NDK is not installed` | AGP's default NDK version was absent | `ndkVersion = "26.1.10909125"` in `app/build.gradle.kts` |
| esbuild: cannot resolve `@omss/framework` | dependency lives in the vendored checkout | `nodePaths` → `engine/.vendor/core/node_modules` |
| esbuild: cannot resolve `./x.js` → `x.ts` | CinePro's TS uses ESM `.js` specifiers from a JS entry | `swift-ts-specifier` resolve plugin |
| Post-build check flagged the word `ioredis` | the check was too naive (it matched the stub's own message) | check now looks for `require("ioredis")` |
| `main.js` imported `../.vendor/...` | wrong relative depth from `engine/` | `./.vendor/...` |
| **SIGABRT on first HTTPS request** | `rustls-platform-verifier` panics on Android without JVM init | switch to bundled `webpki-roots` + `use_preconfigured_tls` (D14) |
| `no method named query` on `RequestBuilder` | reqwest 0.13 made `query` a disabled-by-default feature | add `"query"` to the reqwest features |
| `cannot find fs in tokio` | `tokio::fs` needs the `fs` feature | added |
| `*mut () cannot be sent between threads` | `slint::Image` is `!Send` | move raw RGBA, build the image in the event loop (D15) |
| `specs does not live long enough` | spawned task borrowed the row spec | capture the heading by value before `spawn` |

## Phase 1 device results (emulator DutchReaderTest, Android 14, x86_64)

**Engine spike — passed on device.** Logcat (`adb logcat -s Swift SwiftEngine`):

```
Swift      : engine service requested on port 42711
SwiftEngine: staged engine bundle 0e20ebf9daac3f9f…
SwiftEngine: swift_engine_host: starting node on 127.0.0.1:42711
Swift      : swift::engine: engine ready on http://127.0.0.1:42711 with 12 providers
Swift      : swift::engine: engine returned 1 sources and 32 subtitles for TMDb 550
Swift      : swift::engine:   source provider=VixSrc quality=1080p type=hls proxied=true url=http://127.0.0.1:42711/v1/proxy?data=…
```

- Boot to engine ready: **~1.0 s** (engine starts in parallel with the first frame; the UI never waits for it).
- No Redis: `grep -ci redis` over the whole logcat session = **0**. Provider set logged at startup, 14 registered / 12 enabled.
- `engine/build-report.json`: 14 active, 0 excluded; post-checks all true (`no_ioredis_client`, `no_child_process`, `no_browser_automation`, `manifest_sniffing`, `ssrf_guard`).
- Memory: `:engine` **TOTAL PSS ≈ 100 MB** (RSS ≈ 165 MB), UI process PSS ≈ 65–73 MB. Inside the §12 budget of ~150 MB PSS.

**Slint on Android checks (§11)**

| Check | Result |
|---|---|
| Five tabs navigate | Pass — taps switch pages, active tab turns accent blue |
| Safe-area insets | Pass — top **48.76 dp**, bottom **24 dp** on this AVD; title clears the status bar, tab labels clear the gesture bar |
| Text input + soft keyboard | Pass — tapping the Discover field raises Gboard, `adb shell input text "dune"` lands in the field and the bound query updates live; cursor and IME toolbar render correctly |
| Back button | Pass — first Back dismisses the IME, second Back finishes the activity and returns to the launcher |
| Font rendering | Pass — system sans renders the large title, body and caption tokens cleanly |
| Scrolling inertia / virtualisation | Pass — verified with a temporary 300-row `ListView` (reverted afterwards): inertial fling scrolls, only visible rows are instantiated, alternating surfaces and the scrollbar draw correctly |
| Frame rate while scrolling | **48 fps avg**, median frame **19.1 ms**, p95 **34.5 ms** — measured with `dumpsys SurfaceFlinger --latency-clear` + `--latency` during a 300 ms fling. Note `dumpsys gfxinfo` reports *0 frames*: Slint renders through its own GL surface, outside the HWUI pipeline, so gfxinfo is useless here. This is a **software-GPU (swiftshader) emulator**, so treat it as a floor, not a device number |

Insets detail: attaching `setOnApplyWindowInsetsListener` alone reported **0/0** for this native surface (insets are dispatched before the listener attached). Reading `windowManager.currentWindowMetrics.windowInsets` in `onCreate`/`onResume` gives real values; the listener is kept for later changes. Both paths push dp values into Rust atomics.

**Keyboard/IME limitation (recorded, not fixed here):** the IME overlays the Slint surface instead of resizing it — `adjustResize` has no effect on `NativeActivity`'s native window. Harmless today (the search field sits at the top), but Discover must consume IME insets when results and grid scrolling arrive in Phase 6.

**Engine lifecycle caveat (deliberate, Phase 6 scope):**
- `EngineService` refuses a second `node::Start` in one process; on a request with a different port it ends the process so the next launch starts clean.
- The service writes this session's `port|token|tmdbKey` to `files/engine/running.txt`; a restarted UI process reads it and **only adopts it if something is actually listening on that port** (80 ms loopback connect probe). Verified: cold start gets a fresh port/token (42711 → 36703), while a live engine is reused. The "UI process killed, engine alive" variant could not be forced from an unrooted shell.
- After Back the service stops, but Node keeps the `:engine` process alive until Android reclaims it; a subsequent launch reuses it via the same file. Stopping the engine after several minutes in the background is explicitly Phase 6 work.

## Phase 2 device results (same emulator)

Confirmed TMDb endpoints against the live API before writing the client: `trending/movie/week`, `movie/popular`, `movie/top_rated`, `discover/movie?with_genres=…`, `trending/tv/week`, `tv/popular`, `tv/top_rated`, `genre/movie/list`, `genre/tv/list` — all HTTP 200 with the hardcoded read token.

| Check | Result |
|---|---|
| Movies page | Real hero (backdrop, title, meta, 3-line overview, Watch / Watch Later) plus 5 shelves: Trending, Popular, Top Rated, Action, Comedy |
| TV Shows page | Same structure with its own hero and Drama / Sci-Fi & Fantasy shelves |
| Vertical scrolling | Pass — hero and rows scroll as one page |
| Horizontal shelves | Pass — each strip flicks independently (content-width 2900 px vs 411 px viewport; verified `content-x` reaching -450 px) |
| Posters | 14 per shelf, decoded to 360 px, round corners, title + "year · rating" line |
| Skeletons | Shown while the first load runs (block geometry matches the real rows, so nothing shifts) |
| Cold start | **604 ms** `am start -W TotalTime` with warm caches — inside the §12 1.5 s budget |
| Offline with cache | Full catalog and posters render instantly; no error shown because the cached JSON is still young (by design) |
| Offline, empty cache | Skeletons, then "You're offline. Check your connection and try again." with Retry, no crash |
| Retry | Tapping it logs `movies retry requested`, reloads, and repopulates the page once the network returns |
| Disk cache | 152 poster files + 10 TMDb JSON files after one session |
| Memory | UI process **170 MB PSS** with both pages visited (engine unchanged at ~98 MB) |

**Slint findings from this phase** (all cost a build cycle):
- `viewport-width/height` on `Flickable` is **deprecated** in 1.18 → `content-width` / `content-height`.
- A percentage only converts to a length for `width`, `height`, `preferred-width`, `preferred-height`; a custom `in property <length>` cannot take `100%`.
- `Text` is **not a layout element**: `padding-left/right` on it does nothing. Wrap it in a `HorizontalLayout` that carries the padding.
- `clip` is only allowed on `Rectangle` and `Path` — not on `Flickable` (it clips its content anyway).
- There is no `%` operator: use `Math.mod(a, b)`.
- Binding `Flickable.content-width` to the inner layout's `preferred-width` collapses (it evaluates to 32 px before layout). Compute it from the model instead.
- To reference an element's own properties from a child (`Timer`, `debug()`), give the element an id first.
- Nested Flickables are fine: a vertical page Flickable and horizontal shelves coexist; the drag has to start on the cards, not on the heading.

## Phase 4 decisions (streaming and player)

- **D27** — **The video surface is composited above the Slint window, and the player page keeps solid bars clear of it.** Slint's Android backend draws into the `NativeActivity` window surface (verified in `i-slint-backend-android-activity`: it only ever uses `AndroidApp::native_window()`), so every View is composited *above* Slint's output, and the "SurfaceView behind a transparent window" shape from §10 is not reachable. A translucent window was tried first and is worse: Slint repaints only damaged regions, so the previously drawn page stayed visible through the "transparent" player area. A dedicated `PlayerActivity` with a duplicated View-based control layer was rejected because §15 requires the UI to be Slint. Instead the player page owns a 56 dp top bar and a 104 dp bottom bar on solid black, and ExoPlayer's surface is placed in the rectangle between them. When the controls hide, Kotlin re-lays the surface to the full window, so tapping the picture really is a cinema-mode toggle.
- **D28** — **Taps over the video reach Slint, not the SurfaceView.** The native window owns the input queue, so the View hierarchy never sees touches (proved by an `OnClickListener` that never fired). The player page has its own full-page `TouchArea` to toggle the controls, and the bars are later siblings so their buttons win over it.
- **D29** — **Source ranking lives in Rust and fallback is automatic.** Playable sources first, then highest quality, then HLS before progressive; when ExoPlayer reports an error the next ranked source is prepared at the last known position, and the error page only appears when the list is exhausted. This is §10's "player-side safety net" without involving the engine again.
- **D30** — **The engine token is attached only to loopback requests.** `ResolvingDataSource` adds `X-Swift-Token` when the host is `127.0.0.1`/`localhost`, so proxied manifests and segments authenticate while a direct third-party stream never sees the token (D8).
- **D31** — **The proxy patch now detects playlists by body only.** VixSrc serves AES-128-encrypted MPEG-TS segments as `…/0000-0250.html` with `Content-Type: text/html`; the upstream `isManifestFile()` treats every `text/*` response as a playlist, decoded 210 KB of ciphertext as UTF-8 and rewrote it into proxy URLs. ExoPlayer then reported `Cannot find sync byte. Most likely not a Transport Stream`. `engine/patches/framework-proxy.mjs` now sniffs `#EXTM3U` and nothing else.

## Phase 4 device results (same emulator)

Media3 **1.11.1** (current stable). The engine's proxy already resolves and rewrites every URI (segment lines, `#EXT-X-MEDIA`, `#EXT-X-KEY`), so no extra client-side rewriting was needed; the gate token is the only addition.

| Check | Result |
|---|---|
| Movie playback | HLS through the proxy, AES-128 encrypted; first frame ~3 s after the source was prepared |
| TV episode | `tap episode` → same player, `…S1E2` in the title bar |
| Pause / resume | Pass — two frames 1 s apart are identical while paused, and the icon switches back to play |
| Skip ±10 s | Pass — `skip 10000 ms from 40521 -> 50521` |
| Seek | Pass — `seek to 5177839 ms (50% of 10355678 ms)`, re-buffers and continues (`onRenderedFirstFrame` again) |
| Auto-hide | Pass — controls disappear 4 s into playback |
| Tap to show | Pass — tap on the picture restores the bars and shrinks the surface |
| Back | Pass — player → detail → catalog, one press each (debounced, because hardware Back reaches both `onKeyUp` and `onBackPressed`) |
| Failure path | Pass — before the proxy fix every source failed and the error page appeared instead of a crash |
| Memory | UI PSS 242 MB, `:engine` 122 MB (budget ~150 MB) |

### Proxy acceptance tests (§10)

| # | Test | Result |
|---|---|---|
| 1 | Master playlist with several variants | Pass — 3 variants (480p/720p/1080p), 2087 segments in the 480p rendition |
| 2 | Variants and segments fetched through the proxy | Pass — every child URI is `/v1/proxy?data=…` relative to the gate; `Range: bytes=1000-2999` returns `206`, `Content-Range: bytes 1000-2999/210000`, `Content-Length: 2000` |
| 3 | Seeking forward and backward | Pass — seek to 50 % resumes with Range requests |
| 4 | Quality switching mid-stream | Deferred to Phase 5 (the menu); `PlayerBridge.setMaxVideoHeight` is the mechanism |
| 5 | External and in-manifest subtitles | Deferred to Phase 5 (the OMSS response already carries 4-7 subtitle tracks, kept in the session) |
| 6 | `#EXT-X-KEY` and `#EXT-X-MAP` | `#EXT-X-KEY` pass (AES-128 key fetched through the proxy, playback decrypts); no `#EXT-X-MAP` source was available to test |
| 7 | 10-minute playback with no engine growth | Not run — needs a long session; engine memory is measured above |

**Other things that bit us in this phase:**
- JNI class names use slashes (`cc/swift/PlayerBridge`), and `FindClass` on a native-attached thread only sees the bootstrap loader — the activity hands the bridge object to Rust once at start-up.
- A Kotlin expression body (`fun play() = handler.post { … }`) returns `Boolean`, so the JNI signature became `()Z` and every call threw. Block bodies keep `()V`.
- A SurfaceView only owns a surface while it is visible; keeping it `INVISIBLE` until the first video size arrived meant the video renderer never started and `onRenderedFirstFrame` never fired.
- `#EXTM3U` sniffing alone is not enough if the playlist is BOM-prefixed; the patch tolerates a BOM and leading whitespace.

## Phase 3 device results (same emulator)

Detail data verified against the live API first: `movie/550?append_to_response=release_dates` (runtime 139, US certification "R"), `tv/1396?append_to_response=content_ratings` (6 seasons, US "TV-MA"), `tv/1396/season/1` (episodes with `still_path`, `runtime`, `air_date`).

| Check | Result |
|---|---|
| Movie detail | Backdrop fading into the background, title, **R** badge, "2026 · 6.5 · 1 h 33 min", genres, description, exactly two buttons |
| TV detail | Same header plus season chips and an episode list with still, number, title, runtime and air date |
| Season switching | Pass — tapping Season 2 replaces the list and reloads stills |
| Stills | Load for episodes that have them (MobLand); a talk show with 6 stills across 189 episodes shows placeholders, which is real data |
| Watch Later save | Button flips to "Saved", toast confirms, grid shows the poster |
| Persistence | Force-stop + relaunch → `watch_later.json` reloaded, grid still populated |
| Long-press removal | 900 ms hold removes the title, grid empties, toast offers **Undo** |
| Undo | Restores at the original index (`restoring Model Citizen at 0`), file rewritten |
| System Back | Closes the overlay and returns to the tab it came from (still inside the app) |
| Back chevron | Closes the overlay |
| Open from Watch Later | Tapping a saved poster opens its detail with the Saved state correct |

**Bug caught on device:** a TV card opened the *movie* at the same row/card index. The catalog callback only carried `(row, card)`, so resolution always searched the Movies page first. `open-title` now takes the page kind from the page that raised it.

**Slint findings from this phase:**
- `changed some-element.property => { … }` does not parse: bind a local alias property (`property <bool> touching: touch.pressed;`) and watch that.
- A `Timer` cannot assign an `in` property; toast/undo flags have to be `in-out`.
- `Text.preferred-width` does work for sizing a pill around its label (`width: chip-text.preferred-width + 28px`).
- Slint models and `Image` are `!Send`: plain data crosses threads, models and images are built inside `upgrade_in_event_loop`.

## Open items / limitations for later phases

- Health endpoint reports 12 of 14 providers (two are disabled by default in CinePro).
- Scrolling was measured on an emulator with software GL; the 48 fps figure (Phase 1) is a floor and must be re-measured on real hardware.
- UI memory grows with every poster kept in the models (14 × 5 rows × 2 pages). A viewport-based release, or loading only visible cards, is Phase 6 performance work.
- Hero and card taps are wired to `open-title` but intentionally do nothing until the detail screen exists (Phase 3).
- Pull-to-refresh is not implemented (D20).
- Episode progress bars wait for real progress (Phase 5, D26).
- Resume/Continue Watching, subtitles and the quality menu are Phase 5; the resolved sources and subtitle list are already kept per session.
- The player does not yet use the episode list to advance to the next episode (Phase 5).
- Watch Later is a grid of saved titles; "swipe to remove" (§11 offers long-press **or** swipe) is covered by long-press.
- `dumpsys gfxinfo` cannot see Slint frames; use `dumpsys SurfaceFlinger --latency <layer>` for Slint performance work.
- Framework 1.1.22 has no `platform=native`, so all playback goes through the loopback proxy (Phase 4 proxy acceptance tests will exercise it).
- Only one HLS provider returned a source for TMDb 550 during the spike; source quality varies per provider and per day, not per app bug.
- Proxy Range/206, quality switching and subtitle fetching on device are Phase 4 work; the desktop check above only covers manifest rewriting.

## Phase 5 — subtitles, quality, Next Episode, progress, speed

Goal: subtitles, quality switching, Next Episode, saved progress with Continue Watching and
exact-position resume, and — the user's priority — **faster start and less buffering**.

### Decisions

| # | Decision | Why |
|---|---|---|
| D32 | No provider scrape at startup; the engine is warmed by *prefetching* the hero title when the catalog paints, the title on the detail screen, and the first Continue Watching entry | The Phase 1 probe spent a provider's budget before the user asked for anything; prefetch reuses the engine's 1 h source cache, so Watch returns from cache instead of scraping |
| D33 | Continue Watching is a real row (row 0 of each page), built from `progress.json`, and a tap resumes straight into the player | Two taps from launch to the exact frame, no detail screen in between |
| D34 | Captions are drawn by Slint in a 40 dp solid strip under the picture; ExoPlayer only reports cue text | The video is a `SurfaceView` layer *above* the Slint window (D27), so nothing drawn over the video rectangle is ever visible. A `TextureView` + `SubtitleView` experiment rendered no frames at all and hid the whole UI, so it was reverted |
| D35 | `SWIFT_PROVIDER_TIMEOUT_MS=8000`, side-loaded WebVTT merged with `MergingMediaSource`, `TextRenderer.experimentalSetLegacyDecodingEnabled(true)`, and subtitle playlists unwrapped by the proxy patch | Measured: one unresponsive provider held every resolve for the full 25 s default. Media3 1.11 refuses VTT samples on its non-legacy text path, and VixSrc wraps each WebVTT file in a one-segment HLS playlist that Media3 cannot read as a text track |

### Buffer tuning (`DefaultLoadControl`)

`8 s / 45 s / 700 ms / 1 500 ms` (min, max, playback, after-seek) with
`prioritizeTimeOverSizeThresholds`, plus a 720p cap for the first frame.

### Measurements on the emulator (DutchReaderTest, x86_64, software GL)

| Check | Before | After |
|---|---|---|
| Cold source resolve (The Odyssey, 12 providers) | 25 276 ms | 9 943 ms |
| Tap Watch (sources already resolved) → first frame | — | 2 808 ms |
| App start → engine ready | probe scrape on top | 1.1 s, no scrape |
| Resume from Continue Watching | — | seeks to the saved ms (verified 3 643 160 / 4 134 040 / 5 121 370) |

### What was verified on device

- Continue Watching: row appears above Trending, resumes at the exact saved position, and the
  saved position survives force-stop + relaunch (`progress: 1 titles to resume` → 49 %).
- Progress is written every ~5 s while playing and on exit.
- Subtitle menu opens with the language list (`Off`, `Italian [Forced]`) and reports the pick.
- Quality menu lists the heights the stream offers (`1080,720,480`) with Auto.
- The player bars, seek bar, transport, lock and full-screen tap-to-show all still work after the
  bottom bar grew to 132 dp.

### Slint finding that cost the most time

A `TouchArea` inside a plain `Rectangle` is **0 × 0** unless it is given `width: 100%; height: 100%`.
Every new button silently forwarded its taps to the full-page `TouchArea` underneath.

### Follow-up pass (second session)

The emulator came back and the four loose ends were closed, plus two real bugs they exposed.

| Check | Result |
|---|---|
| Subtitle menu → pick | `subtitles: Italian [Forced]`, cues decoded (`cues: IN UN TEMPO DI APPARENTE MAGIA...`), caption drawn in the strip under the picture |
| Caption strip | Reads "BASATO SULL'ODISSEA DI OMERO" while the bars are up; nothing over the video rectangle |
| Quality menu | Sheet lists `Auto / 720p / 480p`, picking 720p logs `quality: 720p cap` and re-applies the track cap without restarting playback |
| Next Episode button | `advancing to S1E2`, then a fresh resolve, first frame in 1.7 s, English cues on the next episode |
| 95 % removal | Seek to 98 % → `finished The Odyssey at 98%`, entry dropped, Continue Watching row gone from Movies on Back |
| Cold start again | Engine ready 1.1 s after launch; resumed TV episode at 161.6 s, first frame 2.8 s |

**Bugs found and fixed in this pass**

1. Subtitles played by default while the menu said **Off**: a side-loaded track carries
   `SELECTION_FLAG_DEFAULT`, so ExoPlayer selected it before Rust had a say. The language choice
   (empty = Off) is now applied right after every `prepare`, and the menu reflects it.
2. That choice is remembered for the rest of the session, so the next episode keeps the language —
   `subtitles at open: remembered "und" -> menu index Some(1)`. It is deliberately not persisted
   across launches: a new session starts with subtitles off.
3. Parking at the end of a finished film rewrote the store every 5 s (`finished … at 98%` repeating).
   A single `FINISHED` guard now drops the entry once.
4. `EVENT_CUES` left stale text on the next title; `open_target` and `close` clear it.

### Not verified

- Real-hardware frame rate and memory after the caption strip and the larger bottom bar; the
  emulator runs software GL.
- Two-rendition switching on a stream that actually offers more than the ABR picks on its own; the
  cap is applied and logged, but this title settles on 480p regardless.

## Phase 6 — redsign, Discover, Settings

The old five-tab shell (Movies, TV, Discover, Watch Later, Settings) is gone: three tabs now,
matching the reference: **Home**, **Discover**, **Settings**. UI and data work were done together
because every page changed shape.

### Decisions

- **D36 — one home surface.** Home is a feature banner plus Continue Watching, Suggested Movies,
  Suggested TV Shows and Your Saved. The separate movies/TV pages and the Watch Later page are
  deleted rather than hidden; their backends (row fetching, saved store, progress) are reused.
- **D37 — heading-routed shelves.** Shelf taps carry the row heading, not its index, because rows
  appear as their answers land and indices shift while loading.
- **D38 — English audio by default.** Sources resolve with Italian audio first. The player now
  applies `setPreferredAudioLanguage` from Settings (default English) to every prepare and reports
  the stream's audio languages back for an **Audio** menu, so a title with both tracks starts in
  English and can be switched on the fly.
- **D39 — Discover is real.** Filter (type, genre, year, rating, sort) + search, both server-side,
  with `certification_country`/`certification.lte` added whenever the mature filter is on. The grid
  pages in through TMDb's `page` parameter and asks for the next page 800 dp before the end.
- **D40 — model ownership.** Slint models are not `Send`, so every page keeps them on the UI thread
  and only plain `Title`/`Entry` values cross thread boundaries. Reading a component property (or
  upgrading its `Weak`) from a Tokio worker returns nothing useful, which is why the search debounce
  now owns its snapshot in Rust state instead of reading `search-query` off-thread.
- **D41 — motion that can be turned off.** Page fade-ins, shelf card reveals, banner crossfade and
  pill transitions all read `Theme.motion-*`, and the Settings *Animations* switch sets it to 0 ms.
- **D42 — blur is a tiny Rust job.** `Decoded::blurred(width)` averages the artwork down to ~96 px and
  runs two separable box passes over it (~5k pixels), then hands Slint an `Image`. Home pushes the
  visible slide's blur to the window backdrop through `hero-changed`; the detail screen carries its own
  `DetailData.blur`, because an overlay cannot show the tab pages through itself.
- **D43 — a floating pill, not a bar.** The tab bar is a translucent capsule (`#141419D4`) with a
  hairline edge and a drop shadow, drawn above the scrolling content. Pages reserve 112 dp at the bottom
  and the pill hides while the detail or player screen is open.
- **D44 — the player has a cancellation epoch.** `open_target` captures `OPEN_EPOCH` before resolving;
  `close`/`retry`/a newer open bump it, and a resolve that finishes afterwards is dropped instead of
  writing a session and calling `prepare`. Without it, leaving a loading title let ExoPlayer keep
  buffering, so the film played under the tabs.
- **D45 — colours are `#RRGGBBAA`.** Slint parses an eight-digit literal with the alpha last; the nav
  pill and the sheets were invisible at first because their alpha was written first.

- **D46 — icons are positioned, not laid out.** Slint places layout children from the left edge, so an
  icon inside a `HorizontalLayout` sat at the far left of its pill with the label floating beside it.
  `PillLabel` measures the label (`preferred-width`) and centres both halves from that width; icon-only
  buttons centre on their parent's box; the nav pill pins its icon at 11dp and its label at 38dp
  instead of leaning on padding.
- **D47 — mature means IMDb's sex & nudity rating.** Capping certifications hid every R title, and
  dropping TMDb keywords could be routed around (the tags are community-maintained). The filter now reads
  IMDb's own parents guide: TMDb `/external_ids` gives the `tt` id, then one batched POST to
  `api.graphql.imdb.com` fetches `parentsGuide.categories[]` for all of them at once. The `NUDITY`
  category is "Sex & Nudity"; Mild, Moderate or Severe (`NONE=0, MILD=1, MODERATE=2, SEVERE=3`) blocks the
  title, and a title whose guide has no rating yet is kept rather than dropped. IMDb's HTML pages answer
  bots with a 202 and no body and its GraphQL introspection is closed, so the aliased query is the only
  way in. Guides are cached in `parental.json` and external ids for 30 days.
- **D48 — banners are always PG-13.** The carousel asks discover for `certification.lte` PG-13 / TV-14
  whatever the mature setting says: the first thing on screen never shows adult material.
- **D49 — the filter sheet is a spring.** `sheet` runs 0 (closed) to 1 (open) through a damped spring
  (stiffness 120, damping ~0.64) on a 16ms timer, so it overshoots a few percent and settles. Its
  height stops above the navigation pill, which is why the buttons are never under it.
- **D50 — shows open on their episodes.** `detail-start-tab` comes from the media kind and seeds the
  page's tab directly; a `changed` handler alone never fired, because Slint builds the page after Rust
  has already set the property.
- **D51 — Discover fills itself, and ranks what it fills with.** Each displayed page pulls two TMDb
  pages, interleaves them, and sends them through `recommend::rank`: 55% rating, 25% freshness, 20% log
  popularity, deduplicated, finished titles dropped, and at most two titles per genre until 75% of the
  page is filled, 20 cards a page. A 400ms timer loads the next page as the grid nears its end, so
  scrolling never runs dry.
- **D52 — the filter sheet is opaque black and full height.** It runs from `sheet-top` to the very bottom
  of the screen (`#000000E6`) while only its contents stop above the nav pill (`nav-clearance` = 82px +
  safe bottom), so the sheet is a backdrop and the buttons are never under the bar. The spring moved to
  stiffness 270 / damping 21, which keeps the ~0.64 damping ratio and settles in two thirds of the time.
- **D53 — watched means 90%.** `storage::watched` keeps finished titles (a movie, or a season + episode)
  in `watched.json`; the player marks at `WATCHED_FRACTION = 0.90`, and both the home shelves and the
  episode rows paint a yellow `EyeBadge` in their top-right corner.
- **D54 — playback is landscape.** `PlayerBridge.setPlayerLandscape` asks for sensor landscape while a
  player is open and restores portrait when it closes. The bars slim to 44dp / 96dp once `width > height`,
  and Kotlin reserves the same two heights around the video surface, so the picture is not cropped.
- **D55 — every rendition is offered.** `AUTO_MAX_HEIGHT` is 0, so Auto no longer caps the ladder at
  720p and the Quality menu lists whatever the stream declares — 480p / 720p / 1080p / 1440p when they
  exist.
- **D56 — seeking is optimistic.** `commit_seek` moves the bar's fraction at once and arms a guard that
  keeps the next playhead ticks from dragging the thumb back to the pre-seek position, so a skip no longer
  jumps to the end of the track and corrects itself.
- **D57 — the hero carousel swipes, and backdrops dissolve.** A `SwipeGestureHandler` over the strip of
  hero cards follows the finger and snaps to a slide; the backdrop underneath fades through two images
  (`backdrop-prev` under a `backdrop-fade` opacity animated over `motion-hero`, 420ms) instead of cutting.
  Blurred artwork is also saturated 1.25×, which is what makes the posters behind the pages read.
- **D59 — the video is the bottom layer.** The picture is a `SurfaceView` added at
  index 0 without `setZOrderOnTop`, and the player page, the window and the page
  backdrop are all transparent while it is open. Everything Slint draws — bars,
  menus, captions — is therefore over the video, which is what the old
  "reserve solid bars around the picture" (D27) design could not do. Nothing is
  reserved around the surface either (`layoutSurface` keeps only the system
  insets), so there is no black strip under the picture.
- **D60 — Discover's endless scroll was a sign error.** Slint's `content-y` is the
  offset applied to the content and is negative once scrolled, so the near-end
  test `content-y + height > content-height - 1200px` could never be true and no
  page was ever requested. It is now `-content-y > content-height - height - 1200px`,
  in both the scroll handler and the 400ms timer, and a page that is on its way
  sets `discover-loading` so the timer waits instead of asking every tick.
- **D61 — a season chip sends its number, not its index.** The chip bound the callback to
  `chip.number`, but `select_season` read the argument as a position in `detail.seasons`, so tapping
  Season 1 asked for element 1 (Season 2) and every chip opened the season after the one tapped. It now
  finds the season whose number matches, which also keeps working when the row starts at Season 0.
- **D62 — the save toast dismisses itself, and the picture has three sizes.** The toast is
  `#FFFFFF80`, and one 16ms clock runs it to 3s, fades it over 260ms and then clears it; Rust clears the
  property before setting the message so an identical message still restarts the clock. The player's new
  button right of the lock cycles Fit → Crop → Stretch → Fit: Kotlin sizes the `SurfaceView` rect
  (`minOf` for contain, `maxOf` for cover, the window for stretch), and every open re-applies Fit, which
  is centred and never cropped.
- **D63 — the detail page must not paint over the picture.** A `SurfaceView` without
  `setZOrderOnTop` sits *behind* the Slint window, so anything opaque in the window hides the video.
  Movies started from Home had no detail page underneath, but every episode starts from the show's
  detail screen, which is opaque — so the episode played behind it and the player looked transparent.
  The detail page is now not rendered while `player-open` (it stays open in Rust, so closing the player
  returns to it). The player's control bars also lost their `#0A0A0C` plates: only the buttons paint.
  Shows land in landscape with their own smaller menu pills, so Next no longer crowds the transport.
  The save toast is now `#FFFFFFE6`, the picture-size glyph is a plain square (fit), one diagonal arrow
  pair (crop) and one horizontal arrow pair (stretch), the detail page is plain black under its header,
  episode rows are 25 % transparent with a `#00000059` shade on each still, and the player's menus keep
  their panel mounted (via `sheet-shown`/`sheet-menu`) so they spring away instead of vanishing. The
  Settings language rows are one `Rectangle` each with the `TouchArea` as a sibling of the row's layout
  — inside the `HorizontalLayout` the touch area got no width, which is why the rows never answered —
  and the picker sheet now springs in and out, closes on a tap outside, and sizes its content so Close
  stays on screen.
- **D64 — the player is glass with a paper trail, and sheets glide.** Every player control is now
  transparent black (`#000000A6`, `#000000D9` when active) with a white glyph, a `#FFFFFF33` hairline
  and a drop shadow; the top and bottom bars are scrims that fade to nothing instead of plates, the
  time label and title are opaque white, and the seek track is `#FFFFFF3D`. Both sheets keep their
  panel mounted while `menu`/`picker` is already 0 and slide the whole panel past the bottom edge
  (`y = height - panel-height * sheet`) with a critically damped spring, so the close is one downward
  movement with no bounce and no vanish. The Settings picker uses the same `#000000F2` sheet as the
  player menus and the filter panel, its rows are inset 16px like every other settings row, its card
  frames are exact multiples of their 62px rows, its list is clipped in its own frame and Close sits
  outside the layout and is declared last so rows can never take its taps. The dim backdrop only
  covers the strip above the sheet, so the nav pill stays reachable while it closes.
- **D71 — the review pass: one ranker, one set of requests, no repeated cards.** Behaviour was
  kept exactly as D69/D70 left it (7.0 floor, no anime, no unreleased, US-first popularity); this
  pass removes the ways the surrounding code could contradict it.
  `recommend::rank` is now a thin wrapper over `rank_scored`, and `rank_home(us, uk, limit)` ranks the
  two market pools together with `HOME_MARKET_BONUS = 0.02` on the US pool — worth less than half a
  rating point, so it settles near-ties for the home market and a clearly better UK title still wins.
  US is seeded first, so a title in both markets resolves to the US copy; `shelf_titles` is gone
  because `rank_home` applies the same three rules. The hero, both Home shelves and Discover's
  default view now build their URLs from `home::{regional_popular, top_rated, HOME_REGIONS}`, and the
  shelves use `client.page(&list, 1)` exactly as Discover does, so whichever page loads second is
  answered from the disk cache instead of a second round trip.
  Two real bugs came out of the pass. `top_rated` first appended `vote_count.gte` on top of the
  shared floor and TMDb rejects the repeated parameter with HTTP 400 — every "all-time top rated"
  request failed silently (`discover failed: TMDb returned HTTP 400`), which is also why the client
  now logs the path and parameters of a rejected request. Second, the default view had picked up the
  hero's PG-13 / TV-14 cap, which drops every uncertified title and all TV-MA shows and contradicted
  the parents-guide mature filter; the cap belongs to the banner alone and is now only there.
  The rest is reliability and cleanup: the grid keeps a `(id, kind)` set of what it has shown, so two
  regions or a reshuffled TMDb page can no longer put the same card on screen twice (and `row * 2 +
  col` keeps matching `state.titles`); poster patching matches `(id, kind)` in both pages, because a
  movie and a show can share a TMDb id and used to swap artwork; a request that cannot reach TMDb now
  falls back to the last stored body instead of an error page, which is what the cache module always
  claimed; concurrent writers get their own temporary file, so the two identical requests no longer
  race on one path (`could not commit cache file …`); the hero's four market lists run concurrently
  rather than one after another; and `Client::{fetch, cached_fresh, cached_any}` and the write-only
  in-memory cache they read from are gone — nothing ever read that map, it only grew.
- **D70 — recommendations follow the US/UK market.** Trending was global, which leaned on
  other markets; the default Discover view, the two Home shelves and the hero now sort by
  popularity with `region=US` and `region=GB`, so what shows up is what people in those
  markets are actually watching (D70). TMDb's `region` param drives the popularity ordering.
- **D69 — nothing under seven stars, no anime, ever.** The ranker now drops anything rated
  under 7.0 and every anime title outright, in browsing, search, shelves and the hero; the
  TMDb queries carry `vote_average.gte=7.0` and `vote_count.gte=150` so the candidate pool
  is already clean, and the score weights rating (0.50) and popularity (0.34) over freshness
  (0.16), so "best rated and most popular" is what a page actually shows.
- **D68 — the Discover grid packs across page boundaries.** Filtering makes a page come back with an odd
  number of titles almost every time (the log reads `discover page 1: 17 titles`, `page 4: 19 titles`),
  and `append_rows` chunked each page on its own, so every page ended with a half-empty row: the same
  blank cell in the right column, repeating at each page boundary down the grid. Appended pages now
  fill any half row the previous page left before starting a new one, which also repairs the tap
  mapping — `discover_open` indexes `state.titles` as `row * 2 + col`, so a gap used to shift every
  card below it by one. The grid also asks for a full redraw once a page has landed.
- **D67 — nothing unreleased, a Continue Watching that shows up, and a repaint after a relaunch.**
  *Unreleased* titles were coming from TMDb's trending and popularity lists, which lead with films
  that are months away. `Title` now carries TMDb's `release_date`, `tmdb::today()` formats today's
  UTC date without a date crate, and three layers apply it: `recommend::rank_for` drops any title
  dated after today (so trending, search and every ranked page are covered), `recommend::shelf_titles`
  does the same for Home's shelves (renamed from `without_anime`, which it still does), and the hero
  plus the discover queries add `primary_release_date.lte` / `first_air_date.lte = today` so TMDb
  itself stops returning them and pages stay full. A title with no date is kept — TMDb omits it for
  plenty of catalogue entries.
  *Continue Watching* never appeared for a short watch: the player persisted from 3 s but
  `continue_watching::resumable` required 10 s, so the log read `continue watching: 0 of 1 entries`.
  Both now share `MIN_RESUME_MS = 3_000`, and the row appears the moment there is a position worth
  resuming.
  *Garbled text and artwork after a relaunch* is Slint's partial rendering: it repaints only what
  changed, so a frame painted for a surface geometry the window no longer has stays on screen. The
  activity now asks Rust for a full-window `request_redraw()` 120 ms and 900 ms after every resume
  (`MainActivity.nativeRepaint` → `app::nativeRepaint`), which repaints the whole surface once the
  window has settled. It could not be reproduced on the emulator (rotation, backgrounding and cold
  relaunches all rendered correctly), so this is a mitigation, not a confirmed fix for the exact
  trigger the phone hit.
  *UI*: Discover opens on the same 34 px page title as Home and Settings; the round controls (Home
  search, Discover filter) are one `Theme.control` (46 px) and every primary pill one
  `Theme.pill-height` (48 px); the hero card gained the year · rating line it was missing, a stronger
  scrim and the same 8 px rhythm; the About tab's "Released" row shows the real date ("23 Sep 2008")
  instead of repeating the header meta; content scrolling under the nav pill fades into a bottom
  scrim instead of being sliced by it, the pill is more opaque, and the Android window background
  matches `Theme.bg`.
- **D66 — consistency pass, faster art, a smarter Discover.**
  *Episode rows* drop the frost: the still is sharp, the card is the same `Theme.surface` panel and
  hairline as every other list row, and it brightens while held. *Detail* now lifts into place and
  fades/lifts away on close (Rust holds `detail-open` for 180ms so the animation can finish). The tab
  bar carries a soft capsule that *slides* between the three slots, filter pills and settings rows
  answer a press with an animated background, and the search field grows a hairline when focused.
  *Search shortcut* on Home sets `search-focus`, Discover focuses its field 90ms after being built
  and Android raises the keyboard. *Art* is cached decoded in memory (48 entries, 6 decodes in
  flight) so revisiting a page is instant, and stream segments go through a 256MB `SimpleCache` with
  a 60s forward buffer, so resume/scrub/reopen costs no network. *Discover* takes TMDb's weekly
  trending list when nothing is filtered, Home shelves use trending/movie|tv/week, and the ranker
  scores a Bayesian rating (vote-count weighted), an exponential freshness decay and log popularity;
  a genre may own at most two slots near the top, and anime is scored ×0.3 and capped at one per page
  unless the Animation genre was picked on purpose.
- **D65 — every player button is the same glass.** Round buttons, the menu pills and the player's
  back button all use the same recipe: `#000000BF` (a quarter transparent, `#000000E6` when active or
  when a menu is open), a `#FFFFFF33` hairline, a drop shadow and a white glyph. The back button is a
  `RoundButton` now instead of its own lighter circle, so it can never drift from the transport.
- **D58 — episode rows and season chips are frosted.** The detail page paints each row's own still,
  blurred at 96px in Rust, under a `#0A0A0C99` wash. The season chips are plain translucent black
  pills (`#17171ECC`) with the label centred in the pill, so the chip's rectangle is exactly the hitbox.

### Verified on the emulator

| Check | Result |
|---|---|
| Home | Banner rotates with dots; Continue Watching (S1E1 · 29 min left), Suggested Movies, Suggested TV Shows all painted with posters |
| Save | Save on a detail screen logs `saved Heart of the Beast` and the **Your Saved** shelf appears on Home |
| Discover grid | Two columns, poster + title + star rating + Movie/Show chip |
| Filters | Sheet slides up, Movies + Comedy applied, grid reloads with Movie chips only; the filter button turns white with a dot |
| Search | `discover reload: query "batman"` after the 320 ms debounce; scrolling pages past the first 20 results |
| Detail | Backdrop, back/save circles, title, meta + PG-13 chip, overview, Play/Save pills, About/Episodes tabs, info rows, rating card |
| Settings | Mature switch logs `mature content filter: true/false` and reloads Home + Discover; Audio picker shows Auto/English/… with English selected; engine row reads Ready · 12 providers |
| Audio | Player Audio menu lists `Italian (it)` and `English (en)` with **English selected** on a dual-audio stream |
| Blur | Home, Discover, Settings and the detail screen paint the current artwork blurred behind their content; the nav pill and the filter/settings sheets are translucent over it |
| Nav pill | Floating capsule above the gesture bar, icons and labels centred, hidden on detail and in the player |
| Rating card | Star, `7.5` and `TMDb rating` share one centre line on the detail screen |
| Player loading | Three-dot throbber instead of the "Getting ready…" text |
| Leave while loading | Opening *Resident Evil*, backing out during the resolve, logs `resolve finished after the player closed; dropping it` — no `preparing`, no ExoPlayer init, and the detail screen stays on top |
| Icon alignment | Watch Now, Play and Save put their icon and label on one centre line; the nav pill's icons and labels are centred in the capsule |
| Banners | The featured slides come from the PG-13 / TV-14 query, so the carousel never shows an adult title |
| Detail | About/Episodes hitboxes are the text itself, the duplicate rating line above the card is gone, and the poster blur reads behind the page |
| Show detail | *American Horror Story* opens on Episodes, with season chips and episode rows |
| Filter sheet | Six options per category in a three-column grid, `See more..` expands to all of them, `See less..` folds them back, and Reset / Show results sit above the nav pill |
| Mature filter | With it on, *Eyes Wide Shut* returns "No results" while *Hereditary* (R, horror) still lists; the switch logs `mature content filter: true/false` and reloads both pages |
| Player | Centred three-dot throbber while loading, round transport controls, white play button, Audio/Subtitles/Quality pills on the app's near-black |
| Player menu | Quality pill opens its sheet with Auto / 720p / 480p on this stream; the rows highlight across the sheet and a tap picks one |
| Landscape | The player opens rotated, bars slim to 44dp / 96dp, and taps land on Play, the seek bar and the menu pills where they are drawn |
| Watched | Playing *Heart of the Beast* past 90% writes it to `watched.json` and its Home poster takes the yellow eye badge; back from the player returns to its detail page |
| Filter sheet | Opaque black panel from the sheet's top to the bottom of the screen, options and buttons above the nav pill, opening noticeably quicker |
| Discover | Grid is ranked and mixed; `discover reload` pages itself as the grid nears its end |
| Banner | Swiping the hero strip follows the finger and lands on the next slide; the backdrop behind it dissolves instead of cutting |
| Unreleased | `avengers` lists Endgame and Infinity War but not *Avengers: Doomsday*; `doomsday` returns only released titles; the hero and shelves carry no future release |
| Continue Watching | Play 14 s of *Spider-Man: Brand New Day*, back out, and the Home row appears with its poster and "2 h 24 min left" (`continue watching: 1 of 1 entries`) |
| Relaunch | Cold relaunch, background + reopen and a portrait/landscape round trip all render text and artwork correctly |
| Alignment | Discover's title sits on the same baseline as Home's and Settings'; the 46 px search and filter circles line up; Play/Save/Watch Now are all 48 px tall |
| About | *The Mentalist* About tab reads `Released 23 Sep 2008` instead of repeating `2008 · 8.4` |
| Grid packing | Scrolling Discover across several page boundaries (`17`, `20`, `19`, `13` title pages) shows a full two-column grid with no repeating blank cell |
| Quality floor | Discover page 1 (18 titles) and Home shelves all show ratings of 7.0 or higher; a `jujutsu` search returns zero anime titles |
| Region | Home shelves show US/UK-popular titles (`Doctor Who`, `Project Hail Mary`); Discover default shows `Project Hail Mary`, `Phineas and Ferb` |
| Region first | The hero leads with `Spider-Man: Brand New Day` (8.5) and the shelves with `Project Hail Mary` / `Rings of Power` / `Doctor Who`, all US-market titles, all ≥ 7 |
| Full page | Discover page 1 comes back with 20 titles from an 80-title US+UK pool (`discover page 1: 20 titles, 279 pages`) after the mature filter keeps 37 of 80 |
| No repeats | Scrolling Discover through pages 2–6 (`16`, `7`, `11`, `13`, `12` new titles after de-duplication) shows no card twice and no blank cell |
| Rejected request | No `TMDb returned HTTP 400` in the log after the duplicate `vote_count.gte` was removed |

### Known gaps

- The mature filter reads IMDb's parents guide, which is user-contributed and sometimes unrated; an
  unrated title is kept, because blocking every unknown would empty the catalogue.
- The relaunch corruption was not reproduced on the emulator, so the full-repaint nudge is a
  mitigation: it fixes the *symptom* path (a frame left over from a stale surface) rather than a
  confirmed root cause in the renderer.
- The Quality ladder can only be checked against what the source declares: this test stream carries just
  `video=720,480`, so 1080p and 1440p are listed when a source has them but were not seen on this one.
- The filter sheet's spring speed and the backdrop dissolve were checked by eye, not measured frame by
  frame (the emulator's software GL makes timing unrepresentative anyway).
- Some catalogue titles fail to resolve (`Could not reach the engine: HTTP 400 Bad Request`) — a
  provider-side miss for that title, shown as a retryable player error.
- The detail screen has About and Episodes tabs only: TMDb would need a credits request for a Cast
  tab and a recommendations request for Similar, and neither is wired yet.

## Phase 7 — audit and cleanup pass

A whole-project audit (dead references checked, not assumed) drove thirteen batches. Every batch keeps
the product behaviour identical: same recommendation rules, same Discover result sets, same JNI
signatures and event codes, same layout and copy.

### Decisions

- **D72 — `Engine`/`EngineState` and their watch channel are gone.** The only caller discarded the
  returned receiver, so the engine handle was a detached task nothing could observe. `start` now
  spawns the supervisor directly.
- **D73 — `preferences::engine_status` was a second writer of a value `engine::set_status` already
  owns**; with zero callers it is deleted rather than redirected.
- **D74 — The three debounced JSON stores became one `storage::list::Store<T>`.** `watch_later`,
  `watched` and `progress` are thin newtypes over it and keep their public methods, so call sites are
  unchanged. The generic store loads through `serde_json::Value` because deriving `Deserialize` on a
  generic `File<T>` demands `T: Default` and the derive is imperfect (E0277).
- **D75 — Every temp file is unique.** `storage::temp_path` appends the pid and an atomic counter; both
  `write_json_atomic` and the image cache use it, so a crash mid-write can no longer leave two writers
  sharing `*.tmp`.
- **D76 — The caches are bounded.** `storage::prune_dir(dir, keep)` keeps the newest 600 files in the
  TMDb and image caches and runs from both constructors. Nothing evicted before this; the image cache
  on the test device had grown past 300 files in a day.
- **D77 — One overlap gate per image URL.** `Loader` holds `Mutex<HashMap<String, Arc<Semaphore>>>` and
  releases the gate when the last waiter leaves, so a cold start decodes each poster once instead of
  once per shelf that wants it. `home::permits()` and its `POSTER_CONCURRENCY` semaphore are deleted:
  the loader's own gate already limits the work.
- **D78 — The US and UK pools are filtered in one pass.** `mature::filter_pair` takes one mask per pool
  and logs both counts; the two IMDb round trips that `filter` used to make serially became one
  concurrent pair. `filter` stays for single-pool callers.
- **D79 — Insets are pushed, not polled.** `nativeSetInsets` calls `engine::push_insets()` directly and
  the permanent 300 ms polling thread is deleted. Nothing polls the UI thread ever again; the log line
  dropped to debug because it now fires per inset change.
- **D80 — JNI calls share one attach path.** `player/bridge::with_bridge` attaches, calls, logs and
  clears a pending exception in one place; the closure returns `Result<()>` so no JNI value's lifetime
  can escape the attachment.
- **D81 — Poster patching shares one helper.** `cards::edit_cards` and `cards::sync_watched` replace
  the three hand-rolled "patch the visible card for this id" loops in Home, Discover and Continue
  Watching.
- **D82 — The settings picker and the three player menus share `PickerRow`.** Sizes, insets, font,
  selected tint, pressed tint and background animation are properties, so each screen keeps exactly the
  look it had; the four copies of the row markup are gone.
- **D83 — `parental::remember` writes only when a level actually changed.** The in-memory map was
  already a cache; the write was happening on every lookup.
- **D84 — Discover sends one `vote_count.gte`.** The 300-vote push for "Top rated" is deleted and the
  remaining floor reads `home::MIN_VOTES` (150), so every sort — including Top rated — keeps exactly
  the result set it had. `home::TOP_RATED_VOTES` stays private to `home`.
- **D85 — The audio and caption menus are one list.** `storage::settings::languages(first)` builds
  "empty code, then every language" once; `audio_options()` and `caption_options()` differ only in
  their leading label.
- **D86 — The dead UI surface is gone:** `DetailData.blur` (which cost a full-size poster decode per
  detail open), `PlayerPage.duration` (written every tick, never read), `row.slint`'s `see-all` branch
  and `Theme.destructive`.
- **D87 — Dead-but-documented left in place.** `ProviderRef{id, name}` and `StreamSource.provider` are
  read by nothing but mirror the engine's JSON, so they stay and produce the only two `dead_code`
  warnings. `player::language_name` also stays separate from `settings::LANGUAGES`: it resolves
  three-letter ISO codes from the stream (`eng`, `fra`, `zho`) that the menu deliberately does not list,
  because adding them would put duplicate rows in the picker.

### Recorded measurements (emulator DutchReaderTest, x86_64)

| Check | Result |
|---|---|
| `./gradlew :app:assembleDebug -PrustAbis=x86_64` | BUILD SUCCESSFUL (42 tasks) |
| `cargo ndk -t x86_64 test --lib` on device | 18 passed, 0 failed (`--test-threads=1`) |
| Cache pruning at cold start | `pruned 14 cache files from …/cache/tmdb`, `pruned 305 cache files from …/cache/images` |
| Mature filter, one pass per pair | `kept 37 of 80 US and 37 of 80 UK titles in 835 ms` (Discover's 80-title pool); `kept 3 of 20 …` and `kept 13 of 20 …` for the Home shelves |
| Discover payload after the vote-floor change | `discover page 1: 20 titles, 279 pages, has_more true` — same 20 titles, same page count |

No before/after speedup is claimed: the mature-filter figure above was captured once, after the change,
and the emulator's software GL makes timing unrepresentative.

### Verified on the emulator

| Check | Result |
|---|---|
| Home | Hero, dot strip, Continue Watching shelf with its poster, nav pill — unchanged |
| Settings | Mature/Autoplay switches, Languages rows (`English` / `Off`), engine row `Ready · 12 providers` |
| Audio picker | Sheet slides up through `PickerRow`: `Auto`, `English` selected in accent, `Italian`, `Spanish`, `French`, `German`; `Close` above the nav pill |
| Discover | Two-column ranked grid with posters, star ratings and Movie/Show chips |
| Detail | Backdrop header, back/save circles, title, PG-13 chip, overview, Play/Save, About tab — the blur strip removal changed nothing visible |
| Player | Stream plays; controls show `English (en)` / `Subtitles` / `Quality`; the Quality sheet lists `Auto` (selected), `720p`, `480p` in `PickerRow` |
| Logs | No panic, no `AndroidRuntime` error, no `TMDb returned HTTP 400` during the run |

### Not verified

- The player's **Subtitles** and **Audio language** sheets were rebuilt on the same `PickerRow` as
  Quality, and Quality was exercised on device; the other two were not opened in this pass.
- Battery wakeups were not measured with `dumpsys batterystats`: the 300 ms polling thread is gone
  from the source, but the wakeup count was not captured before the change, so no number is reported.
- The single-flight image gate is proven by construction (`inflight` map) and by a clean cold start;
  the fetch counter that would show "one network fetch per poster instead of two" was not instrumented.

## Phase 8 — the movie-loading profile

The first thing a user sees is Home's shelves and Discover's grid, so that is what was profiled: app start
to "grid has titles", by timestamping the existing log lines on the emulator. The answer was not what the
code suggested. Catalog *fetches* were never the problem; **the mature filter was 80 % of the wait**, and
the catalog cache was doing the same work three times.

| Stage (cold install, app data cleared) | Before | After |
|---|---|---|
| App paths logged → `discover page 1: 20 titles` | **6.04 s** | **1.98 s / 2.77 s** (two runs) |
| Home TV shelf, 20 titles: `mature filter: … in` | 3.11 s | 0.93–1.21 s |
| Home movie shelf, 20 titles | 2.90 s | 0.93–1.33 s |
| Discover's 80-title pool | 4.99 s | 1.31–2.34 s cold, **34 ms** warm |
| `am start -W` TotalTime, cold | 2034 ms | 505–880 ms |
| Warm launch → first grid page (warm target, same device) | 1.11 s | **0.13 s** |

Caveats, stated because they matter. The original-build figures come from the **first launch on a freshly
booted emulator**, so they also paid cold DNS/TLS/OS-cache costs that later runs did not: the cold-start
comparison is an upper bound on the improvement, not a clean A/B. The warm row's 1.11 s is not the original
build either — it is the intermediate build with D88–D92 but before D93, which is the only code difference
between those two numbers, so *that* pair is a clean comparison of the last change. The per-stage mature
filter numbers are what the work was aimed at: a page of twenty went from ~2.9–3.1 s to ~0.9–1.2 s cold and
**22–35 ms** warm.

### Decisions

- **D88 — Catalog cache I/O is async.** `tmdb::cache` uses `tokio::fs` (`read_to_string`, `metadata`, `write`,
  `rename`, `remove_file`) instead of `std::fs`. Every catalog request previously did a synchronous file read
  and a sync rename-then-write on one of two runtime worker threads.
- **D89 — Four runtime workers, not two.** Catalog, image-decode and mature-filter tasks shared a 2-thread
  pool, so one slow filter starved the poster decodes. `worker_threads(4)` in `app.rs`.
- **D90 — One catalog body per key per session, and one fetch per key.** `tmdb::client` keeps up to 96 bodies
  in memory (dropped wholesale past that, which costs file reads and never requests), remembers disk hits,
  and gates each cache key so callers that race share one round trip. Home's hero, both Home shelves and
  Discover ask for the same four regional lists at startup: that used to be three fetches of each.
- **D91 — One continuous `external_ids` pool, 24 wide.** `mature::CONCURRENCY` 16 → 24 so a page of twenty is
  one wave, and `keep` no longer waits for a whole chunk to drain: a slow lookup does not hold finished slots
  idle.
- **D92 — The IMDb parental batches run together.** `parental::lookup` spawns every 24-id batch on a
  `JoinSet` instead of awaiting them in series; an 80-title pool used to pay four request latencies one after
  another.
- **D93 — An empty parental answer is remembered for three days.** `parental::File` gains an additive
  `unrated` map (`{id: asked_unix}`), and `mature::keep` asks only about ids that are neither rated nor
  recently answered. Titles IMDb has no guide for were re-queried on **every** launch; that single round trip
  was the last ~0.8–1.0 s before Discover's first page. The TTL is short on purpose: a guide published later
  is picked up within three days, and until then the title is kept — which is exactly how an unanswered title
  was already treated. A version-1 `parental.json` still loads (`#[serde(default)]`).
- **D94 — The hero backdrop's blur runs on the worker, not the UI thread.** `Decoded::blurred` downscales and
  box-filters a 1080px buffer; it was computed inside an `upgrade_in_event_loop` closure.
- **D95 — The image memory cache is a real LRU.** A hit touches recency, an insert goes to the back, and only
  the oldest entry is dropped (it used to clear the whole cache when full, then keep insertion order).
  `MEMORY_ENTRIES` 48 → 64.
- **D96 — The HTTP client pools connections.** `pool_max_idle_per_host(32)`, `pool_idle_timeout(90 s)`,
  `tcp_keepalive(60 s)`, and the `http2` feature is enabled. A cold start makes dozens of requests to two
  hosts within a second.
- **D97 — A body in memory keeps the age of its file.** D90 first stamped every remembered body with the
  moment it was read, so the offline fallback — a body that may be months old — looked fresh for a whole
  TTL and the next ask was answered from memory instead of retrying TMDb. `DiskCache::read_any` and
  `read_fresh` now return `(body, age)` from the file's timestamp, and `Client::remember` takes that age and
  stores `Instant::now() - age`; an age the monotonic clock cannot express is not kept at all. A
  disk-fresh body therefore stops being fresh when its file does, and a stale one never blocks a retry.
- **D98 — Enter in the search field drops the keyboard.** `accepted` on the Discover `TextInput` now calls
  `clear-focus()` before `search-submitted`. Enter means "search": the results are the answer, so leaving
  the soft keyboard covering half of them is just something to dismiss by hand. Slint clears focus with
  the IME, so the keyboard goes down without touching the query.

- **D99 — The search hint is tied to focus, not to the query.** The Discover placeholder was drawn from
  `root.query == ""`, and the first key of a word reaches the scene before the bound property does, so the
  hint painted over the first letter for a frame — the flash that came and went. It is now
  `search-input.text == "" && !search-input.has-focus`: a focused field never shows it, and the text the
  widget itself holds is checked, not a copy that lags behind the IME.
- **D100 — The engine answers when the sources stop growing.** `resolveExternal` used to `await Promise.all`
  over ten adapters, so one slow backend held every already-probed source for its full 18 s timeout. The
  collection is now a mutable set that `build()` reads at any time, probes start as each adapter answers,
  and the response goes out once nothing new has arrived for 2.5 s (hard cap 9 s). The 2.5 s is there so a
  backend that answered a second ago has its probes (an HLS source counts only once its playlist answered)
  in the answer; an answer with zero sources while the scrape is still running is never sent — that is the
  case where waiting is strictly better, so it falls through to the complete scrape. A partial answer is
  marked `complete: false` and carries a `pending` promise for the full scrape; the gate does not cache the
  partial body (a pinned partial list would hide the 1080p files for ten minutes) and instead stores the
  complete merge when it lands, so the next open is a hit. `aggregate()` is also single-flight per route:
  the detail-screen prefetch and the Watch tap used to start two fan-outs and wait for the slower one.
  `build()` copies sources instead of deleting `subtitles`/`reliability` through them, so the second build
  still sees the same list.
- **D101 — Ranking asks the device which codecs it has.** Kotlin reports `MediaCodecList` as
  `{"video":[...],"audio":[...]}` (`codecSupport()`), Rust caches it once (`device_codecs()`), and
  `rank_sources` puts video-decodable and audio-decodable sources ahead of height. This is the Interstellar
  case on the emulator: all five sources were 1080p HEVC 10-bit, so every one of them failed
  `NO_EXCEEDS_CAPABILITIES` and the first choice spent the whole first-frame guard before falling back. An
  empty or unknown list keeps the old order exactly.
- **D102 — The Audio menu lists what can be heard.** Each audio track now carries `decodable` from the same
  decoder list, only decodable tracks are menu rows (`Session::audio_menu` maps a row back to the player's
  track index), and the preferred-language pick is chosen from that menu. A source whose sound the device
  cannot decode is retried only when *no* track is decodable (the old silent-playback path), not merely
  because nothing is selected. At READY with nothing selected, Kotlin picks the first decodable track
  itself so silence is not shown while waiting for the retry.
- **D103 — Every source is a Quality step.** `Session.qualities: Vec<u32>` became `quality_steps:
  Vec<QualityStep>`, one per ranked source (`rank` = position in the fallback order) plus any rendition the
  playing stream offers (`rank: None`). Picking a step whose `rank` differs from the playing one switches to
  that source first and then caps, so the second 1080p provider is a real menu row, labelled `1080p · host`
  only when two steps share a height.
- **D104 — The hero warms the engine, and a show's hero opens its detail.** `on_hero_changed` prefetches
  the visible title (movie id, or season 1 episode 1 for a show) instead of waiting for the detail screen,
  and `on_home_hero_watch` opens the detail screen for `MediaKind::Tv` — it used to call `open_movie` with a
  show id, which asked the engine for a movie that does not exist.

### Verified

| Check | Result |
|---|---|
| `cargo ndk -t x86_64-linux-android build` | Finished, 2 pre-existing dead-code warnings only |
| `cargo ndk -t x86_64 test --lib -- --test-threads=1` on the emulator | **40 passed, 0 failed** |
| `./gradlew :app:assembleDebug -PrustAbis=x86_64` | BUILD SUCCESSFUL in 5m 4s, EXIT=0 |
| Cold install → Home + Discover | Same titles as before: `kept 3 of 20`, `kept 11 of 20`, `kept 35 of 80`, `discover page 1: 20 titles, 279 pages` |
| Caches after a cold browse | 27 posters in `cache/images`, 91 bodies in `cache/tmdb` |
| Logs | No `AndroidRuntime`, no panic, no `TMDb returned HTTP 4xx/5xx` on either run |

### Verified — loading (D100, D104), search hint (D99), audio (D101, D102), quality (D103)

| Check | Result |
|---|---|
| `cargo ndk -t x86_64-linux-android build` | Finished in 27.7 s, the 2 pre-existing dead-code warnings only |
| `./gradlew :app:assembleDebug -PrustAbis=x86_64` | BUILD SUCCESSFUL, APK installed on `emulator-5554` |
| Engine fan-out, desktop harness on the same adapters | Inception partial **3.7 s** / full 8.4 s · Interstellar **3.6 s** / 8.2 s · The Dark Knight **4.1 s** / 8.4 s · Project Hail Mary **2.6 s** / 11.4 s. Full answers carried 3–7 sources where the early one had 1; the partial body is not cached, the complete merge is. |
| Cached open on the emulator | Interstellar from Continue Watching: `resolved=11 ms prepare=514 ms` against 6.7–19.1 s for the same titles before (the hero prefetch of D104 had filled the cache). |
| Cold open on the emulator | Rings of Power S1E2 `resolved=12615 ms frame=15820 ms`. The emulator's adapter network is far slower than the desktop's, so the empty-partial guard waited for the full scrape; no speedup was measured for this title on this network. |
| Search hint | Typing `dune`: field shows the text, no hint. Empty + focused: caret only. Empty + Enter (unfocused): "Search movies and shows" is back. Three screenshots. |
| TV hero | Watch Now on two different TV heroes opened the show's detail screen (Family Guy, Shetland), not a movie. |
| Audio | `audio tracks: en/E-AC-3!, hi/E-AC-3! selected=0 preferred=en` — the `!` marks the emulator's missing E-AC-3 decoder; the AAC source then logs `ready: playing audio=en/AAC` and `selecting audio track 0 for preference en`. |
| Device codecs | `device decoders: video=av1,avc,hevc,vp9 audio=aac,flac,mp3,opus,vorbis` — AAC is decodable on the emulator, E-AC-3/AC-3 are not, which is what the `!` rows follow from. |

**Menus, verified on screen this round:** the touch coordinate space is the portrait base (1080×2400) while
the app renders landscape (rotation 1), so the buttons are reached with rotated coordinates. With that,
both menus opened and were captured:
- **Quality menu** (Toy Story 5): `Auto`, then `1080p · video-downloads.googleusercontent.com`,
  `1080p · cee4a5cf74935f8a680f710564b4282f.r2.cloudflarestorage.com`,
  `1080p · video-downloads.googleusercontent.com`, `1080p · pixeldrain.dev` — repeated heights carry the
  `· host` suffix (D103).
- **Audio menu**: opened and a track was picked — logcat records `audio: Eng` /
  `audio selected index=1 language=en` (D102). The Audio rows list only decodable tracks on titles that
  have one; titles whose sources are E-AC-3-only fall back to listing every track (the emulator has no
  E-AC-3 decoder), which is the documented fallback, not a silent-play regression.

No frame-time improvement was measured for a cold scrape on the emulator; the measured speeds are the cached
open and the engine's own fan-out.

### Not verified / still open

- The blur relocation (D94) was checked visually afterwards, on a windowed emulator: the app-wide blurred
  backdrop is present and the Home composition is intact (`hero-blur.png`). There is no *pixel diff*
  against the pre-move build, because no screenshot of it was ever taken (that run was headless): the
  evidence is "the blurred layer renders and is blurred", not "byte-identical to before".
- Measured on that screenshot: adjacent-pixel difference is **0.25** across the blurred backdrop strip
  behind the header, against **3.02** on the sharp hero artwork and **6.39** on a sharp poster — so the layer
  really is blurred, not sharp artwork under the scrim.
- Sampling happened once per build, not as a repeated benchmark; the emulator's software GL and shared host
  CPU make absolute numbers noisy (cold runs varied 1.98–2.77 s).
- `mature::keep` still resolves `external_ids` per title rather than per list; TMDb has no bulk endpoint for
  it, so the only lever left there is caching (done) and concurrency (done).
- Poster decoding itself was not profiled: the emulator's software decode is not representative of a phone
  GPU, and no frame timing was captured. The image changes (D95) are cache-behaviour fixes, not decode work.

## Release 1.0.0 — review pass, fixes, signed APK

The first shipping build. This pass was a bug hunt over the whole app plus a few
loading-time wins that fell out of it; nothing was rewritten.

### Decisions

- **D105 — an empty resolve is retried once, and only once.** `StreamProvider::get`
  turns an empty source list into `ProviderError::Empty`, so the old retry check
  (`Ok(media) if media.sources.is_empty()`) could never fire: every \"no sources\"
  answer went straight to the error page. The check now accounts for `Empty` too.
  A second retry was tried and removed: each attempt is a full engine scrape, so
  two retries turned a definite empty answer into a 24 s wait. One retry after
  600 ms still catches a transient blip without doubling the failure time.
- **D106 — the latency probe authenticates.** Source URLs are the engine's
  loopback proxy, which sits behind the `X-Swift-Token` gate. The ranking probe
  sent no token, got `403`, recorded no latency and silently kept the old order.
  It now adds the token for loopback URLs (only those), and the probe timeout is
  450 ms. Single-source lists skip probing entirely.
- **D107 — a detail response never paints onto another title.** `open` captures
  its epoch and both the detail and the season/episode-still callbacks check it
  before writing. Backdrop loads also check the id. Previously a slow response
  for a closed or superseded title could replace the page the user was reading.
- **D108 — episodes resume.** The detail page's Watch button and episode rows
  always started at 0:00; only Continue Watching resumed. The tapped episode now
  looks up its own progress entry (same show *and* same season/episode) and
  resumes at the saved position.
- **D109 — the detail screen warms the engine immediately.** The prefetch used to
  wait for the TMDb detail response, which serialised the slow engine scrape
  behind a TMDb round trip. It now starts on tap, in parallel with the detail
  request.
- **D110 — a successful Home load clears the offline banner.** `Retry` repopulated
  the shelves but left \"You're offline\" on screen until the next launch;
  `publish` now clears it.
- **D111 — search is search, not a recommendation row.** The Discover text query
  ran through `recommend::rank_with`, so the 7.0 rating floor, the anime ban, the
  watched filter and the genre cap applied to what the user typed. "The Flash"
  (7.7 TV / 6.6 film) and "Snow Bride" (6.3) were simply deleted from their own
  results. The query path now keeps TMDb relevance order and applies only the
  kind/year/duplicate filters. A trailing year is split off and used as a year
  filter: `snow bride 2013` searches `snow bride` for 2013.
- **D112 — the mature filter starts at Moderate, not Mild.** IMDb files The Flash
  (both the 2014 show and the 2023 film) as *Mild*, so a `severity >= MILD`
  block hid the title the user had just searched for. `parental::blocks` now
  blocks from `MODERATE`, which still hides the titles the filter exists for but
  stops swallowing ordinary network TV. This knowingly overrides the earlier
  "mild or higher" choice; it is a one-line change to put back.
- **D113 — an undecodable audio track no longer kills the source.** An E-AC-3
  episode (`Rings of Power` S1E1, `ERROR_CODE_DECODER_INIT_FAILED`) made ExoPlayer
  fail the whole source, and the app walked through every remaining source and
  closed the player. The bridge now recognises an audio decoder-init failure,
  disables the audio renderer and re-prepares **the same source**, so the episode
  plays silently instead of failing. `setEnableDecoderFallback(true)` is on, the
  audio rescue only tries mimes the device reported as decodable, and the audio
  menu is emptied rather than keeping the previous source's tracks.
- **D114 — running out of sources keeps the player open.** Total exhaustion used
  to `close()` the player: the user was thrown back to the detail page with no
  explanation. It now stays on the player's error page, "This title isn't
  available right now.", with a Back pill.
- **D115 — TV episodes were resolved with the episode name as the show name.**
  The vendored OMSS framework's `validateTVEpisode` returned
  `title: episodeData.name`, and `getMediaObject('tv', …)` hands that to every
  provider, which searches by `media.title`. So GoT S1E1 asked fourteen
  providers for a show called "Winter Is Coming" and every one returned
  nothing — no TV episode in the app could resolve, while films worked. Fixed by
  a build patch (`engine/patches/framework-tv-title.mjs`) that returns the
  show's name and first air date; the build fails loudly if the anchor moves.
- **D116 — VixSrc was returning 403 on every playlist, and is now an adapter.**
  The vendored `vixsrc.js` scraped the first `url:` in the embed page (the
  `?cf=1` mirror) and rebuilt it with `h=1`, which the endpoint rejects; the
  token it used was the Cloudflare beacon's. It now reads
  `window.masterPlaylist` and sends `token`/`expires`/`asn` with the embed page
  as Referer. With that fixed it resolves a film or an episode in ~0.5 s and
  returns an HLS master with every rendition and its audio/subtitle renditions,
  so it was added to `engine/resolvers/index.cjs`.

### Release build

- `versionName` is **1.0.0**.
- Release signing: a generated RSA-2048 key at `android/swift-release.jks`,
  described by `android/keystore.properties`. Both are gitignored; `assembleRelease`
  falls back to an unsigned APK if the properties file is absent.
- Artifact (as built in the ranking pass, see the section below):
  `Releases/Swift-1.0.0.apk` — **172 872 516 bytes**, signed, v1.0.0,
  `minSdk 26`, `targetSdk 36`, containing `arm64-v8a` and `x86_64`.

### Verified this round

| Check | Result |
|---|---|
| `cargo ndk -t x86_64 build --release` | Finished in 2 m 20 s, only the two pre-existing dead-code warnings |
| `./gradlew :app:assembleRelease -PrustAbis=arm64-v8a,x86_64` | BUILD SUCCESSFUL in 2 m 47 s (Rust and engine bundle reused from the debug pass) |
| `apksigner verify --print-certs` | Signed, `CN=Swift, OU=Mobile, O=Swift, C=US` |
| `aapt2 dump badging` | `cc.swift`, versionCode 1, versionName 1.0.0 |
| APK ABIs | `arm64-v8a` and `x86_64`, each with `libnode.so`, `libc++_shared.so`, `libswift.so`, `libswift_engine_host.so` |
| Emulator launch (release-built Rust, debug packaging) | Engine ready in 1.2 s, Home and Discover painted, no panic and no `rustls-platform-verifier` abort |
| Search `the flash` | 15 results on page 1 including *The Flash* (TV, 7.7) and *The Flash* (film, 6.6) |
| Search `snow bride 2013` | One result: *Snow Bride* (film, 6.3) |
| Search `dance moms a new era` | One result; detail page prefetched `tv:258866:1:1` with 1 source in 15 ms |
| Dance Moms S1E1 playback | 720p HLS H.264/AAC, `renderedFirstFrame` at 1.67 s, `startup … frame=1782ms`, audio advancing |
| Rings of Power S1E1 playback | 720p HLS, `renderedFirstFrame` at 1.69 s, `frame=2155ms`, audio tracks `it/AAC,en/AAC` with **English selected**, no decoder error and no player close |
| Shetland S1E1 (Continue Watching) | Resumed, H.264/AAC, `frame=5311ms` |
| Engine TV routes | `tv/1399/seasons/1/episodes/1` 2 sources (VixSrc 720p HLS); `tv/258866/…` and `tv/1396/…` 1 each; `movies/550` 2 (VixSrc 720p HLS + StreamFlix) |
| APK SHA-256 | `12e6e843db4aec087c4df20fbf24fff08b94ff7cfb6197d33341178eda4f7ce1` |

### Not verified / limitations

- The silent-audio fallback (D113) was **not** exercised: after the VixSrc fix
  every title tested carries AAC, so no source reached the decoder-init failure
  path. The code compiles and the branch is guarded by the reported mime, but no
  E-AC-3-only session was run.
- The in-player failure page (D114) was likewise not reached, for the same
  reason: no tested title ran out of sources.
- Playback was verified on the x86_64 emulator (software GL) only; the arm64
  build was compiled and signed but not played on a physical device.
- The TV provider landscape is third-party and volatile. VixSrc is the only
  backend that returned a real episode file for all three problem shows today;
  CastleTV still serves storyboards for TV, VidLink's CDN did not answer from
  this network, and 4KHDHub's TV files are Google downloads that ignore Range
  and are therefore rejected. A show VixSrc does not carry can still resolve to
  "not available right now".
- The 172 MB figure is a universal APK (both ABIs). An `arm64-v8a`-only split is
  roughly half the size; shipping that as the store artifact is a Play/App Bundle
  concern, not a code change.
- The release APK was verified structurally (signature, version, ABIs, bundle
  contents) but not installed and launched: it is signed with the release key,
  and replacing the debug install would have wiped the emulator's app data and
  Continue Watching state. The debug build of the same sources was launched and
  exercised for every fix above.
- Frame rate, memory and start time were measured on the software-GL emulator,
  not on a physical arm64 device.

## Ranking pass — quality, popularity and trending; search Enter; deep bug hunt

The recommendation rows were ordered by a formula that barely moved for rating: a
title 0.6 stars better could lose to a title with more attention. This pass makes
a better-rated title win, adds a real trending signal, and fixes the search field's
Enter behaviour. Then it audited the rest of the app; the defects it found are
D120–D123.

### Decisions

- **D117 — rating leads the ranker, and there is a trending feed.** The Balanced
  preset is now **quality 0.52 / attention 0.40 / freshness 0.08** (was 0.50 /
  0.34 / 0.16); Popular now is **0.45 / 0.50 / 0.05**. The attention term is a log
  of popularity plus a vote-count credibility factor, so a 9.1 from 12 votes no
  longer outscores an 8.4 from 30 000. A new feed, TMDb `trending/{movie|tv}/week`,
  joins the US/GB popular and US/GB top-rated pools on Home and on Discover's
  unfiltered first page, carrying `TRENDING_BONUS = 0.03` (about half a rating
  point) and merged by `recommend::rank_feeds(Vec<(Vec<Title>, f32)>, …)`. The
  first market keeps `HOME_MARKET_BONUS = 0.02`. Trending is page 1 only: asking
  for it again for page 5 would duplicate what page 1 already showed.
- **D118 — Enter in the search field is handled in Rust, and the keyboard is
  actually hidden.** D98 assumed `TextInput.clear-focus()` closes the IME; on
  Android it does not, and the IME's commit also appended a space to the query.
  The field now reports `accepted` through a new `discover-submitted` callback;
  Rust strips control characters, `trim()`s, writes the cleaned text back into the
  field, calls `keyboard::hide()` and reloads immediately. `keyboard::hide()` is
  the first Rust→Activity call: `MainActivity.hideKeyboard()` posts to the decor
  view and calls `InputMethodManager.hideSoftInputFromWindow`. The debounce is
  skipped on purpose — Enter is an explicit request, not a keystroke.
- **D119 — the search field never paints a selection.** `selection-background-color`
  and `selection-foreground-color` are transparent on the Discover `TextInput`, so
  the IME re-selecting the word it is composing no longer reads as the field
  highlighting the characters being deleted. The caret is unaffected.
- **D120 — a season that is no longer on screen cannot replace the one that is.**
  `detail::load_season` checked the title epoch but not the season: tapping Season
  2 and then Season 3 quickly let whichever request finished last win, so the chip
  said 3 while the rows (and `STATE.episodes`, which Watch reads) were Season 2's.
  Both the episode rows and the per-episode stills now check that the requested
  season is still selected before writing.
- **D121 — `selected: -1` is not a preferred audio pick.** `apply_audio` mapped
  the bridge's "nothing selected" (`-1`) to track 0 with `.max(0)`, so a file whose
  only decodable track was not track 0 could be judged "already preferred" and the
  wanted track was never forced. The check now treats `-1` as no selection.
- **D122 — Continue Watching patched posters by id alone.** TMDb ids are unique
  per kind, and the row mixes films and shows: a film and a show sharing an id had
  one card's artwork painted onto the other. The patch now carries the kind, like
  Home's and Discover's already did.
- **D123 — the playback ticker stops when the app is backgrounded.** Pausing left
  the 250 ms ticker running, so a backgrounded app kept waking four times a second
  (and re-running the surface layout) until it was killed. `onActivityStop` stops
  it; `onIsPlayingChanged` restarts it when playback resumes.
- Removed `recommend::rank_markets` (dead once Home and Discover moved to
  `rank_feeds`); its two tests now build feeds directly.

### Verified this pass

| Check | Result |
|---|---|
| `cargo ndk -t x86_64 clippy --lib --tests` | exit 0; warnings only (pre-existing style/dead-code items) |
| Unit tests on `emulator-5554` (`--test-threads=1`) | **42 passed, 0 failed** — includes `a_trending_title_wins_a_near_tie`, `the_market_order_decides_who_gets_the_edge`, `a_single_market_pool_still_fills_a_page` |
| `./gradlew :app:assembleDebug -PrustAbis=x86_64` | BUILD SUCCESSFUL, installed on `emulator-5554` |
| Enter in the search field (emulator) | Typed `the` + Enter: keyboard down, query stays `the` (no trailing space), results reload |
| Discover, unfiltered page 1 | `Slow Horses` 8.1, `The Mentalist` 8.4, `Community`, `Spider-Man: Brand New Day` — the trending/top-rated mix replaced the old popularity-only order |
| Home hero | `Iron Man` |
| `./gradlew :app:assembleRelease -PrustAbis=arm64-v8a,x86_64` | BUILD SUCCESSFUL in 2 m 8 s (the run after the last Rust edit, so `cargoNdkBuild` really re-ran) |
| `apksigner verify --print-certs` | signed, `CN=Swift, OU=Mobile, O=Swift, C=US` |
| `aapt2 dump badging` | `cc.swift`, versionName `1.0.0`, `minSdk 26`, `targetSdk 36` |
| Artifact | `Releases/Swift-1.0.0.apk` — **172 872 516 bytes**, SHA-256 `c5a1db4514e7d706e0353e445c27512fc52508ad2a77c99e22fcb7a4bde94787` |

### Not verified / limitations

- The release APK is signed but was not installed over the emulator's debug build
  (that would wipe its app data), and no physical arm64 device was available; the
  same sources were exercised as a debug build.
- The silent-audio fallback (D113) and the in-player failure page (D114) are still
  unexercised: every title tested resolves AAC audio, so neither branch is reached.
- Keyboard hiding was verified through the emulator's IME; a hardware Enter key on
  a physical keyboard sends the same `accepted` event, but that path was not run.
- "0 bugs" is not something a finite review can establish. This pass read every
  source file, fixed the defects listed above, and left the clippy warnings that
  are style-only. The third-party provider landscape remains the largest source of
  runtime failure, and it is outside this repository's control.

## Pass — 2026-11-24: episode numbers, portrait app, launcher icon

- **D124 — an episode row reads "Name (number)".** TMDb episode names repeat
  across a show ("Pilot", "Chapter One") and say nothing about where the row sits
  in the season. `detail::episode_title(number, name)` appends the episode number
  in brackets; a nameless episode falls back to "Episode N". Only the row label
  changes: `STATE.episodes` and the player still carry the bare name, so
  continuation/resume logic is untouched.
- **D125 — the app is portrait-only; the player is still forced landscape.**
  `AndroidManifest.xml` now declares `android:screenOrientation="portrait"` on the
  activity. Every path that used to "hand orientation back to the system" now
  asks for `SCREEN_ORIENTATION_PORTRAIT` explicitly — `setPlayerLandscape(false)`,
  releasing the player's rotate lock in `setOrientationLocked`, and
  `releaseInternal` — because `SCREEN_ORIENTATION_UNSPECIFIED` would re-enable
  sensor rotation. Entering the player still requests `SENSOR_LANDSCAPE`, which
  overrides the manifest for that activity only; `configChanges` means the
  activity (and the engine) survives the rotation.
- **D126 — the launcher icon is the supplied artwork.** Manifest points at
  `@mipmap/ic_launcher` instead of `@android:drawable/sym_def_app_icon`. Legacy
  icons (mdpi…xxxhdpi, 48–192 px) keep the artwork's transparent rounded corners;
  `mipmap-anydpi-v26/ic_launcher.xml` is an adaptive icon whose background layer
  is the artwork at 108 dp, full bleed, with its transparent corners filled from a
  blurred copy of the art so no launcher mask exposes empty pixels. The foreground
  layer is transparent (there is no separate glyph).

### Why the release APK is 168 MB

Measured from `Releases/Swift-1.0.0.apk` (173 240 772 bytes, 181 922 647 bytes of
entries):

| Entry | Bytes | Share |
|---|---|---|
| `lib/x86_64/libnode.so` | 67 253 520 | 37 % |
| `lib/arm64-v8a/libnode.so` | 65 139 832 | 36 % |
| `lib/x86_64/libswift.so` | 17 057 768 | 9 % |
| `lib/arm64-v8a/libswift.so` | 15 854 256 | 9 % |
| `classes.dex` (Media3, Kotlin) | 7 338 672 | 4 % |
| `assets/engine/bundle.js` | 5 357 043 | 3 % |
| `libc++_shared.so` (both ABIs) | 2 611 672 | 1 % |

The Rust + Slint application itself is ~16 MB per ABI (~19 % of the APK). The
other ~77 % is the embedded Node.js runtime the CinePro engine runs on
(`engine/nodejs-mobile`): a full V8 + Node build, ~86 MB per ABI unstripped, of
which ~65–67 MB survives packaging. Nothing is compressed: with
`useLegacyPackaging = false` AGP page-aligns and **stores** `.so` files
uncompressed, so the APK is essentially the sum of its libraries (181.9 MB of
entries vs a 173.2 MB file). A Rust/Slint-only app of this feature set would be
roughly 16 MB per ABI; the engine is what makes it 168 MB.

Ways to shrink it (not done in this pass): per-ABI APK splits or an AAB halve the
duplicated native payload (~100 MB for one ABI); dropping x86_64 from release
removes the emulator copy; and packaging with `useLegacyPackaging = true` would
deflate the libraries — one measured data point: the unstripped x86_64
`libnode.so` deflates from 85.9 MB to 26.0 MB.

### Verified this pass (2026-11-24)

| Check | Result |
|---|---|
| `./gradlew :app:assembleRelease -PrustAbis=arm64-v8a,x86_64` | BUILD SUCCESSFUL; `cargo-ndk` rebuilt `libswift` after the D124 edit. A second run after the test-only module produced the byte-identical APK (same SHA-256) |
| Unit tests on `emulator-5554` (`--test-threads=1`) | **43 passed, 0 failed**, including the new `episode_rows_show_the_number_after_the_name` |
| `aapt2 dump xmltree --file AndroidManifest.xml` | `screenOrientation=1` (portrait), `icon`/`roundIcon` = `@mipmap/ic_launcher` |
| `aapt2 dump badging` | `cc.swift`, versionName `1.0.0`, minSdk 26, targetSdk 36, application icon `res/BW.xml` (the adaptive icon) |
| `aapt2 dump resources` | `mipmap/ic_launcher` = 5 density PNGs + the anydpi adaptive XML; `mipmap/ic_launcher_background` = 5 density PNGs, all packaged |
| Icon pixels | legacy and adaptive PNGs rendered from the supplied 500×500 artwork; both inspected after generation |
| `apksigner verify --print-certs` | signed, `CN=Swift, OU=Mobile, O=Swift, C=US` |
| Artifact | `Releases/Swift-1.0.0.apk` — **173 240 772 bytes**, SHA-256 `054d0c617118bcac4dd47086dee391045091a553a71cbbb2c8cb1d1683b90dcb` |

### Not verified / limitations (this pass)

- Rotation was **not observed live**: this AVD's display refused to turn at all —
  both `adb emu rotate` and `cmd window user-rotation lock 1` left the launcher
  itself at `ROTATION_0`, so there was no control to compare against. What is
  verified is the packaged manifest value (portrait) and the three Kotlin paths
  that now request portrait explicitly; the player's landscape transition was not
  re-run on a device.
- The new episode labels are covered by a unit test on the formatted string; the
  row was not read on a device.
- The launcher icon was not viewed in a launcher. Its resources are confirmed in
  the APK and the generated PNGs were inspected directly.
- The release APK was not installed over the emulator's debug build (that would
  wipe its app data), and no physical arm64 device was available.

---

## Pass — 2026-11-25

### Decisions

- **D127 — closing from Recents ends the engine.** `EngineService.onTaskRemoved`
  deletes `files/engine/running.txt`, stops itself and kills the `:engine`
  process. Node cannot be stopped once started (see the class comment), so ending
  the process is the only way the service stops existing; the deleted config also
  means the next launch starts a fresh session instead of reusing a dead token.
  Nothing changes for the normal background case: a Home press keeps the engine
  warm, only removing the task ends it.
- **D128 — Next keeps working and stops the old episode.** Two separate faults:
  1. `detail::watch` built the player target with a single `next` hop, so the
     first hand-off consumed it and every later episode had `has_next == false`
     and no Next button. `episode_target()` now chains the whole rest of the
     season.
  2. `open_target` started the resolve without touching the current player, so
     the previous episode kept playing under the spinner. It now calls
     `bridge::pause()` as it opens (the next `prepare` releases it), and
     `play_next` persists the finished episode's position first.
- **D129 — one source list per title, every time.** The engine answered as soon
  as the external source set stopped growing (`SOURCE_SETTLE_MS`), with the full
  scrape only warming the cache for the *next* open. That is why the first Watch
  of a title could list 480p/720p with two audio tracks while a second open
  listed 1080p and many more: the 1080p files (and the tracks inside them) came
  from backends still running at answer time. `scrapeAggregate` now awaits
  `external.pending`, so the response is the complete merge (each adapter keeps
  its own 18 s timeout); the result is cached once, so later opens are instant
  and identical. CinePro's 1.5 s grace and background cache warm are unchanged.
- **D130 — the banner is a Flickable, not a swipe gesture.** The old
  `SwipeGestureHandler` only moved after a fast 36 px swipe was recognised and
  then animated two offsets with different durations, which is what made the
  carousel feel stuck and choppy. `ui/components/hero_pager.slint` is a real
  horizontal `Flickable` (finger tracking and momentum for free), a 140 ms
  one-shot settle timer pages to the nearest slide, and the snap itself is a
  16 ms exponential approach on `content-x` (Slint 1.18.1 has no `scroll-to`).
  Outside index changes (the rotation timer) use the same snap, and a new touch
  cancels a snap in progress.
- **D131 — shelves place their cards absolutely.** The horizontal strip no longer
  puts a 14-card `HorizontalLayout` inside the `Flickable`; `x` is a constant per
  card, so nothing is re-laid-out while the strip is dragged. `mouse-drag-pan` is
  off on touch-only shelves. Behaviour and sizes are unchanged.
- **D132 — the playhead follows the finger, one seek on release.** The bar used
  to send a seek on every pointer move, each one restarting a media seek and
  fighting the 4 Hz progress ticks. `PlayerPage` now keeps a local
  `scrub-position` shown while `scrubbing`, with no width/x animation during the
  drag, and calls `seek()` once when the finger lifts. TouchArea has no
  press/release callbacks in 1.18.1, so `changed pressed` drives the drag.
- **D133 — the homepage backdrop dissolves between slides.** The new artwork is
  an always-opaque base layer and the outgoing one sits above it, brought back at
  opacity 1 with a 0 ms duration and then faded to 0 over 700 ms. The old code
  animated its reset from 1 to 0 as well (same `animate opacity`), which is the
  frame-long flash of the previous palette. The scrim gradient is unchanged.

### Verified this pass

| Check | Result |
|---|---|
| `./gradlew :app:assembleDebug -PrustAbis=x86_64` | BUILD SUCCESSFUL (Slint UI + Rust + engine bundle) |
| `./gradlew :app:assembleRelease -PrustAbis=arm64-v8a,x86_64` | BUILD SUCCESSFUL |
| Engine bundle | `assets/engine/bundle.sha256` = `b8da2f56ad46cf6238db295738dd97c4044f33087b6fec361a30823c92f4abfb`; the built bundle contains the new complete-scrape wait |
| App launch on `emulator-5554` | no FATAL / no Slint warnings; `engine ready … with 14 providers` |
| Banner swipe (`input swipe` across the hero) | slide changed through the settle timer (a `prefetched tv:1420:1:1` line follows the index change) |
| Recents dismissal | log line `SwiftEngine: task removed; ending the engine process`, then `Killing … cc.swift:engine … remove task`; `ps` shows no `cc.swift` processes afterwards |
| `apksigner verify --print-certs` | signed, `CN=Swift, OU=Mobile, O=Swift, C=US` |
| Artifact | `Releases/Swift-1.0.0.apk` — 173 240 728 bytes, SHA-256 `4b637eaa348caf4d2bf5372d9c49daa5cf513d718de526714244bdceea904195` |

### Not verified / limitations (this pass)

- Smoothness itself was not measured: no frame timing, and the emulator's swipe
  injection cannot show how a drag feels. The banner and shelf changes are
  structural (native Flickable, absolute card positions); the playhead drag and
  the 700 ms backdrop dissolve were compiled but not exercised by hand.
- The Next button was not tapped on a device, and the 1080p/audio consistency was
  not re-tested against The Odyssey — verifying it needs a live scrape of that
  title; what is proven is that the engine no longer answers before the external
  backends finish.
- The release APK was not installed (that would wipe the emulator's debug data);
  no physical arm64 device was available.

---

## Pass — 2026-11-25 (device checks, compressed release)

### Decisions

- **D134 — the release APK is compressed.** `packaging.jniLibs.useLegacyPackaging`
  is now `true`, so the native libraries are deflated inside the APK and
  extracted once at install (`extractNativeLibs=true` in the manifest). Size:
  **173 240 728 → 67 231 952 bytes (−61 %)**, with every other byte unchanged
  (`classes.dex` 7 338 952 → 2 838 639, `libnode.so` arm64 65 139 832 → 22 192 635,
  `libswift.so` arm64 15 859 280 → 7 850 605). Cost: a slower first install and
  the extracted copies on disk, because the libraries live in the APK twice now
  (compressed inside, extracted outside). Loading is unchanged — verified by
  installing the legacy-packaged debug build over the previous one and watching
  the engine reach `engine ready … with 14 providers`.
- **D135 — the hero snap had the wrong sign and could page twice.** The first
  device drag showed the strip returning to the slide it came from: `content-x`
  is negative while scrolled in, but the snap target was `index * step`. Then a
  second problem appeared: Flickable reports the snap's *own* `content-x` writes
  as a flick, so the settle timer re-read the half-glided offset and could page
  one slide too far (two `hero slide` log lines 200 ms apart from one drag).
  The target is now `-index * step`, and a `snap-writing` flag (set only around
  the snap's own write) separates our glide from a finger. A drag that starts
  while a glide is still running now takes the strip back instead of being
  swallowed by a blanket `snapping` guard.
- **D136 — `hero slide N` is logged on every banner change.** The carousel moves
  on its own every seven seconds and by touch, so the log line with its
  timestamp is what attributes a slide change to a drag in a device test.
- **D137 — the banner is a swipe per slide, nothing follows the finger.** All of
  the paging machinery from D130/D135 (a Flickable content position, a settle
  timer, a snap glide and their hand-offs) is gone: together they produced a
  shiver and could land two banners away. `HeroPager` now keeps only an `index`;
  the strip's offset is `-index * step`, animated once by `animate shift`
  (320 ms, ease-in-out, 0 ms when animations are off in Settings). A swipe is
  simply `index + 1` or `index - 1`, so the same fixed animation plays every
  time, and swiping past an end wraps to the other side (the sweep the old glide
  did on wrap).
  * The swipe is measured by the card's own `TouchArea` (12 px of travel), so a
    tap on the artwork still opens the detail page and the Watch Now pill keeps
    its own tap. A swipe is never also a tap: `clicked` only fires under 16 px
    of travel. Slint's `SwipeGestureHandler` was tried first and swallowed
    quick taps on both, which is why it is not used.
  * The auto-advance is counted by a 1 s ticker with a `quiet` counter, because
    a `Timer` cannot be restarted reliably from inside its own callback. A swipe
    sets `quiet` to seven, so a banner never rotates away right after the user
    chose one.
- **D139 — a title's source list is only answered once both halves are in.**
  `scrapeAggregate` still sent the answer after a 1.5 s `PARTIAL_GRACE_MS` for
  CinePro, composing without its providers when they were slower — which is why
  the same title could come back with a different ladder of qualities from one
  open to the next. It now awaits `cineproTask` as well; both halves are bounded
  on their own (`PROVIDER_TIMEOUT_MS` per provider, `CINEPRO_TIMEOUT_MS` for the
  fan-out, `EXTERNAL_BUDGET_MS` plus the 2.5 s settle for the external adapters),
  the client's own request timeout is 35 s, and the one complete list is what
  gets cached. The `complete`/`pending` hand-off from the external half stays: it
  returns early only to seed the same wait, and `main.js` still awaits it.
- **D140 — one gesture moves the shelf or the page, never both.** Slint's nested
  Flickables each own an axis, so a diagonal swipe panned the poster strip *and*
  scrolled the page. A `RowView` now reports its own panning (`changed
  content-x`, handed back after a quiet 140 ms round counted, not a restarted
  timer) and Home turns its vertical Flickable off while that is set. A vertical
  scroll still reaches the page first, because the page's Flickable takes a
  vertical drag before the shelf sees it.
- The playhead drag needed no further change: on the device it followed the
  finger and produced exactly one `seek to … (61 %)` at release.

### Measured latency of the complete-scrape wait (D129)

Same emulator, same titles, engine process restarted before each run; the value
is the Rust prefetch's own report (`prefetched <key>: N sources in X ms`), i.e.
time from request to the source list the player gets.

| Title | Early answer (previous engine) | Complete scrape (now) |
|---|---|---|
| `tv:46923` S1E1 | 1 source, 9 300 ms | 1 source, 9 704 ms |
| `movie:1726` (Iron Man) | **2 sources**, 9 760 ms | **8 sources**, 15 368 ms |
| `movie:1300968` | 1 source, 5 414 ms | 1 source, 8 302 ms |
| `tv:1420` S1E1 | 1 source, 5 090 ms | 1 source, 8 383 ms |

So a cold scrape is **0.4–5.6 s slower** and the first answer is the complete
one (Iron Man: eight sources instead of two). A normal Watch tap does not pay
this: opening a detail page already prefetches, and the measured tap-to-ranked
path on the device was 0.33 s (cache hit). The detail/hero prefetch starts the
scrape while the user is still reading.

### Verified this pass

| Check | Result |
|---|---|
| Banner swipe (left, then right) | exactly one `hero slide` line per swipe, one banner, in the swipe's direction (D137 build) |
| Banner mid-animation frame | strip between two banners, dot pager mid-move: the fixed 320 ms slide |
| Banner at rest | banner flush at the left padding, matching dot active |
| Banner tap | artwork still opens the detail page, no `hero slide` line |
| Banner, swipe then wait | next rotation is ≥ 7 s away: a swipe pushes the auto-advance out |
| Runtime | no panic or Slint warning in logcat through the swipes |
| Shelf swipe (300 px) | strip panned 1:1 and the page did not move ("Continue Watching" still at the same y) |
| Page scroll over a shelf | page scrolled, the strip stayed on the same cards |
| Diagonal swipe (300 px across, 90 px down) | only the page moved |
| Page after a shelf pan | scrolls again on the next gesture (the hand-back works) |
| Cold movie scrape | `prefetched movie:969681: 8 sources in 12 954 ms` (both halves merged) |
| Playhead drag (2 s, 600→1600 px) | thumb follows the finger, video keeps playing; exactly one `seek to 2085425 ms (61%)` at release, label jumps 20:57 → 34:47 |
| Compressed build installed | `adb install -r` over the previous install, engine `ready with 14 providers`, no `UnsatisfiedLinkError` |
| Manifest | `extractNativeLibs=true`, `screenOrientation=1` (portrait) |
| Release APK | 67 230 012 bytes (was 173 240 728), rebuilt with D137/D139/D140: `Releases/Swift-1.0.0.apk`, signed `CN=Swift, OU=Mobile, O=Swift, C=US` (cert SHA-256 `847edff9…`), SHA-256 `7fc591a738f828dfaff9304349e1cc31ee394296125f7c461dbdf9d07bba8f87`, `arm64-v8a` + `x86_64` |

### Not verified / limitations (this pass)

- Smoothness was judged from still frames during the drags, not from frame
  timings; the emulator cannot show how the motion feels on a phone.
- The slide was checked from still frames (one mid-animation, one at rest), not
  from frame timings, and the emulator cannot show how the 320 ms motion feels
  on a phone.
- The release APK itself was not installed (its signing key differs from the
  debug build, so that needs an uninstall and loses the emulator's app data);
  the compressed-native-library path was proven with the debug APK, which uses
  the same packaging flags.
- The A/B latency table is one run per title on one network; the tail is set by
  whichever adapter is slowest, so absolute numbers move between runs.

- **D141 — the player's top bar follows the window when the activity rotates.**
  The top bar was never padded wrongly: `Theme.safe-top` was. The activity
  survives the player's forced rotation (`configChanges`), and the window does
  not hand its insets to the view again afterwards, so the tokens kept the
  portrait values (48.8 dp) while landscape needs 24 dp. Measured on the
  emulator: the back button's top edge sat at real y 128 px (48.8 dp) instead of
  63 px (24 dp), i.e. about 25 dp too low, with the status bar hidden by
  immersive mode so the space above it was empty. `MainActivity` now overrides
  `onConfigurationChanged`, and 200 ms later (once the new geometry is applied)
  publishes `decorView.rootWindowInsets` and calls `PlayerBridge.relayout()`.
  It publishes the view's own insets, not `currentWindowMetrics`: those describe
  the display, and in landscape this window already sits clear of the cutout, so
  its left inset would be applied a second time (that run put the controls at
  screen x 298 px instead of 170). The listener attached in `onCreate` is not
  called again by the rotation, and `requestApplyInsets()` did not reach it
  either, which is why the read is explicit. `top-bar` is also a flat 40 px
  (`compact ? 44 : 60` before), exactly the round button's box, so the title and
  the button share one centre line instead of the title sitting two pixels off.
- **D142 — the skip glyphs' arrowheads point along the ring, outwards.** The old
  paths put a chevron at the arc's start opening into the ring and a radial stub
  at the far end (`M4 12 L6 12`), so the small arrow read as bent inwards. Each
  glyph is now one arc plus one chevron whose tip sits on the arc's end and
  whose legs open away from the circle: back
  `M12 4.6 A7.6 7.6 0 1 1 4.4 12.2 M14.9 2.2 L11.9 4.7 L14.9 7.2` (gap top
  left, head pointing anticlockwise) and forward
  `M12 4.6 A7.6 7.6 0 1 0 19.6 12.2 M9.1 2.2 L12.1 4.7 L9.1 7.2` (the mirror).
  The two are exact mirror images, so they cannot drift apart in a later edit.
- **D143 — the mature-content row gets the room its second line needs.** The
  settings card is two rows of a fixed 62 px, and the first row carries a title
  plus a description that wraps to two lines: about 61 px of text in a 62 px
  row, so it overflowed its own row and crowded the row below (title ink 30 px
  below the card's top, the next title only 45 px below its own row's top).
  That row is 76 px and the card 138 px — still exactly the two rows, so no dead
  strip appears at the bottom — and both titles now sit the same distance below
  their row's top.
- **D144 — the insets settle before they are published.** Launching the app gave
  correct values, but after leaving the player the normal app had lost its
  status-bar padding: the title and the search button sat under the clock, and
  no page had a `safe-top` until the next launch. The activity re-read the insets
  once, 200 ms after `onConfigurationChanged`, and for the first frames of the
  way out the window still describes the immersive landscape one (status bar
  hidden, top 0), so that zero was the value every page kept. `settleInsets()`
  now re-reads at 0, 150, 400, 900 and 1600 ms and the last value wins. In
  portrait it queries `currentWindowMetrics`, which is fresh on every call and,
  with the window covering the whole display, reports exactly the bars and cutout
  to keep clear. Landscape still uses `rootWindowInsets`, the window's own,
  because `currentWindowMetrics` would inset a window that already sits clear of
  the cutout a second time (D141). `PlayerBridge.relayout()` follows each read,
  so the video surface is recut once the geometry has really settled.

### Verified this pass (cosmetic pass)

| Check | Result |
|---|---|
| Player, landscape, after rotation | back button top edge at real y 63 px (24 dp), left edge 170 px; title `Iron Man` on the button's centre line |
| Player top bar height | button box 105 real px = 40 dp, `top-bar` = `self.box` |
| Skip back glyph | ring with its gap at the top left, chevron tip on the arc's end pointing anticlockwise, no radial stub |
| Skip forward glyph | the mirror: gap top right, tip pointing clockwise |
| Settings, mature-content row | card 360 real px (138 px), row 1 199 px (76), row 2 163 px (62); both titles the same distance below their row's top, nothing crowding the row below |
| Inset tokens after rotation | `safe-area insets: top=24 bottom=24 left=0 right=0` (landscape) instead of the portrait `top=48.76 …` |
| Runtime | no panic, no Slint warning, no `AndroidRuntime` exception through the rotations and playback |
| Release APK | 67 230 068 bytes, `Releases/Swift-1.0.0.apk`, SHA-256 `67fecae1ec01759b16ca608d317c5e8fa1ab923f06d5fe39b6047a1a6cdb596b`, `arm64-v8a` + `x86_64` |

### Not verified / limitations (this pass)

- Only the emulator was used (1080x2400, density 2.625, cutout left in
  landscape). On a phone the cutout sits under a different pixel width and the
  window manager may or may not offset the window; the insets are now read from
  the window itself, which is correct in both cases, but that second case was not
  seen on a device.
- The 200 ms delay before the re-read is a settle margin, not a measured
  requirement: the insets were correct at that point on every run, and nothing
  tests a shorter one.
- The portrait player (orientation pinned in Settings) was not re-checked; only
  `top-bar` changed there, from 60 px to 40 px.
- The release APK was not installed (different signing key from the debug
  build), so the shipped artefact's own behaviour is the debug build's, which
  uses the same sources and packaging flags.

### Verified this pass (safe-area settle)

| Check | Result |
|---|---|
| Cold launch, Home | title and search button clear the status bar (`safe-top` = 48.76 dp, bottom 24 dp) |
| Player, landscape | top bar and back button on the cutout's insets, video surface letterboxed as before |
| Back from the player → detail → Home | both keep the 48.76 dp top inset; content is not pushed right and nothing narrowed |
| Build | `:app:assembleDebug -PrustAbis=x86_64`, BUILD SUCCESSFUL, installed with `adb install -r` |

### Not verified / limitations (safe-area settle)

- The zero-inset state that started this pass could not be reproduced on
  demand on the emulator: the route out of the player (play, Back, Back to
  Home) came out with the padding on both the old and the new build, so the
  fix was checked against the values the new code publishes on that route,
  not against a reproduced failure. The screenshot from the start of the
  pass — title under the clock, search button over the battery icon — is the
  failure this addresses.
- Not tried on the phone again. The emulator's cutout is at the top only, so
  the landscape left-inset behaviour is unchanged from D141 and was not
  re-measured beyond the player looking as it did before.
