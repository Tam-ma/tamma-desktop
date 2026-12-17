//! Integration tests for pre-execution out-of-allowlist tool calls held for the orchestrator's
//! rules-only decider ([`Workflows::authorize_held_tool_call`]):
//! - Allow (action level within automation dial, `decider: "rules"`)
//! - Deny (disabled action in policy and hard local security refusal, `decider: "rules"`)
//! - Escalate to person (action level above dial; person accept and person deny, `decider: "user"`)
//! - Latency: p99 < 100 ms over 100 consecutive rules decisions, with `decisionMs` recorded on
//!   every `DECISION.AUDIT.MADE` event.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{pending_task, respond, Harness};
use serde_json::json;
use std::sync::Arc;
use std::time::Instant;
use tamma_workflows::decision::DECISION_MADE_EVENT;
use tamma_workflows::engine::{HeldToolCall, HeldToolDecision, WorkflowRow};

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
    // Put workflow into `running` status for cloud-step action gating.
    let db_path = h.config().dir.join("workflows.sqlite");
    let conn = rusqlite::Connection::open(&db_path).unwrap();
    conn.execute(
        "UPDATE workflows SET status = 'running' WHERE workflow_id = ?1",
        [&wf_id],
    )
    .unwrap();
    wf.workflow_row(&wf_id).unwrap()
}

#[test]
fn held_tool_call_allows_within_dial_and_records_audit_event() {
    let h = Harness::new();
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 75}), "local:test")
        .unwrap();
    let row = start_running_workflow(&h, &wf);

    let call = HeldToolCall {
        step: "plan",
        tool_call: "Edit",
        action_key: "tool:file_write", // fs.write level 25 <= dial 75
        level: None,
        hard_refusal: None,
        role_denied: None,
        title: "Apply this edit in the project worktree?",
        card: None,
    };
    let decision = wf
        .authorize_held_tool_call(Some(&row), &call, || false)
        .unwrap();
    match decision {
        HeldToolDecision::Allow {
            decider,
            decision_ms,
        } => {
            assert_eq!(decider, "rules");
            assert!(decision_ms < 100, "took {decision_ms} ms");
        }
        other => panic!("expected Allow, got {other:?}"),
    }

    let audits = h.events_of(DECISION_MADE_EVENT);
    let audit = audits
        .iter()
        .find(|e| e["outsideAllowlist"] == true)
        .expect("DECISION.AUDIT.MADE for held tool call");
    assert_eq!(audit["step"], "plan");
    assert_eq!(audit["toolCall"], "Edit");
    assert_eq!(audit["actionKey"], "tool:file_write");
    assert_eq!(audit["decider"], "rules");
    assert_eq!(audit["outcome"], "proceed");
    assert_eq!(audit["choice"], "allow_once");
    assert!(audit["decisionMs"].as_u64().is_some_and(|ms| ms < 100));
}

#[test]
fn held_tool_call_denies_hard_refusal_and_disabled_policy_immediately() {
    let h = Harness::new();
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 90}), "local:test")
        .unwrap();
    let row = start_running_workflow(&h, &wf);

    // 1) Hard refusal (e.g. secret file read).
    let secret_call = HeldToolCall {
        step: "review",
        tool_call: "Read",
        action_key: "fs.read.secrets",
        level: Some(101),
        hard_refusal: Some("Refused: this reads a secret file."),
        role_denied: None,
        title: "Read this file?",
        card: None,
    };
    let res = wf
        .authorize_held_tool_call(Some(&row), &secret_call, || false)
        .unwrap();
    match res {
        HeldToolDecision::Deny {
            decider,
            reason,
            decision_ms,
        } => {
            assert_eq!(decider, "rules");
            assert!(reason.contains("secret"));
            assert!(decision_ms < 100);
        }
        other => panic!("expected Deny, got {other:?}"),
    }

    // 2) Role-denied action.
    let role_call = HeldToolCall {
        step: "review",
        tool_call: "Bash",
        action_key: "tool:shell_execute",
        level: Some(40),
        hard_refusal: None,
        role_denied: Some("Reviewer role may not run shell commands."),
        title: "Run command?",
        card: None,
    };
    let res = wf
        .authorize_held_tool_call(Some(&row), &role_call, || false)
        .unwrap();
    assert!(matches!(
        res,
        HeldToolDecision::Deny {
            decider: "rules",
            ..
        }
    ));

    let audits: Vec<_> = h
        .events_of(DECISION_MADE_EVENT)
        .into_iter()
        .filter(|e| e["outsideAllowlist"] == true)
        .collect();
    assert_eq!(audits.len(), 2);
    for a in &audits {
        assert_eq!(a["step"], "review");
        assert_eq!(a["decider"], "rules");
        assert_eq!(a["outcome"], "refuse");
        assert_eq!(a["choice"], "deny");
        assert!(a["decisionMs"].as_u64().is_some());
    }
}

