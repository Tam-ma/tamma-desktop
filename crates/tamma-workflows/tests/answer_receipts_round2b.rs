//! A person's answer to a saved wait, driven in the same call, leaves a command receipt that
//! reports what driving did: a retry of the same command sees that outcome, not the snapshot
//! taken before driving.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::Harness;
use serde_json::json;

fn db(h: &Harness) -> rusqlite::Connection {
    rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap()
}

#[test]
fn a_retried_requirements_answer_reports_the_failed_drive_that_followed_it() {
    // The requirements engine drives its run whatever the run's id looks like.
    for run_id in ["req-invoices", "invoice-needs"] {
        retried_requirements_answer(run_id);
    }
}

fn retried_requirements_answer(run_id: &str) {
    let h = Harness::new();
    let wf = h.open();
    let wait = json!({"wait_id":"invoice-users","stage_id":"ask","kind":"question",
        "question":"Who exports invoices?","questions":[{"id":"q1","text":"Who exports invoices?"}],
        "options":[{"id":"answer","label":"Answer"},{"id":"proceed","label":"Proceed"}]});
    db(&h)
        .execute(
            "INSERT INTO requirements_runs
            (run_id, workflow_id, engine, remote_run_id, project_id, thread_id, wire_thread_id, origin,
             status, phase, stage, waiting_for, wait, bookmark_token, max_rounds, started_at_ms, updated_at_ms)
            VALUES (?2,'desktop-requirements','brain',?2,'shop','invoices','invoices',
             'chat','active','human','ask','human',?1,'saved-token',2,0,0)",
            [wait.to_string().as_str(), run_id],
        )
        .unwrap();
    db(&h)
        .execute(
            "INSERT INTO requirements_data(run_id,request) VALUES (?1,'Export invoices')",
            [run_id],
        )
        .unwrap();
    let answer = json!({"run_id":run_id,"wait_id":"invoice-users","choice":"answer",
        "note":"Only the finance team.","command_id":"finance-only"});
    // No kicker: the answer is driven in this call, and Tamma AI is not connected.
    let first = wf
        .requirements_respond(answer.clone(), "local:test")
        .unwrap();
    assert!(
        first["last_error"]
            .as_str()
            .is_some_and(|e| e.contains("Tamma AI is not connected")),
        "{first}"
    );
    let mut retried = h.open().requirements_respond(answer, "local:test").unwrap();
    assert_eq!(retried["replayed"], true);
    retried.as_object_mut().unwrap().remove("replayed");
    assert_eq!(retried, first);
    let saved = wf.requirements_get(json!({"run_id":run_id})).unwrap();
    assert_eq!(saved["answers"].as_array().unwrap().len(), 1, "{saved}");
    assert_eq!(saved["last_error"], first["last_error"]);
}

#[test]
fn a_retried_debug_answer_reports_the_failed_drive_that_followed_it() {
    let h = Harness::new();
    let wf = h.open();
    let wait = json!({"wait_id":"which-screen","stage_id":"intake","kind":"question",
        "question":"Where does the total go wrong?","options":[{"id":"answer","label":"Answer"}],
        "questions":[{"id":"q","text":"Which screen?"}]});
    db(&h)
        .execute(
            "INSERT INTO dev_runs(run_id,kind,workflow_id,engine,work_workflow_id,project_id,thread_id,
            wire_thread_id,origin,status,phase,stage,waiting_for,wait,started_at_ms,updated_at_ms)
         VALUES ('debug-invoices','debug','adl.debug','brain','invoice-work','shop','invoices','wire',
            'chat','active','human','intake','human',?1,0,0)",
            [wait.to_string()],
        )
        .unwrap();
    db(&h)
        .execute(
            "INSERT INTO dev_run_data(run_id,request) VALUES ('debug-invoices','Totals are off by a cent')",
            [],
        )
        .unwrap();
    let answer = json!({"run_id":"debug-invoices","wait_id":"which-screen","choice":"answer",
        "answers":[{"question_id":"q","answer":"The invoice summary."}],"command_id":"summary-screen"});
    let first = wf.devruns_respond(answer.clone(), "local:test").unwrap();
    assert!(
        first["last_error"]
            .as_str()
            .is_some_and(|e| e.contains("Tamma AI is not connected")),
        "{first}"
    );
    let mut retried = h.open().devruns_respond(answer, "local:test").unwrap();
    assert_eq!(retried["replayed"], true);
    retried.as_object_mut().unwrap().remove("replayed");
    assert_eq!(retried, first);
    let saved = wf.devruns_get(json!({"run_id":"debug-invoices"})).unwrap();
    assert_eq!(saved["last_error"], first["last_error"]);
}
