//! Verifies that `tammad` replaces a macOS TCC-protected `TMPDIR` (such as `/Volumes/...`) at
//! startup with Darwin's local boot-volume per-user temp directory, without touching the
//! TCC-protected path.

#![cfg(target_os = "macos")]

use std::io::{BufRead, BufReader};
use std::process::Stdio;
use std::time::{Duration, Instant};

use tamma_core::process::Cmd;

#[test]
fn tammad_replaces_volumes_tmpdir_at_startup() {
    let local_home = tempfile::Builder::new()
        .prefix("tammad-tmpdir-test-")
        .tempdir_in("/tmp")
        .expect("local temp dir under /tmp");
    let state_root = local_home.path().join("state");

    let mut child = Cmd::new(env!("CARGO_BIN_EXE_tammad"))
        .args(["run", "--home"])
        .arg(&state_root)
        .env("TMPDIR", "/Volumes/NonExistentTccVolume/tmp")
        .env("TAMMA_TEST_NO_OS_KEYCHAIN", "1")
        .env("TAMMA_CONNECTORS_OFFLINE", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn tammad");

    let stdout = child.stdout.take().expect("stdout pipe");
    let mut reader = BufReader::new(stdout);
    let mut ready_line = String::new();
    reader.read_line(&mut ready_line).expect("read ready line");
    assert!(
        ready_line.contains("\"status\":\"ready\""),
        "expected tammad ready JSON, got: {ready_line:?}"
    );

    let stop = Cmd::new(env!("CARGO_BIN_EXE_tammad"))
        .args(["stop", "--home"])
        .arg(&state_root)
        .env("TMPDIR", "/Volumes/NonExistentTccVolume/tmp")
        .env("TAMMA_TEST_NO_OS_KEYCHAIN", "1")
        .output()
        .expect("stop tammad");
    assert!(
        stop.status.success(),
        "tammad stop failed: {}",
        String::from_utf8_lossy(&stop.stderr)
    );

    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(st) = child.try_wait().expect("try_wait") {
            break st;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("tammad did not exit within 10s after stop");
        }
        std::thread::sleep(Duration::from_millis(25));
    };
    assert!(status.success(), "tammad exited with {status}");

    let log_path = state_root.join("logs").join("tammad.jsonl");
    let log_text = std::fs::read_to_string(&log_path).expect("read tammad.jsonl");
    assert!(
        log_text.contains("replaced TCC-protected TMPDIR with local macOS user temp directory"),
        "expected TMPDIR replacement log entry in tammad.jsonl:\n{log_text}"
    );
    assert!(
        log_text.contains("\"source\":\"darwin_user_temp_dir\""),
        "expected darwin_user_temp_dir source in tammad.jsonl:\n{log_text}"
    );
}
