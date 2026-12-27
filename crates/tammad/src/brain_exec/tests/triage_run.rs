//! A whole `desktop-triage` run through [`DaemonExecutor`] and [`BrainService`] against the
//! loopback mock Brain, a scripted provider account and an in-memory issue tracker.

use super::*;
use serde_json::json;
use std::sync::Mutex as StdMutex;
use tamma_brain_client::mock::MockBrain;
use tamma_brain_client::triage::{ALLOWED_RECEIPT_FIELDS, DESKTOP_TRIAGE_WORKFLOW_ID};
use tamma_brain_client::{BrainConfig, BrainService, ConfigureParams, RegisterParams, RetryPolicy};
use tamma_providers::driver::{TokenUsage, TurnOutcome, TurnRequest};
use tamma_providers::drivers::{ScriptedAccount, ScriptedFactory};
use tamma_workflows::issues::{Issue, IssueRef, RecordingIssues, Tracker, TRIAGING_LABEL};

pub(super) const SEAT: &str = "h.e30.s";
const MARKER: &str = "SENTINEL-desktop-triage-189";
const PROJECT: &str = "billing";
const TITLE_CANARY: &str = "CANARY-TRIAGE-TITLE-189-4f2a";
const BODY_CANARY: &str = "CANARY-TRIAGE-BODY-189 see /home/alice/billing/src/ledger.rs";
const HUMAN_LABEL: &str = "team-ledger-human-label";

fn issue(reference: &str, labels: &[&str]) -> Issue {
    Issue {
        tracker: Tracker::Github,
        reference: reference.into(),
        title: TITLE_CANARY.into(),
        body: BODY_CANARY.into(),
        state: "open".into(),
        labels: labels.iter().map(|s| (*s).to_owned()).collect(),
        comments: vec![],
        linked_prs: vec![],
        url: String::new(),
        updated_at: "2026-12-01T10:00:00Z".into(),
        parent: None,
        children: vec![],
        triaging: labels
            .iter()
            .any(|l| l.eq_ignore_ascii_case(TRIAGING_LABEL)),
        blocked: false,
        source_alert: None,
    }
}

/// What the local model answers each triage stage (named in the compiled brief's heading).
fn answer(req: &TurnRequest) -> TurnOutcome {
    let output = if req.input.contains("## ambiguity.score") {
        json!({"clarity": "clear", "why": TITLE_CANARY}).to_string()
    } else if req.input.contains("## decision.draft") {
        format!(
            "Decision:\n{}",
            json!({"kind": "tamma:backend-bug", "priority": "high", "automation": "auto",
                   "split": false, "reasoning": BODY_CANARY, "labels": [HUMAN_LABEL]})
        )
    } else if req.input.contains("## decision.review") {
        json!({"verdict": "approve", "issues": []}).to_string()
    } else {
        format!("Context gathered for {TITLE_CANARY}")
    };
    reply(output)
}

/// A finished turn that answered `output`.
pub(super) fn reply(output: String) -> TurnOutcome {
    TurnOutcome {
        output,
        native_thread_id: None,
        usage: TokenUsage::default(),
        reported_cost_micros: None,
        reported_cost_is_incremental: false,
        headers: Vec::new(),
        usage_id: None,
        model: None,
        launched_model: None,
        aux_models: Vec::new(),
        model_usage: Vec::new(),
        usage_reported: None,
        usage_from_session_log: false,
        single_request: false,
        tool_activity: false,
    }
}

/// A forge that only says where the work lands. `real` is the one the app uses, for a test that
/// lands it.
#[derive(Debug)]
pub(super) struct LandingForge {
    pub(super) remote: std::sync::atomic::AtomicBool,
    pub(super) real: crate::workflow_forge::WorkflowForge,
}

impl tamma_workflows::ports::Forge for LandingForge {
    fn perform(
        &self,
        req: &tamma_workflows::ports::EffectRequest,
    ) -> Result<serde_json::Value, tamma_workflows::ports::PortError> {
        tamma_workflows::ports::NoForge.perform(req)
    }

    fn reconcile(&self, _effect_key: &str) -> Option<serde_json::Value> {
        None
    }

    fn try_lands_remotely(
        &self,
        _project_id: &str,
        _repo: &std::path::Path,
    ) -> Result<bool, tamma_workflows::ports::PortError> {
        Ok(self.remote.load(std::sync::atomic::Ordering::SeqCst))
    }

    fn try_has_remote(
        &self,
        _repo: &std::path::Path,
    ) -> Result<bool, tamma_workflows::ports::PortError> {
        Ok(self.remote.load(std::sync::atomic::Ordering::SeqCst))
    }
}

pub(super) struct World {
    /// Set when the world has a workspace for checkouts.
    pub(super) forge: Option<Arc<LandingForge>>,
    pub(super) _dir: tempfile::TempDir,
    /// The run store's database, for reading what a gate recorded.
    pub(super) workflows_db: PathBuf,
    pub(super) wf: Arc<Workflows>,
    pub(super) hub: Arc<ProviderHub>,
    pub(super) account: Arc<ScriptedAccount>,
    pub(super) issues: Arc<RecordingIssues>,
    pub(super) mock: MockBrain,
    pub(super) svc: BrainService,
    pub(super) checkout: PathBuf,
    pub(super) worktree: PathBuf,
    pids: tamma_core::agent_pids::AgentPidRegistry,
}

pub(super) async fn world() -> World {
    world_with(None).await
}

/// [`world`] with a workspace for the runs' managed checkouts.
pub(super) async fn world_with_checkouts() -> World {
    world_built(None, true, None).await
}

/// [`world`] whose paused runs read their events every `poll`.
pub(super) async fn world_with_event_poll(poll: std::time::Duration) -> World {
    world_built(None, false, Some(poll)).await
}

async fn world_with(decisions: Option<Arc<dyn tamma_decide::DecisionEngine>>) -> World {
    world_built(decisions, false, None).await
}

/// The Brain config the test world's service opens with (a restart opens it again).
pub(super) fn brain_config(
    dir: &std::path::Path,
    poll: Option<std::time::Duration>,
) -> BrainConfig {
    let mut bcfg = BrainConfig::new(dir.join("brain"));
    bcfg.retry = RetryPolicy {
        attempts: 2,
        base: std::time::Duration::from_millis(5),
        max: std::time::Duration::from_millis(10),
    };
    if let Some(poll) = poll {
        bcfg.event_poll = poll;
    }
    bcfg
}

