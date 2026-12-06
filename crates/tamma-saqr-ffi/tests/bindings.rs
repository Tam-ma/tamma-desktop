//! The Swift and Kotlin bindings are generated reproducibly from the compiled library by the
//! bundled `uniffi-bindgen` binary and must match the copies checked in at `apps/ios/Bindings/`
//! (Swift) and `apps/android/core/domain/src/main/kotlin/uniffi/tamma_saqr_ffi/` (Kotlin/JNA).
//! Refresh both with `SAQR_UPDATE_BINDINGS=1 cargo test -p tamma-saqr-ffi --test bindings`.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const SWIFT_FILES: [&str; 3] = [
    "tamma_saqr_ffi.swift",
    "tamma_saqr_ffiFFI.h",
    "tamma_saqr_ffiFFI.modulemap",
];

const CDYLIB_NAMES: [&str; 3] = [
    "libtamma_saqr_ffi.dylib",
    "libtamma_saqr_ffi.so",
    "tamma_saqr_ffi.dll",
];

/// Collects every cdylib copy below `dir` (skipping incremental caches).
fn find_cdylibs(dir: &Path, depth: usize, found: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        if path.is_dir() {
            if depth > 0 && name != "incremental" {
                find_cdylibs(&path, depth - 1, found);
            }
        } else if CDYLIB_NAMES.iter().any(|n| name == *n) {
            found.push(path);
        }
    }
}

/// Locates the cdylib that `cargo test` built alongside this test binary.
///
/// Where it lands depends on the cargo version and platform: `target/<profile>/deps/`
/// (classic layout), `target/<profile>/` (when uplifted), or
/// `target/<profile>/build/<pkg>/<hash>/out/` (the newer build-dir layout). Rather than
/// hard-coding one, search the build tree that contains this executable and take the most
/// recently written copy.
fn library() -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    // The build root is the nearest ancestor holding cargo's `CACHEDIR.TAG`; fall back to a
    // few levels up if a custom layout omits it.
    let root = exe
        .ancestors()
        .skip(1)
        .find(|a| a.join("CACHEDIR.TAG").is_file())
        .or_else(|| exe.ancestors().nth(4))
        .unwrap()
        .to_path_buf();
    let mut found = Vec::new();
    find_cdylibs(&root, 8, &mut found);
    found
        .into_iter()
        .max_by_key(|p| fs::metadata(p).and_then(|m| m.modified()).ok())
        .unwrap_or_else(|| {
            panic!(
                "no tamma_saqr_ffi cdylib found under {} (test binary {})",
                root.display(),
                exe.display()
            )
        })
}

fn repo_path(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(rel)
}

/// Runs the bundled `uniffi-bindgen` against the freshly built cdylib into a temp dir.
///
/// `--metadata-no-deps` keeps `cargo metadata` offline and fast; `--no-format` (Kotlin) keeps
/// the output independent of whether `ktlint` happens to be installed on the machine.
fn generate(language: &str, extra: &[&str]) -> tempfile::TempDir {
    let out = tempfile::tempdir().unwrap();
    let status = Command::new(env!("CARGO_BIN_EXE_uniffi-bindgen"))
        .args(["generate", "--library"])
        .arg(library())
        .args(["--language", language, "--metadata-no-deps"])
        .args(extra)
        .arg("--out-dir")
        .arg(out.path())
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .status()
        .unwrap();
    assert!(status.success(), "uniffi-bindgen ({language}) failed");
    out
}

/// Compares (or, with `SAQR_UPDATE_BINDINGS`, rewrites) each generated file against its
/// checked-in copy below `pinned_dir` (repo-relative).
fn assert_pinned(generated: &Path, pinned_dir: &str, files: &[&str]) {
    let update = std::env::var_os("SAQR_UPDATE_BINDINGS").is_some();
    let dir = repo_path(pinned_dir);
    for name in files {
        let fresh = fs::read_to_string(generated.join(name)).unwrap();
        let pinned = dir.join(name);
        if update {
            fs::create_dir_all(&dir).unwrap();
            fs::write(&pinned, &fresh).unwrap();
        }
        let current = fs::read_to_string(&pinned).unwrap_or_default();
        assert!(
            current == fresh,
            "{pinned_dir}/{name} is stale; regenerate with SAQR_UPDATE_BINDINGS=1"
        );
    }
}

#[test]
fn swift_bindings_are_reproducible_and_checked_in() {
    let out = generate("swift", &[]);
    let swift = fs::read_to_string(out.path().join(SWIFT_FILES[0])).unwrap();
    for api in [
        "public func parsePairingQr(",
        "public func deriveSas(",
        "open class SaqrPairingSession",
        "open class SaqrNoiseSession",
        "public func sealEnvelope(",
        "public func openEnvelope(",
        "public func buildDpopProof(",
        "open class SaqrOfflineQueue",
        "public func reconcileSyncDeltas(",
        "public func validateWakePayload(",
        "public func assertMobileCommandAllowed(",
        "public enum SaqrFfiError",
    ] {
        assert!(swift.contains(api), "generated Swift lacks `{api}`");
    }
    assert_pinned(out.path(), "apps/ios/Bindings", &SWIFT_FILES);
}

/// The Kotlin package directory UniFFI derives from the namespace (`uniffi.tamma_saqr_ffi`).
const KOTLIN_FILE: &str = "uniffi/tamma_saqr_ffi/tamma_saqr_ffi.kt";

#[test]
fn kotlin_bindings_are_reproducible_and_checked_in() {
    let out = generate("kotlin", &["--no-format"]);
    let kotlin = fs::read_to_string(out.path().join(KOTLIN_FILE)).unwrap();
    for api in [
        "package uniffi.tamma_saqr_ffi",
        "import com.sun.jna.Native",
        "fun `parsePairingQr`(",
        "fun `deriveSas`(",
        "open class SaqrPairingSession",
        "open class SaqrNoiseSession",
        // Kotlin-only fixups applied by the bundled generator (see src/bin/uniffi-bindgen.rs).
        "fun `closeSession`()",
        "override val message: kotlin.String = `message`",
        "fun `sealEnvelope`(",
        "fun `openEnvelope`(",
        "fun `buildDpopProof`(",
        "open class SaqrOfflineQueue",
        "fun `reconcileSyncDeltas`(",
        "fun `validateWakePayload`(",
        "fun `assertMobileCommandAllowed`(",
        "sealed class SaqrFfiException",
    ] {
        assert!(kotlin.contains(api), "generated Kotlin lacks `{api}`");
    }
    // The JNA loader must resolve the plain library name, so `jna.library.path`, Android's
    // `jniLibs/<abi>/libtamma_saqr_ffi.so` and a host cdylib all load the same component.
    assert!(kotlin.contains("return \"tamma_saqr_ffi\""));
    // No machine-specific path may leak into the checked-in source.
    assert!(!kotlin.contains(env!("CARGO_MANIFEST_DIR")));
    assert_pinned(
        &out.path().join("uniffi/tamma_saqr_ffi"),
        "apps/android/core/domain/src/main/kotlin/uniffi/tamma_saqr_ffi",
        &["tamma_saqr_ffi.kt"],
    );
}
