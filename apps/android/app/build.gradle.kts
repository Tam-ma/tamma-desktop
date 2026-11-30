// AGP 9 ships built-in Kotlin support: no `org.jetbrains.kotlin.android` plugin.
plugins {
    alias(libs.plugins.android.application)
    alias(libs.plugins.kotlin.compose)
}

android {
    namespace = "app.tamma.companion"
    // API 36 is preinstalled on GitHub's ubuntu-latest image (Compose 1.12+/Adaptive 1.3 need 37.x).
    compileSdk = 36

    defaultConfig {
        applicationId = "app.tamma.companion"
        // 28: JCA ChaCha20-Poly1305 (XChaCha reference) + StrongBox-capable Keystore.
        minSdk = 28
        targetSdk = 36
        versionCode = 1
        versionName = "0.1.0"

        // Exactly the ABIs scripts/build-jni-libs.sh builds libtamma_saqr_ffi.so for (the JNA
        // AAR also ships armeabi/mips/x86 dispatch libraries we never pair with the core).
        ndk {
            abiFilters += listOf("arm64-v8a", "armeabi-v7a", "x86_64")
        }
    }

    val releaseKeystorePath = System.getenv("ANDROID_KEYSTORE_PATH")
        ?.takeIf { it.isNotBlank() && file(it).isFile }
    val releaseKeystorePassword = System.getenv("ANDROID_KEYSTORE_PASSWORD").orEmpty()
    val releaseKeyAlias = System.getenv("ANDROID_KEY_ALIAS").orEmpty()
    val releaseKeyPassword = System.getenv("ANDROID_KEY_PASSWORD").orEmpty()
    val hasReleaseSigning = releaseKeystorePath != null &&
        releaseKeystorePassword.isNotEmpty() &&
        releaseKeyAlias.isNotEmpty() &&
        releaseKeyPassword.isNotEmpty()

    signingConfigs {
        if (hasReleaseSigning) {
            create("release") {
                storeFile = file(releaseKeystorePath!!)
                storePassword = releaseKeystorePassword
                keyAlias = releaseKeyAlias
                keyPassword = releaseKeyPassword
            }
        }
    }

    buildTypes {
        release {
            isMinifyEnabled = false
            if (hasReleaseSigning) {
                signingConfig = signingConfigs.getByName("release")
            }
        }
    }

    buildFeatures {
        compose = true
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    testOptions {
        unitTests {
            isIncludeAndroidResources = true
            all { it.systemProperty("robolectric.logging.enabled", "false") }
        }
    }

    packaging {
        resources.excludes += "/META-INF/{AL2.0,LGPL2.1}"
    }
}

dependencies {
    implementation(project(":core:domain"))
    // The UniFFI bindings in :core:domain call through JNA; the AAR carries libjnidispatch.so
    // for every ABI. libtamma_saqr_ffi.so itself comes from src/main/jniLibs/ (gitignored),
    // produced by scripts/build-jni-libs.sh.
    implementation(libs.jna) { artifact { type = "aar" } }

    implementation(libs.androidx.core.ktx)
    implementation(libs.androidx.activity.compose)
    implementation(libs.androidx.lifecycle.viewmodel.compose)
    implementation(libs.androidx.lifecycle.runtime.compose)
    implementation(libs.androidx.window)
    implementation(libs.kotlinx.coroutines.android)
    implementation(libs.kotlinx.serialization.json)
    implementation(libs.okhttp)
    implementation(libs.camerax.core)
    implementation(libs.camerax.camera2)
    implementation(libs.camerax.lifecycle)
    implementation(libs.camerax.view)
    implementation(libs.zxing.core)

    implementation(platform(libs.compose.bom))
    implementation(libs.compose.ui)
    implementation(libs.compose.foundation)
    implementation(libs.compose.material3)
    implementation(libs.compose.material3.navigation.suite)
    implementation(libs.compose.ui.tooling.preview)
    implementation(libs.adaptive)
    implementation(libs.adaptive.layout)
    implementation(libs.adaptive.navigation)

    implementation(libs.glance.appwidget)
    implementation(libs.glance.material3)

    debugImplementation(libs.compose.ui.tooling)
    debugImplementation(libs.compose.ui.test.manifest)

    testImplementation(libs.junit)
    testImplementation(libs.robolectric)
    testImplementation(libs.androidx.test.core)
    testImplementation(platform(libs.compose.bom))
    testImplementation(libs.compose.ui.test.junit4)
}
