//! Shared hermetic fixtures: a temp `TAMMA_HOME`, a real `tamma-store`, a D3 provider hub on
//! scripted drivers (three model families), a clean-env Git repository and a `Threads`
//! runtime wired to all of them with explicit (step-through) driving.
#![allow(clippy::unwrap_used, clippy::expect_used, dead_code)]

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use tamma_providers::clock::{Clock, SystemClock};
use tamma_providers::drivers::ScriptedFactory;
use tamma_providers::{AmbientEnv, HubConfig, ProviderHub};
use tamma_store::{Store, StoreConfig};
use tamma_threads::events::{store_request, ThreadEvent};
use tamma_threads::{EventSink, Faults, HubProviders, Threads, ThreadsConfig, TrustedKey};

/// A deterministic test signing key (not a real credential).
pub fn signing_key() -> ed25519_dalek::SigningKey {
    ed25519_dalek::SigningKey::from_bytes(&[7u8; 32])
}

pub fn trusted_key() -> TrustedKey {
    TrustedKey {
        key_id: "legacy-exporter-test".into(),
        public_key: signing_key().verifying_key().to_bytes(),
    }
}

/// Runs git with a hermetic environment (no user/system config).
pub fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env_remove("GIT_DIR")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_WORK_TREE")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {} failed (exit {:?})",
        args.first().copied().unwrap_or(""),
        out.status.code()
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// Every event observed by the contract sink.
#[derive(Default)]
pub struct Seen {
    pub events: Vec<ThreadEvent>,
    pub rejected: Vec<String>,
}

pub struct Fx {
    pub _tmp: tempfile::TempDir,
    pub base: PathBuf,
    pub home: PathBuf,
    pub repo: PathBuf,
    pub store: Store,
    pub factory: Arc<ScriptedFactory>,
    pub hub: Arc<ProviderHub>,
    pub workspace: Arc<tamma_git::Workspace>,
    pub faults: Arc<Faults>,
    pub seen: Arc<Mutex<Seen>>,
}

fn spec<T: serde::de::DeserializeOwned>(v: Value) -> T {
    serde_json::from_value(v).unwrap()
}

impl Fx {
    pub fn new() -> Fx {
        Self::with_clock(Arc::new(SystemClock))
    }

    pub fn with_clock(clock: Arc<dyn Clock>) -> Fx {
        Self::with_servers(clock, Vec::new())
    }

