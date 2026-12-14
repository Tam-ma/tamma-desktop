//! A bug that panics inside a stage fails the run loudly; it never leaves the run "running"
//! with nothing driving it (roombook benchmark, 2026-12-13: 9 minutes idle in the brief stage).
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
mod common;

use common::{status, Harness};
use serde_json::json;
use tamma_workflows::documents::DocumentTypeKey;
use tamma_workflows::ports::Scripted;

#[test]
fn a_stage_that_panics_fails_the_run_with_the_panic_message() {
    let h = Harness::new();
    let wf = common::open_after_tutorial(h.config(), tamma_workflows::null_sink()).unwrap();
    for _ in 0..3 {
        h.agent.push(
            DocumentTypeKey::TriageDecision,
            Scripted::Panic("end byte index 107 is not a char boundary".into()),
        );
    }
    let run = wf
        .workflow_start(
            json!({"project_id":"shop","definition_id":"adl.triage","brief":"Review invoices."}),
            "local:test",
        )
        .unwrap();
    let id = run["workflow_id"].as_str().unwrap();
    let saved = status(&wf, id);
    assert_eq!(saved["status"], "failed", "{saved}");
    assert!(
        saved.to_string().contains("not a char boundary"),
        "the panic's message is kept: {saved}"
    );
    // Driving it again changes nothing and does not panic.
    assert_eq!(wf.drive(id).unwrap(), "failed");
}
