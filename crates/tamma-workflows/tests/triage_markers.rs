//! Stale `tamma:triaging` marker cleanup when a `desktop-triage` cell run is gone on resume
//! or nudge, preserving human-added labels and markers Desktop did not set.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use common::Harness;
use serde_json::json;
use tamma_workflows::engine::WorkflowRow;
use tamma_workflows::issues::{Issue, IssueRef, RecordingIssues, Tracker, TRIAGING_LABEL};
use tamma_workflows::service::{CellRunPresence, CloudPlanner};
use tamma_workflows::triage_markers::{
    MissingRunAction, TriageReconcileOutcome, TriageReconcileTrigger,
};
use tamma_workflows::Workflows;

const PROJECT: &str = "proj-triage";

#[derive(Default)]
struct FakeCloud {
    presence: Mutex<HashMap<String, CellRunPresence>>,
}

impl FakeCloud {
    fn set_presence(&self, run_id: &str, state: CellRunPresence) {
        self.presence
            .lock()
            .unwrap()
            .insert(run_id.to_owned(), state);
    }
}

impl CloudPlanner for FakeCloud {
    fn enabled(&self) -> tamma_workflows::Result<bool> {
        Ok(true)
    }

    fn validate_request(&self, _request: &str) -> tamma_workflows::Result<()> {
        Ok(())
    }

    fn start(&self, _workflow: &WorkflowRow, _playbook: &str) -> tamma_workflows::Result<String> {
        Ok("run-fake".into())
    }

    fn status(&self, _run_id: &str) -> tamma_workflows::Result<String> {
        Ok("running".into())
    }

    fn cancel(&self, _run_id: &str) -> tamma_workflows::Result<()> {
        Ok(())
    }

    fn cell_run_presence(&self, run_id: &str) -> tamma_workflows::Result<CellRunPresence> {
        Ok(self
            .presence
            .lock()
            .unwrap()
            .get(run_id)
            .copied()
            .unwrap_or(CellRunPresence::Unknown))
    }
}

