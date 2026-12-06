//! `TAMMA_AI.RUN.ENGINE`: one event per Tamma AI run naming the engine it started on, with ids
//! and engine names only.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::Harness;
use serde_json::json;
use tamma_workflows::service::TAMMA_AI_RUN_ENGINE;

#[test]
fn each_run_records_its_engine_once() {
    let h = Harness::new();
    let wf = h.open();
    assert!(wf
        .record_tamma_ai_engine("run-1", "issue-to-pr", "lite", "lite")
        .unwrap());
    assert!(wf
        .record_tamma_ai_engine("run-2", "desktop-requirements", "full", "full")
        .unwrap());
    // A replayed start of the same run records nothing more.
    assert!(!wf
        .record_tamma_ai_engine("run-1", "issue-to-pr", "lite", "lite")
        .unwrap());
    let events = h.events_of(TAMMA_AI_RUN_ENGINE);
    assert_eq!(
        events,
        vec![
            json!({"runId": "run-1", "workflowId": "issue-to-pr", "engine": "lite",
                "requested": "lite"}),
            json!({"runId": "run-2", "workflowId": "desktop-requirements", "engine": "full",
                "requested": "full"}),
        ]
    );
}

#[test]
fn only_ids_and_engine_names_are_recorded() {
    let h = Harness::new();
    let wf = h.open();
    for (run, workflow, engine, requested) in [
        ("/home/dev/run", "issue-to-pr", "lite", "lite"),
        ("run-1", "ada@example.com issue", "lite", "lite"),
        ("run-1", "issue-to-pr", "fast", "lite"),
        ("run-1", "issue-to-pr", "lite", ""),
        ("", "issue-to-pr", "full", "full"),
    ] {
        assert!(wf
            .record_tamma_ai_engine(run, workflow, engine, requested)
            .is_err());
    }
    assert!(h.events_of(TAMMA_AI_RUN_ENGINE).is_empty());
}
