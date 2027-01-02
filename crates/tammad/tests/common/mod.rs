#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::time::Duration;

use serde_json::{json, Value};
use tamma_core::{CommandId, StateRoot};
use tammad::{Client, DaemonConfig, RunningDaemon};

pub const WAIT: Duration = Duration::from_secs(5);

/// A temporary state root. Unix socket paths are limited to ~104 bytes, so keep it short.
#[derive(Debug)]
pub struct Home {
    pub dir: tempfile::TempDir,
    pub root: StateRoot,
    /// Stands in for this computer's keychain; survives daemon restarts like the real one.
    pub secrets: std::sync::Arc<tamma_secrets::SecretRegistry>,
    /// This home's stand-in keychain for the Saqr root key, kept across daemon restarts.
    pub saqr_vault: std::sync::Arc<tamma_connectors::vault::MemoryVault>,
}

impl Drop for Home {
    /// The fake programs' folder beside this one (`fake_provider::tools_dir`) goes too.
    fn drop(&mut self) {
        let mut name = self
            .dir
            .path()
            .file_name()
            .unwrap_or_default()
            .to_os_string();
        name.push("-tools");
        let _ = std::fs::remove_dir_all(self.dir.path().with_file_name(name));
    }
}

impl Home {
    /// A folder for fake programs beside this Tamma folder, never inside it (Tamma doesn't run
    /// programs from its own folder). Removed with this `Home`.
    pub fn tools(&self) -> std::path::PathBuf {
        let mut name = self
            .dir
            .path()
            .file_name()
            .unwrap_or_default()
            .to_os_string();
        name.push("-tools");
        let tools = self.dir.path().with_file_name(name);
        std::fs::create_dir_all(&tools).unwrap();
        tools
    }

    pub fn new() -> Self {
        let dir = tempfile::Builder::new().prefix("td").tempdir().unwrap();
        let root = StateRoot::open(dir.path()).unwrap();
        let secrets = Self::memory_secrets();
        let home = Home {
            dir,
            root,
            secrets,
            saqr_vault: Default::default(),
        };
        home.seed_finished_tutorial();
        home.seed_role_prompts();
        home
    }

    /// Gives every role a `_system` prompt in the person's own prompt layer, as a home that has
    /// downloaded the prompt store has one for each. Steps whose stage takes a role prompt fail
    /// without it (no prompts are built into the app).
    pub fn seed_role_prompts(&self) {
        tamma_workflows::role_prompts::testing::seed_system_prompts(self.root.path()).unwrap();
    }

    /// A home whose person has not finished the automation tutorial yet.
    pub fn before_tutorial() -> Self {
        let dir = tempfile::Builder::new().prefix("td").tempdir().unwrap();
        let root = StateRoot::open(dir.path()).unwrap();
        let home = Home {
            dir,
            root,
            secrets: Self::memory_secrets(),
            saqr_vault: Default::default(),
        };
        home.seed_role_prompts();
        home
    }

    /// Never the developer's real keychain or 1Password.
    pub fn memory_secrets() -> std::sync::Arc<tamma_secrets::SecretRegistry> {
        std::sync::Arc::new(
            tamma_secrets::SecretRegistry::new(vec![std::sync::Arc::new(
                tamma_secrets::keychain::KeychainProvider::new(
                    std::sync::Arc::new(tamma_secrets::keychain::MemoryKeychain::default()),
                    "test",
                ),
            )])
            .unwrap(),
        )
    }

    /// Records the automation tutorial as finished, so automation follows the level the test
    /// sets (most tests are about what runs). The workflow database's migrations create every
    /// other table on first start.
    pub fn seed_finished_tutorial(&self) {
        tamma_workflows::tutorial::testing::seed_finished(&self.root.path().join("workflows"))
            .unwrap();
    }

