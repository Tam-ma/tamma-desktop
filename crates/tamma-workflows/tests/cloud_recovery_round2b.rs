//! Restored cloud steps use the accepted requirements and the original managed revision.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
mod common;

use rusqlite::{params, Connection};
use serde_json::json;
use std::sync::{Arc, Mutex};
use tamma_workflows::{
    cloud_inputs::CloudStep, engine::WorkflowRow, service::CloudPlanner, Result, Workflows,
};

#[derive(Default)]
struct Started(Mutex<Option<WorkflowRow>>);

impl CloudPlanner for Started {
    fn enabled(&self) -> Result<bool> {
        Ok(true)
    }
    fn validate_request(&self, _: &str) -> Result<()> {
        Ok(())
    }
    fn start(&self, row: &WorkflowRow, _: &str) -> Result<String> {
        *self.0.lock().unwrap() = Some(row.clone());
        Ok("server-run".into())
    }
    fn status(&self, _: &str) -> Result<String> {
        Err(tamma_workflows::WorkflowError::coded(
            tamma_core::ErrorCode::Conflict,
            tamma_workflows::ports::DAEMON_STOPPING,
            "Restart after dispatch",
        ))
    }
    fn cancel(&self, _: &str) -> Result<()> {
        Ok(())
    }
}

fn start() -> (common::Harness, Workflows, WorkflowRow) {
    let (h, repo) = common::Harness::new().with_git();
    let wf = h.open();
    let cloud = Arc::new(Started::default());
    wf.set_cloud_planner(cloud.clone());
    wf.governance_dial_set(json!({"value":100}), "local:test")
        .unwrap();
    let paused = wf
        .workflow_start(
            json!({"definition_id":"tamma-ai.issue-to-pr","repo_path":repo,
        "project_id":"shop","brief":"Add the invoice export.","test_command":["cargo","test"]}),
            "local:test",
        )
        .unwrap_err();
    assert_eq!(
        paused.stable_code(),
        Some(tamma_workflows::ports::DAEMON_STOPPING)
    );
    let row = cloud.0.lock().unwrap().take().unwrap();
    (h, wf, row)
}

