//! Keeps test runs out of the person's real keychain.
//!
//! Cargo test binaries have a hashed name in the deps or per-unit build directory. A test
//! that reaches the real OS credential store (the macOS login keychain, Windows Credential
//! Manager, the Secret Service) would leave items there that belong to a throwaway binary, so
//! every OS store calls [`forbid_in_tests`] first, and daemon configs pick in-memory stores
//! when [`is_test_harness`] is true.
//!
//! Debug builds of `tammad`, `tamma`, and `tamma-jev-eval` spawned from a test are also
//! recognized automatically—via [`TEST_NO_OS_KEYCHAIN_ENV`], the test-runner environment
//! (`NEXTEST=1`, `CARGO_TARGET_TMPDIR`, `CARGO_BIN_EXE_*`), or (on Linux and macOS) a test
//! binary in the process's ancestor chain—without changing ordinary `cargo run` / `tauri dev`
//! or release builds. Release builds ignore all of those signals so a shipped program can never
//! be talked out of the keychain.

#[cfg(any(target_os = "macos", test))]
use std::collections::HashMap;
use std::ffi::OsStr;
use std::path::Path;
#[cfg(any(target_os = "macos", test))]
use std::path::PathBuf;
use std::sync::OnceLock;

/// Set to `1` by tests on the `tammad` / `tamma` programs they spawn (required when a test
/// clears the environment on Windows, or when a script starts a debug daemon outside `cargo test`).
/// Honoured only by debug builds: a release build ignores it, so a shipped program can't be
/// talked out of the keychain.
pub const TEST_NO_OS_KEYCHAIN_ENV: &str = "TAMMA_TEST_NO_OS_KEYCHAIN";

/// Whether this process is a test: a Cargo test binary (unit or integration test), or a debug
/// build of a Tamma program spawned inside a test run.
pub fn is_test_harness() -> bool {
    cfg!(test)
        || std::env::current_exe()
            .ok()
            .is_some_and(|exe| is_test_binary_path(&exe))
        || spawned_under_test()
}

fn spawned_under_test() -> bool {
    if !cfg!(debug_assertions) {
        return false;
    }
    env_switch_honoured(true, std::env::var(TEST_NO_OS_KEYCHAIN_ENV).ok().as_deref())
        || has_test_runner_env(std::env::vars_os())
        || has_test_binary_ancestor()
}

/// The spawned-test switch: on only in a debug build and only when set to `1`. `debug` is
/// `cfg!(debug_assertions)` at the call site, a compile-time constant, so a release build
/// passes `false` and never reads the switch as on.
pub fn env_switch_honoured(debug: bool, value: Option<&str>) -> bool {
    debug && value == Some("1")
}

/// Environment variables set by `cargo test` and `cargo nextest` on test processes (and
/// inherited by children they spawn), never by `cargo run` or `tauri dev`.
pub fn has_test_runner_env<K, V>(vars: impl IntoIterator<Item = (K, V)>) -> bool
where
    K: AsRef<OsStr>,
    V: AsRef<OsStr>,
{
    vars.into_iter().any(|(key, value)| {
        let value = value.as_ref();
        if value.is_empty() {
            return false;
        }
        match key.as_ref().to_str() {
            Some("NEXTEST") => value == OsStr::new("1"),
            Some("CARGO_TARGET_TMPDIR") => true,
            Some(name) => name.starts_with("CARGO_BIN_EXE_"),
            None => false,
        }
    })
}

fn has_test_binary_ancestor() -> bool {
    static ANCESTOR: OnceLock<bool> = OnceLock::new();
    *ANCESTOR.get_or_init(detect_test_binary_ancestor)
}

