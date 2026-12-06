//! #206: benchmark mode (per-run Jev act thresholds and context mode) is decided once at
//! daemon start from the folder's unattended origin. It keeps working after the folder is
//! sealed (the first turn has started and the kit's marker is gone), also across a restart,
//! and a normal folder never gets it.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use serde_json::{json, Value};
use tamma_core::StateRoot;
use tammad::{Client, CODE_USER_SESSION_REQUIRED};

fn chat(run: &str) -> Value {
    json!({"project_id": "shop", "text": "Start.", "run_id": run,
        "jev": {"context_mode": "abstract", "thresholds": {"P4": {"ask": 0.7}}}})
}

async fn plain(daemon: &tammad::RunningDaemon) -> Client {
    Client::connect_and_hello(daemon.endpoint(), "kit")
        .await
        .unwrap()
}

/// Starts a benchmark run. The turn after it may still fail (no accounts in a fresh folder);
/// only the gate and the run's Jev settings matter here.
async fn start_run(client: &mut Client, run: &str) -> Result<(), String> {
    match client.call("orc.chat", chat(run)).await {
        Ok(_) => Ok(()),
        Err(e) => {
            let gated = e
                .rpc()
                .and_then(|r| r.data.as_ref())
                .and_then(|d| d["code"].as_str())
                .map(str::to_owned);
            let text = e.to_string();
            match gated {
                Some(code) => Err(code),
                None if text.contains("jev.") => Err(text),
                None => Ok(()),
            }
        }
    }
}

async fn run_settings(client: &mut Client, run: &str) -> Value {
    client
        .call("decision.jev_calls", json!({"run_id": run}))
        .await
        .unwrap()["settings"]
        .clone()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn benchmark_mode_still_works_after_the_folder_is_sealed() {
    let dir = tempfile::Builder::new().prefix("bj").tempdir().unwrap();
    let home = tamma_core::unattended::init(Some(&dir.path().join("h"))).unwrap();
    let root = StateRoot::open(&home).unwrap();
    let daemon = tammad::start(tammad::DaemonConfig::new(root.clone()))
        .await
        .unwrap();
    // The first turn starts: the folder is sealed and the kit's marker is removed.
    daemon.agent_pids().ensure_sealed().unwrap();
    assert!(tamma_core::unattended::check(&home).is_err());
    assert!(tamma_core::unattended::origin(&home));

    let mut kit = plain(&daemon).await;
    start_run(&mut kit, "bench-1").await.unwrap();
    let settings = run_settings(&mut kit, "bench-1").await;
    assert_eq!(settings["context_mode"], "abstract");
    assert_eq!(settings["thresholds"]["P4"]["ask"], 0.7);
    daemon.shutdown().await;

    // After a restart in the sealed folder it is still a benchmark folder.
    let daemon = tammad::start(tammad::DaemonConfig::new(root))
        .await
        .unwrap();
    let mut kit = plain(&daemon).await;
    start_run(&mut kit, "bench-2").await.unwrap();
    assert_eq!(
        run_settings(&mut kit, "bench-2").await["context_mode"],
        "abstract"
    );
    daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_normal_folder_never_gets_benchmark_mode() {
    let home = common::Home::new();
    let daemon = tammad::start(tammad::DaemonConfig::new(home.root.clone()))
        .await
        .unwrap();
    let mut client = plain(&daemon).await;
    assert_eq!(
        start_run(&mut client, "bench-1").await,
        Err(CODE_USER_SESSION_REQUIRED.to_owned())
    );
    // A seal forged after start changes nothing: the origin is read once.
    tamma_core::unattended::seal(home.root.path()).unwrap();
    assert_eq!(
        start_run(&mut client, "bench-1").await,
        Err(CODE_USER_SESSION_REQUIRED.to_owned())
    );
    assert_eq!(run_settings(&mut client, "bench-1").await, Value::Null);
    daemon.shutdown().await;
}
