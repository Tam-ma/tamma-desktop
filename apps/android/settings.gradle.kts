// Tamma native Android companion — multi-module Gradle (Kotlin DSL).
//
//   :core:domain  pure Kotlin/JVM: foldable posture engine, the five companion
//                 surfaces, zero-PTY contract, content-free push, Saqr parity.
//                 Runs anywhere with a JDK:  gradle -PjvmOnly=true :core:domain:test
//   :app          Jetpack Compose + Material 3 Adaptive + WindowManager. Included
//                 automatically when an Android SDK is discoverable.

pluginManagement {
    repositories {
        google {
            content {
                includeGroupByRegex("com\\.android.*")
                includeGroupByRegex("com\\.google.*")
                includeGroupByRegex("androidx.*")
            }
        }
        mavenCentral()
        gradlePluginPortal()
    }
}

dependencyResolutionManagement {
    repositoriesMode.set(RepositoriesMode.FAIL_ON_PROJECT_REPOS)
    repositories {
        google()
        mavenCentral()
    }
}

rootProject.name = "tamma-android"

include(":core:domain")

/** `-PjvmOnly=true` forces a JVM-only build even when an SDK is installed. */
val jvmOnly: Boolean = providers.gradleProperty("jvmOnly").map { it.trim().equals("true", ignoreCase = true) }.getOrElse(false)

fun sdkFromLocalProperties(): String? {
    val props = file("local.properties")
    if (!props.isFile) return null
    return props.readLines()
        .map { it.trim() }
        .firstOrNull { it.startsWith("sdk.dir=") }
        ?.substringAfter("sdk.dir=")
        ?.takeIf { it.isNotBlank() }
}

val androidSdk: String? = sequenceOf(
    providers.environmentVariable("ANDROID_HOME").orNull,
    providers.environmentVariable("ANDROID_SDK_ROOT").orNull,
    sdkFromLocalProperties(),
).filterNotNull()
    // A blank value (e.g. `ANDROID_HOME: ""` in CI) would resolve to this directory — ignore it.
    .filter { it.isNotBlank() }
    .firstOrNull { file(it).isDirectory }

when {
    jvmOnly -> logger.lifecycle("tamma-android: -PjvmOnly=true — building :core:domain only")
    androidSdk == null -> logger.lifecycle("tamma-android: no Android SDK (ANDROID_HOME / ANDROID_SDK_ROOT / local.properties) — building :core:domain only")
    else -> include(":app")
}
