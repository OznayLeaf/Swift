# Swift — engineering notes

Running log for Phase 1 (Skeleton + engine spike). Newest decisions are appended; the
"Decisions" section is kept current.

## Machine / toolchain (measured 2026-11-10)

| Thing | Value |
|---|---|
| Rust | rustc 1.98.1 (msvc default host), stable-x86_64-pc-windows-gnu 1.99.1 installed |
| Host linker | **No MSVC linker installed** — VS 2022 dir is empty, no Build Tools. `cargo install` failed with `link: extra operand` because Git Bash's `/usr/bin/link.exe` shadowed MSVC `link.exe`. |
| Chosen host toolchain | `stable-x86_64-pc-windows-gnu` via `rust-toolchain.toml` (MSYS2 gcc 16.1.0 at `C:/msys64/ucrt64/bin/gcc`) |
| Android targets installed | `aarch64-linux-android`, `x86_64-linux-android` |
| cargo-ndk | 4.1.2 (installed with the gnu toolchain) |
| JDK | OpenJDK 17.0.19 (Microsoft) |
| Node/npm | v24.18.0 / 11.16.0 |
| Android SDK | `C:/Android-SDK` — platforms 34 & 36, build-tools 34.0.0 & 36.1.0, NDK 26.1.10909125 |
| adb | 37.0.0 at `C:/Android-SDK/platform-tools/adb.exe` (not on PATH; use full path) |
| Gradle | not installed standalone — use the Gradle wrapper |
| Emulator AVD | `DutchReaderTest` (pre-existing) |

## Decisions

- **D1:** Project pinned to the GNU host toolchain in `rust-toolchain.toml` — no MSVC linker exists on this machine, and the Android targets only need the host toolchain for build scripts.
- **D2:** Slint 1.18.1 with feature `backend-android-activity-06`; `MainActivity` extends `android.app.NativeActivity` (required by that backend).
- **D3:** Build with Gradle per spec §2 (not `xbuild`/`cargo-apk` as the Slint docs suggest), because Media3/Node `.so` and Kotlin helpers must be in one APK.
- **D4:** Emulator `DutchReaderTest` (x86_64) is the Phase 1 test device; x86_64 `libnode.so` is published by the digidem fork, so the spike is testable there before a physical device.