async fn world_built(
    decisions: Option<Arc<dyn tamma_decide::DecisionEngine>>,
    checkouts: bool,
    event_poll: Option<std::time::Duration>,
) -> World {
    let dir = tempfile::tempdir().unwrap();
    let root = tamma_core::StateRoot::open(&dir.path().join("state")).unwrap();
    let mut cfg = crate::DaemonConfig::new(root);
    let pids = tamma_core::agent_pids::AgentPidRegistry::new();
    let factory = ScriptedFactory::new();
    cfg.providers.factory = factory.clone();
    cfg.providers.ambient = tamma_providers::AmbientEnv::Fixed(Vec::new());
    cfg.providers.env_secrets = Arc::new(tamma_providers::env_secrets::MemoryEnvSecrets::default());
    cfg.providers.sign_in_keychain = Arc::new(tamma_providers::sign_ins::NoKeychainItems);
    cfg.workflows.requirements.gate_work = false;
    if let Some(decisions) = decisions {
        cfg.workflows.ports.decisions = decisions;
    }
    let mut forge = None;
    if checkouts {
        let workspace = Arc::new(
            tamma_git::Workspace::open(tamma_git::WorkspaceConfig::new(
                dir.path().join("worktrees"),
            ))
            .unwrap(),
        );
        let landing = Arc::new(LandingForge {
            remote: false.into(),
            real: crate::workflow_forge::WorkflowForge {
                workspace: workspace.clone(),
                connectors: Default::default(),
            },
        });
        cfg.workflows.ports.workspace = Some(workspace);
        cfg.workflows.ports.forge = landing.clone();
        forge = Some(landing);
    }
    tamma_workflows::tutorial::testing::seed_finished(&cfg.workflows.dir).unwrap();
    let workflows_db = cfg.workflows.dir.join("workflows.sqlite");
    let hub = Arc::new(
        ProviderHub::open(
            cfg.providers,
            tamma_providers::events::null_sink(),
            pids.clone(),
        )
        .unwrap(),
    );
    hub.register(
        serde_json::from_value(json!({"instance_id": "local", "driver": "claude",
            "account_home": "isolated", "models": ["opus"]}))
        .unwrap(),
    )
    .unwrap();
    let entries = json!([{"instance_id": "local", "model": "opus"}]);
    hub.set_roles(
        serde_json::from_value(json!({"roles": [
            {"role": "architect", "entries": entries},
            {"role": "reviewer", "entries": entries},
            {"role": "orchestrator", "entries": entries},
            {"role": "developer", "entries": entries},
            {"role": "product_owner", "entries": entries},
            {"role": "tester", "entries": entries},
            {"role": "pentester", "entries": entries},
            {"role": "devops", "entries": entries},
        ]}))
        .unwrap(),
    )
    .unwrap();
    let account = factory.account("local");

    let wf =
        Arc::new(Workflows::open(cfg.workflows, super::shell_approvals::gate_events()).unwrap());
    wf.set_kicker(Arc::new(|_| {}));
    wf.governance_dial_set(json!({"value": 100}), "desktop")
        .unwrap();
    let issues = RecordingIssues::new();
    wf.set_issue_tracker(issues.clone());

    let mock = MockBrain::start(SEAT, MARKER).await.unwrap();
    mock.set_playbook(
        DESKTOP_TRIAGE_WORKFLOW_ID,
        vec![
            ("triage.mark", Role::Orchestrator, vec![]),
            ("triage.context", Role::Planner, vec![]),
            ("ambiguity.score", Role::Planner, vec![]),
            ("decision.draft", Role::Planner, vec![]),
            ("decision.review.developer", Role::Reviewer, vec![]),
            ("labels.write", Role::Orchestrator, vec![]),
            ("triage.unmark", Role::Orchestrator, vec![]),
        ],
        MARKER,
    );
    let bcfg = brain_config(dir.path(), event_poll);
    let idle = Arc::new(DaemonExecutor::new(
        None,
        None,
        Weak::new(),
        None,
        pids.clone(),
    ));
    let svc = BrainService::open(bcfg, idle).unwrap();
    svc.configure(ConfigureParams {
        tamma_ai_enabled: Some(true),
        brain_url: Some(mock.url()),
        engine: None,
    })
    .unwrap();
    svc.accept_workflow_consent().unwrap();
    svc.set_session(serde_json::from_value(json!({"seat_jwt": SEAT})).unwrap())
        .await
        .unwrap();
    svc.register_device(RegisterParams { label: None })
        .await
        .unwrap();

    // The person's checkout and the run's own worktree are different folders.
    let checkout = dir.path().join("checkout");
    let worktree = dir.path().join("run-worktree");
    std::fs::create_dir_all(&checkout).unwrap();
    std::fs::create_dir_all(&worktree).unwrap();
    std::fs::write(checkout.join("README.md"), "person's file\n").unwrap();
    World {
        forge,
        _dir: dir,
        workflows_db,
        wf,
        hub,
        account,
        issues,
        mock,
        svc,
        checkout: tamma_core::paths::canonicalize(checkout).unwrap(),
        worktree: tamma_core::paths::canonicalize(worktree).unwrap(),
        pids,
    }
}

impl World {
    /// A running work run on this computer, as the triage run's local record.
    fn work(&self) -> WorkflowRow {
        let started = self
            .wf
            .workflow_start(
                json!({"definition_id": "adl.issue-to-pr", "project_id": PROJECT,
                   "brief": "Triage the issue", "dry_run": true, "wait": false}),
                "desktop",
            )
            .unwrap();
        let id = started["workflow_id"].as_str().unwrap().to_owned();
        assert_eq!(started["status"], "running", "{started}");
        WorkflowRow {
            workflow_id: id.clone(),
            definition_id: "adl.issue-to-pr".into(),
            definition_version: 1,
            project_id: PROJECT.into(),
            issue_id: String::new(),
            correlation_id: id,
            status: "running".into(),
            generation: started["generation"].as_i64().unwrap(),
            dry_run: true,
            graph: Vec::new(),
            stage_index: 0,
            params: json!({"brief": "Triage the issue"}),
            accepted: Default::default(),
            outputs: Default::default(),
            escalation: None,
            occurrence_id: None,
            created_at: tamma_core::now_rfc3339(),
            updated_at: tamma_core::now_rfc3339(),
        }
    }

    pub(super) fn executor(&self, reference: &str) -> Arc<DaemonExecutor> {
        self.executor_for(self.work(), reference)
    }

    /// [`Self::executor`] for a run that names a confirmed test command, so its steps may use
    /// the shell (a step that may has a check to run).
    pub(super) fn executor_with_a_confirmed_check(&self, reference: &str) -> Arc<DaemonExecutor> {
        let mut row = self.work();
        row.params["test_command"] = json!(["npm", "run", "test"]);
        row.params["confirmed_commands"] = json!([["npm", "run", "test"]]);
        self.executor_for(row, reference)
    }

    /// [`Self::executor`] without pre-populating `exec.worktree`, backed by a real Git repository
    /// so `ensure_worktree` can actually create a managed worktree when a step requires one.
    pub(super) fn executor_without_worktree(&self) -> (Arc<DaemonExecutor>, PathBuf) {
        if !self.checkout.join(".git").exists() {
            let run = |args: &[&str]| {
                let st = std::process::Command::new("git")
                    .args(args)
                    .current_dir(&self.checkout)
                    .status()
                    .expect("git");
                assert!(st.success(), "git {args:?} failed");
            };
            run(&["init", "-q", "-b", "main"]);
            run(&["config", "user.email", "test@example.com"]);
            run(&["config", "user.name", "Test"]);
            run(&["add", "-A"]);
            run(&["commit", "-qm", "init"]);
        }
        let mut row = self.work();
        row.params["repo_path"] = json!(self.checkout.to_string_lossy());
        let exec = DaemonExecutor::new(
            Some(self.hub.clone()),
            Some(self.checkout.clone()),
            Arc::downgrade(&self.wf),
            Some(row),
            self.pids.clone(),
        );
        (Arc::new(exec), self.checkout.clone())
    }

