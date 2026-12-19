//! The held tool call's rules decision stays within its 100 ms target (p99), on every OS.
//!
//! What is timed is the rules evaluation alone (`rulesMs` on each `DECISION.AUDIT.MADE`): from
//! the read inputs (run, threshold, policy) to the outcome, with no I/O, lock or thread spawn in
//! it. It is a binary of its own so `cargo test` runs it alone, and nextest's `ci` profile runs it
//! in the serial `latency-gates` group with the machine to itself (`.config/nextest.toml`).
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::Harness;
use serde_json::{json, Value};
use tamma_workflows::decision::DECISION_MADE_EVENT;
use tamma_workflows::engine::{HeldToolCall, HeldToolDecision, WorkflowRow};

const WARMUP: usize = 20;
const MEASURED: usize = 200;
const TARGET_MS: f64 = 100.0;

fn start_running_workflow(h: &Harness, wf: &tamma_workflows::service::Workflows) -> WorkflowRow {
    let started = wf
        .workflow_start(
            json!({
                "definition_id": "adl.plan",
                "issue_id": "ISSUE-99",
                "project_id": "proj-held",
                "brief": "Plan and inspect code",
            }),
            "local:test",
        )
        .unwrap();
    let wf_id = started["workflow_id"].as_str().unwrap().to_owned();
    let conn = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    conn.execute(
        "UPDATE workflows SET status = 'running' WHERE workflow_id = ?1",
        [&wf_id],
    )
    .unwrap();
    wf.workflow_row(&wf_id).unwrap()
}

/// Every other call an allow under the dial, the rest a hard refusal.
fn call(i: usize) -> HeldToolCall<'static> {
    let allow = i.is_multiple_of(2);
    HeldToolCall {
        step: if allow { "plan" } else { "review" },
        tool_call: if allow { "Edit" } else { "Read" },
        action_key: if allow {
            "tool:file_write"
        } else {
            "fs.read.secrets"
        },
        level: if allow { None } else { Some(101) },
        hard_refusal: if allow {
            None
        } else {
            Some("Refused: secret file")
        },
        role_denied: None,
        title: if allow { "Edit file?" } else { "Read secret?" },
        card: None,
        started_at: None,
        deadline: None,
        decision_key: None,
    }
}

#[test]
fn latency_gate_held_tool_call_rules_decision_p99_is_under_100ms() {
    let h = Harness::new();
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 75}), "local:test")
        .unwrap();
    let row = start_running_workflow(&h, &wf);

    for i in 0..WARMUP + MEASURED {
        let res = wf
            .authorize_held_tool_call(Some(&row), &call(i), || false)
            .unwrap();
        if i.is_multiple_of(2) {
            assert!(
                matches!(
                    res,
                    HeldToolDecision::Allow {
                        decider: "rules",
                        ..
                    }
                ),
                "{res:?}"
            );
        } else {
            assert!(
                matches!(
                    res,
                    HeldToolDecision::Deny {
                        decider: "rules",
                        ..
                    }
                ),
                "{res:?}"
            );
        }
    }

    wf.flush();
    let audits: Vec<Value> = h
        .events_of(DECISION_MADE_EVENT)
        .into_iter()
        .filter(|e| e["outsideAllowlist"] == true)
        .collect();
    assert_eq!(audits.len(), WARMUP + MEASURED);
    let measured = &audits[WARMUP..];
    let mut rules: Vec<f64> = measured
        .iter()
        .map(|a| {
            a["rulesMs"]
                .as_f64()
                .expect("rulesMs recorded on every held audit")
        })
        .collect();
    rules.sort_by(f64::total_cmp);
    let p99 = rules[(rules.len() * 99).div_ceil(100) - 1];
    let mut slowest: Vec<(f64, &Value, &Value)> = measured
        .iter()
        .map(|a| {
            (
                a["rulesMs"].as_f64().unwrap_or(0.0),
                &a["actionKey"],
                &a["outcome"],
            )
        })
        .collect();
    slowest.sort_by(|a, b| b.0.total_cmp(&a.0));
    slowest.truncate(5);
    let mut decision: Vec<u64> = measured
        .iter()
        .map(|a| a["decisionMs"].as_u64().unwrap_or(0))
        .collect();
    decision.sort_unstable();
    eprintln!(
        "held rules decision (N={MEASURED} after {WARMUP} warm-up): rulesMs p50={:.3} p99={p99:.3} max={:.3}; \
         decisionMs (with reads) p50={} p99={}",
        rules[rules.len() / 2],
        rules[rules.len() - 1],
        decision[decision.len() / 2],
        decision[(decision.len() * 99).div_ceil(100) - 1],
    );
    assert!(
        p99 <= TARGET_MS,
        "rules decision p99={p99:.3} ms exceeded {TARGET_MS} ms; slowest: {slowest:?}"
    );
}