#[test]
fn a_resumed_planner_reads_legacy_question_ids_and_knows_which_decisions_are_settled() {
    let (h, _, mut row) = start();
    let db = Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    db.execute(
        "INSERT INTO requirements_runs
        (run_id, workflow_id, engine, project_id, thread_id, wire_thread_id, origin, status, phase,
         stage, waiting_for, max_rounds, started_at_ms, updated_at_ms, answered_by)
        VALUES ('req-old','desktop-requirements','local','shop','billing','wire-billing','issue',
        'completed','done','approve','none',2,0,0,'automation')",
        [],
    )
    .unwrap();
    let questions = json!([{"id":"currency","text":"Which currency is used?"}]);
    let answers = json!([{"round":1,"answers":[{"question_id":"currency","answer":"Use euros."}],"by":"person"}]);
    let document = "AC-1 Export invoices.\n## Open points\n- Which currency is used?";
    db.execute(
        "INSERT INTO requirements_data(run_id,request,document,questions,answers)
        VALUES ('req-old','Add the invoice export.',?1,?2,?3)",
        params![document, questions.to_string(), answers.to_string()],
    )
    .unwrap();
    row.params["requirements"] = json!({"state":"accepted","run_id":"req-old"});
    db.execute(
        "UPDATE workflows SET params=?2 WHERE workflow_id=?1",
        params![row.workflow_id, row.params.to_string()],
    )
    .unwrap();

    let context = json!({"clarifications":{"clarified_requirement":"  Keep cent precision.  "}});
    db.execute(
        "INSERT INTO lifecycle_runs(run_id,workflow_id,stage_id,generation,document_type,
         lineage_id,phase,repair_attempt,round,spec,context,created_at,updated_at)
         VALUES(?1,?2,'ambiguity',?3,'ambiguity-assessment','saved-clarification','done',
                0,0,'{}',?4,'yesterday','yesterday')",
        params![
            format!("{}:ambiguity:g{}", row.workflow_id, row.generation),
            row.workflow_id,
            row.generation,
            context.to_string()
        ],
    )
    .unwrap();
    let wf = h.open();
    let source = wf.requirements_source(&row).unwrap().unwrap();
    assert_eq!(source.request_id, "req-old");
    assert_eq!(source.thread_id, "billing");
    assert_eq!(source.origin, "issue");
    let step = CloudStep {
        role: "planner",
        stage_id: "plan",
        step_seq: 1,
        run_id: "server-run",
        live_turn_id: None,
        diff: None,
        checks: None,
        reads_stages: &[],
        mutating: false,
        pinned: None,
    };
    let inputs = wf.cloud_turn_inputs(&row, &step).unwrap();
    assert!(inputs.contains("Question currency: Which currency is used?\nAnswer: Use euros."));
    assert!(inputs.contains(document));
    assert!(inputs.contains("- Clarified requirement: Keep cent precision."));
    assert!(inputs.contains("Approved by the person's automation level"));
    assert!(inputs.contains("The person already answered the points"));
    db.execute(
        "UPDATE requirements_data SET answers='[]' WHERE run_id='req-old'",
        [],
    )
    .unwrap();
    let without_answer = wf.cloud_turn_inputs(&row, &step).unwrap();
    assert!(without_answer.contains("if a point has no answer from the person, stop and ask"));
    assert!(!without_answer.contains("Use euros."));

    // A round kept before rounds named their author (no `by`) is not known to be the
    // person's: its answer settles no open point, and it is not read as their answer.
    db.execute(
        "UPDATE requirements_data SET answers=?1 WHERE run_id='req-old'",
        params![
            json!([{"round":1,"answers":[{"question_id":"currency","answer":"Use euros."}]}])
                .to_string()
        ],
    )
    .unwrap();
    let legacy = wf.cloud_turn_inputs(&row, &step).unwrap();
    assert!(legacy.contains("if a point has no answer from the person, stop and ask"));
    assert!(!legacy.contains("The person already answered the points"));
    assert!(!legacy.contains("Answer: Use euros."));
}

#[test]
fn first_commit_or_sync_can_open_the_checkout_and_incomplete_remediation_preserves_it() {
    for sync_first in [false, true] {
        let (h, wf, mut row) = start();
        let ws = h.workspace.as_ref().unwrap();
        assert!(ws.list(None).unwrap().is_empty());
        if sync_first {
            let (sync, updated) = wf.cloud_sync(&row, None).unwrap();
            assert!(matches!(
                sync,
                tamma_git::BranchSyncOutcome::Synced { changed: false, .. }
            ));
            assert!(updated.is_none());
        }
        let change = wf.cloud_commit(&row, "seal").unwrap();
        let tree = wf.cloud_worktree(&row).unwrap();
        let id = change["worktree_id"].as_str().unwrap();
        assert_eq!(ws.active_path(id).unwrap(), tree);
        assert_eq!(
            common::git(&tree, &["rev-parse", "HEAD^{tree}"]),
            change["tree"]
        );
        assert_eq!(
            common::status(&h.open(), &row.workflow_id)["outputs"]["implement"],
            change
        );
        row.outputs.insert(
            "completion_remediation".into(),
            json!({"previous_worktree_id":id}),
        );
        for error in [
            wf.cloud_commit(&row, "after-restart").unwrap_err(),
            wf.cloud_sync(&row, Some(&change)).unwrap_err(),
        ] {
            assert!(
                error
                    .message
                    .contains("Missing landed change for completion remediation"),
                "{error}"
            );
        }
        assert_eq!(ws.active_path(id).unwrap(), tree);
        assert!(wf.cloud_checkout_matches(&row, &change));
        assert_eq!(
            common::status(&h.open(), &row.workflow_id)["outputs"]["implement"],
            change
        );
    }
}

