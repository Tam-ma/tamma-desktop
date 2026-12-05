//! Keeps test runs out of the person's real keychain.
//!
//! Cargo test binaries are named `<test>-<16 hex digits>` and live either in a `deps` folder
//! (for example `target/debug/deps/d12_8-0123456789abcdef`) or, with Cargo's newer build
//! folder layout, in `build/<package>/<the same 16 hex digits>/out/` (for example
//! `target/debug/build/tammad/0123456789abcdef/out/d12_8-0123456789abcdef`). Tamma's own
//! programs never are. A test
//! that reaches the real OS credential store (the macOS login keychain, Windows Credential
//! Manager, the Secret Service) would leave items there that belong to a throwaway binary, so
//! every OS store calls [`forbid_in_tests`] first, and daemon configs pick in-memory stores
//! when [`is_test_harness`] is true. A test that spawns `tammad` or `tamma` sets
//! [`TEST_NO_OS_KEYCHAIN_ENV`] on the child; only debug builds honour it.

use std::path::Path;

/// Set to `1` by tests on the `tammad` / `tamma` programs they spawn. Honoured only by debug
/// builds: a release build ignores it, so a shipped program can't be talked out of the keychain.
pub const TEST_NO_OS_KEYCHAIN_ENV: &str = "TAMMA_TEST_NO_OS_KEYCHAIN";

/// Whether this process is a test: a Cargo test binary (unit or integration test), or a debug
/// build of a Tamma program a test spawned with [`TEST_NO_OS_KEYCHAIN_ENV`].
pub fn is_test_harness() -> bool {
    cfg!(test)
        || std::env::current_exe()
            .ok()
            .is_some_and(|exe| is_test_binary_path(&exe))
        || env_switch_honoured(
            cfg!(debug_assertions),
            std::env::var(TEST_NO_OS_KEYCHAIN_ENV).ok().as_deref(),
        )
}

/// The spawned-test switch: on only in a debug build and only when set to `1`. `debug` is
/// `cfg!(debug_assertions)` at the call site, a compile-time constant, so a release build
/// passes `false` and never reads the switch as on.
pub fn env_switch_honoured(debug: bool, value: Option<&str>) -> bool {
    debug && value == Some("1")
}

/// A Cargo test binary's path: `…/deps/<name>-<hash>[.exe]`, or
/// `…/build/<package>/<hash>/out/<name>-<hash>[.exe]` in Cargo's newer build folder layout,
/// where `<hash>` is 16 hex digits.
pub fn is_test_binary_path(exe: &Path) -> bool {
    let Some(hash) = exe
        .file_stem()
        .and_then(|s| s.to_str())
        .and_then(|s| s.rsplit_once('-'))
        .filter(|(name, hash)| {
            !name.is_empty() && hash.len() == 16 && hash.bytes().all(|b| b.is_ascii_hexdigit())
        })
        .map(|(_, hash)| hash)
    else {
        return false;
    };
    let mut folders = exe.ancestors().skip(1).map(Path::file_name);
    match folders.next().flatten() {
        Some(dir) if dir == "deps" => true,
        Some(dir) if dir == "out" => {
            folders.next().flatten().is_some_and(|dir| dir == hash)
                && folders.next().flatten().is_some()
                && folders.next().flatten().is_some_and(|dir| dir == "build")
        }
        _ => false,
    }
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
            // Cargo's newer build folder layout.
            "/repo/target/debug/build/tammad/0123456789abcdef/out/tammad-0123456789abcdef",
            "/repo/target/debug/build/tamma-cli/89abcdef01234567/out/d1-89abcdef01234567",
            r"C:\repo\target\debug\build\tamma-cli\89abcdef01234567\out\ai-89abcdef01234567.exe",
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
            // A build script's output folder holds no test binary of this hash.
            "/repo/target/debug/build/tammad/0123456789abcdef/out/tammad-fedcba9876543210",
            "/repo/target/debug/build/tammad-0123456789abcdef/out/tammad-0123456789abcdef",
            "/repo/target/debug/0123456789abcdef/out/tammad-0123456789abcdef",
            "/Applications/Tamma.app/Contents/out/tammad-0123456789abcdef",
        ] {
            assert!(!is_test_binary_path(Path::new(program)), "{program}");
        }
    }

    /// Whatever folder layout this Cargo uses, the binary running this test is recognized.
    #[test]
    fn this_test_binary_is_recognized() {
        let exe = std::env::current_exe().unwrap();
        assert!(is_test_binary_path(&exe), "{}", exe.display());
    }

    #[test]
    fn the_spawned_test_switch_is_ignored_by_release_builds() {
        assert!(env_switch_honoured(true, Some("1")));
        assert!(!env_switch_honoured(false, Some("1")), "release ignores it");
        assert!(!env_switch_honoured(true, None));
        assert!(!env_switch_honoured(true, Some("0")));
        assert!(!env_switch_honoured(true, Some("true")));
    }

    #[test]
    #[should_panic(expected = "real OS keychain")]
    fn the_guard_panics_in_tests() {
        forbid_in_tests("test");
    }
}
