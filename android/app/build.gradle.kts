import org.gradle.api.tasks.Exec

// Media3 (ExoPlayer) renders video into an Android SurfaceView; Slint draws the
// controls on top (architecture.md §10). Pinned to the current stable release.
val media3Version = "1.11.1"

plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
}

// The Rust cdylib is produced by cargo-ndk and dropped straight into jniLibs.
// Phase 1 targets the x86_64 emulator and a physical arm64 device.
// -PrustAbis=x86_64 narrows the build for fast emulator iteration.
val rustAbis: List<String> =
    (project.findProperty("rustAbis") as String?)
        ?.split(",")
        ?.map { it.trim() }
        ?.filter { it.isNotEmpty() }
        ?: listOf("arm64-v8a", "x86_64")

android {
    namespace = "cc.swift"
    compileSdk = 36
    // Pinned to the NDK installed on this machine; also used by cargo-ndk.
    ndkVersion = "26.1.10909125"

    defaultConfig {
        applicationId = "cc.swift"
        minSdk = 26
        targetSdk = 36
        versionCode = 1
        versionName = "0.1.0"

        ndk {
            abiFilters += rustAbis
        }
    }

    buildTypes {
        release {
            isMinifyEnabled = false
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    kotlinOptions {
        jvmTarget = "17"
    }

    sourceSets {
        getByName("main") {
            jniLibs.srcDirs("src/main/jniLibs")
        }
    }

    packaging {
        jniLibs {
            useLegacyPackaging = false
        }
    }
}

dependencies {
    implementation("androidx.media3:media3-exoplayer:$media3Version")
    implementation("androidx.media3:media3-exoplayer-hls:$media3Version")
    implementation("androidx.media3:media3-datasource:$media3Version")
}

val sdkDir: String = android.sdkDirectory.absolutePath
val ndkDir: String = android.ndkDirectory.absolutePath

// gradle.properties/local.properties can override the crate root (used when the
// Gradle project is not directly inside the Cargo workspace).
val cargoRoot: File = rootProject.projectDir.parentFile

val cargoNdkBuild = tasks.register<Exec>("cargoNdkBuild") {
    group = "rust"
    description = "Builds the Swift Rust cdylib for the packaged ABIs via cargo-ndk"
    workingDir = cargoRoot

    val args = mutableListOf("cargo", "ndk")
    rustAbis.forEach { abi ->
        args.add("-t")
        args.add(abi)
    }
    args.add("-o")
    args.add(File(projectDir, "src/main/jniLibs").absolutePath)
    args.add("build")
    args.add("--release")
    commandLine(args)

    // Slint's android backend build script (android-build crate) needs to locate
    // android.jar and d8; passing them explicitly avoids SDK auto-discovery.
    environment("ANDROID_HOME", sdkDir)
    environment("ANDROID_SDK_ROOT", sdkDir)
    environment("ANDROID_JAR", File(sdkDir, "platforms/android-36/android.jar").absolutePath)
    environment("ANDROID_BUILD_TOOLS_VERSION", "36.1.0")
    environment("ANDROID_NDK_HOME", ndkDir)
    environment("ANDROID_NDK_ROOT", ndkDir)

    inputs.dir(File(cargoRoot, "src"))
    inputs.dir(File(cargoRoot, "ui"))
    inputs.file(File(cargoRoot, "Cargo.toml"))
    inputs.file(File(cargoRoot, "build.rs"))
    outputs.dir(File(projectDir, "src/main/jniLibs"))

    doFirst { println("cargo-ndk: building ${rustAbis.joinToString()} in ${cargoRoot}") }
}

// ---------------------------------------------------------------------------
// Embedded engine: Node runtime (libnode.so), its Rust host, and the CinePro
// bundle. architecture.md §8 wires all of this into a normal Gradle build.
// ---------------------------------------------------------------------------

val nodejsMobile = File(cargoRoot, "engine/nodejs-mobile")
val engineAssets = File(projectDir, "src/main/assets/engine")

// 1) Download the pinned nodejs-mobile Android runtime if it is missing.
val fetchNodeRuntime = tasks.register<Exec>("fetchNodeRuntime") {
    group = "engine"
    description = "Downloads the pinned nodejs-mobile Android runtime"
    workingDir = File(cargoRoot, "engine")
    commandLine("node", "fetch-nodejs-mobile.mjs")
    outputs.dir(nodejsMobile)
}

// 2) Bundle CinePro: vendor at the pinned commit, audit, patch, esbuild.
val engineBundle = tasks.register<Exec>("engineBundle") {
    group = "engine"
    description = "Builds the audited CinePro bundle into assets/engine"
    workingDir = File(cargoRoot, "engine")
    commandLine("node", "build.mjs")
    dependsOn(fetchNodeRuntime)
    inputs.dir(File(cargoRoot, "engine/patches"))
    inputs.file(File(cargoRoot, "engine/main.js"))
    inputs.file(File(cargoRoot, "engine/build.mjs"))
    outputs.dir(engineAssets)
}

// 3) Build the :engine process's native library against libnode.so.
val cargoNdkEngineHost = tasks.register<Exec>("cargoNdkBuildEngineHost") {
    group = "rust"
    description = "Builds the engine-host cdylib that starts Node"
    workingDir = File(cargoRoot, "engine-host")

    val args = mutableListOf("cargo", "ndk")
    rustAbis.forEach { abi ->
        args.add("-t")
        args.add(abi)
    }
    args.add("-o")
    args.add(File(projectDir, "src/main/jniLibs").absolutePath)
    args.add("build")
    args.add("--release")
    commandLine(args)

    environment("ANDROID_HOME", sdkDir)
    environment("ANDROID_SDK_ROOT", sdkDir)
    environment("ANDROID_JAR", File(sdkDir, "platforms/android-36/android.jar").absolutePath)
    environment("ANDROID_BUILD_TOOLS_VERSION", "36.1.0")
    environment("ANDROID_NDK_HOME", ndkDir)
    environment("ANDROID_NDK_ROOT", ndkDir)

    dependsOn(fetchNodeRuntime)
    inputs.dir(File(cargoRoot, "engine-host/src"))
    inputs.file(File(cargoRoot, "engine-host/Cargo.toml"))
    inputs.file(File(cargoRoot, "engine-host/build.rs"))
    outputs.dir(File(projectDir, "src/main/jniLibs"))
}

// 4) Copy libnode.so next to the Rust libraries for packaging.
val syncNodeRuntime = tasks.register<Copy>("syncNodeRuntime") {
    group = "engine"
    description = "Copies libnode.so into jniLibs for each packaged ABI"
    dependsOn(fetchNodeRuntime)
    // libnode.so links libc++_shared.so, which nodejs-mobile does not ship.
    val sysroot = File(ndkDir, "toolchains/llvm/prebuilt/windows-x86_64/sysroot/usr/lib")
    val cxxTriple = mapOf(
        "x86_64" to "x86_64-linux-android",
        "arm64-v8a" to "aarch64-linux-android",
        "armeabi-v7a" to "arm-linux-androideabi",
    )
    rustAbis.forEach { abi ->
        from(File(nodejsMobile, "bin/$abi/libnode.so")) {
            into(abi)
        }
        cxxTriple[abi]?.let { triple ->
            from(File(sysroot, "$triple/libc++_shared.so")) {
                into(abi)
            }
        }
    }
    into(File(projectDir, "src/main/jniLibs"))
}

tasks.named("preBuild") {
    dependsOn(cargoNdkBuild, cargoNdkEngineHost, engineBundle, syncNodeRuntime)
}
