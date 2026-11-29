//! The Swift bindings are generated reproducibly from the compiled library by the bundled
//! `uniffi-bindgen` binary and must match the copy checked in at `apps/ios/Bindings/`.
//! Refresh with `SAQR_UPDATE_BINDINGS=1 cargo test -p tamma-saqr-ffi --test bindings`.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::process::Command;

const FILES: [&str; 3] = [
    "tamma_saqr_ffi.swift",
    "tamma_saqr_ffiFFI.h",
    "tamma_saqr_ffiFFI.modulemap",
];

fn library() -> PathBuf {
    // Integration tests live in target/<profile>/deps; the cdylib sits one level up.
    let exe = std::env::current_exe().unwrap();
    let dir = exe.parent().and_then(Path::parent).unwrap();
    [
        "libtamma_saqr_ffi.dylib",
        "libtamma_saqr_ffi.so",
        "tamma_saqr_ffi.dll",
    ]
    .iter()
    .map(|n| dir.join(n))
    .find(|p| p.exists())
    .expect("the tamma_saqr_ffi cdylib is built alongside the tests")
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