    /// A second Brain service on this world's folders, as after a restart: it reads the run
    /// store and device this world's service wrote, and shares nothing in memory with it.
    pub(super) async fn reopened_brain(&self) -> BrainService {
        let mut bcfg = BrainConfig::new(self._dir.path().join("brain"));
        bcfg.retry = RetryPolicy {
            attempts: 2,
            base: std::time::Duration::from_millis(5),
            max: std::time::Duration::from_millis(10),
        };
        let idle = Arc::new(DaemonExecutor::new(
            None,
            None,
            Weak::new(),
            None,
            self.pids.clone(),
        ));
        let svc = BrainService::open(bcfg, idle).unwrap();
        svc.set_session(serde_json::from_value(json!({"seat_jwt": SEAT})).unwrap())
            .await
            .unwrap();
        svc
    }

    pub(super) fn executor_for(&self, row: WorkflowRow, reference: &str) -> Arc<DaemonExecutor> {
        let exec = DaemonExecutor::new(
            Some(self.hub.clone()),
            Some(self.checkout.clone()),
            Arc::downgrade(&self.wf),
            Some(row),
            self.pids.clone(),
        )
        .with_triage_issue(PROJECT, IssueRef::parse(reference).unwrap());
        exec.worktree.set(self.worktree.clone()).unwrap();
        Arc::new(exec)
    }

    async fn run(&self, exec: Arc<DaemonExecutor>) -> serde_json::Value {
        let params = serde_json::from_value(json!({
            "workflow_id": DESKTOP_TRIAGE_WORKFLOW_ID,
            "issue": {"title": TITLE_CANARY, "summary": BODY_CANARY,
                      "labels": [HUMAN_LABEL, "tamma:p2"]},
            "wait": true,
        }))
        .unwrap();
        self.svc.run_from_chat(params, exec).await.unwrap()
    }