fn gh_issue(reference: &str, labels: &[&str]) -> Issue {
    Issue {
        tracker: Tracker::Github,
        reference: reference.into(),
        title: "CANARY-TITLE-NEVER-IN-EVENTS".into(),
        body: "CANARY-BODY-/home/alice/repo/src/lib.rs".into(),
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

fn setup() -> (Harness, Workflows, Arc<RecordingIssues>, Arc<FakeCloud>) {
    let h = Harness::new();
    let wf = h.open();
    let issues = RecordingIssues::new();
    let cloud = Arc::new(FakeCloud::default());
    wf.set_issue_tracker(issues.clone());
    wf.set_cloud_planner(cloud.clone());
    (h, wf, issues, cloud)
}

#[test]
fn nudge_removes_desktop_triaging_marker_when_run_is_gone_and_keeps_human_labels() {
    let (h, wf, issues, cloud) = setup();
    issues.add(gh_issue(
        "acme/app#11",
        &["bug", "needs-triage", "customer-reported"],
    ));

    let issue_ref = IssueRef::parse("acme/app#11").unwrap();
    assert!(wf
        .triage_marker_set(PROJECT, &issue_ref, "cell-run-gone", None)
        .unwrap()
        .is_some());

    // Marker is present on the issue before nudge.
    let marked = issues.issue("acme/app#11").unwrap();
    assert!(marked.triaging);
    assert!(marked.labels.iter().any(|l| l == TRIAGING_LABEL));

    // Cell reports the run is gone (e.g. purged after 48h retention).
    cloud.set_presence("cell-run-gone", CellRunPresence::Missing);

    wf.github_nudge(PROJECT).unwrap();

    // Desktop's `tamma:triaging` marker is removed; all human labels remain intact.
    let after = issues.issue("acme/app#11").unwrap();
    assert!(!after.triaging);
    assert!(!after.labels.iter().any(|l| l == TRIAGING_LABEL));
    assert_eq!(
        after.labels,
        vec!["bug", "needs-triage", "customer-reported"]
    );
    assert!(wf.triage_marker_for_run("cell-run-gone").unwrap().is_none());

    // Emitted cleanup event carries metadata only — never issue title/body/paths.
    let cleaned_events = h.events_of("TRIAGE.MARKER.CLEANED");
    assert_eq!(cleaned_events.len(), 1);
    let cleaned = &cleaned_events[0];
    assert_eq!(cleaned["trigger"], "nudge");
    assert_eq!(cleaned["action"], "requeue_untriaged");
    assert_eq!(cleaned["reason"], "run_expired");
    let raw = serde_json::to_string(&cleaned_events).unwrap();
    assert!(!raw.contains("CANARY-TITLE"));
    assert!(!raw.contains("CANARY-BODY"));
}

#[test]
fn nudge_keeps_triaging_marker_when_cell_run_exists_or_is_unknown() {
    let (_h, wf, issues, cloud) = setup();
    issues.add(gh_issue("acme/app#12", &["bug"]));
    issues.add(gh_issue("acme/app#13", &["docs"]));

    let r12 = IssueRef::parse("acme/app#12").unwrap();
    let r13 = IssueRef::parse("acme/app#13").unwrap();
    assert!(wf
        .triage_marker_set(PROJECT, &r12, "cell-run-alive", None)
        .unwrap()
        .is_some());
    assert!(wf
        .triage_marker_set(PROJECT, &r13, "cell-run-unknown", None)
        .unwrap()
        .is_some());

    cloud.set_presence("cell-run-alive", CellRunPresence::Exists);
    cloud.set_presence("cell-run-unknown", CellRunPresence::Unknown);

    wf.github_nudge(PROJECT).unwrap();

    // Both markers are kept when the cell run still exists or presence is unknown.
    let i12 = issues.issue("acme/app#12").unwrap();
    assert!(i12.triaging);
    assert!(i12.labels.iter().any(|l| l == TRIAGING_LABEL));
    assert!(wf
        .triage_marker_for_run("cell-run-alive")
        .unwrap()
        .is_some());

    let i13 = issues.issue("acme/app#13").unwrap();
    assert!(i13.triaging);
    assert!(i13.labels.iter().any(|l| l == TRIAGING_LABEL));
    assert!(wf
        .triage_marker_for_run("cell-run-unknown")
        .unwrap()
        .is_some());
}

#[test]
fn only_removes_markers_tamma_set_never_human_added_triaging_label() {
    let (_h, wf, issues, cloud) = setup();
    // Person manually added `tamma:triaging` and `bug`; Desktop never recorded ownership.
    issues.add(gh_issue("acme/app#20", &["bug", TRIAGING_LABEL]));
    cloud.set_presence("unowned-run", CellRunPresence::Missing);

    let outcome = wf
        .reconcile_triage_marker("unowned-run", TriageReconcileTrigger::Nudge)
        .unwrap();
    assert_eq!(outcome, TriageReconcileOutcome::NotOwned);

    wf.github_nudge(PROJECT).unwrap();

    let after = issues.issue("acme/app#20").unwrap();
    assert!(after.triaging);
    assert_eq!(after.labels, vec!["bug", TRIAGING_LABEL]);
}

#[test]
fn triage_marker_set_does_not_claim_preexisting_triaging_marker() {
    let (_h, wf, issues, cloud) = setup();
    // Issue already has `tamma:triaging` before Desktop tries to set it.
    issues.add(gh_issue("acme/app#21", &["bug", TRIAGING_LABEL]));

    let r21 = IssueRef::parse("acme/app#21").unwrap();
    let recorded = wf
        .triage_marker_set(PROJECT, &r21, "cell-run-preexisting", None)
        .unwrap();
    assert!(
        recorded.is_none(),
        "must not record ownership when tamma:triaging was already present"
    );
    assert!(wf
        .triage_marker_for_run("cell-run-preexisting")
        .unwrap()
        .is_none());

    cloud.set_presence("cell-run-preexisting", CellRunPresence::Missing);
    assert_eq!(
        wf.reconcile_triage_marker("cell-run-preexisting", TriageReconcileTrigger::Nudge)
            .unwrap(),
        TriageReconcileOutcome::NotOwned
    );
    wf.github_nudge(PROJECT).unwrap();

    // The pre-existing `tamma:triaging` marker and human label both stay untouched.
    let after = issues.issue("acme/app#21").unwrap();
    assert!(after.triaging);
    assert_eq!(after.labels, vec!["bug", TRIAGING_LABEL]);
}

#[test]
fn resume_removes_marker_and_halts_expired_run_or_keeps_marker_when_alive() {
    let (_h, wf, issues, cloud) = setup();
    // Pause at human gate (dial = 0) so `adl.triage` stays waiting and can be resumed.
    wf.governance_dial_set(json!({"value": 0}), "local:test")
        .unwrap();
    issues.add(gh_issue("acme/app#31", &["priority-high"]));
    issues.add(gh_issue("acme/app#32", &["feature-request"]));

    // 1. Expired cell run on resume -> removes Desktop's marker, keeps human label, halts run.
    let started_gone = wf
        .workflow_start(
            json!({"definition_id": "adl.triage", "project_id": PROJECT, "issue_id": "gh-31", "wait": false}),
            "local:test",
        )
        .unwrap();
    let wf_gone = started_gone["workflow_id"].as_str().unwrap().to_owned();
    let r31 = IssueRef::parse("acme/app#31").unwrap();
    assert!(wf
        .triage_marker_set(PROJECT, &r31, "cell-run-resume-gone", Some(&wf_gone))
        .unwrap()
        .is_some());
    cloud.set_presence("cell-run-resume-gone", CellRunPresence::Missing);
    let gone_scratch = wf.run_scratch_dir(&wf_gone).expect("run has temp dir");
    std::fs::write(gone_scratch.join("scratch.txt"), "expired").unwrap();
    assert!(gone_scratch.is_dir());

    let resumed_gone = wf
        .workflow_resume(json!({"workflow_id": wf_gone, "wait": false}), "local:test")
        .unwrap();
    assert_eq!(resumed_gone["status"], "failed");
    assert_eq!(resumed_gone["escalation"]["code"], "run_expired");
    assert_eq!(resumed_gone["escalation"]["marker_removed"], true);
    assert!(
        !gone_scratch.exists(),
        "expired-triage failure path must immediately clean up the run's temp folder"
    );

    let i31 = issues.issue("acme/app#31").unwrap();
    assert!(!i31.triaging);
    assert_eq!(i31.labels, vec!["priority-high"]);
    assert!(wf
        .triage_marker_for_run("cell-run-resume-gone")
        .unwrap()
        .is_none());

    // 2. Existing cell run on resume -> keeps Desktop's marker intact.
    let started_live = wf
        .workflow_start(
            json!({"definition_id": "adl.triage", "project_id": PROJECT, "issue_id": "gh-32", "wait": false}),
            "local:test",
        )
        .unwrap();
    let wf_live = started_live["workflow_id"].as_str().unwrap().to_owned();
    let r32 = IssueRef::parse("acme/app#32").unwrap();
    assert!(wf
        .triage_marker_set(PROJECT, &r32, "cell-run-resume-live", Some(&wf_live))
        .unwrap()
        .is_some());
    cloud.set_presence("cell-run-resume-live", CellRunPresence::Exists);

    let _resumed_live = wf
        .workflow_resume(json!({"workflow_id": wf_live, "wait": false}), "local:test")
        .unwrap();

    let i32 = issues.issue("acme/app#32").unwrap();
    assert!(i32.triaging);
    assert!(i32.labels.iter().any(|l| l == TRIAGING_LABEL));
    assert!(i32.labels.iter().any(|l| l == "feature-request"));
    assert!(wf
        .triage_marker_for_run("cell-run-resume-live")
        .unwrap()
        .is_some());

    // Direct check of MissingRunAction for resume on a fresh issue Desktop marks.
    issues.add(gh_issue("acme/app#33", &["docs"]));
    let r33 = IssueRef::parse("acme/app#33").unwrap();
    assert!(wf
        .triage_marker_set(PROJECT, &r33, "cell-run-direct", None)
        .unwrap()
        .is_some());
    cloud.set_presence("cell-run-direct", CellRunPresence::Missing);
    let outcome = wf
        .reconcile_triage_marker("cell-run-direct", TriageReconcileTrigger::Resume)
        .unwrap();
    assert_eq!(
        outcome,
        TriageReconcileOutcome::Removed {
            run_id: "cell-run-direct".into(),
            issue: "acme/app#33".into(),
            action: MissingRunAction::HaltExpired,
        }
    );
}
