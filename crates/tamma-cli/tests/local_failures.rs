//! File, process and transport errors must reach callers as stable CLI errors.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
mod common;
use serde_json::Value;
use std::process::{Command, Output, Stdio};

fn error(output: Output, code: i32, fragment: &str) {
    assert_eq!(common::code(&output), code, "{fragment}");
    let body: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(
        body["error"]["message"]
            .as_str()
            .is_some_and(|m| m.contains(fragment)),
        "{fragment}"
    );
}

#[test]
fn hook_cleanup_resolves_only_the_configured_disposable_user_folder() {
    let dir = tempfile::tempdir().unwrap();
    let registry = dir.path().join(".tamma/hooks/pre-commit.json");
    std::fs::create_dir_all(registry.parent().unwrap()).unwrap();
    std::fs::write(&registry, b"{").unwrap();
    for variable in ["HOME", "USERPROFILE"] {
        let out = Command::new(env!("CARGO_BIN_EXE_tamma"))
            .args(["--json", "hooks", "remove", "--all"])
            .env_remove("TAMMA_HOME")
            .env("TAMMA_TEST_NO_OS_KEYCHAIN", "1")
            .env("HOME", "")
            .env("USERPROFILE", "")
            .env(variable, dir.path())
            .output()
            .unwrap();
        error(out, 3, "hook list can't be read");
        assert!(std::fs::read(&registry).unwrap() == b"{");
    }
    let out = Command::new(env!("CARGO_BIN_EXE_tamma"))
        .args(["--json", "hooks", "remove", "--all"])
        .env_remove("TAMMA_HOME")
        .env("TAMMA_TEST_NO_OS_KEYCHAIN", "1")
        .env("HOME", "")
        .env_remove("USERPROFILE")
        .output()
        .unwrap();
    error(out, 2, "set TAMMA_HOME");
}

#[cfg(unix)]
#[test]
fn a_read_only_hook_registry_preserves_the_stored_switch() {
    use std::os::unix::fs::PermissionsExt;
    let home = common::Home::new();
    let dir = home.path().join("hooks");
    let path = dir.join("pre-commit.json");
    std::fs::create_dir_all(&dir).unwrap();
    let before = br#"{"enabled":false}"#;
    std::fs::write(&path, before).unwrap();
    let perms = std::fs::metadata(&dir).unwrap().permissions();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).unwrap();
    // Privileged test runners can still write to the directory.
    let probe = dir.join("probe");
    let writable = std::fs::File::create(probe).is_ok();
    let out = common::tamma(home.path(), &["--json", "hooks", "remove", "--all"]);
    std::fs::set_permissions(&dir, perms).unwrap();
    if writable {
        assert!(out.status.success());
    } else {
        error(out, 1, "hook list can't be saved");
        assert!(std::fs::read(path).unwrap() == before);
    }
}

#[test]
fn the_hook_refuses_to_pass_a_commit_when_git_is_missing() {
    let dir = tempfile::tempdir().unwrap();
    let out = common::tamma_cmd(dir.path(), &["--json", "hook", "pre-commit"])
        .current_dir(dir.path())
        .env_remove("GIT_EXEC_PATH")
        .env("PATH", dir.path())
        .output()
        .unwrap();
    assert_eq!(common::code(&out), 5);
    assert!(serde_json::from_slice::<Value>(&out.stdout).unwrap()["outcome"] == "failed");
}

#[tokio::test]
async fn an_unusable_bootstrap_lock_is_reported_before_starting_a_daemon() {
    use tamma_cli::session::{bootstrap_lock_path, BootstrapLock};
    let home = common::Home::new();
    std::fs::create_dir(bootstrap_lock_path(&home.root)).unwrap();
    let unavailable = BootstrapLock::acquire(&home.root, std::time::Duration::ZERO)
        .await
        .err()
        .unwrap();
    assert_eq!(unavailable.exit, tamma_cli::exit::Exit::Unavailable);
    assert!(unavailable.message.contains("cannot open bootstrap lock"));
    assert!(!home.root.pid_path().exists());
}

