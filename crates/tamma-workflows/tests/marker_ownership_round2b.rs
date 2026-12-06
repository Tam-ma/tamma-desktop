//! Failed tracker writes preserve exactly the ownership the next cleanup can act on.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
mod common;
use serde_json::{json, Value};
use std::sync::Arc;
use tamma_workflows::{issues::*, ports::PortError};

#[derive(Debug)]
struct ReadOnly(Arc<RecordingIssues>);
impl IssueTracker for ReadOnly {
    fn read(&self, ctx: &IssueContext, issue: &IssueRef) -> Result<Issue, PortError> {
        self.0.read(ctx, issue)
    }
    fn update(
        &self,
        ctx: &IssueContext,
        issue: &IssueRef,
        change: &IssueChange,
        id: &str,
        confirmed: bool,
    ) -> Result<Value, PortError> {
        NoIssueTracker.update(ctx, issue, change, id, confirmed)
    }
    fn search(&self, ctx: &IssueContext, query: &AlertQuery) -> Result<Vec<AlertItem>, PortError> {
        NoIssueTracker.search(ctx, query)
    }
}

#[test]
fn marker_ownership_changes_only_after_the_tracker_commits_its_label_change() {
    let h = common::Harness::new();
    let wf = h.open();
    let issues = RecordingIssues::new();
    let reference = IssueRef::parse("sample/invoices#7").unwrap();
    wf.set_issue_tracker(issues.clone());
    let set = || wf.triage_marker_set("invoices", &reference, "triage-run", Some("invoice-work"));
    assert!(set().unwrap_err().message.contains("not found"));
    let issue:Issue=serde_json::from_value(json!({"tracker":"github","reference":"sample/invoices#7","title":"Totals","body":"","state":"open","labels":["billing"],"comments":[],"linked_prs":[],"url":"","updated_at":"2026-01-01T00:00:00Z","triaging":false,"blocked":false})).unwrap();
    issues.add(issue);
    wf.set_issue_tracker(Arc::new(ReadOnly(issues.clone())));
    assert!(set().is_err());
    assert!(wf
        .triage_marker_for_workflow("invoice-work")
        .unwrap()
        .is_none());
    wf.set_issue_tracker(issues.clone());
    assert!(set().unwrap().is_some());
    let reopened = h.open();
    reopened.set_issue_tracker(Arc::new(ReadOnly(issues.clone())));
    assert!(reopened.triage_marker_clear("triage-run").is_err());
    assert_eq!(
        reopened
            .triage_markers_for_project("invoices")
            .unwrap()
            .len(),
        1
    );
    assert!(issues.issue("sample/invoices#7").unwrap().triaging);
    reopened.set_issue_tracker(issues.clone());
    assert!(reopened.triage_marker_clear("triage-run").unwrap());
    assert!(reopened
        .triage_markers_for_project("invoices")
        .unwrap()
        .is_empty());
    assert_eq!(
        issues.issue("sample/invoices#7").unwrap().labels,
        ["billing"]
    );
}

#[test]
fn older_tracker_summaries_without_an_open_field_are_eligible_for_intake() {
    let mut raw = json!({"tracker":"github","reference":"sample/invoices#7","title":"Totals","updated_at":"2026-01-01","labels":["tamma:feature","tamma:auto"]});
    for (value, expected) in [(None, true), (Some(false), false), (Some(true), true)] {
        if let Some(v) = value {
            raw["open"] = json!(v);
        }
        let summary: IssueSummary = serde_json::from_value(raw.clone()).unwrap();
        assert_eq!(summary.facts().is_ready(), expected);
    }
}

#[test]
fn unsupported_tracker_queries_are_distinct_from_a_successful_empty_result() {
    let read_only = ReadOnly(RecordingIssues::new());
    let ctx = IssueContext {
        project_id: "shop".into(),
        repo_path: None,
        tracked_repos: vec![],
    };
    for kind in [FindKind::Ready, FindKind::Untriaged] {
        let query = FindQuery { kind, limit: 10 };
        let err = read_only.find(&ctx, Tracker::Github, &query).unwrap_err();
        assert_eq!(err.reason.as_deref(), Some("unsupported"));
        assert!(err.message.contains("list issues for triage"));
    }
    let err = read_only.find_alerts(&ctx, 10).unwrap_err();
    assert!(err.message.contains("list security alerts"));
    assert!(!err.retryable);
    let q = serde_json::from_value(json!({"source":"issues"})).unwrap();
    let offline = read_only.search(&ctx, &q).unwrap_err();
    assert_eq!(offline.reason.as_deref(), Some("not_connected"));
}
