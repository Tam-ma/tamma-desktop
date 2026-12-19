//! Verifies that `tammad` replaces a macOS TCC-protected `TMPDIR` (such as `/Volumes/...`) at
//! startup with Darwin's local boot-volume per-user temp directory, without touching the
//! TCC-protected path, logs Desktop-side replacements passed via `TAMMA_TMPDIR_REPLACED_BY_DESKTOP`,
//! and respects `TAMMA_KEEP_TMPDIR=1`.

#![cfg(target_os = "macos")]

use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Child, ExitStatus, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use tamma_core::paths::{KEEP_TMPDIR_ENV, TMPDIR_REPLACED_SOURCE_ENV};
use tamma_core::process::Cmd;

const READY_TIMEOUT: Duration = Duration::from_secs(15);
const STOP_TIMEOUT: Duration = Duration::from_secs(10);
const KILL_GRACE: Duration = Duration::from_secs(5);
const POLL_INTERVAL: Duration = Duration::from_millis(25);

struct ChildGuard(Child);

impl ChildGuard {
    fn kill_and_reap_bounded(&mut self, grace: Duration) {
        if self.0.kill().is_err() {
            // Already exited or could not be signalled: check once without blocking.
            let _ = self.0.try_wait();
            return;
        }
        let deadline = Instant::now() + grace;
        loop {
            match self.0.try_wait() {
                Ok(Some(_)) | Err(_) => return,
                Ok(None) if Instant::now() >= deadline => return,
                Ok(None) => std::thread::sleep(POLL_INTERVAL),
            }
        }
    }

    fn wait_bounded(&mut self, timeout: Duration, label: &str) -> ExitStatus {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(status) = self.0.try_wait().expect("try_wait") {
                return status;
            }
            if Instant::now() >= deadline {
                self.kill_and_reap_bounded(KILL_GRACE);
                panic!("{label} did not exit within {timeout:?}");
            }
            std::thread::sleep(POLL_INTERVAL);
        }
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_none() {
            self.kill_and_reap_bounded(KILL_GRACE);
        }
    }
}

fn read_line_bounded(stdout: std::process::ChildStdout, timeout: Duration) -> String {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        let res = reader.read_line(&mut line).map(|_| line);
        let _ = tx.send(res);
    });
    rx.recv_timeout(timeout)
        .unwrap_or_else(|_| panic!("tammad did not emit ready line within {timeout:?}"))
        .expect("read ready line")
}

fn stop_daemon_bounded(state_root: &Path, tmpdir: &str) {
    let mut stop = ChildGuard(
        Cmd::new(env!("CARGO_BIN_EXE_tammad"))
            .args(["stop", "--home"])
            .arg(state_root)
            .env("TMPDIR", tmpdir)
            .env("TAMMA_TEST_NO_OS_KEYCHAIN", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn tammad stop"),
    );
    let status = stop.wait_bounded(STOP_TIMEOUT, "tammad stop");
    assert!(status.success(), "tammad stop failed with {status}");
}

fn run_daemon_once(
    tmpdir: &str,
    keep_tmpdir: Option<&str>,
    desktop_notice: Option<&str>,
) -> String {
    let local_home = tempfile::Builder::new()
        .prefix("tammad-tmpdir-test-")
        .tempdir_in("/tmp")
        .expect("local temp dir under /tmp");
    let state_root = local_home.path().join("state");

    let mut cmd = Cmd::new(env!("CARGO_BIN_EXE_tammad"));
    cmd.args(["run", "--home"])
        .arg(&state_root)
        .env("TMPDIR", tmpdir)
        .env("TAMMA_TEST_NO_OS_KEYCHAIN", "1")
        .env("TAMMA_CONNECTORS_OFFLINE", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    match keep_tmpdir {
        Some(v) => {
            cmd.env(KEEP_TMPDIR_ENV, v);
        }
        None => {
            cmd.env_remove(KEEP_TMPDIR_ENV);
        }
    }
    match desktop_notice {
        Some(v) => {
            cmd.env(TMPDIR_REPLACED_SOURCE_ENV, v);
        }
        None => {
            cmd.env_remove(TMPDIR_REPLACED_SOURCE_ENV);
        }
    }
    let mut daemon = ChildGuard(cmd.spawn().expect("spawn tammad"));
    let stdout = daemon.0.stdout.take().expect("stdout pipe");
    let ready_line = read_line_bounded(stdout, READY_TIMEOUT);
    assert!(
        ready_line.contains("\"status\":\"ready\""),
        "expected tammad ready JSON, got: {ready_line:?}"
    );

    stop_daemon_bounded(&state_root, tmpdir);
    let status = daemon.wait_bounded(STOP_TIMEOUT, "tammad");
    assert!(status.success(), "tammad exited with {status}");

    let log_path = state_root.join("logs").join("tammad.jsonl");
    std::fs::read_to_string(&log_path).expect("read tammad.jsonl")
}

#[test]
fn tammad_replaces_volumes_tmpdir_at_startup() {
    let log_text = run_daemon_once("/Volumes/NonExistentTccVolume/tmp", None, None);
    assert!(
        log_text.contains("replaced TCC-protected TMPDIR with local macOS user temp directory"),
        "expected TMPDIR replacement log entry in tammad.jsonl:\n{log_text}"
    );
    assert!(
        log_text.contains("\"replaced_by\":\"daemon\""),
        "expected replaced_by=daemon in tammad.jsonl:\n{log_text}"
    );
    assert!(
        log_text.contains("\"source\":\"darwin_user_temp_dir\""),
        "expected darwin_user_temp_dir source in tammad.jsonl:\n{log_text}"
    );
    assert!(
        log_text.contains("\"opt_out\":\"TAMMA_KEEP_TMPDIR\""),
        "expected opt_out field in tammad.jsonl:\n{log_text}"
    );
}

#[test]
fn tammad_logs_desktop_tmpdir_replacement_notice() {
    let log_text = run_daemon_once("/tmp", None, Some("darwin_user_temp_dir"));
    assert!(
        log_text.contains("replaced TCC-protected TMPDIR with local macOS user temp directory"),
        "expected Desktop TMPDIR replacement log entry in tammad.jsonl:\n{log_text}"
    );
    assert!(
        log_text.contains("\"replaced_by\":\"desktop\""),
        "expected replaced_by=desktop in tammad.jsonl:\n{log_text}"
    );
    assert!(
        log_text.contains("\"source\":\"darwin_user_temp_dir\""),
        "expected darwin_user_temp_dir source in tammad.jsonl:\n{log_text}"
    );
    assert!(
        log_text.contains("\"opt_out\":\"TAMMA_KEEP_TMPDIR\""),
        "expected opt_out field in tammad.jsonl:\n{log_text}"
    );
}

#[test]
fn tammad_respects_keep_tmpdir_opt_out() {
    let log_text = run_daemon_once("/Volumes/NonExistentTccVolume/tmp", Some("1"), None);
    assert!(
        !log_text.contains("replaced TCC-protected TMPDIR"),
        "TAMMA_KEEP_TMPDIR=1 must not replace TMPDIR:\n{log_text}"
    );
}
