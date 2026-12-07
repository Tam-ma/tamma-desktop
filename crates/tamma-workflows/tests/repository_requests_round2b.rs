//! The project and workflow identifiers persisted by the repository command handlers.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
mod common;
use serde_json::json;
use std::sync::Arc;

#[test]
fn commit_requests_require_an_owner_and_keep_only_the_provided_original_checkout() {
    let (h, repo) = common::Harness::new().with_git();
    let wf = h.open();
    wf.set_kicker(Arc::new(|_| {}));
    for project in [serde_json::Value::Null, json!("")] {
        let bad = wf
            .git_commit_push_start(
                json!({"project_id":project,"repo_path":repo,"message":"Invoice changes"}),
                "local:test",
            )
            .unwrap_err();
        assert_eq!(bad.message, "project_id is required");
    }
    assert_eq!(
        wf.git_commit_push_status(json!({})).unwrap_err().message,
        "workflow_id is required"
    );
    assert!(wf.workflow_list(json!({})).unwrap()["workflows"]
        .as_array()
        .unwrap()
        .is_empty());
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    for (project, original) in [("billing", ""), ("receipts", "/original/receipts")] {
        let started = wf.git_commit_push_start(json!({"project_id":project,"repo_path":repo,"message":"Invoice changes","original_path":original,"wait":false}), "local:test").unwrap();
        let id = started["workflow_id"].as_str().unwrap();
        let stored: (String, Option<String>) = db
            .query_row(
                "SELECT project_id,original_path FROM git_commit_push_runs WHERE workflow_id=?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(stored.0, project);
        assert_eq!(
            stored.1.as_deref(),
            (!original.is_empty()).then_some(original)
        );
        assert_eq!(
            wf.git_commit_push_status(json!({"workflow_id":id}))
                .unwrap()["state"],
            "running"
        );
    }
}

#[test]
fn repo_hygiene_passes_only_known_trigger_sources_to_the_saved_workflow() {
    let (h, repo) = common::Harness::new().with_git();
    let wf = h.open();
    wf.set_kicker(Arc::new(|_| {}));
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    for source in tamma_workflows::repo_hygiene::SOURCES
        .iter()
        .copied()
        .chain(["other"])
    {
        let run = wf.repo_hygiene_run(json!({"project_id":source,"repo_path":repo,"trigger":"chat-request","source":source,"wait":false}),"local:test").unwrap();
        let raw: String = db
            .query_row(
                "SELECT params FROM workflows WHERE workflow_id=?1",
                [run["workflow_id"].as_str().unwrap()],
                |r| r.get(0),
            )
            .unwrap();
        let params: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(params["input"]["trigger"], "chat-request", "{params}");
        assert_eq!(
            params["input"]["source"].as_str(),
            (source != "other").then_some(source),
            "{params}"
        );
    }
}

#[test]
fn an_impossible_repeating_wake_has_no_scheduled_occurrence() {
    let h = common::Harness::new();
    let wf = h.open();
    wf.governance_dial_set(json!({"value":100}), "local:test")
        .unwrap();
    let caller = tamma_workflows::tools::ToolCaller::Tamma {
        project_id: "shop".into(),
        orc_id: "billing".into(),
    };
    let error = wf
        .builtin_tool_call(&caller, "wake.schedule", json!({"cron":"0 9 31 2 *"}))
        .unwrap_err();
    assert_eq!(error.message, "that schedule never runs");
    let list = wf
        .builtin_tool_call(&caller, "watch.list", json!({}))
        .unwrap();
    assert_eq!(list["result"]["watchers"], json!([]), "{list}");
    assert!(h.events_of("ORC.WATCH.CREATED").is_empty());
}

#[test]
fn a_scheduled_run_at_a_level_that_does_not_automate_it_is_denied_after_the_tutorial() {
    let h = common::Harness::new();
    let wf = h.open();
    wf.schedule_create(
        json!({"schedule_id":"invoice-sweep","project_id":"shop","definition_id":"adl.triage",
            "trigger":{"kind":"cron","expr":"0 6 * * *"},"input":{"brief":"Sweep unpaid invoices."}}),
        "local:test",
    )
    .unwrap();
    wf.governance_dial_set(json!({"value":0}), "local:test")
        .unwrap();
    let out = wf
        .schedule_run_now(
            json!({"schedule_id":"invoice-sweep","command_id":"sweep-now","wait":true}),
            "local:test",
        )
        .unwrap();
    // Automation is on, so nothing is queued for later: the occurrence is denied, and no run starts.
    assert_eq!(out["state"], "denied", "{out}");
    let denied = h.events_of("SCHEDULE.OCCURRENCE.DENIED");
    assert_eq!(denied.len(), 1);
    assert_eq!(denied[0]["occurrenceId"], out["occurrence_id"]);
    assert!(h.events_of("SCHEDULE.OCCURRENCE.QUEUED").is_empty());
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    let runs: i64 = db
        .query_row("SELECT COUNT(*) FROM workflows", [], |r| r.get(0))
        .unwrap();
    assert_eq!(runs, 0);
}