    pub fn config(&self) -> DaemonConfig {
        let mut config = DaemonConfig::new(self.root.clone());
        // Fake accounts share fixture folders, never the developer's own ones.
        let mut ambient: Vec<_> = std::env::vars_os()
            .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
            .filter(|(k, _)| {
                !k.eq_ignore_ascii_case("HOME") && !k.eq_ignore_ascii_case("USERPROFILE")
            })
            .collect();
        let home = self.root.path().join("home").display().to_string();
        ambient.push(("HOME".into(), home.clone()));
        ambient.push(("USERPROFILE".into(), home));
        config.providers.ambient = tamma_providers::AmbientEnv::Fixed(ambient);
        let secrets = self.secrets.clone();
        config.connectors.secrets = Some(secrets.clone());
        config.providers.secrets = Some(secrets.clone());
        config.secrets = secrets;
        // Tests never touch the real system keychain (the OS stores panic in a test binary).
        config.decision_vault = Some(std::sync::Arc::new(
            tamma_connectors::vault::MemoryVault::new(),
        ));
        config.saqr_vault = Some(self.saqr_vault.clone());
        config.providers.env_secrets =
            std::sync::Arc::new(tamma_providers::env_secrets::MemoryEnvSecrets::default());
        config.providers.sign_in_keychain =
            std::sync::Arc::new(tamma_providers::sign_ins::NoKeychainItems);
        // These tests are about what runs once work starts; the requirements stage in front of
        // it has its own tests (`tamma-workflows/tests/requirements.rs`, `requirements_ipc`).
        config.workflows.requirements.gate_work = false;
        // Implement stages run their own loop here; debug and coding runs have their own tests
        // (`tamma-workflows/tests/devruns.rs`, `devruns_ipc`).
        config.workflows.devruns.enabled = false;
        // Full multi-stage planning is exercised here; the fast path has its own tests
        // (`tamma-workflows/tests/fast_path_brief.rs`).
        config.workflows.fast_path = false;
        config
    }

    /// Test-only switch (`TAMMA_TEST_SIMULATE_NO_SANDBOX=1`) that reports the OS sandbox as
    /// unavailable on Unix (including macOS) so unsandboxed Linux/Windows paths can be exercised
    /// locally. Never set in production.
    ///
    /// Like [`Self::config`], with the real OS sandbox probe enabled on Unix (matching
    /// production `tammad`, since `default_sandbox_probe()` disables itself in Rust test
    /// binaries). Put the fixture repo in [`Self::tools`] (beside `state_root`) so
    /// `worktree_git_read_roots` covers `repo/.git`.
    pub fn config_with_sandbox(&self) -> DaemonConfig {
        let config = self.config();
        if std::env::var(SIMULATE_NO_SANDBOX_ENV).as_deref() == Ok("1") {
            return config;
        }
        #[cfg(unix)]
        {
            let probe = option_env!("CARGO_BIN_EXE_tammad")
                .map(std::path::PathBuf::from)
                .expect("CARGO_BIN_EXE_tammad must be set in tammad integration tests");
            config.with_sandbox_probe(Some(probe))
        }
        #[cfg(not(unix))]
        {
            config
        }
    }

    pub async fn start(&self) -> RunningDaemon {
        tammad::start(self.config()).await.unwrap()
    }
}

/// Drops the background task approving `computer_only` project-check cards (`shell.run.local`)
/// in fixtures that run on hosts without a working OS sandbox (such as Linux CI runners with
/// disabled user namespaces). Never enabled when a working sandbox is active (including macOS).
pub struct UnconfinedCheckApprover {
    handle: Option<tokio::task::JoinHandle<()>>,
    approved: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    sandbox_verified: bool,
}

