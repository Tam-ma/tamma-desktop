//! Benchmark run v0.1.48 roombook-move (wf-01a24d75-86dc-7570-bc92-32ac5bc1bf15): the plan stage
//! took 12 minutes (22:25 to 22:44 with its reviews): one produce, one review round that sent it
//! back (the revision), and two repair requests for `SHAPE.TOO_BIG`:
//! - seq 1584 (22:40:13): `repair_attempt: 0`, `round: 1`, violation codes
//!   `[SHAPE.TOO_BIG, SHAPE.TOO_BIG]`;
//! - seq 1604 (22:41:25): `repair_attempt: 1`, `round: 1`, `[SHAPE.TOO_BIG]` (one of the two
//!   was still too big after the first repair).
//!
//! The store keeps the codes only: not the pointers, the field's length or the repair prompt, so
//! which fields they were and by how much is not recoverable. The plan's text bounds: `title()`
//! 200 characters (a task's title, an `acceptanceTests` entry's `test`), `short_text()` 2000,
//! `long_text()` 8000 (`summary`), `tasks` 1..=128 entries, `acceptanceTests` 0..=256, each task's
//! `files` 1..=64. The run's plan had 34 acceptance criteria (ac1..ac34).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use serde_json::{json, Value};
use tamma_workflows::documents::{examples, validate_body, DocumentTypeKey as K, ReferenceSets};
use tamma_workflows::ports::AgentRequest;

fn plan_request(violations: Vec<tamma_workflows::documents::Violation>, notes: Vec<String>, attempt: u32) -> AgentRequest {
    AgentRequest {
        stage_id: Some("plan".into()),
        approval_policy: Default::default(),
        cwd: None,
        review_authors: Vec::new(),
        review_author_models: Vec::new(),
        review_author_reported_models: Vec::new(),
        sub_thread_id: "wf-1:plan".into(),
        op_id: "wf-1:plan:g1".into(),
        workflow_id: "wf-1".into(),
        project_id: "proj".into(),
        issue_id: "issue".into(),
        role: "product_owner".into(),
        action: "plan".into(),
        document_type: K::Plan,
        brief: "Plan the room-booking move.".into(),
        inputs: Vec::new(),
        previous: None,
        previous_cut: false,
        violations,
        review_notes: notes,
        subject: None,
        attempt,
        round: 1,
        role_prompt: None,
        may_ask_person: false,
        env_facts: None,
    }
}

/// A plan whose first acceptance test is `len` characters long (the bound is 200).
fn plan_with_long_test(len: usize) -> Value {
    let mut body = examples::valid_example(K::Plan);
    body["acceptanceTests"] = json!([{ "criterion": "ac1", "test": "t".repeat(len) }]);
    body
}

fn too_big(len: usize) -> Vec<tamma_workflows::documents::Violation> {
    let report = validate_body(K::Plan, &plan_with_long_test(len), &ReferenceSets::default());
    let v: Vec<_> = report
        .violations
        .into_iter()
        .filter(|v| v.code == "SHAPE.TOO_BIG")
        .collect();
    assert_eq!(v.len(), 1, "{v:?}");
    v
}

/// The three prompts the plan stage sends (the first draft, the draft revised after a review
/// round, and a repair of a `SHAPE.TOO_BIG` reply) each state every size bound of the plan, where
/// the field is: a model can read the limit before it writes.
#[test]
fn the_plan_prompts_state_the_size_bounds() {
    let notes = vec!["R1: the plan misses a criterion".to_owned()];
    for (what, req) in [
        ("produce", plan_request(Vec::new(), Vec::new(), 0)),
        ("revision", plan_request(Vec::new(), notes, 0)),
        ("repair", plan_request(too_big(250), Vec::new(), 1)),
    ] {
        let prompt = req.render_prompt();
        for bound in ["string(len 1..=200)", "string(len 1..=2000)", "string(len 1..=8000)", "array[1..=128]", "array[0..=256]", "array[1..=64]"] {
            assert!(prompt.contains(bound), "the {what} prompt does not state `{bound}`");
        }
    }
}

/// The repair of a `SHAPE.TOO_BIG` reply says how long the field was, not only the bound: a
/// model cannot count its own characters, and in the run one of the two violations was still too
/// big after the first repair (seq 1604). With "expected at most 200 characters" alone, a repair
/// has to guess how much to cut. (A proposal by the research agent, the shepherd's, not a ruling
/// by the owner or supervisor.)
#[test]
fn a_too_big_repair_says_how_long_the_field_was() {
    let v = too_big(250);
    assert!(
        v[0].message.contains("250"),
        "the violation sent back for repair names only the bound: {:?}",
        v[0]
    );
    let prompt = plan_request(v, Vec::new(), 1).render_prompt();
    assert!(prompt.contains("250 characters"), "{prompt}");
}
