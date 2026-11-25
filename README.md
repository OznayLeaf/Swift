# Swift

A Netflix-style movie and TV app for Android, written in Rust with Slint.
Catalog metadata comes from TMDb; stream links come from **CinePro Core running
entirely on the device** inside the app's own Node.js runtime.

## Status

The app builds, installs and launches: the three-tab shell (Home, Discover,
Settings) renders with correct safe areas, the catalog and the player are live,
and CinePro runs in a separate `:engine` process returning real stream sources
for a TMDb id with no Redis, no server and no PC involved.

See `architecture.md` for the full design and `NOTES.md` for decisions,
measurements and known limitations.

## Distribution and licence

Swift is a **personal, sideloaded APK**, not a Play Store app, and there is no
monetization anywhere in it. It embeds CinePro Core, which is licensed under the
**PolyForm Noncommercial License** and is intended for personal use only.
Streaming sources are third-party sites; you are responsible for how you use
this.

Prebuilt APKs are attached to the [GitHub Releases](https://github.com/OznayLeaf/Swift/releases)
page; sideload at your own risk.

## Requirements

- Rust with `aarch64-linux-android` and `x86_64-linux-android` targets
- `cargo-ndk`
- Android SDK with NDK (26.1.10909125 is what this repo pins), build-tools 36.1.0
- JDK 17
- Node.js 20+ (24.x used here)

This machine has no MSVC linker, so `rust-toolchain.toml` pins the GNU host
toolchain; build-script tooling uses MSYS2 gcc.

## Build

Everything below is also wired into Gradle — a normal build produces the Node
runtime, the CinePro bundle and the Rust libraries.

```bash
# one-time: point Gradle at the SDK
echo 'sdk.dir=C\:\\Android-SDK' > android/local.properties

# build (add -PrustAbis=arm64-v8a for a device-only build)
cd android && ./gradlew :app:assembleDebug -PrustAbis=x86_64

adb install -r app/build/outputs/apk/debug/app-debug.apk
adb shell am start -n cc.swift/.MainActivity
adb logcat -s Swift SwiftEngine
```

Useful individual commands:

```bash
node engine/fetch-nodejs-mobile.mjs    # download the pinned Node runtime
(cd engine && npm install && node build.mjs)   # vendor, audit and bundle CinePro
```

The engine build writes `engine/build-report.json` (active/excluded providers
and audit results) and copies the bundle into `android/app/src/main/assets/engine/`.

## Layout

```
src/            Rust: app wiring, engine supervision, TMDb, models
ui/             Slint: theme tokens, components, pages
android/        Gradle project, MainActivity, EngineService, Media3 (later)
engine/         CinePro vendoring, audit, patches and bundle build
engine-host/    Rust cdylib that boots Node in the :engine process
```
