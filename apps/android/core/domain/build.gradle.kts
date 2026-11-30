import org.jetbrains.kotlin.gradle.dsl.JvmTarget
import org.jetbrains.kotlin.gradle.tasks.KotlinCompile

plugins {
    alias(libs.plugins.kotlin.jvm)
}

java {
    sourceCompatibility = JavaVersion.VERSION_17
    targetCompatibility = JavaVersion.VERSION_17
}

kotlin {
    explicitApi()
    compilerOptions {
        jvmTarget.set(JvmTarget.JVM_17)
        allWarningsAsErrors.set(true)
    }
}

// The UniFFI Kotlin bindings for `crates/tamma-saqr-ffi` are generated, byte-pinned by
// `cargo test -p tamma-saqr-ffi --test bindings` and must never be hand-edited. They live
// under src/main/kotlin/uniffi/ (the package UniFFI derives from the namespace) but compile
// in their own source set: generated code cannot satisfy explicit-API mode or a
// warnings-as-errors build, and neither rule is relaxed for the hand-written domain code.
val uniffiDir = "src/main/kotlin"
val uniffiPattern = "uniffi/**"
sourceSets {
    main {
        kotlin.exclude(uniffiPattern)
    }
}
val uniffi: SourceSet by sourceSets.creating {
    kotlin.srcDir(uniffiDir)
    kotlin.include(uniffiPattern)
}
tasks.named<KotlinCompile>("compileUniffiKotlin") {
    compilerOptions {
        allWarningsAsErrors.set(false)
        suppressWarnings.set(true)
    }
}
// Ship the generated classes as part of :core:domain (jar + classes variants consumed by :app)
// and let the hand-written bridge compile against them.
sourceSets.main {
    compileClasspath += uniffi.output
    output.dir(mapOf("builtBy" to tasks.named("compileUniffiKotlin")), uniffi.output.classesDirs)
}

dependencies {
    implementation(libs.kotlinx.serialization.json)
    implementation(libs.kotlinx.coroutines.core)
    // JNA is compile-only: the JVM test runtime adds the jar, :app adds the Android `@aar`
    // (which carries libjnidispatch.so per ABI). Exporting the jar would duplicate classes.
    "uniffiCompileOnly"(libs.jna)
    compileOnly(libs.jna)
    testImplementation(libs.jna)
    testImplementation(kotlin("test"))
}

// The cross-language vectors live in the monorepo and are read in place, so
// any drift between Rust, TypeScript and Kotlin fails this build.
val saqrVectors = rootProject.layout.projectDirectory.file("../../packages/saqr-protocol/fixtures/saqr-vectors.v1.json")

// The live Kotlin → Rust UniFFI test loads the compiled `tamma_saqr_ffi` cdylib from
// TAMMA_SAQR_FFI_LIB_DIR (or -Djna.library.path / -PsaqrFfiLibDir). When a directory is given
// the test is mandatory (a load failure fails the build); without one it is skipped and the
// pure-Kotlin reference covers the vectors.
val saqrFfiLibDir: Provider<String> = providers.environmentVariable("TAMMA_SAQR_FFI_LIB_DIR")
    .orElse(providers.gradleProperty("saqrFfiLibDir"))
    .orElse(providers.systemProperty("jna.library.path"))

tasks.test {
    useJUnitPlatform()
    inputs.file(saqrVectors).withPathSensitivity(PathSensitivity.NONE)
    systemProperty("tamma.saqrVectors", saqrVectors.asFile.absolutePath)
    val libDir = saqrFfiLibDir.orNull?.takeIf { it.isNotBlank() }
    inputs.property("saqrFfiLibDir", libDir ?: "")
    if (libDir != null) {
        val dir = file(libDir)
        systemProperty("jna.library.path", dir.absolutePath)
        systemProperty("tamma.saqrFfi.required", "true")
        // Re-run when the native library is rebuilt.
        inputs.files(fileTree(dir) { include("*tamma_saqr_ffi.*") }).withPathSensitivity(PathSensitivity.NAME_ONLY)
    }
    testLogging {
        events("failed", "skipped")
        showStandardStreams = false
        exceptionFormat = org.gradle.api.tasks.testing.logging.TestExceptionFormat.FULL
    }
}
