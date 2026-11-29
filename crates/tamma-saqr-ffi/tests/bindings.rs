//! The Swift bindings are generated reproducibly from the compiled library by the bundled
//! `uniffi-bindgen` binary and must match the copy checked in at `apps/ios/Bindings/`.
//! Refresh with `SAQR_UPDATE_BINDINGS=1 cargo test -p tamma-saqr-ffi --test bindings`.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const FILES: [&str; 3] = [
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

fn checked_in() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/ios/Bindings")
}

#[test]
fn swift_bindings_are_reproducible_and_checked_in() {
    let out = tempfile::tempdir().unwrap();
    let status = Command::new(env!("CARGO_BIN_EXE_uniffi-bindgen"))
        .args(["generate", "--library"])
        .arg(library())
        .args(["--language", "swift", "--metadata-no-deps", "--out-dir"])
        .arg(out.path())
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .status()
        .unwrap();
    assert!(status.success(), "uniffi-bindgen failed");

    let swift = std::fs::read_to_string(out.path().join(FILES[0])).unwrap();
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

    let update = std::env::var_os("SAQR_UPDATE_BINDINGS").is_some();
    for name in FILES {
        let fresh = std::fs::read_to_string(out.path().join(name)).unwrap();
        let pinned = checked_in().join(name);
        if update {
            std::fs::create_dir_all(checked_in()).unwrap();
            std::fs::write(&pinned, &fresh).unwrap();
        }
        let current = std::fs::read_to_string(&pinned).unwrap_or_default();
        assert!(
            current == fresh,
            "apps/ios/Bindings/{name} is stale; regenerate with SAQR_UPDATE_BINDINGS=1"
        );
    }
}
