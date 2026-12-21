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

const SEAT: &str = "h.e30.s";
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

pub(super) struct World {
    _dir: tempfile::TempDir,
    /// The run store's database, for reading what a gate recorded.
    pub(super) workflows_db: PathBuf,
    pub(super) wf: Arc<Workflows>,
    pub(super) hub: Arc<ProviderHub>,
    pub(super) account: Arc<ScriptedAccount>,
    issues: Arc<RecordingIssues>,
    mock: MockBrain,
    svc: BrainService,
    checkout: PathBuf,
    worktree: PathBuf,
    pids: tamma_core::agent_pids::AgentPidRegistry,
}

pub(super) async fn world() -> World {
    world_with(None).await
}

/// [`world`] with a workspace for the runs' managed checkouts.
pub(super) async fn world_with_checkouts() -> World {
    world_built(None, true).await
}

async fn world_with(decisions: Option<Arc<dyn tamma_decide::DecisionEngine>>) -> World {
    world_built(decisions, false).await
}

async fn world_built(
    decisions: Option<Arc<dyn tamma_decide::DecisionEngine>>,
    checkouts: bool,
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
    if checkouts {
        cfg.workflows.ports.workspace = Some(Arc::new(
            tamma_git::Workspace::open(tamma_git::WorkspaceConfig::new(
                dir.path().join("worktrees"),
            ))
            .unwrap(),
        ));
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
        ]}))
        .unwrap(),
    )
    .unwrap();
    let account = factory.account("local");

    let wf = Arc::new(Workflows::open(cfg.workflows, tamma_workflows::null_sink()).unwrap());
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
    let mut bcfg = BrainConfig::new(dir.path().join("brain"));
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
        let exec = DaemonExecutor::new(
            Some(self.hub.clone()),
            Some(self.checkout.clone()),
            Arc::downgrade(&self.wf),
            Some(self.work()),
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

    // The receipts carry the closed vocabulary, never the model's text.
    let receipts = w.mock.receipts();
    assert_eq!(
        receipts,
        vec![
            json!({"status": "succeeded"}),
            json!({"status": "succeeded"}),
            json!({"status": "succeeded", "triage": {"clarity": "clear"}}),
            json!({"status": "succeeded", "triage": {
                "kind": "backend-bug", "priority": "p1", "automation": "auto", "split": false}}),
            json!({"status": "succeeded", "review_approved": true}),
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

/// Runs one `desktop-triage` stage's default call through the executor, as the driver does.
fn step(exec: &DaemonExecutor, run_id: &str, stage: &str, role: Role) -> CallOutcome {
    step_calling(exec, run_id, stage, role, None)
}

/// [`step`] with `call` instead of the stage's default call.
fn step_calling(
    exec: &DaemonExecutor,
    run_id: &str,
    stage: &str,
    role: Role,
    call: Option<ExactCall>,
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
        v3: Default::default(),
    };
    let cancel = tokio_util::sync::CancellationToken::new();
    let ctx = StepContext {
        run_id,
        depth: 0,
        directive: &directive,
        cancel: &cancel,
    };
    let call = call.unwrap_or_else(|| tamma_brain_client::driver::default_turn(&directive));
    tokio::task::block_in_place(|| exec.execute(&ctx, &call))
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_draft_a_review_rejected_or_that_failed_is_never_written_as_labels() {
    let w = world().await;
    let draft = || {
        reply(
            json!({"kind": "backend-bug", "priority": "p1", "automation": "auto", "split": false})
                .to_string(),
        )
    };
    // A review that asks for changes.
    w.issues.add(issue("acme/ledger#21", &["bug"]));
    let exec = w.executor("acme/ledger#21");
    w.account.next_turn_from(move |_| draft());
    w.account.next_turn_from(|_| {
        reply(
            json!({"verdict": "request_changes", "issues": [
                {"id": "R1", "severity": "blocking", "description": "Wrong kind."}]})
            .to_string(),
        )
    });
    let drafted = step(&exec, "triage-run-21", "decision.draft", Role::Planner);
    assert!(drafted
        .triage
        .as_ref()
        .is_some_and(|t| t.automation.is_some()));
    let review = step(
        &exec,
        "triage-run-21",
        "decision.review.developer",
        Role::Reviewer,
    );
    assert_eq!(review.review_approved, Some(false));
    assert_eq!(
        step(&exec, "triage-run-21", "labels.write", Role::Orchestrator).status,
        CallStatus::Succeeded
    );
    let labels = w.issues.issue("acme/ledger#21").unwrap().labels;
    assert_eq!(labels, vec!["bug", "tamma:error"]);

    // A later draft that fails replaces an earlier good one.
    w.issues.add(issue("acme/ledger#22", &["bug"]));
    let exec = w.executor("acme/ledger#22");
    w.account.next_turn_from(move |_| draft());
    w.account
        .next_turn_from(|_| reply("I could not decide.".to_owned()));
    assert_eq!(
        step(&exec, "triage-run-22", "decision.draft", Role::Planner).status,
        CallStatus::Succeeded
    );
    assert_eq!(
        step(&exec, "triage-run-22", "decision.draft", Role::Planner).status,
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

/// #204: the triage size fork lets Jev choose among small / medium / large / split from
/// closed facts only; its `split` reaches the draft's receipt and the labels, and nothing the
/// issue holds is sent to Jev.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_triage_size_fork_lets_jev_split_from_abstract_facts_only() {
    let jev = Arc::new(SplitJev::default());
    let w = world_with(Some(jev.clone())).await;
    w.issues.add(issue("acme/ledger#9", &["bug", HUMAN_LABEL]));
    for _ in 0..4 {
        w.account.next_turn_from(answer);
    }
    let result = w.run(w.executor("acme/ledger#9")).await;
    assert_eq!(result["status"], "completed", "{result}");

    let draft = &w.mock.receipts()[3];
    assert_eq!(draft["triage"]["split"], true, "{draft}");
    let after = w.issues.issue("acme/ledger#9").unwrap();
    assert!(
        after.labels.iter().any(|l| l == "tamma:split"),
        "{:?}",
        after.labels
    );
    w.assert_nothing_leaked();

    let states = jev.states.lock().unwrap().clone();
    let fork: Vec<_> = states
        .iter()
        .filter(|s| s.contains("\"triage_size\""))
        .collect();
    assert_eq!(fork.len(), 1, "{states:?}");
    for state in &states {
        for canary in [TITLE_CANARY, BODY_CANARY, "ledger", HUMAN_LABEL, PROJECT] {
            assert!(!state.contains(canary), "{canary} reached Jev: {state}");
        }
    }
    let fork: serde_json::Value = serde_json::from_str(fork[0]).unwrap();
    assert_eq!(fork["fork"]["split_proposed"], false);
    assert_eq!(fork["option_count"], 4);
}

/// #204: a triage run restarted after it filed sub-issues still keeps the split cap: the size
/// fork no longer offers `split` (Jev naming it changes nothing), and nothing is filed again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restarted_triage_run_keeps_the_split_cap_of_the_size_fork() {
    let jev = Arc::new(SplitJev::default());
    let w = world_with(Some(jev.clone())).await;
    w.issues.add(issue("acme/ledger#31", &["bug"]));
    let children = reply(
        json!({"children": [{"title": "Part 0", "body": "a"}, {"title": "Part 1", "body": "b"}]})
            .to_string(),
    );
    w.account.next_turn_from(move |_| children.clone());
    let first = w.executor("acme/ledger#31");
    step(&first, "triage-run-31", "split.decompose", Role::Planner);
    step(&first, "triage-run-31", "split.create", Role::Orchestrator);
    assert_eq!(w.issues.creates().len(), 2);
    drop(first);

    // The daemon restarts: a fresh executor with no in-memory triage state.
    let resumed = w.executor("acme/ledger#31");
    w.account.next_turn_from(answer);
    let draft = step(&resumed, "triage-run-31", "decision.draft", Role::Planner);
    assert_eq!(
        draft.triage.as_ref().and_then(|t| t.split),
        Some(false),
        "{draft:?}"
    );
    let states = jev.states.lock().unwrap().clone();
    let fork: Vec<serde_json::Value> = states
        .iter()
        .filter(|s| s.contains("\"triage_size\""))
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    assert_eq!(fork.len(), 1, "{states:?}");
    assert_eq!(fork[0]["option_count"], 3, "split is not offered");
    let created = step(
        &resumed,
        "triage-run-31",
        "split.create",
        Role::Orchestrator,
    );
    assert_eq!(created.triage.as_ref().and_then(|t| t.child_count), Some(2));
    assert_eq!(w.issues.creates().len(), 2, "nothing filed twice");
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

/// Each v3-only call on `stage` is refused as `unsupported`, writes nothing to the tracker,
/// withdraws the change's approval and is logged with the call and the stage. The stage's
/// normal v2 call on the same executor then still runs.
fn assert_v3_only_calls_are_refused(
    w: &World,
    exec: &DaemonExecutor,
    reference: &str,
    stage: &str,
) {
    let written = || {
        (
            w.issues.issue(reference).unwrap().labels,
            w.issues.updates().len(),
            w.issues.creates().len(),
        )
    };
    let before = written();
    let calls: Vec<ExactCall> = serde_json::from_value(json!([
        {"type": "project_probe", "probes": ["git_status"]},
        {"type": "hygiene_action", "action": "propose"},
        {"type": "done_facts", "checks": ["tests"]},
        {"type": "tracker_action", "action": "close_issue"},
    ]))
    .unwrap();
    for call in calls {
        let kind = call.kind();
        exec.delivery.lock().unwrap().approved = true;
        let (outcome, logs) = super::sec816_gap::warn_logs(|| {
            step_calling(exec, "triage-run-v3", stage, Role::Orchestrator, Some(call))
        });
        assert_eq!(outcome.status, CallStatus::Blocked, "{stage}: {kind}");
        assert_eq!(
            outcome.note.as_deref(),
            Some("unsupported"),
            "{stage}: {kind}"
        );
        assert_eq!(written(), before, "{stage}: {kind} wrote to the tracker");
        assert!(!exec.delivery.lock().unwrap().approved, "{stage}: {kind}");
        assert!(logs.contains(kind) && logs.contains(stage), "{logs}");
    }
    let normal = step(exec, "triage-run-v3", stage, Role::Orchestrator);
    assert_eq!(normal.status, CallStatus::Succeeded, "{stage}: {normal:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn triage_mark_refuses_a_v3_only_call_and_still_marks_on_its_own_call() {
    let w = world().await;
    w.issues.add(issue("acme/ledger#41", &["bug"]));
    let exec = w.executor("acme/ledger#41");
    assert_v3_only_calls_are_refused(&w, &exec, "acme/ledger#41", "triage.mark");
    assert!(w.issues.issue("acme/ledger#41").unwrap().triaging);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn triage_unmark_refuses_a_v3_only_call_and_still_unmarks_on_its_own_call() {
    let w = world().await;
    w.issues.add(issue("acme/ledger#42", &["bug"]));
    let exec = w.executor("acme/ledger#42");
    let mark = step(&exec, "triage-run-v3", "triage.mark", Role::Orchestrator);
    assert_eq!(mark.status, CallStatus::Succeeded, "{mark:?}");
    // The helper checks the marker is still there after each refusal.
    assert_v3_only_calls_are_refused(&w, &exec, "acme/ledger#42", "triage.unmark");
    let labels = w.issues.issue("acme/ledger#42").unwrap().labels;
    assert_eq!(labels, vec!["bug"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn labels_write_refuses_a_v3_only_call_and_still_labels_on_its_own_call() {
    let w = world().await;
    w.issues.add(issue("acme/ledger#43", &["bug"]));
    let exec = w.executor("acme/ledger#43");
    assert_v3_only_calls_are_refused(&w, &exec, "acme/ledger#43", "labels.write");
    // No decision was reached, so the stage's own call writes the error label.
    let labels = w.issues.issue("acme/ledger#43").unwrap().labels;
    assert_eq!(labels, vec!["bug", "tamma:error"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn split_create_refuses_a_v3_only_call_and_still_files_on_its_own_call() {
    let w = world().await;
    w.issues.add(issue("acme/ledger#44", &["bug"]));
    let exec = w.executor("acme/ledger#44");
    w.account.next_turn_from(|_| {
        reply(json!({"children": [{"title": "Part 0", "body": "Do it."}]}).to_string())
    });
    let split = step(&exec, "triage-run-v3", "split.decompose", Role::Planner);
    assert_eq!(split.status, CallStatus::Succeeded, "{split:?}");
    assert_v3_only_calls_are_refused(&w, &exec, "acme/ledger#44", "split.create");
    assert_eq!(w.issues.creates().len(), 1);
}