#[test]
fn an_unstartable_daemon_executable_reports_the_daemon_log_location() {
    let dir = tempfile::tempdir().unwrap();
    let out = common::tamma_cmd(dir.path(), &["--json", "daemon", "start"])
        .env("TAMMA_DAEMON_BIN", dir.path().join("missing-program"))
        .env_remove("TAMMA_NO_BOOTSTRAP")
        .output()
        .unwrap();
    error(out, 5, "daemon log");
}

#[cfg(unix)]
#[test]
fn io_errors_before_protocol_startup_have_the_expected_exit_code() {
    let home = common::Home::new();
    for (args, code, fragment) in [
        (
            vec!["daemon", "run", "--user-session-stdin"],
            2,
            "session secret from stdin",
        ),
        (vec!["mcp"], 1, "mcp stdio failed"),
        (vec!["ai", "login", "--token-stdin"], 2, "reading stdin"),
    ] {
        let input = std::fs::File::open(home.path()).unwrap();
        let mut cmd = common::tamma_cmd(home.path(), &["--json"]);
        let out = cmd.args(args).stdin(Stdio::from(input)).output().unwrap();
        error(out, code, fragment);
    }
}

#[tokio::test]
async fn unreadable_answer_inputs_and_invalid_cursors_return_usage_errors() {
    let home = common::Home::new();
    let daemon = home.start().await;
    let big = u64::MAX.to_string();
    for (args, fragment) in [
        (
            vec!["replay", "", "--after-seq", "0"],
            "invalid workflow id",
        ),
        (vec!["replay", "wf", "--after-seq", &big], "sequence"),
        (vec!["replay", "wf", "--through-seq", &big], "sequence"),
        (vec!["logs", "--workflow", ""], "invalid workflow id"),
        (vec!["logs", "--after-seq", &big], "sequence"),
        (vec!["attach", "", "--no-tui"], "invalid workflow id"),
        (
            vec![
                "ai",
                "run",
                "respond",
                "run",
                "wait",
                "yes",
                "--answered-by",
                "user",
                "--answer-file",
                home.path().to_str().unwrap(),
            ],
            "reading the answer file",
        ),
    ] {
        let mut args = args;
        args.insert(0, "--json");
        error(common::tamma_async(home.path(), &args).await, 2, fragment);
    }
    #[cfg(unix)]
    {
        let input = std::fs::File::open(home.path()).unwrap();
        let mut cmd = common::tamma_cmd(
            home.path(),
            &[
                "--json",
                "ai",
                "run",
                "respond",
                "run",
                "wait",
                "yes",
                "--answered-by",
                "user",
                "--answer-stdin",
            ],
        );
        let out = tokio::task::spawn_blocking(move || cmd.stdin(input).output().unwrap())
            .await
            .unwrap();
        error(out, 2, "reading stdin");
    }
    daemon.shutdown().await;
}

#[test]
fn logs_return_plain_text_as_raw_records_and_preserve_valid_json() {
    let home = common::Home::new();
    let path = home.root.log_path();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, b"plain fixture line\n{\"line\":12}\n").unwrap();
    let out = common::tamma(home.path(), &["--json", "daemon", "logs"]);
    assert!(out.status.success());
    let records: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(
        records["lines"][0]["raw"] == "plain fixture line" && records["lines"][1]["line"] == 12
    );
}

#[test]
fn unreadable_enrollment_sources_fail_before_contacting_the_daemon() {
    let dir = tempfile::tempdir().unwrap();
    tamma_core::unattended::init(Some(dir.path())).unwrap();
    let input = dir.path().join("invalid-text");
    std::fs::write(&input, [0xff]).unwrap();
    let args = ["--json", "unattended", "enroll"];
    let out = common::tamma_cmd(dir.path(), &args)
        .arg("--code-file")
        .arg(&input)
        .output()
        .unwrap();
    error(out, 2, "cannot read the enrollment code file");
    let out = common::tamma_cmd(dir.path(), &args)
        .arg("--code-stdin")
        .stdin(std::fs::File::open(input).unwrap())
        .output()
        .unwrap();
    error(out, 2, "cannot read the enrollment code from stdin");
}

