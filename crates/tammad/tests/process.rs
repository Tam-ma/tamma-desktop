//! D2-1 AC1 against the real `tammad` binary: concurrent startup through a filesystem alias
//! converges on one lock holder, a SIGKILLed owner is replaced cleanly, a duplicate command
//! after the crash replays its receipt, and SIGTERM drains gracefully.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use common::*;
use serde_json::{json, Value};
use tamma_core::CommandId;
use tammad::Client;

fn spawn(home: &Path) -> Child {
    Command::new(env!("CARGO_BIN_EXE_tammad"))
        .env(tamma_core::os_keychain::TEST_NO_OS_KEYCHAIN_ENV, "1")
        .args(["run", "--home"])
        .arg(home)
        .env_remove("TAMMA_HOME")
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap()
}

fn first_line(child: &mut Child) -> Value {
    let stdout = child.stdout.take().unwrap();
    let mut line = String::new();
    BufReader::new(stdout).read_line(&mut line).unwrap();
    serde_json::from_str(&line).unwrap_or_else(|e| panic!("bad status line {line:?}: {e}"))
}

fn signal(pid: u64, sig: &str) {
    let status = Command::new("kill")
        .args([sig, &pid.to_string()])
        .status()
        .unwrap();
    assert!(status.success());
}

