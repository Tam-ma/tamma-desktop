//! #207: in a benchmark data folder (unattended origin: a kit's marker or seal, decided once at
//! daemon start) a plain local client may answer a Tamma AI question (`brain.run.respond`)
//! without Tamma Desktop. Agent processes never may, Desktop folders still need Desktop's
//! session, and a seal file written after start opens nothing.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use serde_json::{json, Value};
use tamma_core::StateRoot;
use tammad::{Client, CODE_AGENT_FORBIDDEN, CODE_USER_SESSION_REQUIRED};

fn answer() -> Value {
    json!({"run_id": "run-1", "wait_id": "wait-1", "choice": "approve"})
}

/// The gate's code for a refused answer, or `None` when the gate let the call through (it
/// may still fail later, e.g. Tamma AI is off in a fresh folder).
async fn gate(client: &mut Client) -> Option<String> {
    match client.call("brain.run.respond", answer()).await {
        Ok(_) => None,
        Err(e) => e
            .rpc()
            .and_then(|r| r.data.as_ref())
            .and_then(|d| d["code"].as_str())
            .filter(|c| [CODE_USER_SESSION_REQUIRED, CODE_AGENT_FORBIDDEN].contains(c))
            .map(str::to_owned),
    }
}

async fn plain(daemon: &tammad::RunningDaemon) -> Client {
    Client::connect_and_hello(daemon.endpoint(), "kit")
        .await
        .unwrap()
}

/// A new benchmark folder: marked by the kit (`tamma unattended init`).
fn benchmark_folder(dir: &tempfile::TempDir) -> StateRoot {
    let home = tamma_core::unattended::init(Some(&dir.path().join("h"))).unwrap();
    StateRoot::open(&home).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_plain_client_answers_in_a_sealed_benchmark_folder_but_an_agent_never() {
    let dir = tempfile::Builder::new().prefix("ua").tempdir().unwrap();
    let root = benchmark_folder(&dir);
    // Runs have started: the folder is sealed (the marker is gone, the origin stays).
    tamma_core::unattended::seal(root.path()).unwrap();
    let daemon = tammad::start(tammad::DaemonConfig::new(root))
        .await
        .unwrap();
    let mut kit = plain(&daemon).await;
    assert_eq!(gate(&mut kit).await, None);

    // An agent process (this test process plays one) is refused all the same.
    let _agent = daemon.agent_pids().register(std::process::id());
    assert_eq!(gate(&mut kit).await.as_deref(), Some(CODE_AGENT_FORBIDDEN));
    daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_desktop_folder_needs_desktop_even_with_a_seal_written_later() {
    // A folder Desktop opened (it removed the kit's marker) stays Desktop's.
    let dir = tempfile::Builder::new().prefix("ub").tempdir().unwrap();
    let root = benchmark_folder(&dir);
    let path = root.path().to_path_buf();
    let cfg = tammad::DaemonConfig::new(root)
        .with_user_session_secret(Some(tammad::UserSessionSecret::generate()));
    let daemon = tammad::start(cfg).await.unwrap();
    assert!(!tamma_core::unattended::origin(&path));
    let mut client = plain(&daemon).await;
    assert_eq!(
        gate(&mut client).await.as_deref(),
        Some(CODE_USER_SESSION_REQUIRED)
    );
    daemon.shutdown().await;

    // An ordinary folder, and a seal forged after the daemon started: still refused. The
    // origin is decided once at start, never re-read per request.
    let home = common::Home::new();
    let daemon = tammad::start(tammad::DaemonConfig::new(home.root.clone()))
        .await
        .unwrap();
    let mut client = plain(&daemon).await;
    assert_eq!(
        gate(&mut client).await.as_deref(),
        Some(CODE_USER_SESSION_REQUIRED)
    );
    tamma_core::unattended::seal(home.root.path()).unwrap();
    assert!(tamma_core::unattended::origin(home.root.path()));
    assert_eq!(
        gate(&mut client).await.as_deref(),
        Some(CODE_USER_SESSION_REQUIRED)
    );
    daemon.shutdown().await;
}