#[cfg(unix)]
#[tokio::test]
async fn desktop_launch_failure_returns_the_resumable_workflow_route() {
    let home = common::Home::new();
    let daemon = home.start().await;
    let mut client = common::client(&daemon).await;
    common::submit(
        &mut client,
        "WORKFLOW.START.COMPLETED",
        serde_json::json!({"workflow_id":"wf","status":"running"}),
        serde_json::json!([{"key":"workflowId","value":"wf"}]),
    )
    .await;
    let mut cmd = common::tamma_cmd(home.path(), &["--json", "handoff", "desktop", "wf"]);
    cmd.env("PATH", home.path());
    let out = tokio::task::spawn_blocking(move || cmd.output().unwrap())
        .await
        .unwrap();
    assert_eq!(common::code(&out), 1);
    let data: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(data["error"]["workflowId"] == "wf");
    assert!(data["error"]["message"]
        .as_str()
        .unwrap()
        .contains("tamma://"));
    daemon.shutdown().await;
}

#[tokio::test]
async fn rejecting_a_pending_approval_persists_feedback_on_its_workflow() {
    use tamma_cli::model::{self, Decision};
    let home = common::Home::new();
    let daemon = home.start().await;
    let mut client = common::client(&daemon).await;
    common::submit(
        &mut client,
        "APPROVAL.REQUEST.PENDING",
        serde_json::json!({"approval_id":"review","workflow_id":"wf"}),
        serde_json::json!([{"key":"workflowId","value":"wf"}]),
    )
    .await;
    let item = model::load(&mut client)
        .await
        .unwrap()
        .pending_decisions()
        .pop()
        .unwrap();
    model::decide(
        &mut client,
        &item,
        Decision::Reject,
        Some("revise the plan"),
    )
    .await
    .unwrap();
    let refreshed = model::load(&mut client).await.unwrap();
    assert!(refreshed.pending_decisions().is_empty());
    let history = client
        .call("events.replay", serde_json::json!({"after_seq":"0"}))
        .await
        .unwrap();
    let decided = history["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["type"] == "APPROVAL.RESPOND.COMPLETED")
        .unwrap();
    assert!(
        decided["payload"]["feedback"] == "revise the plan"
            && decided["payload"]["workflow_id"] == "wf"
            && decided["payload"]["status"] == "rejected"
    );
    daemon.shutdown().await;
}

#[cfg(unix)]
#[test]
fn following_daemon_log_completes_partial_lines_and_handles_rotation() {
    use std::io::{BufRead, BufReader, Write};
    use std::time::Duration;
    let home = common::Home::new();
    let path = home.root.log_path();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, b"initial record\n").unwrap();
    let mut child = common::tamma_cmd(home.path(), &["daemon", "logs", "--follow"])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    let (send, recv) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if send.send(line).is_err() {
                break;
            }
        }
    });
    let observed = (|| -> Option<()> {
        let next = || recv.recv_timeout(Duration::from_secs(10)).ok();
        if next()?.as_str() != "initial record" {
            return None;
        }
        let mut append = std::fs::OpenOptions::new().append(true).open(&path).ok()?;
        append.write_all(b"ready\npartial").ok()?;
        if next()?.as_str() != "ready" {
            return None;
        }
        append.write_all(b" line\n").ok()?;
        if next()?.as_str() != "partial line" {
            return None;
        }
        std::fs::write(&path, b"new\n").ok()?;
        (next()?.as_str() == "new").then_some(())
    })();
    let signal = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap();
    let status = child.wait().unwrap();
    reader.join().unwrap();
    assert!(observed.is_some() && signal.success() && status.success());
}

#[tokio::test]
async fn stale_daemon_metadata_returns_a_retryable_connection_error() {
    let home = common::Home::new();
    let daemon = home.start().await;
    let metadata = std::fs::read(home.root.pid_path()).unwrap();
    daemon.shutdown().await;
    std::fs::write(home.root.pid_path(), metadata).unwrap();
    let err = tamma_cli::session::try_attach(&home.root)
        .await
        .err()
        .unwrap();
    assert!(
        err.exit == tamma_cli::exit::Exit::Unavailable
            && err.message.contains("cannot reach tammad")
    );
}