    /// Nothing the issue holds, nor a local path, ever reached the Brain.
    fn assert_nothing_leaked(&self) {
        let wire = serde_json::to_string(&self.mock.request_bodies()).unwrap();
        for canary in [
            TITLE_CANARY,
            BODY_CANARY,
            "ledger.rs",
            HUMAN_LABEL,
            "Context gathered",
            &self.checkout.display().to_string(),
            &self.worktree.display().to_string(),
        ] {
            assert!(!wire.contains(canary), "canary leaked to the Brain wire");
        }
        for r in self.mock.receipts() {
            for key in r.as_object().unwrap().keys() {
                assert!(
                    ALLOWED_RECEIPT_FIELDS.contains(&key.as_str()),
                    "receipt field {key}: {r}"
                );
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_desktop_triage_run_marks_decides_labels_and_unmarks_in_its_worktree() {
    let w = world().await;
    w.issues.add(issue("acme/ledger#7", &["bug", HUMAN_LABEL]));
    // While the stages run, the marker is on the issue and Desktop owns it.
    let seen = Arc::new(StdMutex::new(Vec::new()));
    for _ in 0..4 {
        let (wf, issues, seen) = (w.wf.clone(), w.issues.clone(), seen.clone());
        w.account.next_turn_from(move |req| {
            let owned = wf
                .triage_markers_for_project(PROJECT)
                .unwrap()
                .iter()
                .any(|m| m.issue.contains('7'));
            let marked = issues.issue("acme/ledger#7").unwrap().triaging;
            seen.lock().unwrap().push((owned, marked));
            answer(req)
        });
    }

    let result = w.run(w.executor("acme/ledger#7")).await;
    assert_eq!(result["status"], "completed", "{result}");
    assert_eq!(
        *seen.lock().unwrap(),
        vec![(true, true); 4],
        "each turn ran while Desktop's marker was on"
    );

    // Every turn ran in the run's worktree, never the person's checkout, and read the issue
    // locally (fenced as untrusted data).
    let cwds = w.account.cwd_seen();
    assert!(
        cwds.len() == 4
            && cwds
                .iter()
                .all(|c| c.as_deref() == Some(w.worktree.as_path())),
        "expected all 4 triage turns to run in the worktree"
    );
    for req in w.account.requests() {
        assert!(req.input.contains(TITLE_CANARY));
        assert!(req.input.contains("<untrusted_issue_data>"));
    }

    // The receipts carry the closed vocabulary + `executed_role` on AI turns (omitted on
    // bookkeeping steps), never the model's text.
    let receipts = w.mock.receipts();
    assert_eq!(
        receipts,
        vec![
            json!({"status": "succeeded"}),
            json!({"status": "succeeded", "executed_role": "architect"}),
            json!({"status": "succeeded", "triage": {"clarity": "clear"}, "executed_role": "architect"}),
            json!({"status": "succeeded", "triage": {
                "kind": "backend-bug", "priority": "p1", "automation": "auto", "split": false},
                "executed_role": "architect"}),
            json!({"status": "succeeded", "review_approved": true, "executed_role": "reviewer"}),
            json!({"status": "succeeded"}),
            json!({"status": "succeeded"}),
        ]
    );
    w.assert_nothing_leaked();

    // The issue ends triaged (not `tamma:error`), with the person's labels kept and Desktop's
    // marker removed together with its ownership row.
    let after = w.issues.issue("acme/ledger#7").unwrap();
    assert_eq!(
        after.labels,
        vec![
            "bug",
            HUMAN_LABEL,
            "tamma:backend-bug",
            "tamma:p1",
            "tamma:auto"
        ]
    );
    assert!(!after.triaging);
    assert!(tamma_workflows::issues::TammaTriage::from_labels(&after.labels).is_triaged());
    assert!(w.wf.triage_markers_for_project(PROJECT).unwrap().is_empty());
    let marks: Vec<_> = w
        .issues
        .updates()
        .into_iter()
        .filter_map(|u| u.change.triaging)
        .collect();
    assert_eq!(marks, vec![true, false]);
    // The person's checkout is untouched.
    assert_eq!(
        std::fs::read_dir(&w.checkout).unwrap().count(),
        1,
        "nothing written to the checkout"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_marker_a_person_set_is_neither_claimed_nor_removed() {
    let w = world().await;
    w.issues
        .add(issue("acme/ledger#8", &[TRIAGING_LABEL, HUMAN_LABEL]));
    for _ in 0..4 {
        w.account.next_turn_from(answer);
    }
    let result = w.run(w.executor("acme/ledger#8")).await;
    assert_eq!(result["status"], "completed", "{result}");

    // No ownership was recorded, so the unmark left the person's marker alone.
    assert!(w.wf.triage_markers_for_project(PROJECT).unwrap().is_empty());
    let after = w.issues.issue("acme/ledger#8").unwrap();
    assert!(after.triaging);
    assert!(after.labels.iter().any(|l| l == TRIAGING_LABEL));
    assert!(after.labels.iter().any(|l| l == HUMAN_LABEL));
    assert!(w
        .issues
        .updates()
        .iter()
        .all(|u| u.change.triaging.is_none()));
    w.assert_nothing_leaked();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_triage_turn_without_the_runs_worktree_never_runs() {
    let w = world().await;
    w.issues.add(issue("acme/ledger#9", &["bug"]));
    // No work run: no managed worktree can exist, so the turn must not fall back to the
    // person's checkout.
    let exec = Arc::new(
        DaemonExecutor::new(
            Some(w.hub.clone()),
            Some(w.checkout.clone()),
            Arc::downgrade(&w.wf),
            None,
            w.pids.clone(),
        )
        .with_triage_issue(PROJECT, IssueRef::parse("acme/ledger#9").unwrap()),
    );
    let params = serde_json::from_value(json!({
        "workflow_id": DESKTOP_TRIAGE_WORKFLOW_ID,
        "issue": {"title": TITLE_CANARY},
        "wait": true,
    }))
    .unwrap();
    let result = w.svc.run_from_chat(params, exec).await.unwrap();
    assert_eq!(result["status"], "failed", "{result}");
    assert_eq!(
        result["last_error_code"],
        tamma_brain_client::BrainClientError::NoWorkspace.stable_code(),
        "{result}"
    );
    assert!(
        w.account.cwd_seen().is_empty(),
        "a turn ran outside the worktree"
    );
    w.assert_nothing_leaked();
}

/// The reason a tool was not started can name a file of the person: it stays on this computer.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn why_a_tool_was_not_started_never_reaches_the_brain() {
    use tamma_providers::driver::{ErrorKind, ProviderError, ReasonCode};
    let w = world().await;
    w.issues.add(issue("acme/ledger#7", &["bug"]));
    let why = "your Codex rules/CANARY-own-words.rules has a saved rule";
    for _ in 0..20 {
        w.account.fail_next_turn(
            ProviderError::new(ErrorKind::Unsupported, why).with_code(ReasonCode::OwnToolSettings),
        );
    }
    w.run(w.executor("acme/ledger#7")).await;
    assert!(w.account.counters().turns > 0, "no turn was tried");
    let receipts = w.mock.receipts();
    assert!(
        receipts
            .iter()
            .any(|r| ["failed", "blocked"].contains(&r["status"].as_str().unwrap())),
        "{receipts:?}"
    );
    let wire = serde_json::to_string(&w.mock.request_bodies()).unwrap();
    assert!(!wire.contains("CANARY-own-words"), "{receipts:?}");
    w.assert_nothing_leaked();
}

/// Runs one `desktop-triage` stage's default call through the executor, as the driver does.
fn step_with(
    exec: &DaemonExecutor,
    run_id: &str,
    stage: &str,
    role: Role,
    review_vote: Option<bool>,
    output_schema: Option<&str>,
    labels: Vec<&str>,
) -> CallOutcome {
    use tamma_brain_client::protocol::{ModelTier, StepDirective};
    let directive = StepDirective {
        step_id: stage.into(),
        step_seq: 1,
        stage_id: stage.into(),
        pack_version: "core@2026.11".into(),
        workflow_version: "3".into(),
        role,
        recommended_tier: ModelTier::Balanced,
        compiled_brief: format!("## {stage}\nTriage the issue."),
        acceptance_checks: vec![],
        exact_calls: vec![],
        max_retries: 1,
        directive_hash: "0".repeat(64),
        expires_at_ms: 0,
        watermark_id: String::new(),
        review_vote,
        output_schema: output_schema.map(str::to_owned),
        labels: labels.into_iter().map(str::to_owned).collect(),
        step_kind: None,
        narration: None,
        timeout_ms: None,
        poll_interval_ms: None,
        retry_policy: None,
        approval_policy: None,
        reads_stages: Vec::new(),
        output: None,
        hash: None,
        for_each: None,
        brief_fill: None,
        after_calls: None,
        seats: Vec::new(),
        pass: None,
        count_targets: None,
        prompt: None,
    };
    let cancel = tokio_util::sync::CancellationToken::new();
    let ctx = StepContext {
        run_id,
        depth: 0,
        directive: &directive,
        cancel: &cancel,
    };
    let call = tamma_brain_client::driver::default_turn(&directive);
    tokio::task::block_in_place(|| exec.execute(&ctx, &call))
}

fn step(exec: &DaemonExecutor, run_id: &str, stage: &str, role: Role) -> CallOutcome {
    step_with(exec, run_id, stage, role, None, None, Vec::new())
}

fn decided(w: &World, action: &str) -> bool {
    w.wf.decide_action(action).unwrap().decision == tamma_workflows::governance::Decision::Automated
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tracker_writes_wait_for_their_own_level_not_the_triage_level() {
    let w = world().await;
    w.issues.add(issue("acme/ledger#20", &["bug"]));
    // No work run: a write the policy does not automate is refused at once (no card).
    let exec = DaemonExecutor::new(
        Some(w.hub.clone()),
        Some(w.checkout.clone()),
        Arc::downgrade(&w.wf),
        None,
        w.pids.clone(),
    )
    .with_triage_issue(PROJECT, IssueRef::parse("acme/ledger#20").unwrap());

    // At dial 50 the triage action itself (level 1) is automated, but changing labels (55)
    // and filing issues (65) are not: every tracker write is refused and nothing is written.
    w.wf.governance_dial_set(json!({"value": 50}), "desktop")
        .unwrap();
    assert!(decided(&w, "agent-action:triage-issue"));
    assert!(!decided(&w, "effect:git.issue.labels.set"));
    assert!(!decided(&w, "tool:issue.create"));
    for stage in ["triage.mark", "labels.write", "split.create"] {
        let o = step(&exec, "triage-run-1", stage, Role::Orchestrator);
        assert_eq!(o.status, CallStatus::Blocked, "{stage}");
        assert_eq!(o.note.as_deref(), Some("governance.denied"), "{stage}");
    }
    assert!(w.issues.updates().is_empty(), "{:?}", w.issues.updates());
    assert!(w.issues.creates().is_empty());
    assert!(w.wf.triage_markers_for_project(PROJECT).unwrap().is_empty());

    // At dial 60 labels may change, but filing sub-issues still is not automated.
    w.wf.governance_dial_set(json!({"value": 60}), "desktop")
        .unwrap();
    assert_eq!(
        step(&exec, "triage-run-1", "triage.mark", Role::Orchestrator).status,
        CallStatus::Succeeded
    );
    let split = step(&exec, "triage-run-1", "split.create", Role::Orchestrator);
    assert_eq!(split.note.as_deref(), Some("governance.denied"));
    assert!(w.issues.creates().is_empty());
    assert_eq!(w.issues.updates().len(), 1);
}

/// D15-2b CT-3: a 3–1 majority approval (1 negative review vote + 3 positive specialist votes)
/// never drops the draft or writes `tamma:error`; `labels.write` writes Brain's supplied
/// `tamma:` labels verbatim and `triage.unmark` removes `tamma:triaging`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ct3_three_to_one_majority_approve_writes_brain_labels_without_dropping_draft() {
    use tamma_brain_client::protocol::{CanonicalRole, ModelTier, StepDirective};
    let w = world().await;
    w.issues.add(issue("acme/ledger#21", &["bug", HUMAN_LABEL]));

    let dir_step = |seq: u32,
                    stage: &str,
                    role: Role,
                    review_vote: Option<bool>,
                    output_schema: Option<&str>,
                    labels: Vec<&str>| StepDirective {
        step_id: format!("{stage}-{seq}"),
        step_seq: seq,
        stage_id: stage.into(),
        pack_version: "core@2026.11".into(),
        workflow_version: "3".into(),
        role,
        recommended_tier: ModelTier::Frontier,
        compiled_brief: format!("## {stage}\nTriage step."),
        acceptance_checks: vec![],
        exact_calls: vec![],
        max_retries: 2,
        directive_hash: "0".repeat(64),
        expires_at_ms: 9_999_999_999_999,
        watermark_id: String::new(),
        review_vote,
        output_schema: output_schema.map(str::to_owned),
        labels: labels.into_iter().map(str::to_owned).collect(),
        step_kind: None,
        narration: None,
        timeout_ms: None,
        poll_interval_ms: None,
        retry_policy: None,
        approval_policy: None,
        reads_stages: Vec::new(),
        output: None,
        hash: None,
        for_each: None,
        brief_fill: None,
        after_calls: None,
        seats: Vec::new(),
        pass: None,
        count_targets: None,
        prompt: None,
    };

    w.mock.set_playbook_directives(
        DESKTOP_TRIAGE_WORKFLOW_ID,
        vec![
            dir_step(1, "triage.mark", Role::Orchestrator, None, None, vec![]),
            dir_step(2, "triage.context", Role::Developer, None, None, vec![]),
            dir_step(3, "ambiguity.score", Role::ProductOwner, None, None, vec![]),
            dir_step(4, "decision.draft", Role::ProductOwner, None, None, vec![]),
            dir_step(
                5,
                "decision.review.developer",
                Role::Developer,
                Some(true),
                Some("review_vote"),
                vec![],
            ),
            dir_step(
                6,
                "decision.review.tester",
                Role::Tester,
                Some(true),
                Some("review_vote"),
                vec![],
            ),
            dir_step(
                7,
                "decision.review.pentester",
                Role::Pentester,
                Some(true),
                Some("review_vote"),
                vec![],
            ),
            dir_step(
                8,
                "decision.review.devops",
                Role::Devops,
                Some(true),
                Some("review_vote"),
                vec![],
            ),
            dir_step(
                9,
                "labels.write",
                Role::Orchestrator,
                None,
                None,
                vec!["tamma:backend-bug", "tamma:p1", "tamma:auto"],
            ),
            dir_step(10, "triage.unmark", Role::Orchestrator, None, None, vec![]),
        ],
    );

    // 7 AI turns: context, score, draft, then 4 specialist seats (1 reject + 3 approve = 3-1).
    w.account
        .next_turn_from(|_| reply("Context gathered.".into()));
    w.account
        .next_turn_from(|_| reply(json!({"clarity": "clear"}).to_string()));
    w.account.next_turn_from(|_| {
        reply(
            json!({"kind": "backend-bug", "priority": "p1", "automation": "auto", "split": false})
                .to_string(),
        )
    });
    // Seat 1 (developer): negative vote!
    w.account.next_turn_from(|_| {
        reply(
            json!({"verdict": "request_changes", "issues": [
                {"id": "R1", "severity": "blocking", "description": "Check priority."}]})
            .to_string(),
        )
    });
    // Seats 2, 3, 4 (tester, pentester, devops): approve!
    for _ in 0..3 {
        w.account
            .next_turn_from(|_| reply(json!({"verdict": "approve", "issues": []}).to_string()));
    }

    let result = w.run(w.executor("acme/ledger#21")).await;
    assert_eq!(result["status"], "completed", "{result}");

    // Verify all 10 receipts: specialist votes extracted without Role::Reviewer,
    // `executed_role` present on all 7 AI turns and omitted on all 3 bookkeeping steps.
    let receipts = w.mock.receipts();
    assert_eq!(receipts.len(), 10, "{receipts:?}");
    assert_eq!(receipts[0], json!({"status": "succeeded"})); // triage.mark
    assert_eq!(
        receipts[1],
        json!({"status": "succeeded", "executed_role": CanonicalRole::Developer.as_str()})
    );
    assert_eq!(
        receipts[4],
        json!({
            "status": "succeeded",
            "review_approved": false,
            "executed_role": CanonicalRole::Developer.as_str(),
        })
    );
    assert_eq!(
        receipts[5],
        json!({
            "status": "succeeded",
            "review_approved": true,
            "executed_role": CanonicalRole::Tester.as_str(),
        })
    );
    assert_eq!(
        receipts[6],
        json!({
            "status": "succeeded",
            "review_approved": true,
            "executed_role": CanonicalRole::Pentester.as_str(),
        })
    );
    assert_eq!(
        receipts[7],
        json!({
            "status": "succeeded",
            "review_approved": true,
            "executed_role": CanonicalRole::Devops.as_str(),
        })
    );
    assert_eq!(receipts[8], json!({"status": "succeeded"})); // labels.write (bookkeeping)
    assert_eq!(receipts[9], json!({"status": "succeeded"})); // triage.unmark (bookkeeping)

    // Tracker received exact Brain-supplied labels (never `tamma:error`) and `tamma:triaging`
    // was removed.
    let after = w.issues.issue("acme/ledger#21").unwrap();
    assert_eq!(
        after.labels,
        vec![
            "bug",
            HUMAN_LABEL,
            "tamma:backend-bug",
            "tamma:p1",
            "tamma:auto"
        ]
    );
    assert!(!after.triaging);
    w.assert_nothing_leaked();
}

/// D15-2b CT-3: on 2–2 panel reject after max rounds, tracker receives Brain's
/// `tamma:needs-human` (never stale draft labels); a malformed or failed review turn returns
/// `needs_revision` / `failed` without wiping the draft and succeeds cleanly on retry.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ct3_panel_reject_writes_brain_needs_human_and_failed_review_retries_without_wiping_draft()
{
    use tamma_brain_client::protocol::CanonicalRole;
    let w = world().await;
    let draft = || {
        reply(
            json!({"kind": "backend-bug", "priority": "p1", "automation": "auto", "split": false})
                .to_string(),
        )
    };

    // Case 1: 2–2 panel reject → Brain supplies `["tamma:needs-human"]` on `labels.write`.
    // Tracker must receive `tamma:needs-human`, NOT stale draft labels.
    w.issues.add(issue("acme/ledger#210", &["bug"]));
    let exec = w.executor("acme/ledger#210");
    w.account.next_turn_from(move |_| draft());
    let drafted = step(
        &exec,
        "triage-run-210",
        "decision.draft",
        Role::ProductOwner,
    );
    assert_eq!(drafted.status, CallStatus::Succeeded);
    assert_eq!(drafted.executed_role, Some(CanonicalRole::ProductOwner));

    // 2 reject + 2 approve votes across specialist seats.
    for (stage, role, verdict) in [
        (
            "decision.review.developer",
            Role::Developer,
            "request_changes",
        ),
        ("decision.review.tester", Role::Tester, "approve"),
        ("decision.review.pentester", Role::Pentester, "reject"),
        ("decision.review.devops", Role::Devops, "approve"),
    ] {
        w.account
            .next_turn_from(move |_| reply(json!({"verdict": verdict, "issues": []}).to_string()));
        let vote = step_with(
            &exec,
            "triage-run-210",
            stage,
            role,
            Some(true),
            Some("review_vote"),
            vec![],
        );
        assert_eq!(vote.status, CallStatus::Succeeded, "{stage}");
        assert_eq!(vote.review_approved, Some(verdict == "approve"), "{stage}");
        assert_eq!(vote.executed_role, Some(role.canonical()), "{stage}");
    }

    // Brain rejects after max rounds and instructs `labels.write` with `tamma:needs-human`
    // (plus an unallowlisted human label that Desktop must filter out).
    let wrote = step_with(
        &exec,
        "triage-run-210",
        "labels.write",
        Role::Orchestrator,
        None,
        None,
        vec!["tamma:needs-human", "untrusted-human-label"],
    );
    assert_eq!(wrote.status, CallStatus::Succeeded, "{wrote:?}");
    assert_eq!(wrote.executed_role, None);
    let labels = w.issues.issue("acme/ledger#210").unwrap().labels;
    assert_eq!(labels, vec!["bug", "tamma:needs-human"]);

    // Case 2: malformed vote returns `needs_revision` with `review_approved: None` (never
    // corrupting tally) and does NOT wipe draft; retry succeeds and writes decided labels
    // even on pre-D15-2b fallback (`labels: []`).
    w.issues.add(issue("acme/ledger#211", &["bug"]));
    let exec = w.executor("acme/ledger#211");
    w.account.next_turn_from(move |_| draft());
    assert_eq!(
        step(
            &exec,
            "triage-run-211",
            "decision.draft",
            Role::ProductOwner
        )
        .status,
        CallStatus::Succeeded
    );
    // Malformed vote (no verdict field): must return NeedsRevision and review_approved: None.
    w.account
        .next_turn_from(|_| reply("not valid json verdict".to_owned()));
    let malformed = step_with(
        &exec,
        "triage-run-211",
        "decision.review.pentester",
        Role::Pentester,
        Some(true),
        Some("review_vote"),
        vec![],
    );
    assert_eq!(malformed.status, CallStatus::NeedsRevision, "{malformed:?}");
    assert_eq!(malformed.review_approved, None, "{malformed:?}");
    assert_eq!(malformed.executed_role, Some(CanonicalRole::Pentester));

    // Retry succeeds with approve vote.
    w.account
        .next_turn_from(|_| reply(json!({"verdict": "approve", "issues": []}).to_string()));
    let retried = step_with(
        &exec,
        "triage-run-211",
        "decision.review.pentester",
        Role::Pentester,
        Some(true),
        Some("review_vote"),
        vec![],
    );
    assert_eq!(retried.status, CallStatus::Succeeded, "{retried:?}");
    assert_eq!(retried.review_approved, Some(true));

    // Even without explicit directive.labels (pre-D15-2b Brain fallback), draft was NOT wiped
    // by the failed/retried review turn.
    assert_eq!(
        step(&exec, "triage-run-211", "labels.write", Role::Orchestrator).status,
        CallStatus::Succeeded
    );
    let labels = w.issues.issue("acme/ledger#211").unwrap().labels;
    assert_eq!(
        labels,
        vec!["bug", "tamma:backend-bug", "tamma:p1", "tamma:auto"]
    );

    // Case 3: a later `decision.draft` that fails replaces an earlier good local fallback draft.
    w.issues.add(issue("acme/ledger#22", &["bug"]));
    let exec = w.executor("acme/ledger#22");
    w.account.next_turn_from(move |_| draft());
    w.account
        .next_turn_from(|_| reply("I could not decide.".to_owned()));
    assert_eq!(
        step(&exec, "triage-run-22", "decision.draft", Role::ProductOwner).status,
        CallStatus::Succeeded
    );
    assert_eq!(
        step(&exec, "triage-run-22", "decision.draft", Role::ProductOwner).status,
        CallStatus::NeedsRevision
    );
    let wrote = step(&exec, "triage-run-22", "labels.write", Role::Orchestrator);
    assert_eq!(wrote.status, CallStatus::Succeeded, "{wrote:?}");
    let labels = w.issues.issue("acme/ledger#22").unwrap().labels;
    assert_eq!(labels, vec!["bug", "tamma:error"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sub_issues_are_filed_once_per_run() {
    let w = world().await;
    w.issues.add(issue("acme/ledger#23", &["bug"]));
    let exec = w.executor("acme/ledger#23");
    let children = |n: usize| {
        let items: Vec<_> = (0..n)
            .map(|i| json!({"title": format!("Part {i}"), "body": "Do it."}))
            .collect();
        reply(json!({ "children": items }).to_string())
    };
    w.account.next_turn_from(move |_| children(2));
    w.account.next_turn_from(move |_| children(3));
    let count = |o: &CallOutcome| o.triage.as_ref().and_then(|t| t.child_count);

    assert_eq!(
        count(&step(
            &exec,
            "triage-run-1",
            "split.decompose",
            Role::Planner
        )),
        Some(2)
    );
    assert_eq!(
        count(&step(
            &exec,
            "triage-run-1",
            "split.create",
            Role::Orchestrator
        )),
        Some(2)
    );
    // A retried create files nothing more.
    assert_eq!(
        count(&step(
            &exec,
            "triage-run-1",
            "split.create",
            Role::Orchestrator
        )),
        Some(2)
    );
    // A decomposition after the filing reports what was filed, and files nothing new.
    assert_eq!(
        count(&step(
            &exec,
            "triage-run-1",
            "split.decompose",
            Role::Planner
        )),
        Some(2)
    );
    assert_eq!(
        count(&step(
            &exec,
            "triage-run-1",
            "split.create",
            Role::Orchestrator
        )),
        Some(2)
    );
    let ids: Vec<String> = w
        .issues
        .creates()
        .into_iter()
        .map(|c| c.command_id)
        .collect();
    assert_eq!(
        ids,
        vec![
            "triage-split:triage-run-1:1:0",
            "triage-split:triage-run-1:1:1"
        ]
    );
}

/// An acting Jev that answers the triage size fork with `split`, keeping every state it saw.
#[derive(Debug, Default)]
struct SplitJev {
    states: StdMutex<Vec<String>>,
}

impl tamma_decide::DecisionEngine for SplitJev {
    fn decision_module_act_enabled(&self) -> bool {
        true
    }
    fn evaluate(
        &self,
        point: &tamma_decide::DecisionPoint,
        state: &tamma_decide::DecisionState,
    ) -> tamma_decide::Evaluation {
        self.states
            .lock()
            .unwrap()
            .push(serde_json::to_string(state).unwrap());
        let mut e = tamma_decide::RulesEngine.evaluate(point, state);
        if point.id != tamma_decide::DECISION_MODULE_POINT_ID {
            return e;
        }
        let choice = |c: &str| tamma_decide::Answer::Choice {
            choice: c.into(),
            confidence: 0.9,
            probabilities: std::collections::BTreeMap::from([(c.to_owned(), 0.95)]),
        };
        e.engine = "jev".into();
        e.fallback_reason = None;
        e.chosen_action = "split".into();
        e.answers = std::collections::BTreeMap::from([
            ("escalate".to_owned(), choice("proceed")),
            ("choice".to_owned(), choice("split")),
        ]);
        e
    }
}

/// D15-2b CT-3: Desktop never rewrites `draft.split` or invokes `triage_size_fork` in Full
/// mode. Both `split: false` and `split: true` reach Brain untouched even when an acting local
/// Jev prefers the opposite, and zero `WorkflowFork` deciders are invoked.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ct3_split_override_is_blocked_and_zero_jev_forks_run_in_full_mode() {
    let jev = Arc::new(SplitJev::default());
    let w = world_with(Some(jev.clone())).await;
    w.issues.add(issue("acme/ledger#9", &["bug", HUMAN_LABEL]));
    for _ in 0..4 {
        w.account.next_turn_from(answer);
    }
    let result = w.run(w.executor("acme/ledger#9")).await;
    assert_eq!(result["status"], "completed", "{result}");

    // `answer` emits `split: false`; Brain must receive `split: false` untouched even though
    // `SplitJev` always wants `"split"`.
    let draft = &w.mock.receipts()[3];
    assert_eq!(draft["triage"]["split"], false, "{draft}");
    let after = w.issues.issue("acme/ledger#9").unwrap();
    assert!(
        !after.labels.iter().any(|l| l == "tamma:split"),
        "{:?}",
        after.labels
    );
    w.assert_nothing_leaked();

    // Also verify `split: true` passes through untouched with zero Jev fork calls.
    w.issues.add(issue("acme/ledger#10", &["bug"]));
    let exec = w.executor("acme/ledger#10");
    w.account.next_turn_from(|_| {
        reply(
            json!({"kind": "feature", "priority": "p2", "automation": "auto", "split": true})
                .to_string(),
        )
    });
    let drafted_true = step(&exec, "triage-run-10", "decision.draft", Role::ProductOwner);
    assert_eq!(
        drafted_true.triage.as_ref().and_then(|t| t.split),
        Some(true),
        "{drafted_true:?}"
    );

    // Zero Jev `WorkflowFork` invocations during Full-mode runs.
    let states = jev.states.lock().unwrap().clone();
    assert!(
        states.iter().all(|s| !s.contains("\"triage_size\"")),
        "Full-mode triage must never invoke triage_size_fork: {states:?}"
    );
    assert!(
        states.is_empty(),
        "Full-mode triage must record zero Desktop Jev fork invocations: {states:?}"
    );
}

/// D15-2b: a restarted triage run still files sub-issues at most once per run and invokes zero
/// Desktop Jev `triage_size` forks.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restarted_triage_run_files_once_and_invokes_zero_jev_forks() {
    let jev = Arc::new(SplitJev::default());
    let w = world_with(Some(jev.clone())).await;
    w.issues.add(issue("acme/ledger#31", &["bug"]));
    let children = reply(
        json!({"children": [{"title": "Part 0", "body": "a"}, {"title": "Part 1", "body": "b"}]})
            .to_string(),
    );
    w.account.next_turn_from(move |_| children.clone());
    let first = w.executor("acme/ledger#31");
    step(&first, "triage-run-31", "split.decompose", Role::Developer);
    step(&first, "triage-run-31", "split.create", Role::Orchestrator);
    assert_eq!(w.issues.creates().len(), 2);
    drop(first);

    // The daemon restarts: a fresh executor with no in-memory triage state.
    let resumed = w.executor("acme/ledger#31");
    w.account.next_turn_from(answer);
    let draft = step(
        &resumed,
        "triage-run-31",
        "decision.draft",
        Role::ProductOwner,
    );
    assert_eq!(
        draft.triage.as_ref().and_then(|t| t.split),
        Some(false),
        "{draft:?}"
    );
    assert!(
        jev.states.lock().unwrap().is_empty(),
        "zero Jev forks on Full-mode triage"
    );
    let created = step(
        &resumed,
        "triage-run-31",
        "split.create",
        Role::Orchestrator,
    );
    assert_eq!(created.triage.as_ref().and_then(|t| t.child_count), Some(2));
    assert_eq!(w.issues.creates().len(), 2, "nothing filed twice");
}

/// D15-2 CT-3: explicit `review_vote` / `output_schema: "review_vote"` extracts
/// `review_approved` on ANY specialist role (even outside `desktop-triage` stages and without
/// `Role::Reviewer`), including `split.review.*` and `split.decide`, while propagating real
/// `executed_role` from `ProviderHub` admission.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ct3_specialist_review_votes_extract_without_reviewer_role() {
    use tamma_brain_client::protocol::CanonicalRole;
    let w = world().await;
    w.issues.add(issue("acme/ledger#40", &["bug"]));
    let exec = w.executor("acme/ledger#40");

    // Triage split review panel seats + orchestrator tie-break (`split.decide`).
    for (stage, role, verdict) in [
        ("split.review.product_owner", Role::ProductOwner, "approve"),
        ("split.review.tester", Role::Tester, "approve"),
        ("split.review.pentester", Role::Pentester, "request_changes"),
        ("split.review.devops", Role::Devops, "approve"),
        ("split.decide", Role::Orchestrator, "approve"),
    ] {
        w.account
            .next_turn_from(move |_| reply(json!({"verdict": verdict, "issues": []}).to_string()));
        let out = step_with(
            &exec,
            "triage-run-40",
            stage,
            role,
            Some(true),
            Some("review_vote"),
            vec![],
        );
        assert_eq!(out.status, CallStatus::Succeeded, "{stage}");
        assert_eq!(out.review_approved, Some(verdict == "approve"), "{stage}");
        assert_eq!(out.executed_role, Some(role.canonical()), "{stage}");
    }

    // Non-triage Brain step with `output_schema: "review_vote"` on a specialist role
    // (`Role::Pentester`, NOT `Role::Reviewer`): must still extract `review_approved`.
    w.account
        .next_turn_from(|_| reply(json!({"verdict": "approve", "issues": []}).to_string()));
    let non_triage = step_with(
        &exec,
        "non-triage-40",
        "security.audit.vote",
        Role::Pentester,
        None,
        Some("review_vote"),
        vec![],
    );
    assert_eq!(non_triage.status, CallStatus::Succeeded, "{non_triage:?}");
    assert_eq!(non_triage.review_approved, Some(true));
    assert_eq!(non_triage.executed_role, Some(CanonicalRole::Pentester));
}

/// D15-2b CT-3: Full-mode coding/review/repair failure run records zero invocations of Desktop
/// Jev `WorkflowFork` deciders.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ct3_full_mode_failure_run_records_zero_desktop_jev_fork_invocations() {
    let jev = Arc::new(SplitJev::default());
    let w = world_with(Some(jev.clone())).await;
    w.mock.set_playbook(
        "full-review-repair-fail",
        vec![
            ("implement", Role::Developer, vec![]),
            ("review", Role::Reviewer, vec![]),
            ("repair", Role::Repairer, vec![]),
        ],
        MARKER,
    );
    w.account.next_turn_from(|_| reply("implemented".into()));
    w.account.next_turn_from(|_| {
        reply(
            json!({"verdict": "request_changes", "issues": [
                {"id": "B1", "severity": "blocking", "description": "Missing check."}]})
            .to_string(),
        )
    });
    w.account.next_turn_from(|_| reply("repaired".into()));

    let exec = Arc::new(DaemonExecutor::new(
        Some(w.hub.clone()),
        Some(w.checkout.clone()),
        Arc::downgrade(&w.wf),
        Some(w.work()),
        w.pids.clone(),
    ));
    exec.worktree.set(w.worktree.clone()).unwrap();

    let params = serde_json::from_value(json!({
        "workflow_id": "full-review-repair-fail",
        "issue": {"title": "Fix check", "summary": "details", "labels": []},
        "wait": true,
    }))
    .unwrap();
    let _ = w.svc.run_from_chat(params, exec).await.unwrap();
    assert!(
        jev.states.lock().unwrap().is_empty(),
        "Full-mode coding/review/repair run must invoke zero Desktop Jev forks: {:?}",
        jev.states.lock().unwrap()
    );
}

/// D15-1: a step that ran an AI turn reports the canonical role the hub admitted its dispatch
/// as (`planner` is admitted as `architect`); a bookkeeping step (marking, writing labels)
/// admits no turn and reports none.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_turn_reports_the_role_it_was_admitted_as_and_bookkeeping_reports_none() {
    use tamma_brain_client::protocol::CanonicalRole;
    let w = world().await;
    w.issues.add(issue("acme/ledger#31", &["bug"]));
    let exec = w.executor("acme/ledger#31");
    let turns = || w.account.counters().turns;
    let mark = step(&exec, "triage-run-31", "triage.mark", Role::Orchestrator);
    assert_eq!(mark.status, CallStatus::Succeeded, "{mark:?}");
    assert_eq!(mark.executed_role, None);
    assert_eq!(turns(), 0, "a bookkeeping step called a provider");

    w.account.next_turn_from(|_| {
        reply(
            json!({"kind": "backend-bug", "priority": "p1", "automation": "auto", "split": false})
                .to_string(),
        )
    });
    let drafted = step(&exec, "triage-run-31", "decision.draft", Role::Planner);
    assert_eq!(drafted.status, CallStatus::Succeeded, "{drafted:?}");
    assert_eq!(drafted.executed_role, Some(CanonicalRole::Architect));
    assert_eq!(turns(), 1);

    w.account
        .next_turn_from(|_| reply(json!({"verdict": "approve", "issues": []}).to_string()));
    let review = step(
        &exec,
        "triage-run-31",
        "decision.review.developer",
        Role::Reviewer,
    );
    assert_eq!(review.review_approved, Some(true), "{review:?}");
    assert_eq!(review.executed_role, Some(CanonicalRole::Reviewer));

    let wrote = step(&exec, "triage-run-31", "labels.write", Role::Orchestrator);
    assert_eq!(wrote.status, CallStatus::Succeeded, "{wrote:?}");
    assert_eq!(wrote.executed_role, None);
    assert_eq!(turns(), 2, "a bookkeeping step called a provider");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tracker_action_on_triage_bookkeeping_stages_never_executes_triage_writes() {
    use tamma_brain_client::protocol::{ModelTier, StepDirective};
    let w = world().await;
    w.issues
        .add(issue("acme/ledger#32", &["bug", "tamma:triaging"]));
    let exec = w.executor("acme/ledger#32");
    let cancel = tokio_util::sync::CancellationToken::new();

    for stage in [
        "triage.mark",
        "labels.write",
        "triage.unmark",
        "split.create",
    ] {
        let directive = StepDirective {
            step_id: format!("{stage}-1"),
            step_seq: 1,
            stage_id: stage.into(),
            pack_version: "core@2026.11".into(),
            workflow_version: "3".into(),
            role: Role::Orchestrator,
            recommended_tier: ModelTier::Balanced,
            compiled_brief: String::new(),
            acceptance_checks: vec![],
            exact_calls: vec![],
            max_retries: 1,
            directive_hash: "0".repeat(64),
            expires_at_ms: 0,
            watermark_id: String::new(),
            review_vote: None,
            output_schema: None,
            labels: vec!["tamma:p1".into()],
            reads_stages: Vec::new(),
            step_kind: None,
            narration: None,
            timeout_ms: None,
            poll_interval_ms: None,
            retry_policy: None,
            approval_policy: None,
            output: None,
            hash: None,
            for_each: None,
            brief_fill: None,
            after_calls: None,
            seats: Vec::new(),
            pass: None,
            count_targets: None,
            prompt: None,
        };
        let ctx = StepContext {
            run_id: "triage-run-32",
            depth: 0,
            directive: &directive,
            cancel: &cancel,
        };
        let out = tokio::task::block_in_place(|| {
            exec.execute(
                &ctx,
                &ExactCall::TrackerAction {
                    action: "tracker.issue.label".into(),
                    params: None,
                },
            )
        });
        assert_eq!(out.status, CallStatus::Blocked, "{stage}: {out:?}");
        assert_eq!(
            out.note.as_deref(),
            Some("tracker_action.unsupported"),
            "{stage}"
        );
    }
    assert!(
        w.issues.updates().is_empty(),
        "TrackerAction on triage stages must never mutate labels: {:?}",
        w.issues.updates()
    );
    assert!(
        w.issues.creates().is_empty(),
        "TrackerAction on split.create must never file sub-issues"
    );
    assert!(
        w.wf.triage_markers_for_project(PROJECT).unwrap().is_empty(),
        "TrackerAction on triage.mark must never record a triage marker"
    );
}
