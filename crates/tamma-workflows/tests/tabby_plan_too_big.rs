//! Benchmark run v0.1.48 Tabby (wf-01a24dc3-f97f-74da-8a2e-f0aee46f0544), item 6:
//! The plan stage took 9 min total (23:59:32 -> 00:08:33), including ~4.5 min for the revision
//! cycle and `SHAPE.TOO_BIG` repair (00:03:36 revision requested -> 00:05:06 `SHAPE.TOO_BIG` at
//! seq 1441 -> 00:06:04 repaired at seq 1460; followed by the item 1 review failure and final
//! approval at 00:08:33).
//!
//! Unlike roombook-move (where the store kept only violation codes), Tabby's `PROVIDER_RUN.TURN.STREAMED`
//! `turn_finished` event at seq 1440 preserves the exact rejected plan JSON:
//!   - `/tasks/8/testIntent` ("Drive the real page in tests for adding, restarting and correcting
//!     converted expenses") was **2107 characters** (UTF-16 code units), exceeding `short_text()`'s
//!     max of **2000** by 107 characters.
//!   - After repair (seq 1459), `/tasks/8/testIntent` was shortened to 1684 characters.
//!
//! The same defect as roombook-move v0.1.48: `documents/shape.rs` said only
//! `"expected at most 2000 characters"`, without the actual length (`2107`), so the repair turn
//! had to guess how much to trim. `SHAPE.TOO_BIG` and `SHAPE.TOO_SMALL` now say `(got N)`.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use serde_json::{json, Value};
use tamma_workflows::documents::{examples, validate_body, DocumentTypeKey as K, ReferenceSets};
use tamma_workflows::ports::AgentRequest;

/// Tabby's recorded overflow at seq 1440: `/tasks/8/testIntent` was 2107 characters (bound: 2000).
const TABBY_TEST_INTENT_LEN: usize = 2107;

fn plan_repair_request(violations: Vec<tamma_workflows::documents::Violation>) -> AgentRequest {
    serde_json::from_value(json!({
        "stage_id": "plan",
        "approval_policy": {"dial": 75, "worktree_edits": false, "commands": []},
        "cwd": null,
        "review_authors": [],
        "review_author_models": [],
        "review_author_reported_models": [],
        "sub_thread_id": "wf-tabby:plan",
        "op_id": "wf-tabby:plan:g1:produce:r1:a1",
        "workflow_id": "wf-tabby",
        "project_id": "default",
        "issue_id": "local-tabby",
        "role": "product_owner",
        "action": "plan",
        "document_type": "plan",
        "brief": "Plan multi-currency support for Tabby.",
        "inputs": [],
        "previous": null,
        "violations": violations,
        "review_notes": [],
        "subject": null,
        "attempt": 1,
        "round": 1,
        "role_prompt": null,
        "may_ask_person": false,
        "env_facts": null
    }))
    .unwrap()
}

fn plan_with_long_task_test_intent(task_index: usize, len: usize) -> Value {
    let mut body = examples::valid_example(K::Plan);
    let template = body["tasks"][0].clone();
    let mut tasks = Vec::new();
    for i in 0..=task_index {
        let mut t = template.clone();
        t["id"] = json!(format!("t{}", i + 1));
        t["title"] = json!(format!("Task {}", i + 1));
        t["dependsOn"] = json!([]);
        if i == task_index {
            t["testIntent"] = json!("x".repeat(len));
        }
        tasks.push(t);
    }
    body["tasks"] = Value::Array(tasks);
    body
}

#[test]
fn tabby_too_big_repair_names_pointer_and_actual_length() {
    let body = plan_with_long_task_test_intent(8, TABBY_TEST_INTENT_LEN);
    let report = validate_body(K::Plan, &body, &ReferenceSets::default());
    let too_big: Vec<_> = report
        .violations
        .into_iter()
        .filter(|v| v.code == "SHAPE.TOO_BIG")
        .collect();
    assert_eq!(too_big.len(), 1, "{too_big:?}");
    assert_eq!(too_big[0].pointer, "/tasks/8/testIntent");
    assert!(
        too_big[0].message.contains("2107"),
        "SHAPE.TOO_BIG violation must report the actual length (2107), not only the 2000 bound: {:?}",
        too_big[0]
    );
    let prompt = plan_repair_request(too_big).render_prompt();
    assert!(
        prompt.contains("/tasks/8/testIntent") && prompt.contains("2107"),
        "repair prompt must include both the pointer and actual length (2107):\n{prompt}"
    );
}
