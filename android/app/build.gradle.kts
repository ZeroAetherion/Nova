import java.util.Properties

plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.plugin.compose")
}

// ── Release signing ─────────────────────────────────────────────────────────
// The Play upload key never lives in the repo. Credentials come from the
// untracked android/local.properties, else from environment variables of the
// same names (CI). Keys: ECHO_RELEASE_STORE_FILE, ECHO_RELEASE_STORE_PASSWORD,
// ECHO_RELEASE_KEY_ALIAS, ECHO_RELEASE_KEY_PASSWORD. Without them a debug
// build still works; a release build fails rather than ship unsigned.
val localProps = Properties().apply {
    val f = rootProject.file("local.properties")
    if (f.exists()) f.inputStream().use { load(it) }
}
fun releaseSecret(key: String): String? {
    val local: String? = localProps.getProperty(key)
    if (!local.isNullOrBlank()) return local
    val env: String? = System.getenv(key)
    return if (env.isNullOrBlank()) null else env
}
val releaseStoreFile = releaseSecret("ECHO_RELEASE_STORE_FILE")

android {
    namespace = "com.nova.echo"
    compileSdk = 36

    defaultConfig {
        // The Play Store package name. Deliberately different from `namespace`
        // (com.nova.echo), which is the Kotlin package and is baked into the
        // JNI export names in echo-android (Java_com_nova_echo_EchoNative_*).
        // Renaming the namespace would mean moving every source file and every
        // native symbol; applicationId is the only thing Play checks.
        applicationId = "com.origin1985.echo"
        // API 26 floors us at Android 8.0. MediaCodec's low-latency path, HEVC
        // decode, and the NDK's own minimum all sit at or below this, and going
        // lower would buy devices that cannot decode 1080p60 anyway.
        minSdk = 26
        targetSdk = 36
        versionCode = 4
        versionName = "0.1.3"
        ndk { abiFilters += "arm64-v8a" }
    }

    signingConfigs {
        if (releaseStoreFile != null) {
            create("release") {
                storeFile = file(releaseStoreFile)
                storePassword = releaseSecret("ECHO_RELEASE_STORE_PASSWORD")
                keyAlias = releaseSecret("ECHO_RELEASE_KEY_ALIAS")
                keyPassword = releaseSecret("ECHO_RELEASE_KEY_PASSWORD")
            }
        }
    }

    buildTypes {
        debug {
            // Installs beside the Play build instead of replacing it: its own
            // package, data, identity and launcher label ("Echo Debug", from
            // src/debug/res). It therefore pairs with Nova as a separate device.
            applicationIdSuffix = ".debug"
            versionNameSuffix = "-debug"
        }
        release {
            if (releaseStoreFile != null) signingConfig = signingConfigs.getByName("release")
            isMinifyEnabled = false
            proguardFiles(getDefaultProguardFile("proguard-android-optimize.txt"), "proguard-rules.pro")
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    buildFeatures { compose = true }

    // `src/main/jniLibs` is already the default location AGP looks in, and it is
    // where cargo-ndk writes libecho.so, so no sourceSets override is needed.

    packaging {
        // Keep the .so uncompressed and page-aligned. Required from Android 15
        // for 16 KB page devices, and it lets the loader mmap the library
        // instead of extracting it.
        jniLibs.useLegacyPackaging = false
    }
}

dependencies {
    implementation("androidx.core:core-ktx:1.13.1")
    implementation("androidx.activity:activity-compose:1.9.3")
    implementation(platform("androidx.compose:compose-bom:2024.10.01"))
    implementation("androidx.compose.ui:ui")
    implementation("androidx.compose.material3:material3")
    // All three arrive transitively through material3 today. Declared anyway
    // because this app uses them directly — `combinedClickable` for the host
    // card's tap and hold, `animateContentSize` for the launch row sliding out
    // from under it, and the gear glyph in the top bar — and a transitive
    // dependency that a future material3 drops takes the build with it.
    implementation("androidx.compose.foundation:foundation")
    implementation("androidx.compose.animation:animation")
    implementation("androidx.compose.material:material-icons-core")
    implementation("androidx.lifecycle:lifecycle-runtime-ktx:2.8.7")
    debugImplementation("androidx.compose.ui:ui-tooling")
}

// ── Rust ────────────────────────────────────────────────────────────────────
// Building the native library from Gradle keeps one command ("build the app")
// truthful. Without this, a Kotlin change would rebuild and silently ship the
// previous libecho.so, which is the kind of staleness that costs an afternoon.
val cargoNdk = tasks.register<Exec>("cargoNdk") {
    workingDir = rootProject.projectDir.parentFile   // the cargo workspace root
    val out = "android/app/src/main/jniLibs"
    // `-P` (capital) is cargo-ndk's API level; lowercase `-p` is cargo's
    // --package and is passed through after `build`. cargo-ndk 4.x reuses the
    // lowercase form for packages too, so mixing them up reads as
    // "unknown package: 26".
    val args = listOf(
        "cargo", "ndk",
        "-t", "arm64-v8a",
        "-P", "26",
        "-o", out,
        "build", "--release",
        "-p", "echo-android",
    )
    commandLine(
        if (System.getProperty("os.name").startsWith("Windows")) listOf("cmd", "/c") + args
        else args
    )
}

tasks.named("preBuild") { dependsOn(cargoNdk) }

// An unsigned bundle cannot be uploaded to Play; say so at the start, not after
// a full Rust + Kotlin build.
tasks.matching { it.name == "bundleRelease" || it.name == "assembleRelease" }.configureEach {
    doFirst {
        check(releaseStoreFile != null) {
            "Release signing is not configured: set ECHO_RELEASE_* in android/local.properties or the environment."
        }
    }
}