    pub fn with_servers(
        clock: Arc<dyn Clock>,
        servers: Vec<tamma_providers::driver::McpServerSpec>,
    ) -> Fx {
        let tmp = tempfile::tempdir().unwrap();
        let base = tamma_core::paths::canonicalize(tmp.path()).unwrap();
        let home = base.join("home");
        std::fs::create_dir_all(&home).unwrap();
        let repo = base.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        // Files keep the bytes the test wrote, whatever the machine's core.autocrlf.
        git(&repo, &["config", "core.autocrlf", "false"]);
        git(&repo, &["config", "user.name", "Test"]);
        git(&repo, &["config", "user.email", "test@example.invalid"]);
        git(&repo, &["config", "commit.gpgsign", "false"]);
        std::fs::write(repo.join("README.md"), "hello\n").unwrap();
        std::fs::write(repo.join(".gitignore"), ".tamma/local.toml\n").unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "--no-verify", "-m", "init"]);

        let store = Store::open_at(
            &base.join("tamma.db"),
            &base.join("blobs"),
            StoreConfig::default(),
        )
        .unwrap();
        let factory = ScriptedFactory::new();
        let hub = Arc::new(
            ProviderHub::open(
                HubConfig {
                    providers_dir: home.join("providers"),
                    factory: factory.clone(),
                    clock,
                    ambient: AmbientEnv::Fixed(vec![("PATH".into(), "/usr/bin:/bin".into())]),
                    default_mcp_servers: servers,
                    secrets: None,
                    env_secrets: std::sync::Arc::new(tamma_providers::env_secrets::NoKeychain),
                    sign_in_keychain: std::sync::Arc::new(
                        tamma_providers::sign_ins::NoKeychainItems,
                    ),
                },
                Arc::new(|_| {}),
                tamma_core::agent_pids::AgentPidRegistry::new(),
            )
            .unwrap(),
        );
        for p in [
            json!({"instance_id": "claude-work", "driver": "claude", "account": "work", "models": ["claude-opus-5-5"]}),
            json!({"instance_id": "claude-personal", "driver": "claude", "account_home": "isolated", "account": "personal", "models": ["claude-sonnet-5-5"]}),
            json!({"instance_id": "codex-work", "driver": "codex", "account": "work", "models": ["gpt-6.2-astra"]}),
            json!({"instance_id": "gemini-work", "driver": "gemini", "account": "work", "models": ["gemini-3-pro"]}),
        ] {
            hub.register(spec(p)).unwrap();
        }
        for (id, role, entries) in [
            (
                "orc",
                "orchestrator",
                json!([{"instance_id": "claude-work", "model": "claude-opus-5-5"}, {"instance_id": "codex-work", "model": "gpt-6.2-astra"}]),
            ),
            (
                "impl",
                "implementer",
                json!([{"instance_id": "claude-work", "model": "claude-opus-5-5"}, {"instance_id": "claude-personal", "model": "claude-sonnet-5-5"}, {"instance_id": "codex-work", "model": "gpt-6.2-astra"}]),
            ),
            (
                "plan",
                "planner",
                json!([{"instance_id": "claude-work", "model": "claude-opus-5-5"}]),
            ),
            (
                "arch",
                "architect",
                json!([{"instance_id": "claude-work", "model": "claude-opus-5-5"}]),
            ),
            (
                "review",
                "reviewer",
                json!([{"instance_id": "claude-work", "model": "claude-opus-5-5"}, {"instance_id": "codex-work", "model": "gpt-6.2-astra"}, {"instance_id": "gemini-work", "model": "gemini-3-pro"}]),
            ),
        ] {
            hub.set_chain(spec(
                json!({"chain": {"id": id, "scope": {"role": role}, "entries": entries}}),
            ))
            .unwrap();
        }
        let workspace = Arc::new(
            tamma_git::Workspace::open(tamma_git::WorkspaceConfig::new(home.join("worktrees")))
                .unwrap(),
        );
        Fx {
            _tmp: tmp,
            base,
            home,
            repo,
            store,
            factory,
            hub,
            workspace,
            faults: Faults::new(),
            seen: Arc::new(Mutex::new(Seen::default())),
        }
    }

    /// A sink that appends to the real store and records rejections.
    pub fn sink(&self) -> EventSink {
        let store = self.store.clone();
        let seen = self.seen.clone();
        Arc::new(move |e: &ThreadEvent| {
            let mut s = seen.lock().unwrap();
            s.events.push(e.clone());
            let res = store_request(e)
                .and_then(|r| store.append(r).map(|_| ()).map_err(|err| err.to_string()));
            if let Err(err) = res {
                s.rejected.push(format!("{}: {err}", e.event_type));
            }
            Ok(())
        })
    }

    pub fn config(&self) -> ThreadsConfig {
        let mut cfg = ThreadsConfig::new(self.home.join("threads"));
        cfg.global_dir = Some(self.home.clone());
        cfg.providers = Arc::new(HubProviders::new(self.hub.clone()));
        cfg.workspace = Some(self.workspace.clone());
        cfg.auto_drive = false;
        cfg.trusted_import_keys = vec![trusted_key()];
        cfg.faults = self.faults.clone();
        cfg
    }

    pub fn threads(&self) -> Threads {
        Threads::open(self.config(), self.sink()).unwrap()
    }

    pub fn repo_str(&self) -> String {
        self.repo.to_string_lossy().into_owned()
    }

    pub fn types(&self) -> BTreeSet<String> {
        self.seen
            .lock()
            .unwrap()
            .events
            .iter()
            .map(|e| e.event_type.clone())
            .collect()
    }

    pub fn count(&self, ty: &str) -> usize {
        self.seen
            .lock()
            .unwrap()
            .events
            .iter()
            .filter(|e| e.event_type == ty)
            .count()
    }

    pub fn events_of(&self, ty: &str) -> Vec<Value> {
        self.seen
            .lock()
            .unwrap()
            .events
            .iter()
            .filter(|e| e.event_type == ty)
            .map(|e| e.payload.clone())
            .collect()
    }

    pub fn rejected(&self) -> Vec<String> {
        self.seen.lock().unwrap().rejected.clone()
    }
}

/// The made-up worktree flow, with `child_repos` set to `value` (`project`: a child may work
/// in another repository the project recorded), reading a checkout's setup command from the
/// repository the work is in.
pub fn flow_with_child_repos(value: &str) -> tamma_workflows::worktree_flow::Plan {
    let mut flow: Value = serde_json::from_str(include_str!(
        "../../../tamma-workflows/tests/fixtures/sample-flows/sample.worktrees.make/1.0.0.json"
    ))
    .unwrap();
    flow["stages"][0]["params"]["child_repos"] = json!(value);
    // A child in another repository runs that repository's setup.
    flow["stages"][2]["params"]["setup_from"] = json!("repository");
    tamma_workflows::worktree_flow::Plan::from_definition(
        "sample.worktrees.make",
        &flow.to_string(),
    )
    .unwrap()
}

/// Calls a method and unwraps, reporting only the stable error code on failure.
pub fn ok(t: &Threads, method: &str, params: Value) -> Value {
    match t.call(method, "test", params) {
        Ok(v) => v,
        Err(e) => panic!(
            "{method} failed with {:?}",
            e.stable_code().unwrap_or("internal")
        ),
    }
}

/// Calls a method expected to fail and returns its stable code.
pub fn err_code(t: &Threads, method: &str, params: Value) -> String {
    match t.call(method, "test", params) {
        Ok(_) => panic!("{method} unexpectedly succeeded"),
        Err(e) => e.stable_code().unwrap_or("none").to_owned(),
    }
}
