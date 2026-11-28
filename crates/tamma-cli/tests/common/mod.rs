#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::path::Path;
use std::process::{Command, Output};

use serde_json::{json, Value};
use tamma_core::{CommandId, StateRoot};
use tammad::{Client, DaemonConfig, RunningDaemon};

/// A temporary state root. Unix socket paths are limited to ~104 bytes, so keep it short.
#[derive(Debug)]
pub struct Home {
    pub dir: tempfile::TempDir,
    pub root: StateRoot,
}

impl Home {
    pub fn new() -> Self {
        let dir = tempfile::Builder::new().prefix("tc").tempdir().unwrap();
        let root = StateRoot::open(dir.path()).unwrap();
        Home { dir, root }
    }

    pub fn path(&self) -> &Path {
        self.root.path()
    }

    /// Starts an in-process daemon on this root.
    pub async fn start(&self) -> RunningDaemon {
        tammad::start(DaemonConfig::new(self.root.clone()))
            .await
            .unwrap()
    }
}

/// Builds a `tamma` invocation pinned to `home`, with auto-bootstrap disabled by default.
pub fn tamma_cmd(home: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_tamma"));
    cmd.arg("--home")
        .arg(home)
        .args(args)
        .env_remove("TAMMA_HOME")
        .env_remove("TAMMA_DAEMON_BIN")
        .env("TAMMA_NO_BOOTSTRAP", "1");
    cmd
}

/// Runs `tamma` to completion (blocking).
pub fn tamma(home: &Path, args: &[&str]) -> Output {
    tamma_cmd(home, args).output().unwrap()
}

/// Runs `tamma` off the async runtime so an in-process daemon keeps serving.
pub async fn tamma_async(home: &Path, args: &[&str]) -> Output {
    let home = home.to_path_buf();
    let args: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
    tokio::task::spawn_blocking(move || {
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        tamma(&home, &refs)
    })
    .await
    .unwrap()
}

pub fn code(out: &Output) -> i32 {
    out.status.code().unwrap_or(-1)
}

pub fn stdout_json(out: &Output) -> Value {
    let text = String::from_utf8_lossy(&out.stdout);
    serde_json::from_str(text.trim()).unwrap_or_else(|e| {
        panic!(
            "stdout is not one JSON object ({e}):\n{text}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stderr)
        )
    })
}

pub async fn client(daemon: &RunningDaemon) -> Client {
    Client::connect_and_hello(daemon.endpoint(), "test")
        .await
        .unwrap()
}

/// Commits one event through `command.submit`.
pub async fn submit(c: &mut Client, ty: &str, payload: Value, tags: Value) -> Value {
    c.call(
        "command.submit",
        json!({
            "command_id": CommandId::generate().to_string(),
            "events": [{"type": ty, "payload": payload, "tags": tags}],
        }),
    )
    .await
    .unwrap()
}

fn wf_tag(wf: &str) -> Value {
    json!([{"key": "workflowId", "value": wf}])
}

/// A small realistic world: a project, two workflows, one resolved and one pending decision,
/// a provider account with a usage window, and a stream of workflow log events.
pub async fn seed(c: &mut Client) {
    submit(
        c,
        "PROJECT.REGISTER.COMPLETED",
        json!({"project_id": "p1", "name": "tamma-desktop"}),
        json!([]),
    )
    .await;
    submit(
        c,
        "WORKFLOW.START.COMPLETED",
        json!({"workflow_id": "wf-1", "status": "running", "title": "Fix retry loop"}),
        wf_tag("wf-1"),
    )
    .await;
    submit(
        c,
        "WORKFLOW.START.COMPLETED",
        json!({"workflow_id": "wf-2", "status": "waiting", "title": "Docs"}),
        wf_tag("wf-2"),
    )
    .await;
    submit(
        c,
        "APPROVAL.REQUEST.PENDING",
        json!({"approval_id": "ap-0", "workflow_id": "wf-2", "title": "Old plan"}),
        wf_tag("wf-2"),
    )
    .await;
    submit(
        c,
        "APPROVAL.RESPOND.COMPLETED",
        json!({"approval_id": "ap-0", "status": "approved"}),
        wf_tag("wf-2"),
    )
    .await;
    submit(
        c,
        "APPROVAL.REQUEST.PENDING",
        json!({"approval_id": "ap-1", "workflow_id": "wf-1", "title": "Merge PR #12"}),
        wf_tag("wf-1"),
    )
    .await;
    submit(
        c,
        "PROVIDER.REGISTER.COMPLETED",
        json!({
            "provider_instance_id": "claude_work",
            "provider": "claude",
            "label": "Work",
            "status": "healthy",
            "access_token": "super-secret-value-123",
        }),
        json!([{"key": "providerInstanceId", "value": "claude_work"}]),
    )
    .await;
    submit(
        c,
        "USAGE.WINDOW.UPDATED",
        json!({"window_id": "claude_work:weekly", "provider_instance_id": "claude_work",
               "window": "weekly", "used_pct": 42}),
        json!([]),
    )
    .await;
    for i in 0..3 {
        submit(
            c,
            "WORKFLOW.STEP.COMPLETED",
            json!({"workflow_id": "wf-1", "status": "running", "message": format!("step {i}")}),
            wf_tag("wf-1"),
        )
        .await;
    }
}