#[cfg(target_os = "linux")]
fn detect_test_binary_ancestor() -> bool {
    let mut pid = std::process::id();
    for _ in 0..32 {
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
            return false;
        };
        let Some(ppid) = parse_linux_ppid(&stat) else {
            return false;
        };
        if ppid <= 1 || ppid == pid {
            return false;
        }
        if let Ok(exe) = std::fs::read_link(format!("/proc/{ppid}/exe")) {
            if is_test_binary_path(strip_deleted_suffix(&exe)) {
                return true;
            }
        }
        pid = ppid;
    }
    false
}

#[cfg(any(target_os = "linux", test))]
fn parse_linux_ppid(stat: &str) -> Option<u32> {
    let (_, rest) = stat.rsplit_once(')')?;
    rest.split_whitespace().nth(1)?.parse().ok()
}

#[cfg(any(target_os = "linux", test))]
fn strip_deleted_suffix(path: &Path) -> &Path {
    path.to_str()
        .and_then(|s| s.strip_suffix(" (deleted)"))
        .map(Path::new)
        .unwrap_or(path)
}

#[cfg(target_os = "macos")]
fn detect_test_binary_ancestor() -> bool {
    let Ok(out) = crate::process::Cmd::new("/bin/ps")
        .part_of_another()
        .args(["-ww", "-A", "-o", "pid=,ppid=,comm="])
        .env_clear()
        .env("LC_ALL", "C")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
    else {
        return false;
    };
    if !out.status.success() {
        return false;
    }
    let table = parse_ps_table(&String::from_utf8_lossy(&out.stdout));
    ancestry_has_test_binary(std::process::id(), &table)
}

#[cfg(any(target_os = "macos", test))]
fn parse_ps_line(line: &str) -> Option<(u32, u32, &str)> {
    let rest = line.trim_start();
    let pid_end = rest.find(char::is_whitespace)?;
    let pid: u32 = rest[..pid_end].parse().ok()?;
    let rest = rest[pid_end..].trim_start();
    let ppid_end = rest.find(char::is_whitespace)?;
    let ppid: u32 = rest[..ppid_end].parse().ok()?;
    let comm = rest[ppid_end..].trim();
    (!comm.is_empty()).then_some((pid, ppid, comm))
}

#[cfg(any(target_os = "macos", test))]
fn parse_ps_table(output: &str) -> HashMap<u32, (u32, PathBuf)> {
    let mut table = HashMap::new();
    for line in output.lines() {
        if let Some((pid, ppid, comm)) = parse_ps_line(line) {
            table.insert(pid, (ppid, PathBuf::from(comm)));
        }
    }
    table
}

#[cfg(any(target_os = "macos", test))]
fn ancestry_has_test_binary(start_pid: u32, table: &HashMap<u32, (u32, PathBuf)>) -> bool {
    let mut pid = start_pid;
    for _ in 0..32 {
        let Some((ppid, _)) = table.get(&pid) else {
            return false;
        };
        let ppid = *ppid;
        if ppid <= 1 || ppid == pid {
            return false;
        }
        if let Some((_, exe)) = table.get(&ppid) {
            if is_test_binary_path(exe) {
                return true;
            }
        }
        pid = ppid;
    }
    false
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn detect_test_binary_ancestor() -> bool {
    false
}

/// Cargo places hashed test executables in `deps/` or `build/<crate>/<hash>/out/`.
pub fn is_test_binary_path(exe: &Path) -> bool {
    let Some((name, hash)) = exe
        .file_stem()
        .and_then(|s| s.to_str())
        .and_then(|s| s.rsplit_once('-'))
    else {
        return false;
    };
    if name.is_empty() || hash.len() != 16 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return false;
    }
    let Some(dir) = exe.parent() else {
        return false;
    };
    if dir.ends_with("deps") {
        return true;
    }
    dir.ends_with("out")
        && dir.parent().is_some_and(|unit| unit.ends_with(hash))
        && dir
            .ancestors()
            .nth(3)
            .is_some_and(|build| build.ends_with("build"))
}

