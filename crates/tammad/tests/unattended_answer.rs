//! #207 / #216 / #247: in a benchmark data folder (unattended origin: a kit's marker or seal,
//! decided once at daemon start) a plain local client may answer a Tamma AI question
//! (`brain.run.respond`), a tool approval (`provider.turn.approval.respond`), a workflow gate
//! (`task.respond`, the project's test command question included) or Tamma's proposal to
//! start a run (`orc.approve_start`) without Tamma Desktop. It never sets a project's test
//! command itself. Agent processes never may, Desktop folders still need Desktop's session,
//! and a seal file written after start opens nothing.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use serde_json::{json, Value};
use tamma_core::{CommandId, StateRoot};
use tammad::{Client, CODE_AGENT_FORBIDDEN, CODE_USER_SESSION_REQUIRED};

fn answer() -> Value {
    json!({"run_id": "run-1", "wait_id": "wait-1", "choice": "approve", "answered_by": "user"})
}

/// A tool approval, a workflow gate and a start proposal that do not exist: the gate decides
/// before the method finds that out.
fn other_answers() -> [(&'static str, Value); 3] {
    [
        (
            "orc.approve_start",
            json!({"project_id": "p-missing", "proposal_id": "m-missing"}),
        ),
        (
            "provider.turn.approval.respond",
            json!({"turn_id": "turn-missing", "request_id": "req-1", "decision": "allow_once"}),
        ),
        (
            "task.respond",
            json!({
                "task_id": "task-missing",
                "expected_revision": 1,
                "command_id": CommandId::generate().to_string(),
                "response": "accept",
            }),
        ),
    ]
}

/// The gate's code for a refused answer, or `None` when the gate let the call through (it
/// may still fail later, e.g. Tamma AI is off in a fresh folder).
async fn gate(client: &mut Client) -> Option<String> {
    gate_on(client, "brain.run.respond", answer()).await
}

async fn gate_on(client: &mut Client, method: &str, params: Value) -> Option<String> {
    match client.call(method, params).await {
        Ok(_) => None,
        Err(e) => e
            .rpc()
            .and_then(|r| r.data.as_ref())
            .and_then(|d| d["code"].as_str())
            .filter(|c| [CODE_USER_SESSION_REQUIRED, CODE_AGENT_FORBIDDEN].contains(c))
            .map(str::to_owned),
    }
}

/// An Antigravity account running a program of the caller's choosing.
fn add_account() -> Value {
    json!({"instance_id": "x", "driver": "antigravity", "account_home": "isolated",
        "config": {"binary": "/nonexistent-agy/agy"}})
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
    for (method, params) in other_answers() {
        assert_eq!(gate_on(&mut kit, method, params).await, None, "{method}");
    }
    // A kit never sets a project's test command: the person answers Tamma's question.
    assert_eq!(
        gate_on(
            &mut kit,
            "config.set_local",
            json!({"repo_path": "/nonexistent-project", "scope": "runtime",
                "path": "project.test_command", "value": ["node", "--test"]}),
        )
        .await
        .as_deref(),
        Some(CODE_USER_SESSION_REQUIRED)
    );
    // Setup itself is closed once sealed, adding an account included.
    assert_eq!(
        gate_on(&mut kit, "governance.dial.set", json!({"value": 90}))
            .await
            .as_deref(),
        Some(CODE_USER_SESSION_REQUIRED)
    );
    assert_eq!(
        gate_on(&mut kit, "provider.account.register", add_account())
            .await
            .as_deref(),
        Some(CODE_USER_SESSION_REQUIRED)
    );
    // An automation-level request is setup, not an approval: only Desktop answers it.
    kit.call(
        "governance.dial.request",
        json!({"value": 100, "surface": "cli", "command_id": CommandId::generate().to_string()}),
    )
    .await
    .unwrap();
    let inbox = kit
        .call("task.inbox", json!({"state": "pending"}))
        .await
        .unwrap();
    let card = inbox["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["kind"] == "governance_change")
        .expect("the request opens a card")
        .clone();
    let respond = json!({
        "task_id": card["task_id"],
        "expected_revision": card["revision"],
        "command_id": CommandId::generate().to_string(),
        "response": "accept",
    });
    assert_eq!(
        gate_on(&mut kit, "task.respond", respond).await.as_deref(),
        Some(CODE_USER_SESSION_REQUIRED)
    );
    // A kit answers Tamma's debugging questions, but never runs a held step again: the hold
    // stands until a person has checked what the last turn did to the workspace.
    assert_eq!(
        gate_on(
            &mut kit,
            "devruns.respond",
            json!({"run_id": "run-missing", "wait_id": "wait-1", "choice": "escalate"}),
        )
        .await,
        None
    );
    assert_eq!(
        gate_on(&mut kit, "devruns.retry", json!({"run_id": "run-missing"}))
            .await
            .as_deref(),
        Some(CODE_USER_SESSION_REQUIRED)
    );

    // An agent process (this test process plays one) is refused all the same, and never adds
    // an account (whose checks would run a program it chose).
    let _agent = daemon.agent_pids().register(std::process::id());
    assert_eq!(gate(&mut kit).await.as_deref(), Some(CODE_AGENT_FORBIDDEN));
    assert_eq!(
        gate_on(&mut kit, "provider.account.register", add_account())
            .await
            .as_deref(),
        Some(CODE_AGENT_FORBIDDEN)
    );
    for (method, params) in other_answers() {
        assert_eq!(
            gate_on(&mut kit, method, params).await.as_deref(),
            Some(CODE_AGENT_FORBIDDEN),
            "{method}"
        );
    }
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
    for (method, params) in other_answers() {
        assert_eq!(
            gate_on(&mut client, method, params).await.as_deref(),
            Some(CODE_USER_SESSION_REQUIRED),
            "{method}"
        );
    }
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
    for (method, params) in other_answers() {
        assert_eq!(
            gate_on(&mut client, method, params).await.as_deref(),
            Some(CODE_USER_SESSION_REQUIRED),
            "{method}"
        );
    }
    daemon.shutdown().await;
}
