//! Shared hermetic fixture: fake providers, an in-memory vault, captured events and a
//! scratch git repository. Nothing here touches the network or the user's machine state.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use tamma_connectors::testing::FakeProviders;
use tamma_connectors::vault::MemoryVault;
use tamma_connectors::{
    ConnectorError, ConnectorEvent, Connectors, ConnectorsConfig, Decision, Faults, Governance,
};

/// A fixed autonomy decision for every action.
#[derive(Debug)]
pub struct Fixed(pub Decision);

impl Governance for Fixed {
    fn decide(&self, _action_key: &str) -> Decision {
        self.0
    }
}

pub const GH_TOKEN_A: &str = "fake-gh-token-alpha-0001";
pub const GH_TOKEN_B: &str = "fake-gh-token-bravo-0002";
pub const LINEAR_TOKEN: &str = "fake-linear-key-0003";
pub const JIRA_TOKEN: &str = "fake-jira-token-0004";

pub struct Fx {
    pub dir: tempfile::TempDir,
    pub fake: Arc<FakeProviders>,
    pub vault: Arc<MemoryVault>,
    pub faults: Arc<Faults>,
    pub events: Arc<Mutex<Vec<ConnectorEvent>>>,
    pub decision: Decision,
    pub svc: Connectors,
}

impl Fx {
    pub fn new() -> Self {
        Self::with(Decision::Automated)
    }

    pub fn with(decision: Decision) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let fake = Arc::new(FakeProviders::new());
        fake.add_token(GH_TOKEN_A, "101", "alice");
        fake.add_token(GH_TOKEN_B, "102", "bob");
        fake.add_token(LINEAR_TOKEN, "lin-user-1", "Ada");
        fake.add_token(JIRA_TOKEN, "jira-user-1", "Grace");
        let vault = Arc::new(MemoryVault::new());
        let faults = Faults::new();
        let events = Arc::new(Mutex::new(Vec::new()));
        let svc = Self::open(dir.path(), &fake, &vault, &faults, &events, decision);
        Fx {
            dir,
            fake,
            vault,
            faults,
            events,
            decision,
            svc,
        }
    }

    fn open(
        root: &Path,
        fake: &Arc<FakeProviders>,
        vault: &Arc<MemoryVault>,
        faults: &Arc<Faults>,
        events: &Arc<Mutex<Vec<ConnectorEvent>>>,
        decision: Decision,
    ) -> Connectors {
        let mut cfg = ConnectorsConfig::new(root.join("connectors"));
        cfg.transport = fake.clone();
        cfg.vault = Some(vault.clone());
        cfg.faults = faults.clone();
        cfg.governance = Arc::new(Fixed(decision));
        let sink_events = events.clone();
        let svc = Connectors::open(
            cfg,
            Arc::new(move |e: &ConnectorEvent| {
                sink_events.lock().unwrap().push(e.clone());
                Ok(())
            }),
        )
        .unwrap();
        svc.recover().unwrap();
        svc
    }

    /// Simulates a daemon restart over the same state.
    pub fn restart(&mut self) {
        let svc = Self::open(
            self.dir.path(),
            &self.fake,
            &self.vault,
            &self.faults,
            &self.events,
            self.decision,
        );
        self.svc = svc;
    }

    pub fn call(&self, method: &str, params: Value) -> Value {
        self.svc
            .call(method, "local:test", params)
            .unwrap_or_else(|e| panic!("{method} failed: {:?}", e.stable_code()))
    }

    pub fn err(&self, method: &str, params: Value) -> ConnectorError {
        match self.svc.call(method, "local:test", params) {
            Ok(_) => panic!("{method} unexpectedly succeeded"),
            Err(e) => e,
        }
    }

    pub fn types(&self) -> Vec<String> {
        self.events
            .lock()
            .unwrap()
            .iter()
            .map(|e| e.event_type.clone())
            .collect()
    }

    pub fn of_type(&self, ty: &str) -> Vec<Value> {
        self.events
            .lock()
            .unwrap()
            .iter()
            .filter(|e| e.event_type == ty)
            .map(|e| e.payload.clone())
            .collect()
    }

    pub fn bind_github(&self, id: &str, token: &str) -> Value {
        self.call(
            "connector.account.bind",
            json!({"account_id": id, "kind": "github", "credential": {"secret": token}, "scopes": ["repo", "project", "read:project"]}),
        )
    }

    pub fn confirm_repo(&self, project_id: &str, host: &str, repo: &str) -> Value {
        self.call(
            "connector.project_repo.confirm",
            json!({"project_id": project_id, "host": host, "repo": repo}),
        )
    }

    pub fn bind_linear(&self) -> Value {
        self.call(
            "connector.account.bind",
            json!({"account_id": "linear", "kind": "linear", "credential": {"secret": LINEAR_TOKEN}, "scopes": ["read", "write"]}),
        )
    }

    pub fn bind_jira(&self) -> Value {
        self.call(
            "connector.account.bind",
            json!({"account_id": "jira", "kind": "jira", "host": "acme.atlassian.net",
                   "credential": {"secret": JIRA_TOKEN, "username": "grace@example.invalid"}}),
        )
    }

    pub fn sqlite_bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        for f in ["connectors.sqlite", "connectors.sqlite-wal"] {
            if let Ok(b) = std::fs::read(self.dir.path().join("connectors").join(f)) {
                out.extend(b);
            }
        }
        out
    }
}

pub fn contains(hay: &[u8], needle: &str) -> bool {
    hay.windows(needle.len()).any(|w| w == needle.as_bytes())
}

/// Runs git hermetically in `dir`.
pub fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env_remove("GIT_DIR")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// A repository with `main` plus an unpublished stack `feat-a` → `feat-b`.
pub fn stacked_repo(base: &Path) -> PathBuf {
    let repo = base.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    // Repo-local identity: clean CI runners have no user config.
    git(&repo, &["config", "user.name", "Test"]);
    git(&repo, &["config", "user.email", "test@example.invalid"]);
    std::fs::write(repo.join("README.md"), "# Demo\n").unwrap();
    std::fs::create_dir_all(repo.join("docs")).unwrap();
    std::fs::write(
        repo.join("docs/design.md"),
        "# Design\n\nThe accepted design.\n",
    )
    .unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "init"]);
    git(&repo, &["checkout", "-q", "-b", "feat-a"]);
    std::fs::write(repo.join("a.txt"), "a\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "a"]);
    git(&repo, &["checkout", "-q", "-b", "feat-b"]);
    std::fs::write(repo.join("b.txt"), "b\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "b"]);
    git(&repo, &["checkout", "-q", "main"]);
    repo
}

pub fn rev(repo: &Path, r: &str) -> String {
    git(repo, &["rev-parse", r])
}