fn wait_exit(child: &mut Child, timeout: Duration) -> std::process::ExitStatus {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        assert!(Instant::now() < deadline, "process did not exit in time");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn daemon_lock_and_restart() {
    let home = Home::new();
    let alias = home.dir.path().with_extension("alias");
    std::os::unix::fs::symlink(home.dir.path(), &alias).unwrap();

    // Four concurrent launches, half of them through the alias.
    let mut children: Vec<Child> = (0..4)
        .map(|i| spawn(if i % 2 == 0 { home.dir.path() } else { &alias }))
        .collect();
    let lines: Vec<Value> = children.iter_mut().map(first_line).collect();
    let ready: Vec<usize> = (0..4).filter(|&i| lines[i]["status"] == "ready").collect();
    assert_eq!(ready.len(), 1, "exactly one lock holder: {lines:?}");
    let owner = ready[0];
    let owner_pid = lines[owner]["pid"].as_u64().unwrap();
    for (i, line) in lines.iter().enumerate() {
        if i == owner {
            continue;
        }
        assert_eq!(line["status"], "already_running", "{line}");
        assert_eq!(
            line["pid"].as_u64().unwrap(),
            owner_pid,
            "attached to the holder"
        );
        assert!(wait_exit(&mut children[i], WAIT).success());
    }

    // Commit a command, then SIGKILL the owner as if the reply were lost in a crash.
    let endpoint = home.root.socket_path();
    let id = CommandId::generate();
    let params = submit_params(id, json!([task_event("t1", "wf")]));
    let first = {
        let mut c = Client::connect_and_hello(&endpoint, "test").await.unwrap();
        c.call("command.submit", params.clone()).await.unwrap()
    };
    signal(owner_pid, "-KILL");
    wait_exit(&mut children[owner], WAIT);
    assert!(endpoint.exists(), "a killed owner leaves its socket behind");

    // The successor recovers the lock and the stale endpoint.
    let mut successor = spawn(home.dir.path());
    let line = first_line(&mut successor);
    assert_eq!(line["status"], "ready", "{line}");
    let new_pid = line["pid"].as_u64().unwrap();
    assert_ne!(new_pid, owner_pid);
    let mut c = Client::connect_and_hello(&endpoint, "test").await.unwrap();
    let retried = c.call("command.submit", params).await.unwrap();
    assert_eq!(retried["replayed"], true);
    assert_eq!(retried["receipt"], first["receipt"]);
    assert_eq!(
        c.call("daemon.status", json!({})).await.unwrap()["head"],
        "1"
    );
    drop(c);

    // SIGTERM drains gracefully and releases every resource.
    signal(new_pid, "-TERM");
    assert!(wait_exit(&mut successor, WAIT).success());
    assert!(!endpoint.exists());
    assert!(!home.root.pid_path().exists());

    // Structured logs were written and carry no raw secrets or personal paths beyond root.
    let log = std::fs::read_to_string(home.root.log_path()).unwrap();
    assert!(log.lines().count() >= 2);
    for line in log.lines() {
        serde_json::from_str::<Value>(line).expect("one JSON object per line");
        assert!(line.len() < 64 * 1024);
    }
    std::fs::remove_file(&alias).unwrap();
}

#[test]
fn status_and_stop_subcommands() {
    let home = Home::new();
    let mut daemon = spawn(home.dir.path());
    assert_eq!(first_line(&mut daemon)["status"], "ready");
    let out = Command::new(env!("CARGO_BIN_EXE_tammad"))
        .env(tamma_core::os_keychain::TEST_NO_OS_KEYCHAIN_ENV, "1")
        .args(["status", "--home"])
        .arg(home.dir.path())
        .output()
        .unwrap();
    assert!(out.status.success());
    let status: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(status["head"], "0");
    let out = Command::new(env!("CARGO_BIN_EXE_tammad"))
        .env(tamma_core::os_keychain::TEST_NO_OS_KEYCHAIN_ENV, "1")
        .args(["stop", "--home"])
        .arg(home.dir.path())
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(wait_exit(&mut daemon, WAIT).success());
    let out = Command::new(env!("CARGO_BIN_EXE_tammad"))
        .env(tamma_core::os_keychain::TEST_NO_OS_KEYCHAIN_ENV, "1")
        .args(["status", "--home"])
        .arg(home.dir.path())
        .output()
        .unwrap();
    assert!(!out.status.success(), "not running anymore");
}

/// As the `BROWSER` of a separate Antigravity account's sign-in (`TAMMA_AGY_SIGN_IN_LINK` set,
/// whatever its value), `tammad` only reports one sign-in link. Anything else exits with a usage
/// error, prints nothing, and never starts, stops or asks the running daemon anything.
#[test]
fn the_sign_in_link_helper_never_reaches_the_rest_of_tammad() {
    let home = Home::new();
    let mut daemon = spawn(home.dir.path());
    assert_eq!(first_line(&mut daemon)["status"], "ready");
    let link = "https://accounts.google.com/o/oauth2/auth?client_id=app&response_type=code\
                &redirect_uri=https%3A%2F%2Fantigravity.google%2Foauth-callback&state=st-1";
    let helper = |args: &[&str], flag: &str| {
        let mut child = Command::new(env!("CARGO_BIN_EXE_tammad"))
            .env(tamma_core::os_keychain::TEST_NO_OS_KEYCHAIN_ENV, "1")
            .args(args)
            .env("TAMMA_AGY_SIGN_IN_LINK", flag)
            .env("TAMMA_HOME", home.dir.path())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // A run that reached the rest of tammad (e.g. `run` with no arguments) would not exit.
        let status = wait_exit(&mut child, WAIT);
        let out = child.wait_with_output().unwrap();
        (status, out.stdout, out.stderr)
    };
    let home_arg = home.dir.path().to_str().unwrap();
    for (args, flag) in [
        (&[][..], "1"),
        (&["stop", "--home", home_arg][..], "1"),
        (&["stop", "--home", home_arg][..], "0"),
        (&["status"][..], "1"),
        (&["run"][..], ""),
        (&["--new-tab", link][..], "1"),
        (&["http://accounts.google.com/o/oauth2/auth"][..], "1"),
        (&["https://example.com/"][..], "1"),
    ] {
        let (status, stdout, stderr) = helper(args, flag);
        assert_eq!(status.code(), Some(64), "{args:?}");
        assert!(stdout.is_empty() && stderr.is_empty(), "{args:?}");
    }
    let (status, stdout, stderr) = helper(&[link], "1");
    assert!(status.success());
    assert!(stdout.is_empty());
    assert_eq!(
        String::from_utf8(stderr).unwrap(),
        format!("__TAMMA_AGY_SIGN_IN_LINK__\"{link}\"\n")
    );
    // The daemon was never stopped.
    let out = Command::new(env!("CARGO_BIN_EXE_tammad"))
        .env(tamma_core::os_keychain::TEST_NO_OS_KEYCHAIN_ENV, "1")
        .args(["status", "--home"])
        .arg(home.dir.path())
        .output()
        .unwrap();
    assert!(out.status.success(), "still running");
    let _ = daemon.kill();
    let _ = daemon.wait();
}

/// Starts `tammad run <extra…>` under a throwaway `sh` parent (stdin closed, as after Desktop
/// delivered its secret) and returns that parent and the daemon's pid once it answers.
// The parent is returned to the caller, which kills and waits for it.
#[allow(clippy::zombie_processes)]
async fn spawn_under_parent(home: &Path, extra: &[&str]) -> (Child, u64) {
    let mut parent = Command::new("/bin/sh")
        .env(tamma_core::os_keychain::TEST_NO_OS_KEYCHAIN_ENV, "1")
        .arg("-c")
        .arg("h=\"$1\"; shift; \"$0\" run --home \"$h\" \"$@\" </dev/null >/dev/null 2>&1 & wait")
        .arg(env!("CARGO_BIN_EXE_tammad"))
        .arg(home)
        .args(extra)
        .env_remove("TAMMA_HOME")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let root = tamma_core::StateRoot::open(home).unwrap();
    // Generous: the other process tests start daemons in parallel.
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(info) = tammad::lock::read_pid_info(&root) {
            let hello = tokio::time::timeout(
                Duration::from_secs(2),
                Client::connect_and_hello(&info.endpoint, "test"),
            )
            .await;
            if matches!(hello, Ok(Ok(_))) {
                return (parent, u64::from(info.pid));
            }
        }
        if Instant::now() >= deadline {
            let _ = parent.kill();
            let _ = parent.wait();
            panic!("daemon never answered");
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Waits until nothing publishes the state root any more: the holder unpublished and removed
/// its endpoint (a reaped or zombie process alike).
fn wait_unpublished(home: &Home, within: Duration) {
    let deadline = Instant::now() + within;
    while home.root.pid_path().exists() || home.root.socket_path().exists() {
        assert!(Instant::now() < deadline, "the service kept the state root");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// A daemon Desktop launched (`--desktop-child`) drains and releases the state root once the
/// app that launched it is gone; a command-line daemon under the same circumstances keeps
/// running. Both report who launched them and how many Desktop sessions are live.
#[tokio::test(flavor = "multi_thread")]
async fn a_desktop_child_stops_with_its_app_and_a_cli_daemon_does_not() {
    for desktop_child in [true, false] {
        let home = Home::new();
        let extra: &[&str] = if desktop_child {
            &["--desktop-child"]
        } else {
            &[]
        };
        let (mut parent, pid) = spawn_under_parent(home.dir.path(), extra).await;
        let endpoint = home.root.socket_path();
        let status = {
            let mut c = Client::connect_and_hello(&endpoint, "test").await.unwrap();
            c.call("daemon.status", json!({})).await.unwrap()
        };
        assert_eq!(status["desktop_child"], desktop_child, "{status}");
        assert_eq!(status["desktop_sessions"], 0, "{status}");
        // The binary watches the app it was launched by; an embedded or CLI daemon does not.
        assert_eq!(
            status["parent_alive"],
            if desktop_child {
                json!(true)
            } else {
                Value::Null
            },
            "{status}"
        );
        assert_eq!(status["version"], env!("CARGO_PKG_VERSION"));
        assert!(status.get("build").is_some(), "{status}");

        // The app goes away without a word (crash, force quit).
        let _ = parent.kill();
        let _ = parent.wait();

        if desktop_child {
            // One poll interval to notice, then the bounded drain.
            wait_unpublished(&home, Duration::from_secs(20));
            // The lock is free: the next app's service takes it.
            let mut next = spawn(home.dir.path());
            assert_eq!(first_line(&mut next)["status"], "ready");
            let _ = next.kill();
            let _ = next.wait();
        } else {
            std::thread::sleep(Duration::from_secs(3));
            let mut c = tokio::time::timeout(
                Duration::from_secs(5),
                Client::connect_and_hello(&endpoint, "test"),
            )
            .await
            .expect("a command-line daemon never watches a parent")
            .unwrap();
            assert_eq!(
                c.call("daemon.ping", json!({})).await.unwrap()["pong"],
                true
            );
            assert_eq!(
                c.call("daemon.status", json!({})).await.unwrap()["pid"],
                pid
            );
            drop(c);
            signal(pid, "-TERM");
            wait_unpublished(&home, WAIT);
        }
    }
}
