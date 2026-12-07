//! `scripts/queries/document-first-try.sql` over synthetic events: one document per validated
//! draft, repair turns counted from the repair requests, and a run that ran out of repairs,
//! was retried by the person and then passed counted once.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use rusqlite::Connection;
use serde_json::{json, Value};

const QUERY: &str = include_str!("../../../scripts/queries/document-first-try.sql");

/// The two statements of the script, without their comment lines.
fn statements() -> Vec<String> {
    QUERY
        .lines()
        .filter(|l| !l.trim_start().starts_with("--"))
        .collect::<Vec<_>>()
        .join("\n")
        .split(';')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

fn store(events: &[(&str, Value)]) -> Connection {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch("CREATE TABLE dcb_events (seq INTEGER PRIMARY KEY, type TEXT, payload TEXT)")
        .unwrap();
    for (ty, payload) in events {
        db.execute(
            "INSERT INTO dcb_events (type, payload) VALUES (?1, ?2)",
            (ty, payload.to_string()),
        )
        .unwrap();
    }
    db
}

const PASSED: &str = "DOCUMENT.VALIDATE.PASSED";
const REPAIR: &str = "WORKFLOW.LIFECYCLE.REPAIR_REQUESTED";
const ESCALATED: &str = "WORKFLOW.LIFECYCLE.ESCALATED";

fn passed(wf: &str, doc: &str, run: &str, round: i64, repairs: i64) -> (&'static str, Value) {
    (
        PASSED,
        json!({"workflow_id": wf, "document_type": doc, "run_id": run, "round": round, "repair_attempts": repairs}),
    )
}

fn repair(
    wf: &str,
    doc: &str,
    run: &str,
    round: i64,
    attempt: i64,
    code: &str,
) -> (&'static str, Value) {
    (
        REPAIR,
        json!({"workflow_id": wf, "document_type": doc, "run_id": run, "round": round,
            "repair_attempt": attempt, "violation_codes": [code]}),
    )
}

fn exhausted(wf: &str, doc: &str, run: &str, round: i64) -> (&'static str, Value) {
    (
        ESCALATED,
        json!({"workflow_id": wf, "document_type": doc, "run_id": run, "round": round,
            "outcome": "ValidationExhausted"}),
    )
}

/// `(document_type, documents, first_try, repair_turns)` per type, for one workflow or all.
fn rates(db: &Connection, workflow: Option<&str>) -> Vec<(String, i64, i64, i64)> {
    let mut stmt = db.prepare(&statements()[0]).unwrap();
    if let Some(wf) = workflow {
        let at = stmt.parameter_index(":workflow_id").unwrap().unwrap();
        stmt.raw_bind_parameter(at, wf).unwrap();
    }
    let mut rows = stmt.raw_query();
    let mut out = Vec::new();
    while let Some(r) = rows.next().unwrap() {
        out.push((
            r.get(0).unwrap(),
            r.get(1).unwrap(),
            r.get(2).unwrap(),
            r.get(4).unwrap(),
        ));
    }
    out.sort();
    out
}

#[test]
fn each_document_counts_once_with_every_repair_turn_its_run_took() {
    let a = "wf-a";
    let db = store(&[
        // findings: passes on the first try.
        passed(a, "findings", "a:research:g1", 0, 0),
        // plan: two repairs, then passes.
        repair(a, "plan", "a:plan:g1", 0, 0, "PLAN.ACCEPTANCE_TEST_UNNAMED"),
        repair(a, "plan", "a:plan:g1", 0, 1, "PLAN.UNKNOWN_CRITERION"),
        passed(a, "plan", "a:plan:g1", 0, 2),
        // plan, second generation: a review revision round passes with no repair.
        passed(a, "plan", "a:plan:g1", 1, 0),
        // review: three repairs, exhausted; the person retries; one more repair, then passes.
        repair(a, "review", "a:diff_review:g1", 0, 0, "SHAPE.INVALID_TYPE"),
        repair(a, "review", "a:diff_review:g1", 0, 1, "SHAPE.INVALID_TYPE"),
        repair(a, "review", "a:diff_review:g1", 0, 2, "SHAPE.INVALID_VALUE"),
        exhausted(a, "review", "a:diff_review:g1", 0),
        repair(a, "review", "a:diff_review:g1", 1, 0, "SHAPE.INVALID_TYPE"),
        passed(a, "review", "a:diff_review:g1", 1, 1),
        // ux-spec: exhausted twice and never passes.
        repair(
            a,
            "ux-spec",
            "a:ux_design:g1",
            0,
            0,
            "UX_DESIGN.TOKEN_NOT_GROUNDED",
        ),
        exhausted(a, "ux-spec", "a:ux_design:g1", 0),
        repair(
            a,
            "ux-spec",
            "a:ux_design:g1",
            1,
            0,
            "UX_DESIGN.TOKEN_NOT_GROUNDED",
        ),
        exhausted(a, "ux-spec", "a:ux_design:g1", 1),
        // Another workflow, left out when the query is scoped to wf-a.
        repair(
            "wf-b",
            "findings",
            "b:research:g1",
            0,
            0,
            "FINDINGS.RANKING_UNSTABLE",
        ),
        passed("wf-b", "findings", "b:research:g1", 0, 1),
    ]);
    let row = |t: &str, d, f, r| (t.to_owned(), d, f, r);
    assert_eq!(
        rates(&db, Some(a)),
        vec![
            row("findings", 1, 1, 0),
            row("plan", 2, 1, 2),
            row("review", 1, 0, 4),
            row("ux-spec", 1, 0, 2),
        ]
    );
    // Unscoped, every workflow counts.
    assert_eq!(rates(&db, None)[0], row("findings", 2, 1, 1));
}

/// A pass recorded before PASSED carried its run counts its own repair_attempts.
#[test]
fn a_pass_without_its_run_counts_its_own_repair_attempts() {
    let db = store(&[
        (
            PASSED,
            json!({"workflow_id": "wf-old", "document_type": "plan", "repair_attempts": 1}),
        ),
        (
            PASSED,
            json!({"workflow_id": "wf-old", "document_type": "findings", "repair_attempts": 0}),
        ),
    ]);
    assert_eq!(
        rates(&db, None),
        vec![("findings".into(), 1, 1, 0), ("plan".into(), 1, 0, 1)]
    );
}

/// The codes query reads the same one parameter.
#[test]
fn the_codes_query_is_scoped_by_the_same_parameter() {
    let db = store(&[
        repair("wf-a", "plan", "a:plan:g1", 0, 0, "PLAN.UNKNOWN_CRITERION"),
        repair(
            "wf-b",
            "plan",
            "b:plan:g1",
            0,
            0,
            "PLAN.ACCEPTANCE_TEST_MISSING",
        ),
    ]);
    let mut stmt = db.prepare(&statements()[1]).unwrap();
    let at = stmt.parameter_index(":workflow_id").unwrap().unwrap();
    stmt.raw_bind_parameter(at, "wf-a").unwrap();
    let mut rows = stmt.raw_query();
    let mut codes = Vec::<String>::new();
    while let Some(r) = rows.next().unwrap() {
        codes.push(r.get(1).unwrap());
    }
    assert_eq!(codes, vec!["PLAN.UNKNOWN_CRITERION".to_owned()]);
    assert_eq!(statements().len(), 2);
}
