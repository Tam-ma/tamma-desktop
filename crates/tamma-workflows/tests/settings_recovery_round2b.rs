//! Restart and settings failures are visible to the callers that can correct them.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
mod common;
use serde_json::json;
use tamma_workflows::{null_sink, tutorial::testing::seed_finished, Workflows};

#[test]
fn restoring_an_obstructed_state_directory_recovers_the_tutorial_and_workflow_store() {
    let h = common::Harness::new();
    let mut cfg = h.config();
    let obstruction = h.base.join("previous-location");
    cfg.dir = obstruction.join("workflows");
    std::fs::write(&obstruction, "previous setting").unwrap();
    let err = Workflows::open(cfg.clone(), null_sink()).unwrap_err();
    assert!(err.message.contains("creating workflow dir"));
    assert!(seed_finished(&cfg.dir).is_err());
    assert_eq!(
        std::fs::read_to_string(&obstruction).unwrap(),
        "previous setting"
    );
    std::fs::rename(&obstruction, h.base.join("old-setting")).unwrap();
    let workflow = Workflows::open(cfg.clone(), null_sink()).unwrap();
    assert!(!workflow.unprompted_work_allowed().unwrap());
    seed_finished(&cfg.dir).unwrap();
    assert!(Workflows::open(cfg, null_sink())
        .unwrap()
        .unprompted_work_allowed()
        .unwrap());
}

#[test]
fn an_invalid_or_mismatched_settings_entry_keeps_the_project_approval_in_place() {
    let h = common::Harness::new();
    let wf = h.open();
    let actor = "local:test";
    let project = json!({"project_id":"shop"});
    let grant = wf
        .governance_hosts_grant(
            json!({"project_id":"shop","host":"billing.example.org","kind":"secret"}),
            actor,
        )
        .unwrap();
    let existing = wf.governance_hosts_list(project.clone()).unwrap();
    assert_eq!(existing["approved"][0]["entry_id"], grant["entry_id"]);
    for wrong in [json!(null), json!("unknown:1"), json!(13)] {
        let err = wf
            .governance_hosts_revoke(json!({"project_id":"shop","entry_id":wrong}), actor)
            .unwrap_err();
        assert_eq!(err.message, "entry_id is required");
    }
    assert_eq!(
        wf.governance_hosts_clear(
            json!({"project_id":"shop","entry_id":grant["entry_id"]}),
            actor
        )
        .unwrap_err()
        .message,
        "entry_id is required"
    );
    assert_eq!(
        h.open().governance_hosts_list(project.clone()).unwrap(),
        existing
    );
    wf.governance_hosts_revoke(
        json!({"project_id":"shop","entry_id":grant["entry_id"]}),
        actor,
    )
    .unwrap();
    assert_eq!(
        wf.governance_hosts_list(project).unwrap()["approved"],
        json!([])
    );
}

#[test]
fn workflow_start_carries_only_a_valid_project_preview_into_the_saved_run() {
    let (h, repo) = common::Harness::new().with_git();
    let wf = h.open();
    wf.set_kicker(std::sync::Arc::new(|_| {}));
    for preview in [" ", "https://localhost:4000", "invalid-preview"] {
        wf.set_project_config(std::sync::Arc::new(move |_| {
            Ok(json!({"preview_url":preview}))
        }));
        let result=wf.workflow_start(json!({"definition_id":"adl.issue-to-pr","project_id":"shop","repo_path":repo,"wait":false}),"local:test");
        if preview == "invalid-preview" {
            assert_eq!(
                result.unwrap_err().message,
                "`preview_url` must be an http(s) URL"
            );
        } else {
            let start = result.unwrap();
            let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
            let saved: Option<String> = db.query_row(
                "SELECT json_extract(params,'$.preview_url') FROM workflows WHERE workflow_id=?1",
                [start["workflow_id"].as_str().unwrap()], |row| row.get(0)
            ).unwrap();
            let expected = (!preview.trim().is_empty()).then_some(preview);
            assert_eq!(saved.as_deref(), expected);
        }
    }
}
