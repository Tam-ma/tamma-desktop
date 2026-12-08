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
    TurnOutcome {
        output,
        native_thread_id: None,
        usage: TokenUsage::default(),
        reported_cost_micros: None,
        headers: Vec::new(),
        usage_id: None,
        model: None,
        usage_reported: None,
        usage_from_session_log: false,
        single_request: false,
        tool_activity: false,
    }
}

struct World {
    _dir: tempfile::TempDir,
    wf: Arc<Workflows>,
    hub: Arc<ProviderHub>,
    account: Arc<ScriptedAccount>,
    issues: Arc<RecordingIssues>,
    mock: MockBrain,
    svc: BrainService,
    checkout: PathBuf,
    worktree: PathBuf,
    pids: tamma_core::agent_pids::AgentPidRegistry,
}

async fn world() -> World {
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
    tamma_workflows::tutorial::testing::seed_finished(&cfg.workflows.dir).unwrap();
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
            {"role": "chat", "entries": entries},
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

    fn executor(&self, reference: &str) -> Arc<DaemonExecutor> {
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
        for secret in [
            TITLE_CANARY,
            BODY_CANARY,
            "ledger.rs",
            HUMAN_LABEL,
            "Context gathered",
            &self.checkout.display().to_string(),
            &self.worktree.display().to_string(),
        ] {
            assert!(!wire.contains(secret), "{secret} leaked: {wire}");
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
    assert_eq!(cwds.len(), 4, "{cwds:?}");
    assert!(
        cwds.iter()
            .all(|c| c.as_deref() == Some(w.worktree.as_path())),
        "{cwds:?}"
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