#[test]
fn a_planner_without_remote_presence_support_leaves_the_issue_owned_on_resume() {
    use tamma_workflows::{
        issues::{IssueRef, RecordingIssues},
        triage_markers::{TriageReconcileOutcome, TriageReconcileTrigger},
    };
    let (_h, wf, row) = start();
    let issues = RecordingIssues::new();
    let issue = IssueRef::parse("sample/invoices#7").unwrap();
    issues.add(serde_json::from_value(json!({"tracker":"github","reference":"sample/invoices#7","title":"Invoice export","body":"","state":"open","labels":["billing"],"comments":[],"linked_prs":[],"url":"","updated_at":"2026-01-01T00:00:00Z","triaging":false,"blocked":false})).unwrap());
    wf.set_issue_tracker(issues.clone());
    wf.triage_marker_set("shop", &issue, "server-run", Some(&row.workflow_id))
        .unwrap();
    for trigger in [
        TriageReconcileTrigger::Resume,
        TriageReconcileTrigger::Nudge,
    ] {
        assert_eq!(
            wf.reconcile_triage_marker("server-run", trigger).unwrap(),
            TriageReconcileOutcome::SkippedUnknown {
                run_id: "server-run".into()
            }
        );
        assert_eq!(
            wf.triage_marker_for_workflow(&row.workflow_id)
                .unwrap()
                .unwrap()
                .run_id,
            "server-run"
        );
        let saved = issues.issue("sample/invoices#7").unwrap();
        assert!(saved.triaging);
        assert!(saved.labels.iter().any(|l| l == "billing"));
    }
}

#[test]
fn cloud_delivery_requires_the_largest_requested_test_count_and_preserved_assertions() {
    let (h, wf, mut row) = start();
    let repo = std::path::PathBuf::from(row.params["repo_path"].as_str().unwrap());
    let initial="#[test]\nfn invoices() {\n    assert_eq!(currency(), EUR);\n    assert_eq!(total(), 15);\n}\n";
    let replacement="#[test]\nfn invoices() {\n    assert_eq!(currency(), USD);\n}\n#[test]\nfn discounts() {}\n";
    std::fs::create_dir(repo.join("tests")).unwrap();
    std::fs::write(repo.join("tests/invoice.rs"), initial).unwrap();
    common::git(&repo, &["add", "tests/invoice.rs"]);
    common::git(&repo, &["commit", "-qm", "Existing invoice checks"]);
    let tree = wf.cloud_worktree(&row).unwrap();
    std::fs::write(tree.join("tests/invoice.rs"), replacement).unwrap();
    row.params["brief"] = json!("Add one test. Write three new tests.");
    let change = wf.cloud_commit(&row, "partial-invoice-tests").unwrap();
    assert!(!wf.cloud_deliver(&row, &change, || false).unwrap());
    let saved = common::status(&h.open(), &row.workflow_id);
    let check = &saved["outputs"]["premerge_check"];
    assert_eq!(check["revision"], change["head"]);
    assert_eq!(check["failed_checks"], json!(["tests_kept", "test_count"]));
    let evidence = &saved["outputs"]["done_evidence"];
    assert_eq!(evidence["required_new_tests"], 3);
    assert_eq!(evidence["test_diff"]["added_tests"], 1);
    assert_eq!(evidence["test_diff"]["removed_assertions"], 1);
    assert!(h.forge.performed().is_empty());
}

