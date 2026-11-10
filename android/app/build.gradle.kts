import org.gradle.api.tasks.Exec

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

tasks.named("preBuild") {
    dependsOn(cargoNdkBuild)
}