/// Panics in a test binary or a debug binary spawned by a test: tests use a mock store or a
/// temporary keychain, never the real one.
pub fn forbid_in_tests(store: &str) {
    if is_test_harness() {
        panic!(
            "a test tried to use the real OS keychain ({store}). Tests must use an in-memory \
             store (MemoryVault, MemoryEnvSecrets), a temporary keychain fixture, or set \
             {TEST_NO_OS_KEYCHAIN_ENV}=1 on spawned debug binaries."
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
            "/repo/target/debug/build/tammad/0123456789abcdef/out/tammad-0123456789abcdef",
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
            "/repo/target/debug/build/tammad/1111111111111111/out/tammad-0123456789abcdef",
        ] {
            assert!(!is_test_binary_path(Path::new(program)), "{program}");
        }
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
    fn test_runner_env_matches_cargo_test_and_nextest_but_not_cargo_run() {
        assert!(has_test_runner_env([("NEXTEST", "1")]));
        assert!(has_test_runner_env([(
            "CARGO_TARGET_TMPDIR",
            "/repo/target/tmp"
        )]));
        assert!(has_test_runner_env([(
            "CARGO_BIN_EXE_tammad",
            "/repo/target/debug/tammad"
        )]));
        // Ordinary `cargo run` / `tauri dev` environment must never match.
        assert!(!has_test_runner_env([
            ("CARGO", "/usr/local/bin/cargo"),
            ("CARGO_MANIFEST_DIR", "/repo/crates/tammad"),
            ("CARGO_PKG_NAME", "tammad"),
            ("CARGO_CRATE_NAME", "tammad"),
            ("NEXTEST", "0"),
            ("CARGO_TARGET_TMPDIR", ""),
            ("CARGO_BIN_EXE_tammad", ""),
        ]));
    }

    #[test]
    fn linux_proc_stat_ppid_and_deleted_exe_are_parsed() {
        assert_eq!(
            parse_linux_ppid("1234 (tammad) S 5678 1234 1234"),
            Some(5678)
        );
        assert_eq!(
            parse_linux_ppid("1234 (my (weird) proc) R 9012 1234"),
            Some(9012)
        );
        assert_eq!(parse_linux_ppid("malformed"), None);
        assert_eq!(
            strip_deleted_suffix(Path::new(
                "/repo/target/debug/deps/process-0123456789abcdef (deleted)"
            )),
            Path::new("/repo/target/debug/deps/process-0123456789abcdef")
        );
        assert_eq!(
            strip_deleted_suffix(Path::new("/repo/target/debug/tammad")),
            Path::new("/repo/target/debug/tammad")
        );
    }

    #[test]
    fn ps_ancestry_recognizes_test_parents_and_ignores_cargo_run() {
        let table = parse_ps_table(
            "\
    1     0 /sbin/launchd
  100     1 /bin/zsh
  200   100 /Users/dev/.cargo/bin/cargo
  300   200 /Users/dev/My Projects/target/debug/deps/process-0123456789abcdef
  400   300 /bin/sh
  500   400 /Users/dev/My Projects/target/debug/tammad
  600   200 /Users/dev/My Projects/target/debug/tammad
",
        );
        // Direct child of a test binary and grandchild behind /bin/sh both match.
        assert!(ancestry_has_test_binary(400, &table));
        assert!(ancestry_has_test_binary(500, &table));
        // `cargo run` child (`cargo` -> `tammad`) does not match.
        assert!(!ancestry_has_test_binary(600, &table));
        // Cycle and missing pid terminate cleanly.
        let mut cyclic = HashMap::new();
        cyclic.insert(10, (11, PathBuf::from("/bin/sh")));
        cyclic.insert(11, (10, PathBuf::from("/bin/sh")));
        assert!(!ancestry_has_test_binary(10, &cyclic));
        assert!(!ancestry_has_test_binary(999, &table));
    }

    #[test]
    #[should_panic(expected = "real OS keychain")]
    fn the_guard_panics_in_tests() {
        forbid_in_tests("test");
    }
}