impl UnconfinedCheckApprover {
    /// Number of distinct `shell.run.local` `computer_only` cards approved by this fixture helper.
    pub fn count(&self) -> usize {
        self.approved.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Asserts check-card count matches both sandbox state and autonomy dial:
    /// - working sandbox OR `dial >= unsandboxed_shell_level` (85): 0 cards;
    /// - no working sandbox AND `dial < 85`: `expected_commands` cards (one per command in the run).
    pub fn assert_for_dial(&self, context: &str, dial: u8, expected_commands: usize) {
        let threshold = tamma_decide::matrix::shipped_matrix().unsandboxed_shell_level();
        let n = self.count();
        if self.sandbox_verified {
            assert_eq!(
                n, 0,
                "{context}: working sandbox must never approve unconfined check cards"
            );
        } else if dial >= threshold {
            assert_eq!(
                n, 0,
                "{context}: dial {dial} >= {threshold} must run unconfined checks without cards"
            );
        } else {
            assert_eq!(
                n, expected_commands,
                "{context}: expected one unconfined shell.run.local card per distinct command ({expected_commands}) at dial {dial} without a sandbox"
            );
        }
    }
}

impl Drop for UnconfinedCheckApprover {
    fn drop(&mut self) {
        if let Some(h) = self.handle.take() {
            h.abort();
        }
    }
}

/// Test-only environment variable (`"1"`) that makes `Home::config_with_sandbox` omit the OS
/// sandbox probe and allows `approve_unconfined_checks_when_no_sandbox` to run on macOS.
pub const SIMULATE_NO_SANDBOX_ENV: &str = "TAMMA_TEST_SIMULATE_NO_SANDBOX";

pub async fn approve_unconfined_checks_when_no_sandbox(
    daemon: &RunningDaemon,
) -> UnconfinedCheckApprover {
    let approved = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    // Whenever a working OS sandbox is active (macOS Seatbelt, or Linux with user namespaces),
    // never spawn an auto-approver so any unexpected `computer_only` card fails the test!
    if daemon.sandbox_verified() {
        return UnconfinedCheckApprover {
            handle: None,
            approved,
            sandbox_verified: true,
        };
    }
    let simulated_no_sandbox = std::env::var(SIMULATE_NO_SANDBOX_ENV).as_deref() == Ok("1");
    #[cfg(target_os = "macos")]
    if !simulated_no_sandbox {
        panic!("macOS test fixture expected a verified OS sandbox");
    }
    let _ = simulated_no_sandbox;
    let mut bg = client(daemon).await;
    let counter = approved.clone();
    let h = tokio::spawn(async move {
        let mut seen = std::collections::HashSet::new();
        loop {
            if let Ok(tasks) = bg.call("task.inbox", json!({"state": "pending"})).await {
                if let Some(arr) = tasks["tasks"].as_array() {
                    for task in arr {
                        // Strictly accept only expected unconfined project checks; never
                        // silently approve previews, installs, or other computer-only cards.
                        if task["subject"]["computer_only"] == true
                            && task["action_key"] == "shell.run.local"
                        {
                            let tid = task["task_id"].as_str().unwrap_or_default().to_owned();
                            if bg
                                .call(
                                    "task.respond",
                                    json!({
                                        "task_id": tid,
                                        "expected_revision": task["revision"],
                                        "command_id": format!("accept-unconfined-check-{tid}"),
                                        "response": "accept",
                                        "wait": false,
                                    }),
                                )
                                .await
                                .is_ok()
                                && !tid.is_empty()
                                && seen.insert(tid)
                            {
                                counter.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
                            }
                        }
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    });
    UnconfinedCheckApprover {
        handle: Some(h),
        approved,
        sandbox_verified: false,
    }
}

pub async fn client(daemon: &RunningDaemon) -> Client {
    Client::connect_with_user_session(
        daemon.endpoint(),
        "test",
        tamma_core::UserSessionAuth::Capability {
            secret: daemon.user_session_secret().to_owned(),
        },
    )
    .await
    .unwrap()
}

/// The person confirms `argv` as the project's test command, the way Desktop stores the
/// answer to the test-command card (runtime `project.test_command`), so runs in `repo` go on
/// without asking.
pub async fn confirm_test_command(c: &mut Client, repo: &std::path::Path, argv: &[&str]) {
    c.call(
        "config.set_local",
        json!({"repo_path": repo, "scope": "runtime", "path": "project.test_command", "value": argv}),
    )
    .await
    .unwrap();
}

pub fn submit_params(command_id: CommandId, events: Value) -> Value {
    json!({"command_id": command_id.to_string(), "events": events})
}

pub fn task_event(task_id: &str, workflow: &str) -> Value {
    json!({
        "type": "TASK.CREATE.COMPLETED",
        "payload": {"task_id": task_id, "workflow_id": workflow},
        "tags": [{"key": "workflowId", "value": workflow}],
    })
}

/// Ranks these accounts (`(instance_id, model)`, best first) for every kind of work, as the
/// person does once on the Roles page. Work refuses to start until then.
pub async fn rank_every_role(client: &mut Client, entries: &[(&str, &str)]) {
    let entries: Vec<Value> = entries
        .iter()
        .map(|(id, model)| json!({"instance_id": id, "model": model}))
        .collect();
    let roles: Vec<Value> = tamma_providers::roles::CanonicalRole::ALL
        .iter()
        .map(|r| json!({"role": r.as_str(), "entries": entries}))
        .collect();
    client
        .call("provider.roles.set", json!({"roles": roles}))
        .await
        .unwrap();
}

/// A Jev stand-in for one point in act mode: every option's threshold is 0.8, it answers the
/// point's one choice question with `answer` (or falls back with `fallback`), and it records
/// what each call carried and which outcomes changed.
#[derive(Debug)]
pub struct ScriptedJev {
    pub point: &'static str,
    pub question: &'static str,
    pub options: &'static [(&'static str, &'static str)],
    pub context_mode: tamma_decide::ContextMode,
    pub answer: Option<(&'static str, f64)>,
    pub fallback: Option<&'static str>,
    pub calls: std::sync::Mutex<Vec<Option<tamma_decide::point_context::PointContext>>>,
    pub changed: std::sync::atomic::AtomicUsize,
}

impl ScriptedJev {
    pub fn new(
        point: &'static str,
        question: &'static str,
        options: &'static [(&'static str, &'static str)],
    ) -> Self {
        Self {
            point,
            question,
            options,
            context_mode: tamma_decide::ContextMode::Full,
            answer: None,
            fallback: None,
            calls: Default::default(),
            changed: Default::default(),
        }
    }
}

impl tamma_decide::DecisionEngine for ScriptedJev {
    fn configure(&self, point: &mut tamma_decide::DecisionPoint) {
        if point.id == self.point {
            point.mode = tamma_decide::DecisionMode::Act;
            for (id, _) in self.options {
                point.thresholds.insert((*id).into(), 0.8);
            }
        }
    }
    fn context_mode(&self, _run_id: Option<&str>) -> tamma_decide::ContextMode {
        self.context_mode
    }
    fn outcome_changed(&self, _correlation_id: uuid::Uuid, _inputs_hash: &str) {
        self.changed
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
    fn evaluate(
        &self,
        point: &tamma_decide::DecisionPoint,
        state: &tamma_decide::DecisionState,
    ) -> tamma_decide::Evaluation {
        let mut e = tamma_decide::RulesEngine.evaluate(point, state);
        if point.id != self.point {
            return e;
        }
        self.calls.lock().unwrap().push(point.context.clone());
        if let Some((choice, p)) = self.answer {
            let rest = (1.0 - p) / (self.options.len() - 1) as f64;
            let probabilities = self
                .options
                .iter()
                .map(|(id, _)| ((*id).to_owned(), if *id == choice { p } else { rest }))
                .collect();
            e.answers.insert(
                self.question.into(),
                tamma_decide::Answer::Choice {
                    choice: choice.into(),
                    confidence: p,
                    probabilities,
                },
            );
            e.engine = "jev".into();
            e.fallback_reason = self.fallback.map(Into::into);
            if self.fallback.is_none() {
                e.chosen_action = choice.into();
            }
        }
        e
    }
}

/// A finished run: `completed` only when Tamma's own completion check said all done;
/// otherwise held as not done for the person (never reported as completed).
#[track_caller]
pub fn assert_ended(run: &Value) {
    let verdict = &run["completion_check"]["verdict"];
    if verdict.is_null() || verdict == "all_done" {
        assert_eq!(run["status"], "completed", "{run}");
    } else {
        assert_eq!(run["status"], "escalated", "{run}");
        assert_eq!(run["escalation"]["code"], "not_done", "{run}");
    }
}

/// Reads a run's full status and checks it ended (see [`assert_ended`]).
pub async fn assert_run_ended(c: &mut Client, workflow_id: &Value) -> Value {
    let run = c
        .call("workflow.status", json!({ "workflow_id": workflow_id }))
        .await
        .unwrap();
    assert_ended(&run);
    run
}
