import org.jetbrains.kotlin.gradle.dsl.JvmTarget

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

dependencies {
    implementation(libs.kotlinx.serialization.json)
    testImplementation(kotlin("test"))
}

// The cross-language vectors live in the monorepo and are read in place, so
// any drift between Rust, TypeScript and Kotlin fails this build.
val saqrVectors = rootProject.layout.projectDirectory.file("../../packages/saqr-protocol/fixtures/saqr-vectors.v1.json")

tasks.test {
    useJUnitPlatform()
    inputs.file(saqrVectors).withPathSensitivity(PathSensitivity.NONE)
    systemProperty("tamma.saqrVectors", saqrVectors.asFile.absolutePath)
    testLogging {
        events("failed")
        showStandardStreams = false
        exceptionFormat = org.gradle.api.tasks.testing.logging.TestExceptionFormat.FULL
    }
}
