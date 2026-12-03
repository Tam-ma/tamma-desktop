//! Keeps test runs out of the person's real keychain.
//!
//! Cargo test binaries live in a `deps` folder and are named `<test>-<16 hex digits>` (for
//! example `target/debug/deps/d12_8-0123456789abcdef`). Tamma's own programs never are. A test
//! that reaches the real OS credential store (the macOS login keychain, Windows Credential
//! Manager, the Secret Service) would leave items there that belong to a throwaway binary, so
//! every OS store calls [`forbid_in_tests`] first, and daemon configs pick in-memory stores
//! when [`is_test_harness`] is true.

use std::path::Path;

/// Whether this process is a Cargo test binary (unit or integration test).
pub fn is_test_harness() -> bool {
    cfg!(test)
        || std::env::current_exe()
            .ok()
            .is_some_and(|exe| is_test_binary_path(&exe))
}

/// A Cargo test binary's path: `…/deps/<name>-<16 hex digits>[.exe]`.
pub fn is_test_binary_path(exe: &Path) -> bool {
    let in_deps = exe
        .parent()
        .and_then(Path::file_name)
        .is_some_and(|dir| dir == "deps");
    let hashed = exe
        .file_stem()
        .and_then(|s| s.to_str())
        .and_then(|s| s.rsplit_once('-'))
        .is_some_and(|(name, hash)| {
            !name.is_empty() && hash.len() == 16 && hash.bytes().all(|b| b.is_ascii_hexdigit())
        });
    in_deps && hashed
}

/// Panics in a test binary: tests use a mock store or a temporary keychain, never the real one.
pub fn forbid_in_tests(store: &str) {
    if is_test_harness() {
        panic!(
            "a test tried to use the real OS keychain ({store}). Tests must use an in-memory \
             store (MemoryVault, MemoryEnvSecrets) or a temporary keychain fixture."
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_binaries_are_recognized_and_tamma_programs_are_not() {
        for test in [
            "/repo/target/debug/deps/d12_8-0123456789abcdef",
            "/repo/target/debug/deps/tammad-89ABCDEF01234567",
            r"C:\repo\target\debug\deps\d12_8-0123456789abcdef.exe",
        ] {
            let path = Path::new(test);
            #[cfg(not(windows))]
            if test.contains('\\') {
                continue;
            }
            assert!(is_test_binary_path(path), "{test}");
        }
        for program in [
            "/Applications/Tamma.app/Contents/MacOS/tammad",
            "/repo/target/debug/tammad",
            "/repo/target/debug/deps/tammad",
            "/repo/target/debug/deps/libfoo-0123.rlib",
            "/opt/deps/tammad-not-a-hash",
        ] {
            assert!(!is_test_binary_path(Path::new(program)), "{program}");
        }
    }

    #[test]
    #[should_panic(expected = "real OS keychain")]
    fn the_guard_panics_in_tests() {
        forbid_in_tests("test");
    }
}
