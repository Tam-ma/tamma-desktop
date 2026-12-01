//! Deterministic harness: scripted ports, a manual clock, an in-memory event log and real
//! temporary SQLite / Git state. "Restarting" reopens the same state directory.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use tamma_providers::clock::ManualClock;
use tamma_workflows::ports::{
    RecordingForge, ScriptedAgent, ScriptedChat, ScriptedImplementer, ScriptedRunner,
};
use tamma_workflows::{Faults, Ports, WorkflowEvent, Workflows, WorkflowsConfig};

/// 2026-11-28T00:00:00Z.
pub const T0: i64 = 1_795_824_000_000;

pub struct Harness {
    pub tmp: tempfile::TempDir,
    pub base: PathBuf,
    pub agent: Arc<ScriptedAgent>,
    pub implementer: Arc<ScriptedImplementer>,
    pub runner: Arc<ScriptedRunner>,
    pub forge: Arc<RecordingForge>,
    pub chat: Arc<ScriptedChat>,
    pub clock: Arc<ManualClock>,
    pub faults: Arc<Faults>,
    pub events: Arc<Mutex<Vec<WorkflowEvent>>>,
    pub workspace: Option<Arc<tamma_git::Workspace>>,
    pub native: Option<Arc<tamma_computer_use::NativeRuntime>>,
}

impl Harness {
    pub fn new() -> Harness {
        let tmp = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(tmp.path()).unwrap();
        Harness {
            tmp,
            base,
            agent: ScriptedAgent::new(),
            implementer: ScriptedImplementer::new(),
            runner: ScriptedRunner::new(),
            forge: RecordingForge::new(),
            chat: ScriptedChat::new(),
            clock: Arc::new(ManualClock::new(T0)),
            faults: Faults::new(),
            events: Arc::new(Mutex::new(Vec::new())),
            workspace: None,
            native: None,
        }
    }

    pub fn with_native(mut self, native: Arc<tamma_computer_use::NativeRuntime>) -> Self {
        self.native = Some(native);
        self
    }

    /// Adds a real daemon-managed Git workspace and a source repository.
    pub fn with_git(mut self) -> (Harness, PathBuf) {
        let repo = self.base.join("repo");
        std::fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["config", "user.name", "Test"]);
        git(&repo, &["config", "user.email", "test@example.invalid"]);
        git(&repo, &["config", "commit.gpgsign", "false"]);
        std::fs::write(repo.join("README.md"), "hello\n").unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "--no-verify", "-m", "init"]);
        let ws = tamma_git::Workspace::open(tamma_git::WorkspaceConfig::new(
            self.base.join("state").join("worktrees"),
        ))
        .unwrap();
        self.workspace = Some(Arc::new(ws));
        (self, repo)
    }

    pub fn config(&self) -> WorkflowsConfig {
        let agent_pids = tamma_core::agent_pids::AgentPidRegistry::new();
        let mut cfg = WorkflowsConfig::new(
            self.base.join("state").join("workflows"),
            agent_pids.clone(),
        );
        cfg.ports = Ports {
            agent: self.agent.clone(),
            implementer: self.implementer.clone(),
            runner: self.runner.clone(),
            forge: self.forge.clone(),
            chat: self.chat.clone(),
            workspace: self.workspace.clone(),
            hub: None,
            native: self.native.clone(),
            ..Ports::with_agent_pids(agent_pids)
        };
        cfg.clock = self.clock.clone();
        cfg.faults = self.faults.clone();
        cfg
    }

    /// Opens (or reopens, simulating a daemon restart) the runtime on the same state.
    pub fn open(&self) -> Workflows {
        let events = self.events.clone();
        Workflows::open(
            self.config(),
            Arc::new(move |e: &WorkflowEvent| {
                events.lock().unwrap().push(e.clone());
                Ok(())
            }),
        )
        .unwrap()
    }

    pub fn event_types(&self) -> Vec<String> {
        self.events
            .lock()
            .unwrap()
            .iter()
            .map(|e| e.event_type.clone())
            .collect()
    }

    pub fn events_of(&self, ty: &str) -> Vec<Value> {
        self.events
            .lock()
            .unwrap()
            .iter()
            .filter(|e| e.event_type == ty)
            .map(|e| e.payload.clone())
            .collect()
    }
}

pub fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env_remove("GIT_DIR")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_WORK_TREE")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// The first pending task of a workflow.
pub fn pending_task(wf: &Workflows, workflow_id: &str) -> Value {
    let inbox = wf.task_inbox(json!({"workflow_id": workflow_id})).unwrap();
    inbox["tasks"][0].clone()
}

pub fn respond(wf: &Workflows, task: &Value, response: &str, extra: Value) -> Value {
    let mut p = json!({
        "task_id": task["task_id"],
        "expected_revision": task["revision"],
        "command_id": format!("cmd-{}-{response}", task["task_id"].as_str().unwrap()),
        "response": response,
    });
    if let (Some(o), Value::Object(e)) = (p.as_object_mut(), extra) {
        o.extend(e);
    }
    wf.task_respond(p, "local:test").unwrap()
}

pub fn status(wf: &Workflows, id: &str) -> Value {
    wf.workflow_status(json!({"workflow_id": id})).unwrap()
}

impl Harness {
    pub fn clock_now(&self) -> i64 {
        use tamma_providers::clock::Clock;
        self.clock.now_ms()
    }
}
