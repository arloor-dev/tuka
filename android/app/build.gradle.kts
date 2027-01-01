import java.io.FileInputStream
import java.util.Properties

plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
    id("org.jetbrains.kotlin.plugin.serialization")
    id("org.jetbrains.kotlin.plugin.compose")
}

val localPropsFile = rootProject.file("local.properties")
val localProps = Properties()
if (localPropsFile.exists()) {
    FileInputStream(localPropsFile).use { localProps.load(it) }
}

fun configValue(name: String): String? =
    ((findProperty(name) as? String) ?: localProps.getProperty(name))
        ?.trim()
        ?.takeIf { it.isNotEmpty() }

val apiBaseUrl = configValue("API_BASE_URL")?.removeSuffix("/")
    ?: "https://tuka.arloor.com/mobile-api"

fun readDesktopCargoVersion(): String {
    val cargoToml = rootProject.file("../desktop/Cargo.toml")
    check(cargoToml.exists()) { "Missing desktop/Cargo.toml at ${cargoToml.absolutePath}" }
    var inPackage = false
    var version: String? = null
    cargoToml.forEachLine { raw ->
        if (version != null) return@forEachLine
        val line = raw.trim()
        when {
            line == "[package]" -> inPackage = true
            line.startsWith("[") -> inPackage = false
            inPackage -> {
                val match = Regex("""^version\s*=\s*"([^"]+)"""").find(line)
                if (match != null) {
                    version = match.groupValues[1]
                }
            }
        }
    }
    return version ?: error("Could not find [package] version in ${cargoToml.absolutePath}")
}

val versionPropsFile = rootProject.file("version.properties")
check(versionPropsFile.exists()) { "Missing version.properties at ${versionPropsFile.absolutePath}" }
val versionProps = Properties().apply {
    FileInputStream(versionPropsFile).use { load(it) }
}
val appVersionCode = (versionProps.getProperty("versionCode") ?: error("version.properties missing versionCode"))
    .trim()
    .toIntOrNull()
    ?: error("version.properties versionCode must be an integer")
val appVersionName = readDesktopCargoVersion()

val keystorePropsFile = rootProject.file("keystore.properties")
val keystoreProps = Properties()
if (keystorePropsFile.exists()) {
    FileInputStream(keystorePropsFile).use { keystoreProps.load(it) }
}
val localDebugKeystoreFile = rootProject.file("debug.keystore")
val localDebugKeystoreAlias = "androiddebugkey"
val localDebugKeystorePassword = "android"

android {
    sourceSets.getByName("test").resources.srcDir("../../testdata/session-runs/v1")
    namespace = "com.arloor.tuka"
    compileSdk = 36

    defaultConfig {
        applicationId = "com.arloor.tuka"
        minSdk = 24
        targetSdk = 36
        versionCode = appVersionCode
        versionName = appVersionName

        testInstrumentationRunner = "androidx.test.runner.AndroidJUnitRunner"

        buildConfigField("String", "API_BASE_URL", "\"$apiBaseUrl\"")
        buildConfigField("long", "REALTIME_REFRESH_MS", "3000L")
    }

    signingConfigs {
        create("projectDebug") {
            storeFile = localDebugKeystoreFile
            storePassword = localDebugKeystorePassword
            keyAlias = localDebugKeystoreAlias
            keyPassword = localDebugKeystorePassword
        }
        create("release") {
            if (keystorePropsFile.exists()) {
                val storeFilePath = (keystoreProps["storeFile"] as? String)?.trim().orEmpty()
                check(storeFilePath.isNotEmpty()) { "keystore.properties missing storeFile" }
                storeFile = if (storeFilePath.startsWith(".") || storeFilePath.contains("/")) {
                    file(storeFilePath)
                } else {
                    rootProject.file(storeFilePath)
                }
                storePassword = (keystoreProps["storePassword"] as? String)?.trim()
                keyAlias = (keystoreProps["keyAlias"] as? String)?.trim()
                keyPassword = (keystoreProps["keyPassword"] as? String)?.trim()
            } else if (localDebugKeystoreFile.exists()) {
                // Fallback to project-local debug keystore to keep signature stable even without RN project.
                storeFile = localDebugKeystoreFile
                storePassword = localDebugKeystorePassword
                keyAlias = localDebugKeystoreAlias
                keyPassword = localDebugKeystorePassword
            } else {
                error(
                    "Missing signing config: provide keystore.properties or ensure local debug keystore exists at " +
                        localDebugKeystoreFile.absolutePath
                )
            }
        }
    }

    buildTypes {
        debug {
            isMinifyEnabled = false
            signingConfig = signingConfigs.getByName("projectDebug")
            applicationIdSuffix = ".debug"
            buildConfigField("boolean", "LOG_HTTP", "true")
        }
        release {
            isMinifyEnabled = false
            signingConfig = signingConfigs.getByName("release")
            proguardFiles(
                getDefaultProguardFile("proguard-android-optimize.txt"),
                "proguard-rules.pro"
            )
            buildConfigField("boolean", "LOG_HTTP", "false")
        }
    }

    flavorDimensions += "channel"
    productFlavors {
        create("prod") {
            dimension = "channel"
            applicationId = "com.arloor.tuka"
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    kotlinOptions {
        jvmTarget = "17"
    }

    buildFeatures {
        compose = true
        buildConfig = true
    }

    packaging {
        resources {
            excludes += "/META-INF/{AL2.0,LGPL2.1}"
            excludes += "/META-INF/versions/*/OSGI-INF/MANIFEST.MF"
            merges += "/META-INF/LICENSE.md"
        }
    }

    testOptions {
        unitTests.isIncludeAndroidResources = true
    }
}

dependencies {
    implementation(platform("androidx.compose:compose-bom:2025.01.00"))
    androidTestImplementation(platform("androidx.compose:compose-bom:2025.01.00"))

    implementation("androidx.core:core-ktx:1.15.0")
    implementation("androidx.activity:activity-compose:1.10.0")
    implementation("androidx.lifecycle:lifecycle-runtime-ktx:2.8.7")
    implementation("androidx.lifecycle:lifecycle-runtime-compose:2.8.7")
    implementation("androidx.lifecycle:lifecycle-viewmodel-compose:2.8.7")
    implementation("androidx.navigation:navigation-compose:2.8.5")

    implementation("androidx.compose.ui:ui")
    implementation("androidx.compose.ui:ui-tooling-preview")
    implementation("androidx.compose.foundation:foundation")
    implementation("androidx.compose.material3:material3")
    implementation("androidx.compose.material:material")
    implementation("androidx.compose.material:material-icons-extended")

    implementation("org.jetbrains.kotlinx:kotlinx-coroutines-android:1.9.0")
    implementation("org.jetbrains.kotlinx:kotlinx-serialization-json:1.7.3")

    implementation("androidx.datastore:datastore-preferences:1.1.1")
    implementation("androidx.browser:browser:1.8.0")
    implementation("com.google.android.material:material:1.12.0")

    implementation("org.bouncycastle:bctls-jdk18on:1.87")
    implementation("com.squareup.okhttp3:okhttp:4.12.0")
    implementation("com.squareup.okhttp3:logging-interceptor:4.12.0")
    implementation("com.squareup.retrofit2:retrofit:2.11.0")
    implementation("com.jakewharton.retrofit:retrofit2-kotlinx-serialization-converter:1.0.0")
	// Stable media URLs are the cache key; Coil provides bounded memory + disk caches.
	implementation("io.coil-kt:coil-compose:2.7.0")

    val markwonVersion = "4.6.2"
    implementation("io.noties.markwon:core:$markwonVersion")
    implementation("io.noties.markwon:ext-strikethrough:$markwonVersion")
    implementation("io.noties.markwon:ext-tables:$markwonVersion")
    implementation("io.noties.markwon:ext-tasklist:$markwonVersion")

    testImplementation("junit:junit:4.13.2")
    testImplementation("org.jetbrains.kotlinx:kotlinx-coroutines-test:1.9.0")

    androidTestImplementation("androidx.test.ext:junit:1.2.1")
    androidTestImplementation("androidx.test.espresso:espresso-core:3.6.1")
    androidTestImplementation("androidx.compose.ui:ui-test-junit4")

    debugImplementation("androidx.compose.ui:ui-tooling")
    debugImplementation("androidx.compose.ui:ui-test-manifest")
}
