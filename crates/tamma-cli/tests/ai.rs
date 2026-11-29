//! `tamma ai …` against a real daemon and a loopback mock Brain: Free mode refuses remote
//! runs locally (exit 4, zero Brain requests), `login --token-stdin` never needs the value on
//! the command line, and a paid run with sub-workflows completes end to end.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::io::Write as _;
use std::process::Stdio;
use std::time::Duration;

use common::*;
use serde_json::{json, Value};
use tamma_brain_client::mock::MockBrain;
use tamma_brain_client::RetryPolicy;

const MARKER: &str = "SENTINEL-cli-91d0-BRIEF";

fn ok(out: &std::process::Output) -> Value {
    assert_eq!(
        code(out),
        0,
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    stdout_json(out)
}

async fn login_stdin(home: &std::path::Path, material: &str) -> std::process::Output {
    let home = home.to_path_buf();
    let material = material.to_owned();
    tokio::task::spawn_blocking(move || {
        let mut child = tamma_cmd(&home, &["ai", "login", "--token-stdin", "--json"])
            .env_remove("TAMMA_SEAT_JWT")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(format!("{material}\n").as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    })
    .await
    .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tamma_ai_free_and_paid_flows() {
    let fixture = "h.e30.s";
    let mock = MockBrain::start(fixture, MARKER).await.unwrap();
    let home = Home::new();
    let mut cfg = tammad::DaemonConfig::new(home.root.clone());
    cfg.brain.url_override = None;
    cfg.brain.retry = RetryPolicy {
        attempts: 2,
        base: Duration::from_millis(5),
        max: Duration::from_millis(20),
    };
    let daemon = tammad::start(cfg).await.unwrap();
    let p = home.path();

    let v = ok(&tamma_async(p, &["ai", "status", "--json"]).await);
    assert_eq!(v["command"], "ai.status");
    assert_eq!(v["mode"], "free_basic_local");
    assert_eq!(v["tamma_ai_enabled"], false);
    let human = tamma_async(p, &["ai", "status"]).await;
    assert!(String::from_utf8_lossy(&human.stdout).contains("Tamma AI: OFF"));

    // Point the daemon at the mock (operator config; the CLI never takes a URL with a value
    // that could be confused for a credential).
    let mut c = client(&daemon).await;
    c.call("brain.configure", json!({"brain_url": mock.url()}))
        .await
        .unwrap();

    // `login` without stdin / env is a usage error; the value is never an argument.
    let out = tamma_cmd(p, &["ai", "login", "--json"])
        .env_remove("TAMMA_SEAT_JWT")
        .output()
        .unwrap();
    assert_eq!(code(&out), 2);
    let v = ok(&login_stdin(p, fixture).await);
    assert_eq!(v["command"], "ai.login");
    assert_eq!(v["signed_in"], true);
    assert!(!v.to_string().contains(fixture));

    // Free mode: exit 4 (auth/entitlement) and zero Brain requests.
    let out = tamma_async(
        p,
        &[
            "ai",
            "run",
            "start",
            "feature.v1",
            "--title",
            "Fix",
            "--json",
        ],
    )
    .await;
    assert_eq!(code(&out), 4, "{}", String::from_utf8_lossy(&out.stdout));
    let err = stdout_json(&out);
    assert_eq!(err["error"]["daemonCode"], "ENTITLEMENT.TAMMA_AI_REQUIRED");
    assert_eq!(mock.request_count(), 0);

    let v = ok(&tamma_async(p, &["ai", "enable", "--json"]).await);
    assert_eq!(v["mode"], "paid_tamma_ai");
    let v = ok(&tamma_async(p, &["ai", "device", "register", "--label", "ci", "--json"]).await);
    assert_eq!(v["device_registered"], true);

    let v = ok(&tamma_async(
        p,
        &[
            "ai",
            "run",
            "start",
            "feature.v1",
            "--title",
            "Fix retry loop",
            "--summary",
            "Backoff never resets",
            "--label",
            "bug",
            "--language",
            "rust",
            "--wait",
            "--json",
        ],
    )
    .await);
    assert_eq!(v["command"], "ai.run.start");
    assert_eq!(v["status"], "completed", "{v}");
    assert_eq!(v["children"].as_array().unwrap().len(), 2);
    assert!(!v.to_string().contains(MARKER));
    let run_id = v["run_id"].as_str().unwrap().to_owned();

    let v = ok(&tamma_async(p, &["ai", "run", "status", &run_id, "--json"]).await);
    assert_eq!(v["children_completed"], 2);
    let v = ok(&tamma_async(p, &["ai", "run", "list", "--json"]).await);
    assert_eq!(v["count"], 3);
    let v = ok(&tamma_async(p, &["ai", "run", "cancel", &run_id, "--json"]).await);
    assert_eq!(v["cancelled"], false);

    let v = ok(&tamma_async(p, &["ai", "disable", "--json"]).await);
    assert_eq!(v["mode"], "free_basic_local");
    let v = ok(&tamma_async(p, &["ai", "logout", "--json"]).await);
    assert_eq!(v["signed_in"], false);

    drop(c);
    daemon.shutdown().await;
}