#[test]
fn cancellation_keeps_the_branch_or_checkout_when_its_publication_cannot_be_verified() {
    for unreadable_receipt in [false, true] {
        let (h, wf, row) = start();
        let tree = wf.cloud_worktree(&row).unwrap();
        let ws = h.workspace.as_ref().unwrap();
        let record = ws.list(None).unwrap().pop().unwrap();
        let repo = std::path::PathBuf::from(row.params["repo_path"].as_str().unwrap());
        std::fs::write(tree.join("invoices.txt"), "unsaved invoice notes").unwrap();
        let branch = record.branch.as_deref().unwrap();
        let original_tip = common::git(&repo, &["rev-parse", branch]);
        let relocated = repo.with_file_name("temporarily-relocated");
        if unreadable_receipt {
            let db = Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
            db.execute("INSERT INTO effects(effect_key,workflow_id,action_key,state,request,result,created_at,updated_at)
                VALUES ('old-push',?1,'effect:git.push','done','{}',x'ff','yesterday','yesterday')",[&row.workflow_id]).unwrap();
        } else {
            std::fs::rename(&repo, &relocated).unwrap();
        }
        wf.workflow_cancel(json!({"workflow_id":row.workflow_id}), "local:test")
            .unwrap();
        let saved = common::status(&h.open(), &row.workflow_id);
        let cleanup = &saved["escalation"]["cleanup"];
        assert_eq!(saved["status"], "cancelled");
        if unreadable_receipt {
            assert_eq!(cleanup["outcome"], "removed");
            assert!(cleanup["message"]
                .as_str()
                .unwrap()
                .contains("remote could not be checked"));
            let cp = ws
                .checkpoint(saved["escalation"]["checkpoint_id"].as_str().unwrap())
                .unwrap();
            let tree_oid = cp.after.unwrap().tree;
            assert_eq!(
                common::git(&repo, &["show", &format!("{tree_oid}:invoices.txt")]),
                "unsaved invoice notes"
            );
            assert!(!tree.exists());
        } else {
            assert_eq!(cleanup["outcome"], "kept");
            assert!(cleanup["message"]
                .as_str()
                .unwrap()
                .starts_with("Nothing was removed:"));
            assert!(!cleanup["message"]
                .as_str()
                .unwrap()
                .contains(tree.to_str().unwrap()));
            std::fs::rename(relocated, &repo).unwrap();
            assert_eq!(ws.active_path(&record.worktree_id).unwrap(), tree);
            assert_eq!(
                std::fs::read_to_string(tree.join("invoices.txt")).unwrap(),
                "unsaved invoice notes"
            );
        }
        assert_eq!(common::git(&repo, &["rev-parse", branch]), original_tip);
    }
}

#[test]
fn failed_implementation_reopens_only_the_recorded_archive_and_restores_its_files() {
    let (h, wf, row) = start();
    let ws = h.workspace.as_ref().unwrap();
    let tree = wf.cloud_worktree(&row).unwrap();
    let record = ws.list(None).unwrap().pop().unwrap();
    std::fs::write(tree.join("draft-invoice.txt"), "uncommitted draft").unwrap();
    let checkpoint = ws.capture_failed(&record.worktree_id).unwrap();
    ws.remove_failed(&checkpoint, false).unwrap();
    assert!(!tree.exists());
    let graph = tamma_workflows::engine::definition("adl.issue-to-pr")
        .unwrap()
        .stages;
    let stage = graph
        .iter()
        .position(|s| matches!(s, tamma_workflows::engine::StageDef::Implement { .. }))
        .unwrap();
    let db = Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    db.execute("UPDATE workflows SET status='failed',graph=?2,stage_index=?3,outputs='{}',escalation=?4 WHERE workflow_id=?1",
        params![row.workflow_id,json!(graph).to_string(),stage,json!({"archived_worktree":record,"checkpoint_id":"gone"}).to_string()]).unwrap();
    let reopened = h.open();
    reopened.set_kicker(Arc::new(|_| {}));
    let resume = json!({"workflow_id":row.workflow_id,"wait":false});
    assert!(reopened
        .workflow_resume(resume.clone(), "local:test")
        .unwrap_err()
        .message
        .contains("gone"));
    assert_eq!(
        common::status(&reopened, &row.workflow_id)["status"],
        "failed"
    );
    assert!(!tree.exists());
    db.execute("UPDATE workflows SET escalation=json_set(escalation,'$.checkpoint_id',?2) WHERE workflow_id=?1",params![row.workflow_id,checkpoint.checkpoint_id]).unwrap();
    let resumed = reopened.workflow_resume(resume, "local:test").unwrap();
    assert_eq!(resumed["status"], "running");
    assert_eq!(
        resumed["outputs"][graph[stage].id()]["failure_baseline"],
        checkpoint.checkpoint_id
    );
    assert_eq!(
        std::fs::read_to_string(
            ws.active_path(&record.worktree_id)
                .unwrap()
                .join("draft-invoice.txt")
        )
        .unwrap(),
        "uncommitted draft"
    );
}

#[test]
fn an_unreadable_repo_or_missing_revision_holds_cloud_delivery_without_running_tests() {
    let (h, wf, mut row) = start();
    let change = wf.cloud_commit(&row, "before-restart").unwrap();
    let repo = row.params["repo_path"].clone();
    for no_repo in [true, false] {
        row.params["repo_path"] = if no_repo {
            json!(h.base.join("unavailable"))
        } else {
            repo.clone()
        };
        let mut candidate = change.clone();
        if !no_repo {
            candidate["head"] = json!("a".repeat(40));
        }
        assert!(!wf.cloud_deliver(&row, &candidate, || false).unwrap());
        let saved = common::status(&h.open(), &row.workflow_id);
        let check = &saved["outputs"]["premerge_check"];
        assert_eq!(check["revision"], candidate["head"]);
        assert_eq!(check["passed"], false);
        assert!(check["failed_checks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "tests_on_head"));
        assert_eq!(saved["outputs"]["done_evidence"]["commands"], json!([]));
        assert!(h.forge.performed().is_empty());
    }
}

#[test]
fn a_cloud_start_reads_the_updated_command_after_a_restart_without_a_command_store() {
    let (h, repo) = common::Harness::new().with_git();
    let wf = h.open_without_confirmed_test_commands();
    h.seed_finished_tutorial();
    wf.set_kicker(Arc::new(|_| {}));
    let cloud = Arc::new(Started::default());
    wf.set_cloud_planner(cloud);
    wf.governance_dial_set(json!({"value":100}), "local:test")
        .unwrap();
    let started = wf
        .workflow_start(
            json!({"definition_id":"tamma-ai.issue-to-pr","repo_path":repo,
        "brief":"Add an invoice report","test_command":["cargo","test"],"wait":false}),
            "local:test",
        )
        .unwrap();
    let id = started["workflow_id"].as_str().unwrap();
    let next = h.open_without_confirmed_test_commands();
    let cloud = Arc::new(Started::default());
    next.set_cloud_planner(cloud.clone());
    assert_eq!(
        next.drive(id).unwrap_err().stable_code(),
        Some(tamma_workflows::ports::DAEMON_STOPPING)
    );
    let dispatched = cloud.0.lock().unwrap().take().unwrap();
    assert_eq!(dispatched.workflow_id, id);
    assert!(dispatched.params["test_command"].is_null());
    assert_eq!(dispatched.params["confirmed_commands"], json!([]));
    assert_eq!(
        common::status(&next, id)["outputs"]["issue-to-pr"]["run_id"],
        "server-run"
    );
}

#[test]
fn a_resumed_cloud_backoff_polls_the_same_run_only_after_its_saved_deadline() {
    use tamma_providers::clock::Clock;
    let (h, wf, row) = start();
    let db = Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    let deadline = h.clock.now_ms() + 5_000;
    db.execute("UPDATE workflows SET status='waiting',escalation='{\"cloud_backoff\":true}',outputs=json_set(outputs,'$.\"issue-to-pr\".retry_after_ms',?2) WHERE workflow_id=?1",params![row.workflow_id,deadline]).unwrap();
    assert_eq!(wf.drive(&row.workflow_id).unwrap(), "waiting");
    h.clock.advance(5_000);
    assert_eq!(
        wf.drive(&row.workflow_id).unwrap_err().stable_code(),
        Some(tamma_workflows::ports::DAEMON_STOPPING)
    );
    let state = common::status(&h.open(), &row.workflow_id);
    assert_eq!(state["status"], "running");
    assert_eq!(state["outputs"]["issue-to-pr"]["run_id"], "server-run");
}

/// The remote host retains no account details for a limits error or run history for an
/// expired issue marker. Only the recorded run may be polled after restart.
struct RestoredHost;
impl CloudPlanner for RestoredHost {
    fn enabled(&self) -> Result<bool> {
        Ok(true)
    }
    fn validate_request(&self, _: &str) -> Result<()> {
        Ok(())
    }
    fn start(&self, _: &WorkflowRow, _: &str) -> Result<String> {
        panic!("duplicated the cloud run")
    }
    fn status(&self, run_id: &str) -> Result<String> {
        assert_eq!(run_id, "server-run");
        Err(tamma_workflows::WorkflowError::coded(
            tamma_core::ErrorCode::Conflict,
            tamma_workflows::ports::WAITING_FOR_LIMITS,
            "No provider capacity",
        ))
    }
    fn cancel(&self, _: &str) -> Result<()> {
        panic!("cancelled the cloud run")
    }
    fn cell_run_presence(&self, run_id: &str) -> Result<tamma_workflows::service::CellRunPresence> {
        assert_eq!(run_id, "server-run");
        Ok(tamma_workflows::service::CellRunPresence::Missing)
    }
}

#[test]
fn expired_triage_escalates_until_the_tracker_confirms_removal_of_its_label() {
    use tamma_workflows::issues::{IssueRef, RecordingIssues};
    let (h, wf, row) = start();
    let tracker = RecordingIssues::new();
    let reference = "sample/invoices#7";
    tracker.add(
        serde_json::from_value(json!({"tracker":"github","reference":reference,
        "title":"Invoice export","body":"","state":"open","labels":["billing"],"comments":[],
        "linked_prs":[],"url":"","updated_at":"2026-01-01","triaging":false,"blocked":false}))
        .unwrap(),
    );
    wf.set_issue_tracker(tracker.clone());
    wf.triage_marker_set(
        "shop",
        &IssueRef::parse(reference).unwrap(),
        "server-run",
        Some(&row.workflow_id),
    )
    .unwrap();
    let next = h.open();
    next.set_cloud_planner(Arc::new(RestoredHost));
    let resume = json!({"workflow_id":row.workflow_id,"wait":false});
    let held = next.workflow_resume(resume.clone(), "local:test").unwrap();
    assert_eq!(held["status"], "escalated");
    assert_eq!(held["escalation"]["code"], "marker_not_removed");
    assert_eq!(held["escalation"]["marker_removed"], false);
    assert!(tracker.issue(reference).unwrap().triaging);
    assert!(next
        .triage_marker_for_workflow(&row.workflow_id)
        .unwrap()
        .is_some());
    next.set_issue_tracker(tracker.clone());
    let cleared = next.workflow_resume(resume, "local:test").unwrap();
    assert_eq!(cleared["status"], "failed");
    assert_eq!(cleared["escalation"]["code"], "run_expired");
    assert_eq!(cleared["escalation"]["marker_removed"], true);
    assert_eq!(tracker.issue(reference).unwrap().labels, ["billing"]);
    assert!(next
        .triage_marker_for_workflow(&row.workflow_id)
        .unwrap()
        .is_none());
}

#[test]
fn an_unstructured_provider_limit_parks_the_original_run_for_manual_resume() {
    let (h, _, row) = start();
    let next = h.open();
    next.set_cloud_planner(Arc::new(RestoredHost));
    assert_eq!(next.drive(&row.workflow_id).unwrap(), "waiting");
    let saved = common::status(&h.open(), &row.workflow_id);
    let limits = &saved["escalation"]["limits"];
    assert_eq!(limits["accounts"], json!([]));
    assert!(limits["resumes_at_ms"].is_null());

    assert_eq!(saved["outputs"]["issue-to-pr"]["run_id"], "server-run");
    assert_eq!(next.drive(&row.workflow_id).unwrap(), "waiting");
    let waits: Vec<_> = h
        .events_of("WORKFLOW.RUN.WAITING")
        .into_iter()
        .filter(|event| event["gate"] == "limits")
        .collect();
    assert_eq!(waits.len(), 1);
    assert_eq!(waits[0]["canAutoCheck"], false);
    assert_eq!(waits[0]["workflow_id"], row.workflow_id);
}

#[test]
fn a_cloud_planner_without_presence_support_preserves_the_owned_triage_marker() {
    use tamma_workflows::{
        issues::{Issue, IssueRef, RecordingIssues},
        triage_markers::{TriageReconcileOutcome, TriageReconcileTrigger},
    };
    let h = common::Harness::new();
    let wf = h.open();
    wf.set_cloud_planner(Arc::new(Started::default()));
    let issues = RecordingIssues::new();
    let reference = IssueRef::parse("sample/invoices#1").unwrap();
    let issue:Issue=serde_json::from_value(json!({"tracker":"github","reference":"sample/invoices#1","title":"Invoice totals","body":"","state":"open","labels":[],"comments":[],"linked_prs":[],"url":"","updated_at":"2026-01-01","triaging":false,"blocked":false})).unwrap();
    issues.add(issue);
    wf.set_issue_tracker(issues.clone());
    wf.triage_marker_set("shop", &reference, "invoice-cell", Some("work"))
        .unwrap()
        .unwrap();
    for trigger in [
        TriageReconcileTrigger::Resume,
        TriageReconcileTrigger::Nudge,
    ] {
        assert_eq!(
            wf.reconcile_triage_marker("invoice-cell", trigger).unwrap(),
            TriageReconcileOutcome::SkippedUnknown {
                run_id: "invoice-cell".into()
            }
        );
        assert!(issues.issue("sample/invoices#1").unwrap().triaging);
        assert_eq!(
            wf.triage_marker_for_workflow("work")
                .unwrap()
                .unwrap()
                .run_id,
            "invoice-cell"
        );
    }
}

/// Tamma AI across a restart: every run is left when the daemon stops. Afterwards the first
/// work waits for the person until the test lets it end, and any other work ends at once.
#[derive(Default)]
struct OneWaits {
    restarted: std::sync::atomic::AtomicBool,
    answered: std::sync::atomic::AtomicBool,
    started: Mutex<Vec<String>>,
}

impl CloudPlanner for OneWaits {
    fn enabled(&self) -> Result<bool> {
        Ok(true)
    }
    fn validate_request(&self, _: &str) -> Result<()> {
        Ok(())
    }
    fn start(&self, row: &WorkflowRow, _: &str) -> Result<String> {
        self.started.lock().unwrap().push(row.workflow_id.clone());
        Ok(format!("server-run-of-{}", row.workflow_id))
    }
    fn status(&self, run: &str) -> Result<String> {
        use std::sync::atomic::Ordering::SeqCst;
        if !self.restarted.load(SeqCst) {
            return Err(tamma_workflows::WorkflowError::coded(
                tamma_core::ErrorCode::Conflict,
                tamma_workflows::ports::DAEMON_STOPPING,
                "Tamma is stopping.",
            ));
        }
        let waits = run.ends_with(&self.started.lock().unwrap()[0]);
        Ok(if waits && !self.answered.load(SeqCst) {
            "awaiting_human"
        } else {
            "completed"
        }
        .into())
    }
    fn cancel(&self, _: &str) -> Result<()> {
        Ok(())
    }
}

#[test]
fn after_a_restart_a_run_that_waits_for_the_person_holds_up_nothing_else() {
    use std::sync::atomic::Ordering::SeqCst;
    use std::time::{Duration, Instant};
    let (h, repo) = common::Harness::new().with_git();
    let cloud = Arc::new(OneWaits::default());
    let wf = h.open();
    wf.set_cloud_planner(cloud.clone());
    wf.governance_dial_set(json!({"value":100}), "local:test")
        .unwrap();
    for brief in ["Add the invoice export.", "Show the invoice total."] {
        wf.workflow_start(
            json!({"definition_id":"tamma-ai.issue-to-pr","repo_path":repo,
                "project_id":"shop","brief":brief,"test_command":["cargo","test"]}),
            "local:test",
        )
        .unwrap_err();
    }
    wf.schedule_create(
        json!({"schedule_id":"due","definition_id":"adl.triage",
            "trigger":{"kind":"cron","expr":"*/5 * * * *"}}),
        "local:test",
    )
    .unwrap();
    drop(wf);
    let ids: Vec<String> = cloud.started.lock().unwrap().clone();
    let [waiting, other] = ids.as_slice() else {
        panic!("{ids:?}")
    };

    h.clock.advance(6 * 60_000);
    cloud.restarted.store(true, SeqCst);
    let wf = Arc::new(h.open());
    wf.set_cloud_planner(cloud.clone());
    let drives: Arc<Mutex<Vec<std::thread::JoinHandle<()>>>> = Arc::default();
    let (weak, kept) = (Arc::downgrade(&wf), drives.clone());
    wf.set_kicker(Arc::new(move |id: String| {
        let weak = weak.clone();
        let drive = std::thread::spawn(move || {
            if let Some(wf) = weak.upgrade() {
                let _ = wf.drive(&id);
            }
        });
        kept.lock().unwrap().push(drive);
    }));
    // As the daemon does: the ticks start once the recovery is done.
    let recovering = wf.clone();
    let recovery = std::thread::spawn(move || {
        recovering.recover().unwrap();
        recovering.schedule_tick().unwrap()
    });
    let done = |id: &str| common::status(&wf, id)["stages"][0]["state"] == "done";
    let deadline = Instant::now() + Duration::from_secs(60);
    while !(recovery.is_finished() && done(other)) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    let (recovered, other_done) = (recovery.is_finished(), done(other));
    let waits = common::status(&wf, waiting);
    // Whatever was found, the waiting run may end now, so no thread is left behind.
    cloud.answered.store(true, SeqCst);
    let ticked = recovery.join().unwrap();
    loop {
        let next = std::mem::take(&mut *drives.lock().unwrap());
        if next.is_empty() {
            break;
        }
        for drive in next {
            drive.join().unwrap();
        }
    }
    assert!(recovered, "the recovery waited for the person's answer");
    assert!(other_done, "the other run went on");
    assert_eq!(waits["status"], "running", "{waits}");
    assert_ne!(waits["stages"][0]["state"], "done", "{waits}");
    assert_eq!(ticked["fired"].as_array().unwrap().len(), 1, "{ticked}");
    assert!(done(waiting), "it goes on once answered");
    assert_eq!(cloud.started.lock().unwrap().len(), 2, "no second start");
}

struct RetryFailedHost {
    starts: Mutex<Vec<String>>,
}

impl CloudPlanner for RetryFailedHost {
    fn enabled(&self) -> Result<bool> {
        Ok(true)
    }
    fn validate_request(&self, _: &str) -> Result<()> {
        Ok(())
    }
    fn start(&self, _: &WorkflowRow, _: &str) -> Result<String> {
        let mut starts = self.starts.lock().unwrap();
        let id = format!("fresh-run-{}", starts.len() + 1);
        starts.push(id.clone());
        Ok(id)
    }
    fn status(&self, run_id: &str) -> Result<String> {
        if run_id == "server-run" {
            Ok("failed".into())
        } else {
            Ok("completed".into())
        }
    }
    fn cancel(&self, _: &str) -> Result<()> {
        Ok(())
    }
}

#[test]
fn a_resumed_failed_cloud_run_starts_a_fresh_continuation_run() {
    let (h, _, row) = start();
    let db = Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    db.execute(
        "UPDATE workflows SET status='failed', escalation='{\"reason\":\"step failed\"}' WHERE workflow_id=?1",
        params![row.workflow_id],
    )
    .unwrap();
    let host = Arc::new(RetryFailedHost {
        starts: Mutex::new(Vec::new()),
    });
    let next = h.open();
    next.set_cloud_planner(host.clone());
    let resumed = next
        .workflow_resume(
            json!({"workflow_id": row.workflow_id, "wait": true}),
            "local:test",
        )
        .unwrap();
    assert_eq!(resumed["stages"][0]["state"], "done", "{resumed}");
    assert_eq!(host.starts.lock().unwrap().as_slice(), ["fresh-run-1"]);
    assert_eq!(resumed["outputs"]["cloud_binding"]["run_id"], "fresh-run-1");
}