#[test]
fn held_tool_call_escalates_above_dial_and_honors_person_accept_and_deny() {
    for accept in [true, false] {
        let h = Harness::new();
        let wf = Arc::new(h.open());
        wf.governance_dial_set(json!({"value": 75}), "local:test")
            .unwrap();
        let row = start_running_workflow(&h, &wf);

        let wf_worker = wf.clone();
        let row_worker = row.clone();
        let handle = std::thread::spawn(move || {
            let call = HeldToolCall {
                step: "plan",
                tool_call: "Bash",
                action_key: "shell.run.local",
                level: Some(85), // above dial 75 -> escalates to person
                hard_refusal: None,
                role_denied: None,
                title: "Run this project command?",
                card: None,
            };
            wf_worker
                .authorize_held_tool_call(Some(&row_worker), &call, || false)
                .unwrap()
        });

        // Wait until the escalation task appears in the workflow inbox, then answer it.
        let deadline = Instant::now() + std::time::Duration::from_secs(5);
        let task = loop {
            let inbox = wf
                .task_inbox(json!({"workflow_id": row.workflow_id}))
                .unwrap();
            let list = inbox["tasks"].as_array().unwrap();
            if let Some(t) = list.iter().find(|t| t["action_key"] == "shell.run.local") {
                break t.clone();
            }
            assert!(Instant::now() < deadline, "escalation task never appeared");
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        assert_eq!(task["kind"], "action");
        let _ = pending_task(&wf, &row.workflow_id);
        respond(
            &wf,
            &task,
            if accept { "accept" } else { "reject" },
            json!({}),
        );

        let decision = handle.join().unwrap();
        if accept {
            assert!(
                matches!(
                    decision,
                    HeldToolDecision::Allow {
                        decider: "user",
                        ..
                    }
                ),
                "expected user Allow, got {decision:?}"
            );
        } else {
            assert!(
                matches!(
                    decision,
                    HeldToolDecision::Deny {
                        decider: "user",
                        ..
                    }
                ),
                "expected user Deny, got {decision:?}"
            );
        }

        let audits: Vec<_> = h
            .events_of(DECISION_MADE_EVENT)
            .into_iter()
            .filter(|e| e["outsideAllowlist"] == true && e["actionKey"] == "shell.run.local")
            .collect();
        assert_eq!(
            audits.len(),
            2,
            "rules escalation + user answer: {audits:?}"
        );
        assert_eq!(audits[0]["decider"], "rules");
        assert_eq!(audits[0]["escalate"], true);
        assert_eq!(audits[0]["step"], "plan");
        assert_eq!(audits[0]["toolCall"], "Bash");
        assert!(audits[0]["decisionMs"].as_u64().is_some_and(|ms| ms < 100));

        assert_eq!(audits[1]["decider"], "user");
        assert_eq!(
            audits[1]["choice"],
            if accept { "allow_once" } else { "deny" }
        );
    }
}

#[test]
fn held_tool_call_rules_decision_p99_is_under_100ms() {
    let h = Harness::new();
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 75}), "local:test")
        .unwrap();
    let row = start_running_workflow(&h, &wf);

    const N: usize = 100;
    let mut latencies_ms = Vec::with_capacity(N);
    for i in 0..N {
        let call = if i % 2 == 0 {
            HeldToolCall {
                step: "plan",
                tool_call: "Edit",
                action_key: "tool:file_write",
                level: None,
                hard_refusal: None,
                role_denied: None,
                title: "Edit file?",
                card: None,
            }
        } else {
            HeldToolCall {
                step: "review",
                tool_call: "Read",
                action_key: "fs.read.secrets",
                level: Some(101),
                hard_refusal: Some("Refused: secret file"),
                role_denied: None,
                title: "Read secret?",
                card: None,
            }
        };
        let t0 = Instant::now();
        let res = wf
            .authorize_held_tool_call(Some(&row), &call, || false)
            .unwrap();
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
        latencies_ms.push(elapsed_ms);
        if i % 2 == 0 {
            assert!(matches!(
                res,
                HeldToolDecision::Allow {
                    decider: "rules",
                    ..
                }
            ));
        } else {
            assert!(matches!(
                res,
                HeldToolDecision::Deny {
                    decider: "rules",
                    ..
                }
            ));
        }
    }

    latencies_ms.sort_by(|a, b| a.total_cmp(b));
    let p99_idx = ((N as f64 * 0.99).ceil() as usize)
        .saturating_sub(1)
        .min(N - 1);
    let p99 = latencies_ms[p99_idx];
    assert!(
        p99 < 100.0,
        "rules decision p99 exceeded 100 ms budget: p99={p99:.2} ms (max={:.2} ms)",
        latencies_ms[N - 1]
    );

    let audits: Vec<_> = h
        .events_of(DECISION_MADE_EVENT)
        .into_iter()
        .filter(|e| e["outsideAllowlist"] == true)
        .collect();
    assert_eq!(audits.len(), N);
    for a in &audits {
        let recorded_ms = a["decisionMs"].as_u64().expect("decisionMs recorded");
        assert!(
            recorded_ms < 100,
            "recorded decisionMs={recorded_ms} >= 100"
        );
    }
}
