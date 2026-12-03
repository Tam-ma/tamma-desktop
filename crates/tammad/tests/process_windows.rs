//! Windows, against the real `tammad` binary: a daemon Desktop launched (`--desktop-child`)
//! drains and releases the state root once the app that launched it is gone; a command-line
//! daemon under the same circumstances keeps running.
#![cfg(windows)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::io::{BufRead, BufReader};
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use common::*;
use serde_json::{json, Value};
use tammad::Client;

/// Stops whatever daemon still serves `home` when a test ends, passed or failed.
struct StopOnDrop<'a>(&'a Path);

impl Drop for StopOnDrop<'_> {
    fn drop(&mut self) {
        let _ = Command::new(env!("CARGO_BIN_EXE_tammad"))
            .args(["stop", "--home"])
            .arg(self.0)
            .env_remove("TAMMA_HOME")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

/// Starts `tammad run --home <home> <extra>` under a throwaway `cmd` parent that stands in for
/// the app (it waits for the daemon), and returns that parent once the daemon answers.
async fn spawn_under_parent(home: &Path, extra: &str) -> Child {
    let mut parent = Command::new("cmd")
        .raw_arg(format!(
            "/d /s /c \"\"%TAMMA_TEST_TAMMAD%\" run --home \"%TAMMA_TEST_HOME%\" {extra}\""
        ))
        .env("TAMMA_TEST_TAMMAD", env!("CARGO_BIN_EXE_tammad"))
        .env("TAMMA_TEST_HOME", home)
        .env_remove("TAMMA_HOME")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let root = tamma_core::StateRoot::open(home).unwrap();
    // Generous: other tests start daemons in parallel.
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(info) = tammad::lock::read_pid_info(&root) {
            let hello = tokio::time::timeout(
                Duration::from_secs(2),
                Client::connect_and_hello(&info.endpoint, "test"),
            )
            .await;
            if matches!(hello, Ok(Ok(_))) {
                return parent;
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

async fn status(home: &Home) -> Value {
    let info = tammad::lock::read_pid_info(&home.root).expect("published");
    let mut c = tokio::time::timeout(
        Duration::from_secs(5),
        Client::connect_and_hello(&info.endpoint, "test"),
    )
    .await
    .expect("the daemon answers")
    .unwrap();
    c.call("daemon.status", json!({})).await.unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_desktop_child_stops_with_its_app_and_a_cli_daemon_does_not() {
    for desktop_child in [true, false] {
        let home = Home::new();
        let cleanup = StopOnDrop(home.dir.path());
        let extra = if desktop_child { "--desktop-child" } else { "" };
        let mut parent = spawn_under_parent(home.dir.path(), extra).await;
        let before = status(&home).await;
        assert_eq!(before["desktop_child"], desktop_child, "{before}");
        assert_eq!(
            before["parent_alive"],
            if desktop_child {
                json!(true)
            } else {
                Value::Null
            },
            "{before}"
        );

        // The app goes away without a word (crash, force quit). Nothing else on Windows tells
        // the daemon: it is not re-parented and its parent pid stays what it was.
        parent.kill().unwrap();
        parent.wait().unwrap();

        if desktop_child {
            // One poll interval to notice, then the bounded drain.
            let deadline = Instant::now() + Duration::from_secs(30);
            while home.root.pid_path().exists() {
                assert!(Instant::now() < deadline, "the service kept the state root");
                std::thread::sleep(Duration::from_millis(50));
            }
            // The lock is free: the next app's service takes it.
            let mut next = Command::new(env!("CARGO_BIN_EXE_tammad"))
                .args(["run", "--home"])
                .arg(home.dir.path())
                .env_remove("TAMMA_HOME")
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            let mut line = String::new();
            BufReader::new(next.stdout.take().unwrap())
                .read_line(&mut line)
                .unwrap();
            let line: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(line["status"], "ready", "{line}");
            drop(cleanup);
            let _ = next.wait();
        } else {
            std::thread::sleep(Duration::from_secs(3));
            let after = status(&home).await;
            assert_eq!(after["pid"], before["pid"], "a CLI daemon keeps running");
            assert_eq!(after["parent_alive"], Value::Null);
        }
    }
}
