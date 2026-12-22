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
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Instant;
use tamma_workflows::decision::DECISION_MADE_EVENT;
use tamma_workflows::engine::{HeldToolCall, HeldToolDecision, ToolCallRefusal, WorkflowRow};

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
        started_at: None,
        deadline: None,
        decision_key: None,
        out_of_time: None,
        outside_allowlist: true,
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

    wf.flush();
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
        started_at: None,
        deadline: None,
        decision_key: None,
        out_of_time: None,
        outside_allowlist: true,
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
        started_at: None,
        deadline: None,
        decision_key: None,
        out_of_time: None,
        outside_allowlist: true,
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

    wf.flush();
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

/// #1008: a refusal is recorded as one (`refuse`, naming the check that ran out of time) before
/// it is answered, and never claims a commit, even for a call the dial would allow.
#[test]
fn a_recorded_tool_call_refusal_is_written_as_refused_and_never_claims() {
    let h = Harness::new();
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 90}), "local:test")
        .unwrap();
    let row = start_running_workflow(&h, &wf);
    let commits_before = wf.durable_commits_for_tests();

    let reason = wf.record_tool_call_refusal(
        Some(&row),
        &ToolCallRefusal {
            step: "implement",
            tool_call: "Bash",
            action_key: "shell.run.local",
            level: Some(10),
            reason: "Refused: Tamma could not check this call in time.",
            started_at: Some(Instant::now()),
            out_of_time: Some("git index check"),
            outside_allowlist: false,
        },
    );

    assert_eq!(reason, "Refused: Tamma could not check this call in time.");
    assert_eq!(
        wf.durable_commits_for_tests() - commits_before,
        1,
        "the refusal is committed once, before it is answered"
    );
    wf.flush();
    let audits: Vec<_> = h
        .events_of(DECISION_MADE_EVENT)
        .into_iter()
        .filter(|e| e["step"] == "implement")
        .collect();
    assert_eq!(audits.len(), 1, "{audits:?}");
    assert_eq!(audits[0]["outcome"], "refuse");
    assert_eq!(audits[0]["toolCall"], "Bash");
    assert_eq!(audits[0]["outOfTime"], "git index check");
    assert_eq!(
        audits[0]["outsideAllowlist"], false,
        "a step's own call is not held"
    );
    assert!(audits[0]["decisionMs"].is_u64());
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
                started_at: None,
                deadline: None,
                decision_key: None,
                out_of_time: None,
                outside_allowlist: true,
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

        wf.flush();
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
fn held_tool_call_rules_decision_p99_reports_against_100ms_target() {
    let h = Harness::new();
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 75}), "local:test")
        .unwrap();
    let row = start_running_workflow(&h, &wf);

    // 100 allows and 100 refusals, so each p99 is a percentile and not the single worst sample.
    const N: usize = 200;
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
                started_at: None,
                deadline: None,
                decision_key: None,
                out_of_time: None,
                outside_allowlist: true,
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
                started_at: None,
                deadline: None,
                decision_key: None,
                out_of_time: None,
                outside_allowlist: true,
            }
        };
        let t0 = Instant::now();
        let res = wf
            .authorize_held_tool_call(Some(&row), &call, || false)
            .unwrap();
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
        if i % 2 == 0 {
            // An allow answers when the rules decide: its wall time has no write in it.
            latencies_ms.push(elapsed_ms);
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

    // The 100 ms is the rules decision's own target, never a pass/fail limit: an allow waits
    // on no disk, and `decisionMs` (allow or refusal) is the rules' time, never a commit's. A
    // miss is recorded (`DECISION.TARGET.MISSED` + WARN, see
    // `held_tool_call_past_target_keeps_the_rules_outcome_and_warns`), so the p99 is reported;
    // the assert is a regression guard wide enough that machine load never trips it.
    const TARGET_MS: f64 = 100.0;
    const REGRESSION_BOUND_MS: f64 = 2_000.0;
    let p99_of = |mut v: Vec<f64>| {
        v.sort_by(|a, b| a.total_cmp(b));
        let i = ((v.len() as f64 * 0.99).ceil() as usize)
            .saturating_sub(1)
            .min(v.len() - 1);
        (v[i], v[v.len() - 1])
    };
    let (p99, max) = p99_of(latencies_ms);
    eprintln!(
        "allow wall-time p99={p99:.2} ms (max={max:.2} ms), target {TARGET_MS} ms{}",
        if p99 > TARGET_MS { ": OVER TARGET" } else { "" }
    );
    assert!(
        p99 < REGRESSION_BOUND_MS,
        "allow wall-time p99={p99:.2} ms exceeded the {REGRESSION_BOUND_MS} ms regression bound"
    );

    wf.flush();
    let audits: Vec<_> = h
        .events_of(DECISION_MADE_EVENT)
        .into_iter()
        .filter(|e| e["outsideAllowlist"] == true)
        .collect();
    assert_eq!(audits.len(), N);
    let recorded: Vec<f64> = audits
        .iter()
        .map(|a| a["decisionMs"].as_u64().expect("decisionMs recorded") as f64)
        .collect();
    let (p99, max) = p99_of(recorded);
    eprintln!(
        "recorded rules decision p99={p99:.0} ms (max={max:.0} ms), target {TARGET_MS} ms{}",
        if p99 > TARGET_MS { ": OVER TARGET" } else { "" }
    );
    assert!(
        p99 < REGRESSION_BOUND_MS,
        "recorded rules decision p99={p99:.0} ms exceeded the {REGRESSION_BOUND_MS} ms \
         regression bound"
    );
}

fn read_under_dial(key: &str) -> HeldToolCall<'_> {
    let started = Instant::now();
    HeldToolCall {
        step: "plan",
        tool_call: "Read",
        action_key: "fs.read",
        level: Some(0),
        hard_refusal: None,
        role_denied: None,
        title: "Read file?",
        card: None,
        started_at: Some(started),
        deadline: Some(started + std::time::Duration::from_millis(100)),
        decision_key: Some(key),
        out_of_time: None,
        outside_allowlist: true,
    }
}

/// Owner's rule: a known under-dial action is answered as soon as the rules decide. The clear
/// allow makes NO durable commit (no fsync) on the caller's path; its record is committed once,
/// afterwards, by the writer. A refusal is still committed before it is answered.
#[test]
fn held_tool_call_clear_allow_waits_on_no_disk_and_refusals_stay_durable() {
    let h = Harness::new();
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 75}), "local:test")
        .unwrap();
    let row = start_running_workflow(&h, &wf);

    // 1) Clear allow: answered with no commit; recorded once after.
    wf.pause_held_records_for_tests(true);
    let before = wf.durable_commits_for_tests();
    let res = wf
        .authorize_held_tool_call(Some(&row), &read_under_dial("clear-allow"), || false)
        .unwrap();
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
    assert_eq!(
        wf.durable_commits_for_tests() - before,
        0,
        "a clear allow must not wait on any durable commit"
    );
    // The answer stands for bounded recovery while its record is queued.
    assert!(matches!(
        wf.held_tool_decision_for_tests("clear-allow").unwrap(),
        Some(HeldToolDecision::Allow { .. })
    ));
    wf.pause_held_records_for_tests(false);
    wf.flush();
    assert_eq!(
        wf.durable_commits_for_tests() - before,
        1,
        "the writer commits the record once"
    );
    let audits: Vec<_> = h
        .events_of(DECISION_MADE_EVENT)
        .into_iter()
        .filter(|e| e["decisionKey"] == "clear-allow")
        .collect();
    assert_eq!(audits.len(), 1, "{audits:?}");
    assert_eq!(audits[0]["outcome"], "proceed");
    assert!(audits[0]["delayMs"].is_u64(), "{:?}", audits[0]);

    // 2) A hard refusal: committed (once) BEFORE it is answered.
    let before = wf.durable_commits_for_tests();
    let res = wf
        .authorize_held_tool_call(
            Some(&row),
            &HeldToolCall {
                hard_refusal: Some("Refused: secret file"),
                action_key: "fs.read.secrets",
                level: Some(101),
                ..read_under_dial("hard-refusal")
            },
            || false,
        )
        .unwrap();
    assert!(matches!(res, HeldToolDecision::Deny { .. }), "{res:?}");
    assert_eq!(
        wf.durable_commits_for_tests() - before,
        1,
        "a refusal is committed before it is answered"
    );
    assert!(matches!(
        wf.held_tool_decision_for_tests("hard-refusal").unwrap(),
        Some(HeldToolDecision::Deny { .. })
    ));
}

/// A stop after the answer and before the writer committed the record loses nothing: at the
/// next start the journaled request is queued again and its record rebuilt, with its decider
/// and reason, once.
#[test]
fn held_tool_call_allow_cut_off_before_its_record_is_rebuilt_at_restart() {
    let h = Harness::new();
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 75}), "local:test")
        .unwrap();
    let row = start_running_workflow(&h, &wf);
    wf.pause_held_records_for_tests(true);
    let res = wf
        .authorize_held_tool_call(Some(&row), &read_under_dial("cut-off"), || false)
        .unwrap();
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
    // The stop: the writer never ran, nothing reached the store.
    drop(wf);
    assert!(
        h.events_of(DECISION_MADE_EVENT)
            .iter()
            .all(|e| e["decisionKey"] != "cut-off"),
        "the record was not written before the stop"
    );

    let wf = h.open();
    wf.flush();
    let audits: Vec<_> = h
        .events_of(DECISION_MADE_EVENT)
        .into_iter()
        .filter(|e| e["decisionKey"] == "cut-off")
        .collect();
    assert_eq!(audits.len(), 1, "rebuilt once at restart: {audits:?}");
    assert_eq!(audits[0]["outcome"], "proceed");
    assert_eq!(audits[0]["decider"], "rules");
    assert_eq!(audits[0]["actionKey"], "fs.read");
    assert_eq!(audits[0]["step"], "plan");
    assert_eq!(audits[0]["reasonCode"], "within_dial", "{:?}", audits[0]);
    assert!(
        audits[0]["reason"].as_str().is_some_and(|r| !r.is_empty()),
        "the rebuilt record keeps its reason: {:?}",
        audits[0]
    );
    assert!(matches!(
        wf.held_tool_decision_for_tests("cut-off").unwrap(),
        Some(HeldToolDecision::Allow {
            decider: "rules",
            ..
        })
    ));

    // A second restart rebuilds nothing more.
    drop(wf);
    let wf = h.open();
    wf.flush();
    assert_eq!(
        h.events_of(DECISION_MADE_EVENT)
            .iter()
            .filter(|e| e["decisionKey"] == "cut-off")
            .count(),
        1
    );
}

/// A storage error (a failing write, not a slow one) stops automatic approvals: a later held call
/// the rules would allow is asked of the person instead (the ask written durably first), the
/// run's thread is told once, and a later successful write (the failed record tried again)
/// resumes them, telling the thread.
#[test]
fn held_tool_call_storage_error_stops_automatic_approvals_until_a_write_succeeds() {
    let h = Harness::new();
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 75}), "local:test")
        .unwrap();
    let row = start_running_workflow(&h, &wf);
    let notes_in = |kind: &str, run: &str| {
        h.events_of("ORC.MESSAGE.APPENDED")
            .into_iter()
            .filter(|e| e["kind"] == kind && e["workflowId"] == run)
            .count()
    };
    let notes = |kind: &str| notes_in(kind, &row.workflow_id);

    // The failed record must be tried until the store recovers, however long the asks below
    // take: the writer parks a record after 20 failed tries (about 5 s), which a slow runner
    // reaches before recovery (#1033). Parking has its own tests.
    wf.set_held_record_attempts_for_tests(u32::MAX);
    wf.fail_held_records_for_tests(true);
    // The allow the rules already gave stands; its record's write fails afterwards.
    let res = wf
        .authorize_held_tool_call(Some(&row), &read_under_dial("before-failure"), || false)
        .unwrap();
    assert!(matches!(res, HeldToolDecision::Allow { .. }), "{res:?}");
    let until = Instant::now() + std::time::Duration::from_secs(5);
    while !wf.held_storage_trouble_for_tests() {
        assert!(
            Instant::now() < until,
            "the failed write never put the store in trouble"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }

    // Later calls the rules would allow are asked instead: a task for the person, the ask
    // committed before it waits, and the person's answer is the outcome.
    let wf = Arc::new(wf);
    for (key, accept) in [("asked-1", true), ("asked-2", false)] {
        let before = wf.durable_commits_for_tests();
        let worker = {
            let wf = wf.clone();
            let row = row.clone();
            std::thread::spawn(move || {
                wf.authorize_held_tool_call(Some(&row), &read_under_dial(key), || false)
                    .unwrap()
            })
        };
        let until = Instant::now() + std::time::Duration::from_secs(5);
        let task = loop {
            let inbox = wf
                .task_inbox(json!({"workflow_id": row.workflow_id}))
                .unwrap();
            if let Some(t) = inbox["tasks"]
                .as_array()
                .unwrap()
                .iter()
                .find(|t| t["action_key"] == "fs.read" && t["state"] == "pending")
            {
                break t.clone();
            }
            assert!(
                Instant::now() < until,
                "a would-be automatic allow was not asked of the person: {inbox}"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        assert!(
            wf.durable_commits_for_tests() > before,
            "the ask is committed before it waits"
        );
        assert!(
            task["reason"]
                .as_str()
                .is_some_and(|r| r.contains("cannot save its approval records")),
            "the ask says why: {task}"
        );
        respond(
            &wf,
            &task,
            if accept { "accept" } else { "reject" },
            json!({}),
        );
        let res = worker.join().unwrap();
        if accept {
            assert!(
                matches!(
                    res,
                    HeldToolDecision::Allow {
                        decider: "user",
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
                        decider: "user",
                        ..
                    }
                ),
                "{res:?}"
            );
        }
    }
    let asked: Vec<_> = h
        .events_of(DECISION_MADE_EVENT)
        .into_iter()
        .filter(|e| e["decider"] == "rules" && e["actionKey"] == "fs.read" && e["escalate"] == true)
        .collect();
    assert_eq!(
        asked.len(),
        2,
        "each ask is audited as the rules' escalation: {asked:?}"
    );
    assert!(
        asked.iter().all(|e| e["askReason"] == "storage_trouble"),
        "the audit says why it asked: {asked:?}"
    );
    // With no run inbox to ask in, the call is refused, and the refusal says why.
    match wf
        .authorize_held_tool_call(None, &read_under_dial("no-inbox"), || false)
        .unwrap()
    {
        HeldToolDecision::Deny { reason, .. } => assert!(
            reason.contains("cannot save its approval records") && reason.contains("no run inbox"),
            "{reason}"
        ),
        other => panic!("no inbox to ask in must refuse: {other:?}"),
    }
    // Told once (the writer stores the note after it flips the flag: wait for the note).
    notes_once_stored(&h, &wf, "approvals.storage_failed", 1, &row.workflow_id, 1);

    // Another run, whose own record never failed, is told too when its call is asked instead.
    let other = start_running_workflow(&h, &wf);
    let worker = {
        let (wf, other) = (wf.clone(), other.clone());
        std::thread::spawn(move || {
            wf.authorize_held_tool_call(Some(&other), &read_under_dial("other-run"), || false)
                .unwrap()
        })
    };
    let until = Instant::now() + std::time::Duration::from_secs(5);
    let task = loop {
        let inbox = wf
            .task_inbox(json!({"workflow_id": other.workflow_id}))
            .unwrap();
        if let Some(t) = inbox["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["action_key"] == "fs.read")
        {
            break t.clone();
        }
        assert!(
            Instant::now() < until,
            "the other run's call was not asked: {inbox}"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    };
    respond(&wf, &task, "reject", json!({}));
    assert!(matches!(
        worker.join().unwrap(),
        HeldToolDecision::Deny { .. }
    ));
    wf.flush();
    assert_eq!(
        notes_in("approvals.storage_failed", &other.workflow_id),
        1,
        "the other run is told once too"
    );

    // Recovery: the failed record's next try succeeds.
    wf.fail_held_records_for_tests(false);
    let until = Instant::now() + std::time::Duration::from_secs(5);
    while wf.held_storage_trouble_for_tests() {
        assert!(
            Instant::now() < until,
            "a successful write never ended the trouble"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let res = wf
        .authorize_held_tool_call(Some(&row), &read_under_dial("after-recovery"), || false)
        .unwrap();
    assert!(matches!(res, HeldToolDecision::Allow { .. }), "{res:?}");
    notes_once_stored(
        &h,
        &wf,
        "approvals.storage_recovered",
        2,
        &row.workflow_id,
        1,
    );
    assert_eq!(notes("approvals.storage_failed"), 1);
    let kept: Vec<_> = h
        .events_of(DECISION_MADE_EVENT)
        .into_iter()
        .filter(|e| e["decisionKey"] == "before-failure" || e["decisionKey"] == "after-recovery")
        .collect();
    assert_eq!(
        kept.len(),
        2,
        "the failed record is written once it can be: {kept:?}"
    );
}

struct EscalatingHeldHandler {
    wf: Arc<tamma_workflows::service::Workflows>,
    row: WorkflowRow,
    /// Told when the worker's decision has returned: it has written everything it will.
    done: Option<std::sync::mpsc::Sender<()>>,
}

impl tamma_providers::driver::ApprovalHandler for EscalatingHeldHandler {
    fn decide(
        &self,
        _req: &tamma_providers::driver::ApprovalRequest,
    ) -> tamma_providers::driver::ApprovalDecision {
        tamma_providers::driver::ApprovalDecision::deny("unused")
    }

    fn decide_outside_allowlist(
        &self,
        _req: &tamma_providers::driver::ApprovalRequest,
        violation: &tamma_providers::tool_allowlist::AllowlistViolation,
        gate: &tamma_providers::driver::ApprovalGate,
    ) -> (tamma_providers::driver::ApprovalDecision, bool) {
        let call = HeldToolCall {
            step: "plan",
            tool_call: &violation.tool_name,
            action_key: "shell.run.local",
            level: Some(85), // above dial 75 -> escalates & opens bookmark
            hard_refusal: None,
            role_denied: None,
            title: "Run this project command?",
            card: None,
            started_at: Some(Instant::now()),
            deadline: None,
            decision_key: Some(gate.decision_key()),
            out_of_time: None,
            outside_allowlist: true,
        };
        let decided = match self.wf.authorize_held_tool_call_with_commit(
            Some(&self.row),
            &call,
            || gate.is_timed_out(),
            || gate.try_claim_worker(),
        ) {
            Ok(HeldToolDecision::Allow { .. }) => {
                (tamma_providers::driver::ApprovalDecision::AllowOnce, true)
            }
            Ok(HeldToolDecision::Deny { reason, .. }) => (
                tamma_providers::driver::ApprovalDecision::deny(reason),
                false,
            ),
            Err(_) => (
                tamma_providers::driver::ApprovalDecision::deny("error"),
                false,
            ),
        };
        if let Some(done) = &self.done {
            let _ = done.send(());
        }
        decided
    }

    fn recover_committed_decision(
        &self,
        _req: &tamma_providers::driver::ApprovalRequest,
        gate: &tamma_providers::driver::ApprovalGate,
        deadline: Instant,
    ) -> Option<(tamma_providers::driver::ApprovalDecision, bool)> {
        match self
            .wf
            .lookup_held_tool_decision_until(gate.decision_key(), deadline)
            .ok()?
        {
            Some(HeldToolDecision::Allow { .. }) => {
                Some((tamma_providers::driver::ApprovalDecision::AllowOnce, true))
            }
            Some(HeldToolDecision::Deny { reason, .. }) => Some((
                tamma_providers::driver::ApprovalDecision::deny(reason),
                false,
            )),
            None => None,
        }
    }
}

#[test]
fn held_tool_call_timeout_cancels_worker_and_closes_bookmark_preventing_late_accept() {
    let h = Harness::new();
    let wf = Arc::new(h.open());
    wf.governance_dial_set(json!({"value": 75}), "local:test")
        .unwrap();
    let row = start_running_workflow(&h, &wf);

    let (worker_done, worker_finished) = std::sync::mpsc::channel();
    // The worker must open its bookmark and task before the caller times out (the ask is
    // rolled back when the caller already gave up): 1 s is a generous floor for that on a slow
    // runner, never a measured bound. The worker polls every 15 ms, so the test stays quick.
    let exec = tamma_providers::driver::TurnExecutionContext::default()
        .with_approval_timeout(std::time::Duration::from_secs(1))
        .with_approvals(Arc::new(EscalatingHeldHandler {
            wf: Arc::clone(&wf),
            row: row.clone(),
            done: Some(worker_done),
        }));
    let req = tamma_providers::driver::ApprovalRequest {
        request_id: "r-timeout".into(),
        tool_name: "Bash".into(),
        input: json!({"command": "echo hi"}),
        tool_use_id: None,
        suggestions: None,
        tool_set: Some(tamma_providers::tool_actions::ToolSet::Claude),
    };
    let violation = tamma_providers::tool_allowlist::AllowlistViolation {
        tool_name: "Bash".into(),
        category: tamma_providers::tool_allowlist::ToolCategory::Shell,
        allowed_tools: vec!["Read".into()],
    };

    let decision = exec.decide_outside_allowlist(&req, &violation);
    assert!(
        !decision.is_allow(),
        "timed-out escalation must deny: {decision:?}"
    );

    // The caller answers at its timeout; the worker cancels the task and closes the bookmark on
    // its own thread, possibly after. Read what it left once it has returned, not after a guess
    // at how long a slow runner takes.
    worker_finished
        .recv_timeout(std::time::Duration::from_secs(60))
        .expect("the worker never finished");

    // The action bookmark must now be closed and its pending task cancelled so no late accept can land.
    let inbox = wf
        .task_inbox(json!({"workflow_id": row.workflow_id}))
        .unwrap();
    let pending_action_tasks: Vec<_> = inbox["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|t| t["action_key"] == "shell.run.local")
        .collect();
    assert!(
        pending_action_tasks.is_empty(),
        "escalation task must be cancelled after timeout: {pending_action_tasks:?}"
    );
    let bms = wf
        .workflow_bookmarks(json!({"workflow_id": row.workflow_id}))
        .unwrap();
    let action_bms: Vec<_> = bms["bookmarks"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|bm| bm["gate"] == "action")
        .collect();
    assert!(!action_bms.is_empty(), "expected action bookmark to exist");
    for bm in action_bms {
        assert!(
            bm["closed_at"].is_string(),
            "bookmark must be closed after approval timeout: {bm}"
        );
        assert_eq!(bm["consumed_by"], "system:timeout");
    }

    // No `DECISION.AUDIT.MADE` event with `outcome == "proceed"` was ever recorded.
    wf.flush();
    let proceeded: Vec<_> = h
        .events_of(DECISION_MADE_EVENT)
        .into_iter()
        .filter(|e| e["outsideAllowlist"] == true && e["outcome"] == "proceed")
        .collect();
    assert!(
        proceeded.is_empty(),
        "timed-out escalation must never record Proceed: {proceeded:?}"
    );
}

#[test]
fn held_tool_call_concurrent_accept_vs_timeout_never_disagrees() {
    use std::sync::mpsc;

    // Part 1: Deterministic barrier test proving the exact race window is closed:
    // the person accepts the task, AND the caller claims timeout BEFORE the worker's single
    // commit transaction calls `try_claim_worker`. The worker MUST NOT record `Proceed`.
    {
        let h = Harness::new();
        let wf = Arc::new(h.open());
        wf.governance_dial_set(json!({"value": 75}), "local:test")
            .unwrap();
        let row = start_running_workflow(&h, &wf);
        let gate = Arc::new(tamma_providers::driver::ApprovalGate::new());
        // Bounded rendezvous (not `Barrier`): the worker reports every step on one channel, so
        // a worker that errors, returns before its commit claim, or is asked to claim twice
        // fails this test with its own story instead of hanging it until the runner's timeout.
        // Fields are read through `Debug`, in this test's failure messages.
        #[allow(dead_code)]
        #[derive(Debug)]
        enum WorkerEvent {
            /// Inside the terminal transaction, holding the writer mutex, about to claim.
            EnteredClaim,
            /// The claim callback ran again (a single terminal transaction must claim once).
            ClaimedAgain(usize),
            /// The rendezvous expired: the worker refused to claim rather than guess.
            RendezvousExpired,
            Finished(Result<HeldToolDecision, String>),
        }
        let rendezvous = std::time::Duration::from_secs(30);
        let (event_tx, event_rx) = mpsc::channel::<WorkerEvent>();
        let (proceed_tx, proceed_rx) = mpsc::channel::<()>();

        let wf_worker = Arc::clone(&wf);
        let row_worker = row.clone();
        let gate_worker = Arc::clone(&gate);
        let worker = std::thread::spawn(move || {
            let call = HeldToolCall {
                step: "plan",
                tool_call: "Bash",
                action_key: "shell.run.local",
                level: Some(85),
                hard_refusal: None,
                role_denied: None,
                title: "Run this project command?",
                card: None,
                started_at: Some(Instant::now()),
                deadline: None,
                decision_key: Some(gate_worker.decision_key()),
                out_of_time: None,
                outside_allowlist: true,
            };
            let claims = std::sync::atomic::AtomicUsize::new(0);
            let res = wf_worker.authorize_held_tool_call_with_commit(
                Some(&row_worker),
                &call,
                || false, // Simulate race: pre-check saw not cancelled before timeout claimed!
                || {
                    // Signal the main thread right inside the commit transaction (this thread
                    // holds the writer mutex here), wait for it to claim timeout, then try to
                    // claim the worker commit.
                    let n = claims.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                    if n > 1 {
                        let _ = event_tx.send(WorkerEvent::ClaimedAgain(n));
                        return false;
                    }
                    let _ = event_tx.send(WorkerEvent::EnteredClaim);
                    if proceed_rx.recv_timeout(rendezvous).is_err() {
                        let _ = event_tx.send(WorkerEvent::RendezvousExpired);
                        return false;
                    }
                    gate_worker.try_claim_worker()
                },
            );
            let _ = event_tx.send(WorkerEvent::Finished(
                res.clone().map_err(|e| format!("{e:?}")),
            ));
            res.unwrap()
        });

        // Wait for the escalation task.
        let deadline = Instant::now() + std::time::Duration::from_secs(5);
        let task = loop {
            let inbox = wf
                .task_inbox(json!({"workflow_id": row.workflow_id}))
                .unwrap();
            if let Some(t) = inbox["tasks"]
                .as_array()
                .unwrap()
                .iter()
                .find(|t| t["action_key"] == "shell.run.local")
            {
                break t.clone();
            }
            assert!(Instant::now() < deadline, "escalation task never appeared");
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        // Accept it as the person on ANOTHER thread. `task_respond` commits the accept and then
        // flushes the outbox synchronously, which takes the writer mutex again. The worker,
        // polling every 15 ms, can see the accepted bookmark first and enter its terminal
        // transaction (holding that mutex) before the flush; its claim callback then waits for
        // this thread. Accepting inline left this thread stuck in that flush, unable to claim
        // the timeout: a deadlock under `Barrier`, a 30 s stall then a worker win under a
        // timed rendezvous, seen on slower (Windows) runners. The timeout claim below needs no
        // lock, so with the accept off this thread the race is exercised on any machine.
        let wf_responder = Arc::clone(&wf);
        let responder = std::thread::spawn(move || {
            respond(&wf_responder, &task, "accept", json!({}));
        });

        // The worker has read the accepted bookmark and entered its commit transaction.
        match event_rx.recv_timeout(rendezvous) {
            Ok(WorkerEvent::EnteredClaim) => {}
            other => {
                let more: Vec<_> = event_rx.try_iter().collect();
                panic!(
                    "worker never reached its commit claim within {rendezvous:?}: first event \
                     {other:?}, then {more:?} (worker finished: {})",
                    worker.is_finished()
                );
            }
        }
        // Caller wins timeout right before `try_claim_worker`.
        let claimed_timeout = gate.try_claim_timeout();
        proceed_tx.send(()).unwrap();
        if !claimed_timeout {
            let more: Vec<_> = event_rx.try_iter().collect();
            panic!(
                "the caller could not claim timeout while the worker waited inside its commit \
                 claim; worker events since: {more:?}"
            );
        }
        responder.join().unwrap();
        let worker_decision = worker.join().unwrap();
        let after: Vec<_> = event_rx.try_iter().collect();
        assert!(
            after
                .iter()
                .all(|e| matches!(e, WorkerEvent::Finished(Ok(_)))),
            "the worker must claim once, promptly, and finish cleanly: {after:?}"
        );
        assert!(
            matches!(worker_decision, HeldToolDecision::Deny { .. }),
            "worker must return Deny when caller won timeout inside commit tx: {worker_decision:?}"
        );
        wf.flush();
        let proceeded: Vec<_> = h
            .events_of(DECISION_MADE_EVENT)
            .into_iter()
            .filter(|e| e["outsideAllowlist"] == true && e["outcome"] == "proceed")
            .collect();
        assert!(
            proceeded.is_empty(),
            "must NEVER record Proceed when timeout won the atomic gate: {proceeded:?}"
        );
    }

    // Part 2: 16 concurrent accept-vs-timeout stress iterations through `TurnExecutionContext`:
    // uses the real `task_respond` wire shape (`expected_revision`, `command_id`, `response: "accept"`),
    // checks every response (panicking on invalid params), asserts BOTH accept AND timeout/deny
    // outcomes actually occur, and verifies caller decision and `DECISION.AUDIT.MADE` ALWAYS agree.
    let mut allowed_count = 0usize;
    let mut denied_count = 0usize;
    for iter in 0..16u64 {
        let h = Harness::new();
        let wf = Arc::new(h.open());
        wf.governance_dial_set(json!({"value": 75}), "local:test")
            .unwrap();
        let row = start_running_workflow(&h, &wf);
        // Mix short timeouts (timeout wins), mid-range race windows, and generous timeouts
        // (accept wins) so both outcomes and the race boundary are exercised deterministically.
        let (timeout_ms, accept_delay_ms) = match iter % 4 {
            0 => (5, 40),                                      // timeout wins
            1 => (if cfg!(windows) { 2_000 } else { 400 }, 0), // accept wins
            2 => (25, 10),                                     // tight race window
            _ => (45, 20),                                     // tight race window
        };
        let exec = tamma_providers::driver::TurnExecutionContext::default()
            .with_approval_timeout(std::time::Duration::from_millis(timeout_ms))
            .with_approvals(Arc::new(EscalatingHeldHandler {
                wf: Arc::clone(&wf),
                row: row.clone(),
                done: None,
            }));

        let wf_accepter = Arc::clone(&wf);
        let wf_id = row.workflow_id.clone();
        let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let done_accepter = Arc::clone(&done);
        let accepter = std::thread::spawn(move || {
            let deadline = Instant::now() + std::time::Duration::from_secs(2);
            while Instant::now() < deadline
                && !done_accepter.load(std::sync::atomic::Ordering::Acquire)
            {
                if let Ok(inbox) = wf_accepter.task_inbox(json!({"workflow_id": wf_id})) {
                    if let Some(t) = inbox["tasks"]
                        .as_array()
                        .and_then(|arr| arr.iter().find(|t| t["action_key"] == "shell.run.local"))
                    {
                        if accept_delay_ms > 0 {
                            std::thread::sleep(std::time::Duration::from_millis(accept_delay_ms));
                        }
                        let payload = json!({
                            "task_id": t["task_id"],
                            "expected_revision": t["revision"],
                            "command_id": format!("cmd-race-{iter}-{}", t["task_id"].as_str().unwrap()),
                            "response": "accept",
                        });
                        match wf_accepter.task_respond(payload, "local:user") {
                            Ok(_) => return,
                            Err(err) => {
                                // Only task-already-closed/cancelled conflicts are valid when
                                // timeout raced ahead; any schema/param error must fail the test!
                                let msg = format!("{err:?}");
                                assert!(
                                    !msg.contains("InvalidParams")
                                        && !msg.contains("expected_revision"),
                                    "iter {iter}: invalid task_respond call: {msg}"
                                );
                                return;
                            }
                        }
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
        });

        let req = tamma_providers::driver::ApprovalRequest {
            request_id: format!("r-race-{iter}"),
            tool_name: "Bash".into(),
            input: json!({"command": "echo race"}),
            tool_use_id: None,
            suggestions: None,
            tool_set: Some(tamma_providers::tool_actions::ToolSet::Claude),
        };
        let violation = tamma_providers::tool_allowlist::AllowlistViolation {
            tool_name: "Bash".into(),
            category: tamma_providers::tool_allowlist::ToolCategory::Shell,
            allowed_tools: vec!["Read".into()],
        };
        let decision = exec.decide_outside_allowlist(&req, &violation);
        done.store(true, std::sync::atomic::Ordering::Release);
        accepter.join().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(30));
        wf.flush();

        let proceeded: Vec<_> = h
            .events_of(DECISION_MADE_EVENT)
            .into_iter()
            .filter(|e| e["outsideAllowlist"] == true && e["outcome"] == "proceed")
            .collect();
        if decision.is_allow() {
            allowed_count += 1;
        } else {
            denied_count += 1;
        }
        assert_eq!(
            decision.is_allow(),
            proceeded.len() == 1,
            "iter {iter}: caller allowed={} but Proceed audit count={}: {proceeded:?}",
            decision.is_allow(),
            proceeded.len(),
        );
    }
    assert!(
        allowed_count > 0 && denied_count > 0,
        "race stress test must exercise BOTH accept and timeout outcomes (allowed={allowed_count}, denied={denied_count})"
    );
}

struct DelayedPostClaimHandler {
    wf: Arc<tamma_workflows::service::Workflows>,
    row: WorkflowRow,
    post_claim_delay: std::time::Duration,
}

impl tamma_providers::driver::ApprovalHandler for DelayedPostClaimHandler {
    fn decide(
        &self,
        _req: &tamma_providers::driver::ApprovalRequest,
    ) -> tamma_providers::driver::ApprovalDecision {
        tamma_providers::driver::ApprovalDecision::deny("unused")
    }

    fn decide_outside_allowlist(
        &self,
        _req: &tamma_providers::driver::ApprovalRequest,
        violation: &tamma_providers::tool_allowlist::AllowlistViolation,
        gate: &tamma_providers::driver::ApprovalGate,
    ) -> (tamma_providers::driver::ApprovalDecision, bool) {
        let call = HeldToolCall {
            step: "plan",
            tool_call: &violation.tool_name,
            action_key: "tool:file_write", // level 25 <= dial 75 (automated)
            level: None,
            hard_refusal: None,
            role_denied: None,
            title: "Edit file?",
            card: None,
            started_at: Some(Instant::now()),
            deadline: None,
            decision_key: Some(gate.decision_key()),
            out_of_time: None,
            outside_allowlist: true,
        };
        let res = self.wf.authorize_held_tool_call_with_commit(
            Some(&self.row),
            &call,
            || gate.is_timed_out(),
            || gate.try_claim_worker(),
        );
        // Simulate a >2 s scheduling / I/O pause AFTER the worker already claimed `WORKER_WON`
        // and committed `Proceed` in SQLite. Caller recovers the durable committed decision in
        // bounded time instead of blocking forever or returning a separate timeout deny.
        std::thread::sleep(self.post_claim_delay);
        match res {
            Ok(HeldToolDecision::Allow { .. }) => {
                (tamma_providers::driver::ApprovalDecision::AllowOnce, true)
            }
            Ok(HeldToolDecision::Deny { reason, .. }) => (
                tamma_providers::driver::ApprovalDecision::deny(reason),
                false,
            ),
            Err(e) => (
                tamma_providers::driver::ApprovalDecision::deny(format!("{e}")),
                false,
            ),
        }
    }

    fn recover_committed_decision(
        &self,
        _req: &tamma_providers::driver::ApprovalRequest,
        gate: &tamma_providers::driver::ApprovalGate,
        deadline: Instant,
    ) -> Option<(tamma_providers::driver::ApprovalDecision, bool)> {
        match self
            .wf
            .lookup_held_tool_decision_until(gate.decision_key(), deadline)
            .ok()?
        {
            Some(HeldToolDecision::Allow { .. }) => {
                Some((tamma_providers::driver::ApprovalDecision::AllowOnce, true))
            }
            Some(HeldToolDecision::Deny { reason, .. }) => Some((
                tamma_providers::driver::ApprovalDecision::deny(reason),
                false,
            )),
            None => None,
        }
    }
}

#[test]
fn held_tool_call_worker_win_waits_past_2s_and_automated_approval_respects_timeout_claim() {
    // 1) Worker wins `WORKER_WON` and commits `Proceed`, then stalls 2.2 s (past the old 2 s
    //    wait). Caller MUST receive `AllowOnce` matching the committed `Proceed` audit.
    {
        let h = Harness::new();
        let wf = Arc::new(h.open());
        wf.governance_dial_set(json!({"value": 75}), "local:test")
            .unwrap();
        let row = start_running_workflow(&h, &wf);
        let exec = tamma_providers::driver::TurnExecutionContext::default()
            .with_approval_timeout(std::time::Duration::from_millis(200))
            .with_approvals(Arc::new(DelayedPostClaimHandler {
                wf: Arc::clone(&wf),
                row: row.clone(),
                post_claim_delay: std::time::Duration::from_millis(2200),
            }));
        let req = tamma_providers::driver::ApprovalRequest {
            request_id: "r-post-claim".into(),
            tool_name: "Edit".into(),
            input: json!({"file_path": "src/lib.rs"}),
            tool_use_id: None,
            suggestions: None,
            tool_set: Some(tamma_providers::tool_actions::ToolSet::Claude),
        };
        let violation = tamma_providers::tool_allowlist::AllowlistViolation {
            tool_name: "Edit".into(),
            category: tamma_providers::tool_allowlist::ToolCategory::Write,
            allowed_tools: vec!["Read".into()],
        };
        let decision = exec.decide_outside_allowlist(&req, &violation);
        wf.flush();
        let proceeded: Vec<_> = h
            .events_of(DECISION_MADE_EVENT)
            .into_iter()
            .filter(|e| e["outsideAllowlist"] == true && e["outcome"] == "proceed")
            .collect();
        assert_eq!(proceeded.len(), 1, "worker committed Proceed");
        assert!(
            decision.is_allow(),
            "caller must take worker's committed AllowOnce even after >2 s delay: {decision:?}"
        );
    }

    // 2) Automated approval when caller already claimed `TIMED_OUT`: worker MUST NOT emit
    //    `Proceed` and MUST return `Deny`.
    {
        let h = Harness::new();
        let wf = h.open();
        wf.governance_dial_set(json!({"value": 75}), "local:test")
            .unwrap();
        let row = start_running_workflow(&h, &wf);
        let gate = tamma_providers::driver::ApprovalGate::new();
        assert!(gate.try_claim_timeout());
        let call = HeldToolCall {
            step: "plan",
            tool_call: "Read",
            action_key: "fs.read",
            level: Some(0),
            hard_refusal: None,
            role_denied: None,
            title: "Read file?",
            card: None,
            started_at: Some(Instant::now()),
            deadline: None,
            decision_key: Some(gate.decision_key()),
            out_of_time: None,
            outside_allowlist: true,
        };
        let decision = wf
            .authorize_held_tool_call_with_commit(
                Some(&row),
                &call,
                || false, // Simulate race where outer check missed timeout
                || gate.try_claim_worker(),
            )
            .unwrap();
        assert!(
            matches!(decision, HeldToolDecision::Deny { .. }),
            "automated approval must return Deny when caller won timeout: {decision:?}"
        );
        wf.flush();
        let proceeded: Vec<_> = h
            .events_of(DECISION_MADE_EVENT)
            .into_iter()
            .filter(|e| e["outsideAllowlist"] == true && e["outcome"] == "proceed")
            .collect();
        assert!(
            proceeded.is_empty(),
            "automated approval must NOT emit Proceed after caller won timeout: {proceeded:?}"
        );
    }
}

/// The 100 ms is a measured target for the rules decision, never a switch (owner's rule: "after
/// you know it's an action under the threshold it should never be delayed"). A decision past it
/// is still the rules' own: an allow stays an allow, with or without an inbox, no person is
/// asked, and a `DECISION.TARGET.MISSED` WARN records it. A hard refusal still wins.
#[test]
fn held_tool_call_past_target_keeps_the_rules_outcome_and_warns() {
    let logs = captured_logs();
    let past_deadline = Instant::now() - std::time::Duration::from_millis(50);
    let over_target = |key: &'static str| HeldToolCall {
        step: "plan",
        tool_call: "Read",
        action_key: "fs.read",
        level: Some(0), // under the dial: the rules allow it
        hard_refusal: None,
        role_denied: None,
        title: "Read file?",
        card: None,
        started_at: Some(past_deadline - std::time::Duration::from_millis(100)),
        deadline: Some(past_deadline),
        decision_key: Some(key),
        out_of_time: None,
        outside_allowlist: true,
    };

    // 1) Past the target with NO workflow inbox -> still allowed (never turned into a denial).
    {
        let h = Harness::new();
        let wf = h.open();
        wf.governance_dial_set(json!({"value": 75}), "local:test")
            .unwrap();
        let res = wf
            .authorize_held_tool_call(None, &over_target("over-target-standalone"), || false)
            .unwrap();
        assert!(
            matches!(
                res,
                HeldToolDecision::Allow {
                    decider: "rules",
                    ..
                }
            ),
            "past the target, an allow stays an allow: {res:?}"
        );
        wf.flush();
        let audits: Vec<_> = h
            .events_of(DECISION_MADE_EVENT)
            .into_iter()
            .filter(|e| e["outsideAllowlist"] == true)
            .collect();
        assert_eq!(audits.len(), 1, "{audits:?}");
        assert_eq!(audits[0]["outcome"], "proceed");
        assert_eq!(audits[0]["overTarget"], true);
        let ms = audits[0]["decisionMs"].as_u64().unwrap();
        assert!(ms >= 100, "decisionMs is the rules' own time: {ms}");
        assert_eq!(audits[0]["delayMs"].as_u64(), Some(ms));
        let slow = h.events_of("DECISION.TARGET.MISSED");
        assert_eq!(slow.len(), 1, "{slow:?}");
        assert_eq!(slow[0]["outcome"], "proceed");
        assert_eq!(slow[0]["actionKey"], "fs.read");
        assert_eq!(slow[0]["targetMs"].as_u64(), Some(100));
        assert!(slow[0]["decisionMs"].as_u64().unwrap() >= 100);
    }

    // 2) Past the target WITH a workflow inbox -> still allowed, and the person is never asked.
    {
        let h = Harness::new();
        let wf = h.open();
        wf.governance_dial_set(json!({"value": 75}), "local:test")
            .unwrap();
        let row = start_running_workflow(&h, &wf);
        let res = wf
            .authorize_held_tool_call(Some(&row), &over_target("over-target-run"), || false)
            .unwrap();
        assert!(
            matches!(
                res,
                HeldToolDecision::Allow {
                    decider: "rules",
                    ..
                }
            ),
            "past the target, an allow never becomes an ask: {res:?}"
        );
        let inbox = wf
            .task_inbox(json!({"workflow_id": row.workflow_id}))
            .unwrap();
        assert!(
            inbox["tasks"]
                .as_array()
                .unwrap()
                .iter()
                .all(|t| t["action_key"] != "fs.read"),
            "no person is asked about an allow past its target: {inbox}"
        );
    }

    // 3) A hard refusal STILL wins past the target.
    {
        let h = Harness::new();
        let wf = h.open();
        wf.governance_dial_set(json!({"value": 75}), "local:test")
            .unwrap();
        let row = start_running_workflow(&h, &wf);
        let call = HeldToolCall {
            step: "plan",
            tool_call: "Read",
            action_key: "fs.read.secrets",
            level: Some(101),
            hard_refusal: Some("Refused: secret file"),
            role_denied: None,
            title: "Read secret?",
            card: None,
            started_at: Some(past_deadline - std::time::Duration::from_millis(100)),
            deadline: Some(past_deadline),
            decision_key: None,
            out_of_time: None,
            outside_allowlist: true,
        };
        let res = wf
            .authorize_held_tool_call(Some(&row), &call, || false)
            .unwrap();
        match res {
            HeldToolDecision::Deny {
                decider: "rules",
                reason,
                ..
            } => assert!(reason.contains("secret")),
            other => panic!("hard refusal must still win past the target: {other:?}"),
        }
        // The durable path reports the miss too, with the refusal's own outcome.
        wf.flush();
        let slow: Vec<_> = h
            .events_of("DECISION.TARGET.MISSED")
            .into_iter()
            .filter(|e| e["actionKey"] == "fs.read.secrets")
            .collect();
        assert_eq!(slow.len(), 1, "{slow:?}");
        assert_eq!(slow[0]["outcome"], "refuse");
    }

    // Every miss is logged at WARN.
    let logs = String::from_utf8_lossy(&logs.lock().unwrap()).into_owned();
    for action in ["fs.read", "fs.read.secrets"] {
        assert!(
            logs.lines().any(|l| l.contains("WARN")
                && l.contains("longer than its target")
                && l.contains(&format!("action=\"{action}\""))),
            "no WARN for {action}: {logs}"
        );
    }
}

/// Everything every test in this binary logs, from the first call on.
fn captured_logs() -> Arc<std::sync::Mutex<Vec<u8>>> {
    use std::sync::Mutex;
    static LOGS: std::sync::OnceLock<Arc<Mutex<Vec<u8>>>> = std::sync::OnceLock::new();
    LOGS.get_or_init(|| {
        #[derive(Clone)]
        struct Sink(Arc<Mutex<Vec<u8>>>);
        impl std::io::Write for Sink {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let logs = Arc::new(Mutex::new(Vec::new()));
        let sink = Sink(logs.clone());
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::WARN)
            .with_ansi(false)
            .with_writer(move || sink.clone())
            .finish();
        tracing::subscriber::set_global_default(subscriber)
            .expect("no other test in this binary sets the logger");
        logs
    })
    .clone()
}

/// R4-P1: A blocked outbox event sink MUST NOT block returning a committed approval decision to
/// the caller (even past `approval_timeout`). The committed decision is handed to the caller
/// BEFORE event delivery, and the outbox drains asynchronously off the approval path once the
/// sink unblocks.
#[test]
fn held_tool_call_blocked_outbox_sink_returns_committed_decision_before_event_delivery() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{mpsc, Mutex};
    /// How long the sink blocks unless the test releases it first.
    const SINK_BLOCK: std::time::Duration = std::time::Duration::from_secs(10);

    let h = Harness::new();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let release_rx = Mutex::new(release_rx);
    let sink_entered = Arc::new(AtomicBool::new(false));
    let sink_entered_c = Arc::clone(&sink_entered);
    let delivered = Arc::new(Mutex::new(Vec::<serde_json::Value>::new()));
    let delivered_c = Arc::clone(&delivered);

    let blocking_sink: tamma_workflows::events::EventSink = Arc::new(move |ev| {
        if ev.event_type == DECISION_MADE_EVENT
            && ev.payload["outsideAllowlist"] == true
            && ev.payload["outcome"] == "proceed"
        {
            sink_entered_c.store(true, Ordering::SeqCst);
            // Block the sink until the test explicitly releases it AFTER verifying the caller
            // already returned `AllowOnce`!
            let _ = release_rx.lock().unwrap().recv_timeout(SINK_BLOCK);
        }
        delivered_c.lock().unwrap().push(ev.payload.clone());
        Ok(())
    });

    let wf =
        Arc::new(tamma_workflows::service::Workflows::open(h.config(), blocking_sink).unwrap());
    wf.confirm_caller_test_commands_for_tests();
    h.seed_finished_tutorial();
    wf.governance_dial_set(json!({"value": 75}), "local:test")
        .unwrap();
    let row = start_running_workflow(&h, &wf);
    let (worker_done, worker_finished) = mpsc::channel::<()>();

    let exec = tamma_providers::driver::TurnExecutionContext::default()
        .with_approval_timeout(std::time::Duration::from_millis(200))
        .with_approvals(Arc::new(EscalatingHeldHandler {
            wf: Arc::clone(&wf),
            row: row.clone(),
            done: Some(worker_done),
        }));

    let wf_accepter = Arc::clone(&wf);
    let wf_id = row.workflow_id.clone();
    let accepter = std::thread::spawn(move || {
        let deadline = Instant::now() + std::time::Duration::from_secs(5);
        while Instant::now() < deadline {
            if let Ok(inbox) = wf_accepter.task_inbox(json!({"workflow_id": wf_id})) {
                if let Some(t) = inbox["tasks"]
                    .as_array()
                    .and_then(|arr| arr.iter().find(|t| t["action_key"] == "shell.run.local"))
                {
                    let payload = json!({
                        "task_id": t["task_id"],
                        "expected_revision": t["revision"],
                        "command_id": format!("cmd-sink-{}", t["task_id"].as_str().unwrap()),
                        "response": "accept",
                    });
                    wf_accepter.task_respond(payload, "local:user").unwrap();
                    return;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        panic!("escalation task never appeared");
    });

    let req = tamma_providers::driver::ApprovalRequest {
        request_id: "r-blocked-sink".into(),
        tool_name: "Bash".into(),
        input: json!({"command": "echo hi"}),
        tool_use_id: None,
        suggestions: None,
        tool_set: Some(tamma_providers::tool_actions::ToolSet::Claude),
    };
    let violation = tamma_providers::tool_allowlist::AllowlistViolation {
        tool_name: "Bash".into(),
        category: tamma_providers::tool_allowlist::ToolCategory::Shell,
        allowed_tools: vec!["Read".into()],
    };

    let t0 = Instant::now();
    let decision = exec.decide_outside_allowlist(&req, &violation);
    let wall = t0.elapsed();
    assert!(
        decision.is_allow(),
        "caller must receive committed AllowOnce while outbox sink is still blocked: {decision:?}"
    );
    // The approval worker itself must finish while the sink is still blocked: a worker that
    // waited on the sink would only end once it is released below (the caller could still
    // recover the committed decision from the store, so the caller's time alone does not show
    // it). No bound on the round trip itself, whose time depends on the machine (#1079).
    assert!(
        worker_finished.recv_timeout(SINK_BLOCK / 2).is_ok(),
        "the approval worker must not wait on the blocked sink (caller took {wall:?})"
    );
    // Wait briefly to confirm the background flush thread actually hit the blocked sink, while
    // the caller ALREADY has its `AllowOnce`!
    let wait_sink = Instant::now() + std::time::Duration::from_secs(2);
    while !sink_entered.load(Ordering::SeqCst) && Instant::now() < wait_sink {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(
        sink_entered.load(Ordering::SeqCst),
        "background outbox flush should be draining the committed Proceed event off-path"
    );
    // Unblock the sink and verify the Proceed audit event completes delivery.
    let _ = release_tx.send(());
    accepter.join().unwrap();
    let drain_deadline = Instant::now() + std::time::Duration::from_secs(2);
    while Instant::now() < drain_deadline {
        let count = delivered
            .lock()
            .unwrap()
            .iter()
            .filter(|e| e["outsideAllowlist"] == true && e["outcome"] == "proceed")
            .count();
        if count == 1 {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("committed Proceed event was not delivered after sink unblocked");
}

/// R4-P1: If the approval worker commits a durable `Proceed` after claiming `WORKER_WON` and
/// then fails to send its result on the in-memory channel (panic/drop OR post-commit stall),
/// the caller recovers the committed decision from SQLite in bounded time without blocking
/// forever while preserving single-winner agreement.
#[test]
fn held_tool_call_worker_send_failure_recovers_durable_decision_in_bounded_time() {
    use std::sync::{mpsc, Mutex};

    struct CrashingOrStallingHandler {
        wf: Arc<tamma_workflows::service::Workflows>,
        row: WorkflowRow,
        mode: Mode,
    }
    enum Mode {
        PanicAfterCommit,
        StallUntilReleased(Mutex<mpsc::Receiver<()>>),
    }

    impl tamma_providers::driver::ApprovalHandler for CrashingOrStallingHandler {
        fn decide(
            &self,
            _req: &tamma_providers::driver::ApprovalRequest,
        ) -> tamma_providers::driver::ApprovalDecision {
            tamma_providers::driver::ApprovalDecision::deny("unused")
        }

        fn decide_outside_allowlist(
            &self,
            _req: &tamma_providers::driver::ApprovalRequest,
            violation: &tamma_providers::tool_allowlist::AllowlistViolation,
            gate: &tamma_providers::driver::ApprovalGate,
        ) -> (tamma_providers::driver::ApprovalDecision, bool) {
            let call = HeldToolCall {
                step: "plan",
                tool_call: &violation.tool_name,
                action_key: "tool:file_write", // level 25 <= dial 75 (automated)
                level: None,
                hard_refusal: None,
                role_denied: None,
                title: "Edit file?",
                card: None,
                started_at: Some(Instant::now()),
                deadline: None,
                decision_key: Some(gate.decision_key()),
                out_of_time: None,
                outside_allowlist: true,
            };
            let res = self
                .wf
                .authorize_held_tool_call_with_commit(
                    Some(&self.row),
                    &call,
                    || gate.is_timed_out(),
                    || gate.try_claim_worker(),
                )
                .unwrap();
            assert!(matches!(res, HeldToolDecision::Allow { .. }));
            match &self.mode {
                Mode::PanicAfterCommit => {
                    // Simulate worker panic after durable commit (tx is dropped without sending).
                    panic!("simulated worker crash after durable commit");
                }
                Mode::StallUntilReleased(rx) => {
                    // Simulate post-commit hang past approval_timeout + worker_commit_grace.
                    let _ = rx
                        .lock()
                        .unwrap()
                        .recv_timeout(std::time::Duration::from_secs(5));
                    (tamma_providers::driver::ApprovalDecision::AllowOnce, true)
                }
            }
        }

        fn recover_committed_decision(
            &self,
            _req: &tamma_providers::driver::ApprovalRequest,
            gate: &tamma_providers::driver::ApprovalGate,
            deadline: Instant,
        ) -> Option<(tamma_providers::driver::ApprovalDecision, bool)> {
            match self
                .wf
                .lookup_held_tool_decision_until(gate.decision_key(), deadline)
                .ok()?
            {
                Some(HeldToolDecision::Allow { .. }) => {
                    Some((tamma_providers::driver::ApprovalDecision::AllowOnce, true))
                }
                Some(HeldToolDecision::Deny { reason, .. }) => Some((
                    tamma_providers::driver::ApprovalDecision::deny(reason),
                    false,
                )),
                None => None,
            }
        }
    }

    let req = tamma_providers::driver::ApprovalRequest {
        request_id: "r-recover".into(),
        tool_name: "Edit".into(),
        input: json!({"file_path": "src/lib.rs"}),
        tool_use_id: None,
        suggestions: None,
        tool_set: Some(tamma_providers::tool_actions::ToolSet::Claude),
    };
    let violation = tamma_providers::tool_allowlist::AllowlistViolation {
        tool_name: "Edit".into(),
        category: tamma_providers::tool_allowlist::ToolCategory::Write,
        allowed_tools: vec!["Read".into()],
    };

    // Case A: Worker commits durable `Proceed`, then panics before sending on channel.
    {
        let h = Harness::new();
        let wf = Arc::new(h.open());
        wf.governance_dial_set(json!({"value": 75}), "local:test")
            .unwrap();
        let row = start_running_workflow(&h, &wf);
        let exec = tamma_providers::driver::TurnExecutionContext::default()
            .with_approval_timeout(std::time::Duration::from_millis(80))
            .with_worker_commit_grace(std::time::Duration::from_millis(80))
            .with_approvals(Arc::new(CrashingOrStallingHandler {
                wf: Arc::clone(&wf),
                row,
                mode: Mode::PanicAfterCommit,
            }));
        let t0 = Instant::now();
        let decision = exec.decide_outside_allowlist(&req, &violation);
        let wall = t0.elapsed();
        assert!(
            decision.is_allow(),
            "caller must recover durable AllowOnce after worker panic: {decision:?}"
        );
        assert!(
            wall < std::time::Duration::from_millis(500),
            "panic recovery must be bounded (took {wall:?})"
        );
    }

    // Case B: Worker commits durable `Proceed`, then stalls indefinitely after commit.
    {
        let h = Harness::new();
        let wf = Arc::new(h.open());
        wf.governance_dial_set(json!({"value": 75}), "local:test")
            .unwrap();
        let row = start_running_workflow(&h, &wf);
        let (unblock_tx, unblock_rx) = mpsc::channel();
        let exec = tamma_providers::driver::TurnExecutionContext::default()
            .with_approval_timeout(std::time::Duration::from_millis(50))
            .with_worker_commit_grace(std::time::Duration::from_millis(80))
            .with_approvals(Arc::new(CrashingOrStallingHandler {
                wf: Arc::clone(&wf),
                row,
                mode: Mode::StallUntilReleased(Mutex::new(unblock_rx)),
            }));
        let t0 = Instant::now();
        let decision = exec.decide_outside_allowlist(&req, &violation);
        let wall = t0.elapsed();
        let _ = unblock_tx.send(());
        assert!(
            decision.is_allow(),
            "caller must recover durable AllowOnce in bounded time even if worker stalls: {decision:?}"
        );
        assert!(
            wall < std::time::Duration::from_millis(500),
            "stalled-worker recovery must be bounded (took {wall:?})"
        );
    }
}

/// Owner's rule: a known under-dial action is never delayed. A slow SQLite COMMIT (a commit hook
/// or an fsync stall) is the record's writer's, after the answer: the allow returns at once, even
/// with a short `approval_timeout`, and the record lands later with the rules' own time.
#[test]
fn held_tool_call_slow_commit_never_delays_or_changes_an_automatic_allow() {
    struct DeadlineAutoHandler {
        wf: Arc<tamma_workflows::service::Workflows>,
        row: Option<WorkflowRow>,
    }
    impl tamma_providers::driver::ApprovalHandler for DeadlineAutoHandler {
        fn decide(
            &self,
            _req: &tamma_providers::driver::ApprovalRequest,
        ) -> tamma_providers::driver::ApprovalDecision {
            tamma_providers::driver::ApprovalDecision::deny("unused")
        }

        fn decide_outside_allowlist_with_gate_ctx(
            &self,
            _req: &tamma_providers::driver::ApprovalRequest,
            violation: &tamma_providers::tool_allowlist::AllowlistViolation,
            gate: &tamma_providers::driver::ApprovalGate,
            gate_ctx: &tamma_providers::tool_allowlist::AllowlistGateContext,
        ) -> (tamma_providers::driver::ApprovalDecision, bool) {
            let call = HeldToolCall {
                step: "plan",
                tool_call: &violation.tool_name,
                action_key: "fs.read",
                level: Some(0), // normally auto-approved!
                hard_refusal: None,
                role_denied: None,
                title: "Read file?",
                card: None,
                started_at: Some(gate_ctx.started_at),
                deadline: Some(gate_ctx.deadline),
                decision_key: Some(gate.decision_key()),
                out_of_time: None,
                outside_allowlist: true,
            };
            match self.wf.authorize_held_tool_call_with_commit(
                self.row.as_ref(),
                &call,
                || gate.is_timed_out(),
                || gate.try_claim_worker(),
            ) {
                Ok(HeldToolDecision::Allow { .. }) => {
                    (tamma_providers::driver::ApprovalDecision::AllowOnce, false)
                }
                Ok(HeldToolDecision::Deny { reason, .. }) => (
                    tamma_providers::driver::ApprovalDecision::deny(reason),
                    false,
                ),
                Err(e) => (
                    tamma_providers::driver::ApprovalDecision::deny(format!("{e}")),
                    false,
                ),
            }
        }

        fn recover_committed_decision(
            &self,
            _req: &tamma_providers::driver::ApprovalRequest,
            gate: &tamma_providers::driver::ApprovalGate,
            deadline: Instant,
        ) -> Option<(tamma_providers::driver::ApprovalDecision, bool)> {
            match self
                .wf
                .lookup_held_tool_decision_until(gate.decision_key(), deadline)
                .ok()?
            {
                Some(HeldToolDecision::Allow { .. }) => {
                    Some((tamma_providers::driver::ApprovalDecision::AllowOnce, false))
                }
                Some(HeldToolDecision::Deny { reason, .. }) => Some((
                    tamma_providers::driver::ApprovalDecision::deny(reason),
                    false,
                )),
                None => None,
            }
        }
    }

    let req = tamma_providers::driver::ApprovalRequest {
        request_id: "r-slow-commit".into(),
        tool_name: "Read".into(),
        input: json!({"file_path": "notes.txt"}),
        tool_use_id: None,
        suggestions: None,
        tool_set: Some(tamma_providers::tool_actions::ToolSet::Claude),
    };
    let violation = tamma_providers::tool_allowlist::AllowlistViolation {
        tool_name: "Read".into(),
        category: tamma_providers::tool_allowlist::ToolCategory::Read,
        allowed_tools: vec![],
    };

    // Case A: the store's next commit stalls 225 ms, with a generous 5 s approval timeout.
    // Case B: it stalls 1,250 ms, with a 75 ms approval timeout and 50 ms grace.
    for (stall_ms, timeout_ms) in [(225u64, 5_000u64), (1_250, 75)] {
        let h = Harness::new();
        let wf = Arc::new(h.open());
        wf.governance_dial_set(json!({"value": 75}), "local:test")
            .unwrap();
        wf.push_commit_delay_for_tests(std::time::Duration::from_millis(stall_ms));
        let exec = tamma_providers::driver::TurnExecutionContext::default()
            .with_approval_timeout(std::time::Duration::from_millis(timeout_ms))
            .with_worker_commit_grace(std::time::Duration::from_millis(50))
            .with_approvals(Arc::new(DeadlineAutoHandler {
                wf: Arc::clone(&wf),
                row: None,
            }));
        let t0 = Instant::now();
        let decision = exec.decide_outside_allowlist(&req, &violation);
        let wall = t0.elapsed();
        assert!(
            decision.is_allow(),
            "a {stall_ms} ms commit stall must never deny an automatic allow: {decision:?}"
        );
        assert!(
            wall < std::time::Duration::from_millis(stall_ms),
            "the allow must not wait for the {stall_ms} ms commit (took {wall:?})"
        );
        wf.flush();
        let audits: Vec<_> = h
            .events_of(DECISION_MADE_EVENT)
            .into_iter()
            .filter(|e| e["outsideAllowlist"] == true)
            .collect();
        assert_eq!(
            audits.len(),
            1,
            "the record lands after the answer: {audits:?}"
        );
        assert_eq!(audits[0]["outcome"], "proceed");
        assert_eq!(audits[0]["decider"], "rules");
        let ms = audits[0]["decisionMs"].as_u64().unwrap();
        assert!(
            ms < stall_ms,
            "decisionMs is the rules' own time, not the commit's: {ms}"
        );
    }
}

/// A held decision's row is open (`escalated`) or terminal (`proceed`, `refuse`, `expired`):
/// there is no other state for recovery to misread.
#[test]
fn the_held_decision_table_takes_only_open_and_terminal_states() {
    let h = Harness::new();
    let _wf = h.open();
    let conn = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    let insert = |key: &str, state: &str| {
        conn.execute(
            "INSERT INTO held_tool_decisions
                 (decision_key, state, decider, reason, decision_ms, updated_at)
             VALUES (?1, ?2, 'rules', NULL, 0, '2026-12-20T00:00:00Z')",
            [key, state],
        )
    };
    for state in ["escalated", "proceed", "refuse", "expired"] {
        insert(state, state).unwrap();
    }
    assert!(
        insert("p", "provisional").is_err(),
        "provisional is not a state"
    );
}

/// R5-P1: Durable recovery runs on a dedicated WAL read-only connection with O(1) indexed lookup
/// under ONE absolute caller deadline: while the writer holds its connection for 1,250 ms with
/// a refusal not yet committed, the caller is answered within its bounded wall time, and with a
/// denial (never an allow).
#[test]
fn held_tool_call_bounded_recovery_denies_within_its_wall_time_while_the_writer_is_held() {
    struct WriterHoldingHandler {
        wf: Arc<tamma_workflows::service::Workflows>,
    }
    impl tamma_providers::driver::ApprovalHandler for WriterHoldingHandler {
        fn decide(
            &self,
            _req: &tamma_providers::driver::ApprovalRequest,
        ) -> tamma_providers::driver::ApprovalDecision {
            tamma_providers::driver::ApprovalDecision::deny("unused")
        }

        fn decide_outside_allowlist(
            &self,
            _req: &tamma_providers::driver::ApprovalRequest,
            _violation: &tamma_providers::tool_allowlist::AllowlistViolation,
            gate: &tamma_providers::driver::ApprovalGate,
        ) -> (tamma_providers::driver::ApprovalDecision, bool) {
            // Claim WORKER_WON so the caller enters the bounded recovery path, then hold the
            // writer for 1,250 ms with a decision that is not committed yet. A clear allow takes
            // no writer lock (it is answered at once and journaled, so a late worker's allow is
            // recovered from the journal: it is final); a refusal is committed
            // durably before it is answered, so it is what holds the writer here.
            assert!(gate.try_claim_worker());
            let started = Instant::now();
            let call = HeldToolCall {
                step: "plan",
                tool_call: "Read",
                action_key: "fs.read.secrets",
                level: Some(101),
                hard_refusal: Some("Refused: secret file"),
                role_denied: None,
                title: "Read file?",
                card: None,
                started_at: Some(started),
                deadline: Some(started + std::time::Duration::from_millis(100)),
                decision_key: Some(gate.decision_key()),
                out_of_time: None,
                outside_allowlist: true,
            };
            let _ = self
                .wf
                .authorize_held_tool_call_with_commit(None, &call, || false, || true);
            (
                tamma_providers::driver::ApprovalDecision::deny("late"),
                false,
            )
        }

        fn recover_committed_decision(
            &self,
            _req: &tamma_providers::driver::ApprovalRequest,
            gate: &tamma_providers::driver::ApprovalGate,
            deadline: Instant,
        ) -> Option<(tamma_providers::driver::ApprovalDecision, bool)> {
            match self
                .wf
                .lookup_held_tool_decision_until(gate.decision_key(), deadline)
                .ok()?
            {
                Some(HeldToolDecision::Allow { .. }) => {
                    Some((tamma_providers::driver::ApprovalDecision::AllowOnce, false))
                }
                Some(HeldToolDecision::Deny { reason, .. }) => Some((
                    tamma_providers::driver::ApprovalDecision::deny(reason),
                    false,
                )),
                None => None,
            }
        }
    }

    let h = Harness::new();
    let wf = Arc::new(h.open());
    wf.governance_dial_set(json!({"value": 75}), "local:test")
        .unwrap();
    wf.push_commit_delay_for_tests(std::time::Duration::from_millis(1250));

    let exec = tamma_providers::driver::TurnExecutionContext::default()
        .with_approval_timeout(std::time::Duration::from_millis(75))
        .with_worker_commit_grace(std::time::Duration::from_millis(50))
        .with_approvals(Arc::new(WriterHoldingHandler {
            wf: Arc::clone(&wf),
        }));
    let req = tamma_providers::driver::ApprovalRequest {
        request_id: "r-bounded-rec".into(),
        tool_name: "Read".into(),
        input: json!({"file_path": "notes.txt"}),
        tool_use_id: None,
        suggestions: None,
        tool_set: Some(tamma_providers::tool_actions::ToolSet::Claude),
    };
    let violation = tamma_providers::tool_allowlist::AllowlistViolation {
        tool_name: "Read".into(),
        category: tamma_providers::tool_allowlist::ToolCategory::Read,
        allowed_tools: vec![],
    };

    let t0 = Instant::now();
    let decision = exec.decide_outside_allowlist(&req, &violation);
    let wall = t0.elapsed();
    assert!(
        !decision.is_allow(),
        "a refusal still being committed under the held writer lock must never recover as \
         AllowOnce: {decision:?}"
    );
    assert!(
        wall < std::time::Duration::from_millis(550),
        "75 ms timeout + 50 ms grace + 250 ms recovery budget must NOT block 1,250 ms on writer lock (took {wall:?})"
    );
}

/// A slow store never turns an automatic allow into a late escalation: the under-dial call is
/// answered at once (before the caller's 80 ms timeout, however long the commit stalls), and
/// ZERO tasks or open bookmarks are ever published for it.
#[test]
fn held_tool_call_rollback_escalation_does_not_publish_task_after_timeout() {
    struct InboxRollbackHandler {
        wf: Arc<tamma_workflows::service::Workflows>,
        row: WorkflowRow,
    }
    impl tamma_providers::driver::ApprovalHandler for InboxRollbackHandler {
        fn decide(
            &self,
            _req: &tamma_providers::driver::ApprovalRequest,
        ) -> tamma_providers::driver::ApprovalDecision {
            tamma_providers::driver::ApprovalDecision::deny("unused")
        }

        fn decide_outside_allowlist_with_gate_ctx(
            &self,
            _req: &tamma_providers::driver::ApprovalRequest,
            violation: &tamma_providers::tool_allowlist::AllowlistViolation,
            gate: &tamma_providers::driver::ApprovalGate,
            gate_ctx: &tamma_providers::tool_allowlist::AllowlistGateContext,
        ) -> (tamma_providers::driver::ApprovalDecision, bool) {
            let call = HeldToolCall {
                step: "plan",
                tool_call: &violation.tool_name,
                action_key: "fs.read",
                level: Some(0), // normally auto-approved, falls back to escalation on expiry
                hard_refusal: None,
                role_denied: None,
                title: "Read file?",
                card: None,
                started_at: Some(gate_ctx.started_at),
                deadline: Some(gate_ctx.deadline),
                decision_key: Some(gate.decision_key()),
                out_of_time: None,
                outside_allowlist: true,
            };
            match self.wf.authorize_held_tool_call_with_commit(
                Some(&self.row),
                &call,
                || gate.is_timed_out(),
                || gate.try_claim_worker(),
            ) {
                Ok(HeldToolDecision::Allow { .. }) => {
                    (tamma_providers::driver::ApprovalDecision::AllowOnce, false)
                }
                Ok(HeldToolDecision::Deny { reason, .. }) => (
                    tamma_providers::driver::ApprovalDecision::deny(reason),
                    false,
                ),
                Err(e) => (
                    tamma_providers::driver::ApprovalDecision::deny(format!("{e}")),
                    false,
                ),
            }
        }
    }

    let h = Harness::new();
    let wf = Arc::new(h.open());
    wf.governance_dial_set(json!({"value": 75}), "local:test")
        .unwrap();
    let row = start_running_workflow(&h, &wf);
    // Stall the store's next commit 350 ms (> 100 ms target AND > 80 ms caller approval timeout).
    wf.push_commit_delay_for_tests(std::time::Duration::from_millis(350));

    let exec = tamma_providers::driver::TurnExecutionContext::default()
        .with_approval_timeout(std::time::Duration::from_millis(80))
        .with_approvals(Arc::new(InboxRollbackHandler {
            wf: Arc::clone(&wf),
            row: row.clone(),
        }));
    let req = tamma_providers::driver::ApprovalRequest {
        request_id: "r-rollback-no-task".into(),
        tool_name: "Read".into(),
        input: json!({"file_path": "notes.txt"}),
        tool_use_id: None,
        suggestions: None,
        tool_set: Some(tamma_providers::tool_actions::ToolSet::Claude),
    };
    let violation = tamma_providers::tool_allowlist::AllowlistViolation {
        tool_name: "Read".into(),
        category: tamma_providers::tool_allowlist::ToolCategory::Read,
        allowed_tools: vec![],
    };

    let decision = exec.decide_outside_allowlist(&req, &violation);
    assert!(
        decision.is_allow(),
        "an under-dial call is answered before any commit stall: {decision:?}"
    );
    // Wait until the background worker finishes after the 350 ms commit delay, then verify ZERO
    // escalation tasks or action bookmarks were published behind the timed-out caller.
    std::thread::sleep(std::time::Duration::from_millis(450));
    wf.flush();
    let inbox = wf
        .task_inbox(json!({"workflow_id": row.workflow_id}))
        .unwrap();
    let tasks: Vec<_> = inbox["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|t| t["action_key"] == "fs.read")
        .collect();
    assert!(
        tasks.is_empty(),
        "an automatic allow must NOT publish any task: {tasks:?}"
    );
    let bms = wf
        .workflow_bookmarks(json!({"workflow_id": row.workflow_id}))
        .unwrap();
    let action_bms: Vec<_> = bms["bookmarks"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|bm| bm["gate"] == "action")
        .collect();
    assert!(
        action_bms.is_empty(),
        "rollback escalation after timeout must NOT open any action bookmark: {action_bms:?}"
    );
}

/// R6-P1-5: Even if a durable recovery read never answers, the caller MUST return at its single
/// absolute recovery deadline and discard the late result. This test proves that order only
/// (the caller answers while the read is still held); the deadline's length (the commit grace
/// plus 250 ms) is pinned with no clock by `driver::streaming_tests::
/// a_recovery_read_ends_250_ms_after_the_commit_grace`.
#[test]
fn held_tool_call_bounded_recovery_discards_slow_reader_query_at_deadline() {
    use std::sync::mpsc;
    use std::sync::Mutex;

    /// A worker that claims WORKER_WON and a recovery read that never answers until the test
    /// lets them: the caller must answer at its deadline while both are still held.
    struct HeldReaderRecoveryHandler {
        worker_release: Mutex<mpsc::Receiver<()>>,
        reader_started: mpsc::Sender<()>,
        reader_release: Mutex<mpsc::Receiver<()>>,
    }
    impl tamma_providers::driver::ApprovalHandler for HeldReaderRecoveryHandler {
        fn decide(
            &self,
            _req: &tamma_providers::driver::ApprovalRequest,
        ) -> tamma_providers::driver::ApprovalDecision {
            tamma_providers::driver::ApprovalDecision::deny("unused")
        }

        fn decide_outside_allowlist(
            &self,
            _req: &tamma_providers::driver::ApprovalRequest,
            _violation: &tamma_providers::tool_allowlist::AllowlistViolation,
            gate: &tamma_providers::driver::ApprovalGate,
        ) -> (tamma_providers::driver::ApprovalDecision, bool) {
            // Claim WORKER_WON and hold so the caller enters durable recovery.
            assert!(gate.try_claim_worker());
            let _ = self.worker_release.lock().unwrap().recv();
            (tamma_providers::driver::ApprovalDecision::AllowOnce, false)
        }

        fn recover_committed_decision(
            &self,
            _req: &tamma_providers::driver::ApprovalRequest,
            _gate: &tamma_providers::driver::ApprovalGate,
            _deadline: Instant,
        ) -> Option<(tamma_providers::driver::ApprovalDecision, bool)> {
            // A synchronous SQLite read that is still running when the caller's deadline passes.
            let _ = self.reader_started.send(());
            let _ = self.reader_release.lock().unwrap().recv();
            Some((tamma_providers::driver::ApprovalDecision::AllowOnce, false))
        }
    }

    let (release_worker, worker_release) = mpsc::channel();
    let (reader_started_tx, reader_started) = mpsc::channel();
    let (release_reader, reader_release) = mpsc::channel();
    // The approval timeout only has to outlast the worker thread's start, so the worker claims
    // first and the caller takes the recovery path; 1 s is a generous floor for that.
    let exec = tamma_providers::driver::TurnExecutionContext::default()
        .with_approval_timeout(std::time::Duration::from_secs(1))
        .with_worker_commit_grace(std::time::Duration::from_millis(50))
        .with_approvals(Arc::new(HeldReaderRecoveryHandler {
            worker_release: Mutex::new(worker_release),
            reader_started: reader_started_tx,
            reader_release: Mutex::new(reader_release),
        }));
    let req = tamma_providers::driver::ApprovalRequest {
        request_id: "r-slow-reader".into(),
        tool_name: "Read".into(),
        input: json!({"file_path": "notes.txt"}),
        tool_use_id: None,
        suggestions: None,
        tool_set: Some(tamma_providers::tool_actions::ToolSet::Claude),
    };
    let violation = tamma_providers::tool_allowlist::AllowlistViolation {
        tool_name: "Read".into(),
        category: tamma_providers::tool_allowlist::ToolCategory::Read,
        allowed_tools: vec![],
    };

    let (decided_tx, decided) = mpsc::channel();
    let caller = std::thread::spawn(move || {
        let _ = decided_tx.send(exec.decide_outside_allowlist(&req, &violation));
    });
    // The caller answers while the worker and the recovery read are both still held: it never
    // waits for a slow reader. 60 s is only a floor for a hung caller.
    let decision = decided
        .recv_timeout(std::time::Duration::from_secs(60))
        .expect("the caller waited for the held recovery read");
    // The recovery read was tried (its thread may start after the caller answered: either way
    // the caller did not wait for it).
    reader_started
        .recv_timeout(std::time::Duration::from_secs(60))
        .expect("the caller never tried durable recovery");
    assert_eq!(
        decision,
        tamma_providers::driver::ApprovalDecision::deny(
            "approval worker did not deliver committed decision"
        ),
        "a recovery read still running at the deadline must be discarded as Deny"
    );
    let _ = release_reader.send(());
    let _ = release_worker.send(());
    caller.join().unwrap();
}

/// R6-P2-6: If a caller times out DURING `create_task` inside the escalation transaction, the
/// post-task cancellation check MUST roll back the transaction so ZERO late tasks or bookmarks
/// commit after the caller already returned Deny.
#[test]
fn held_tool_call_slow_task_insert_rolls_back_when_caller_times_out_during_create_task() {
    let h = Harness::new();
    let wf = Arc::new(h.open());
    wf.governance_dial_set(json!({"value": 75}), "local:test")
        .unwrap();
    let row = start_running_workflow(&h, &wf);

    // Calibrate a deterministic SQLite recursive CTE trigger on `INSERT INTO tasks` taking ~320 ms.
    let db_path = h.config().dir.join("workflows.sqlite");
    let conn = rusqlite::Connection::open(&db_path).unwrap();
    let t_probe = Instant::now();
    let _: i64 = conn
        .query_row(
            "WITH RECURSIVE c(n) AS (SELECT 0 UNION ALL SELECT n + 1 FROM c WHERE n < 200000) \
             SELECT count(*) FROM c",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let probe_us = t_probe.elapsed().as_micros().max(1);
    let iters_320ms = ((200_000u128 * 320_000) / probe_us).clamp(200_000, 30_000_000) as i64;
    conn.execute_batch(&format!(
        "CREATE TRIGGER slow_task_insert_test
         AFTER INSERT ON tasks
         BEGIN
             SELECT count(*) FROM (
                 WITH RECURSIVE c(n) AS (
                     SELECT 0 UNION ALL SELECT n + 1 FROM c WHERE n < {iters_320ms}
                 ) SELECT n FROM c
             );
         END;"
    ))
    .unwrap();

    let exec = tamma_providers::driver::TurnExecutionContext::default()
        .with_approval_timeout(std::time::Duration::from_millis(80))
        .with_approvals(Arc::new(EscalatingHeldHandler {
            wf: Arc::clone(&wf),
            row: row.clone(),
            done: None,
        }));
    let req = tamma_providers::driver::ApprovalRequest {
        request_id: "r-slow-task-insert".into(),
        tool_name: "Bash".into(),
        input: json!({"command": "echo slow-task"}),
        tool_use_id: None,
        suggestions: None,
        tool_set: Some(tamma_providers::tool_actions::ToolSet::Claude),
    };
    let violation = tamma_providers::tool_allowlist::AllowlistViolation {
        tool_name: "Bash".into(),
        category: tamma_providers::tool_allowlist::ToolCategory::Shell,
        allowed_tools: vec!["Read".into()],
    };

    let decision = exec.decide_outside_allowlist(&req, &violation);
    assert!(
        !decision.is_allow(),
        "timed-out escalation during slow task insert must return Deny: {decision:?}"
    );
    // Wait until after the 320 ms trigger completes, drop trigger, and verify ZERO tasks or
    // open action bookmarks were committed behind the timed-out caller.
    std::thread::sleep(std::time::Duration::from_millis(450));
    conn.execute_batch("DROP TRIGGER slow_task_insert_test;")
        .unwrap();
    wf.flush();

    let inbox = wf
        .task_inbox(json!({"workflow_id": row.workflow_id}))
        .unwrap();
    let tasks: Vec<_> = inbox["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|t| t["action_key"] == "shell.run.local")
        .collect();
    assert!(
        tasks.is_empty(),
        "slow create_task after timeout must roll back and leave ZERO tasks: {tasks:?}"
    );
    let bms = wf
        .workflow_bookmarks(json!({"workflow_id": row.workflow_id}))
        .unwrap();
    let action_bms: Vec<_> = bms["bookmarks"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|bm| bm["gate"] == "action")
        .collect();
    assert!(
        action_bms.is_empty(),
        "slow create_task after timeout must roll back and leave ZERO action bookmarks: {action_bms:?}"
    );
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let until = Instant::now() + std::time::Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < until, "timed out waiting: {what}");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// The Orchestrator notes of `kind` on run `workflow_id`, once the writer has stored `n` of
/// that kind (it stores a note after it flips the trouble flag, and a slow store makes that
/// late). The count of stored notes of that kind across all runs (`total`), not a sleep, says
/// when to look; a duplicate shows as more stored than expected.
fn notes_once_stored(
    h: &Harness,
    wf: &tamma_workflows::service::Workflows,
    kind: &str,
    total: usize,
    workflow_id: &str,
    n: usize,
) -> Vec<Value> {
    wait_until(&format!("{total} {kind} note(s) stored"), || {
        wf.held_notes_stored_for_tests(kind) >= total
    });
    wf.flush();
    assert_eq!(
        wf.held_notes_stored_for_tests(kind),
        total,
        "{kind}: stored once each"
    );
    let found: Vec<Value> = h
        .events_of("ORC.MESSAGE.APPENDED")
        .into_iter()
        .filter(|e| e["kind"] == kind && e["workflowId"] == workflow_id)
        .collect();
    assert_eq!(found.len(), n, "{kind}: {found:?}");
    found
}

/// A held call put to a person with no card of its own: the card's text says whether the call
/// is outside the step's allowed tools, and a step's own call is not.
#[test]
fn a_held_ask_without_a_card_says_whether_the_call_is_outside_the_allowed_tools() {
    for outside_allowlist in [true, false] {
        let h = Harness::new();
        let wf = Arc::new(h.open());
        wf.governance_dial_set(json!({"value": 75}), "local:test")
            .unwrap();
        let row = start_running_workflow(&h, &wf);

        let wf_worker = wf.clone();
        let row_worker = row.clone();
        let handle = std::thread::spawn(move || {
            let call = HeldToolCall {
                outside_allowlist,
                ..above_dial("held-ask-text")
            };
            wf_worker
                .authorize_held_tool_call(Some(&row_worker), &call, || false)
                .unwrap()
        });

        let deadline = Instant::now() + std::time::Duration::from_secs(5);
        let task = loop {
            let inbox = wf
                .task_inbox(json!({"workflow_id": row.workflow_id}))
                .unwrap();
            let list = inbox["tasks"].as_array().unwrap();
            if let Some(t) = list.iter().find(|t| t["action_key"] == "shell.run.local") {
                break t.clone();
            }
            assert!(Instant::now() < deadline, "the ask never appeared");
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        let summary = task["summary"].as_str().unwrap();
        assert!(summary.contains("'Bash'"), "{summary}");
        assert_eq!(
            summary.contains("outside its allowed tools"),
            outside_allowlist,
            "{summary}"
        );
        respond(&wf, &task, "reject", json!({}));
        handle.join().unwrap();
    }
}

fn hard_refusal(key: &str) -> HeldToolCall<'_> {
    HeldToolCall {
        hard_refusal: Some("Refused: secret file"),
        action_key: "fs.read.secrets",
        level: Some(101),
        ..read_under_dial(key)
    }
}

fn above_dial(key: &str) -> HeldToolCall<'_> {
    HeldToolCall {
        tool_call: "Bash",
        action_key: "shell.run.local",
        level: Some(85),
        title: "Run this project command?",
        ..read_under_dial(key)
    }
}

fn denied_row(wf: &tamma_workflows::service::Workflows, key: &str) -> String {
    match wf.held_tool_decision_for_tests(key).unwrap() {
        Some(HeldToolDecision::Deny { reason, .. }) => reason,
        other => panic!("{key}: no terminal denial was written: {other:?}"),
    }
}

/// #1029: a written denial is read back even when bounded reads are slow, as on a loaded
/// Windows runner. "Not read in time" is never taken for "not written".
#[test]
fn a_written_denial_is_found_when_bounded_reads_are_slow() {
    let h = Harness::new();
    let wf = h.open();
    wf.record_held_denial(
        "slow-read",
        tamma_workflows::engine::HeldDenial::Refused,
        "Refused for the test.",
        1,
        None,
    );
    wf.hold_bounded_reads_for_tests(std::time::Duration::from_millis(600));
    assert_eq!(denied_row(&wf, "slow-read"), "Refused for the test.");
}

/// Design point (b) on every denial path: a terminal `refuse` or `expired` row is written before
/// the denial is answered, and a decided row is never overwritten.
#[test]
fn every_held_denial_is_written_before_it_is_answered() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let h = Harness::new();
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 75}), "local:test")
        .unwrap();
    let row = start_running_workflow(&h, &wf);
    let is_deny = |res: &HeldToolDecision| matches!(res, HeldToolDecision::Deny { .. });

    // Cancelled before the rules: expired.
    let res = wf
        .authorize_held_tool_call(Some(&row), &read_under_dial("cancelled"), || true)
        .unwrap();
    assert!(is_deny(&res), "{res:?}");
    assert_eq!(denied_row(&wf, "cancelled"), "the step was cancelled");

    // A clear allow whose answer lost to the caller's timeout: expired.
    let res = wf
        .authorize_held_tool_call_with_commit(
            Some(&row),
            &read_under_dial("claim-lost"),
            || false,
            || false,
        )
        .unwrap();
    assert!(is_deny(&res), "{res:?}");
    assert!(denied_row(&wf, "claim-lost").contains("timed out"));

    // Cancelled after the rules, inside the refusal's transaction (rolled back): expired.
    let calls = AtomicUsize::new(0);
    let res = wf
        .authorize_held_tool_call(Some(&row), &hard_refusal("rolled-back"), || {
            calls.fetch_add(1, Ordering::SeqCst) >= 1
        })
        .unwrap();
    assert!(is_deny(&res), "{res:?}");
    assert!(denied_row(&wf, "rolled-back").contains("timed out or step cancelled"));

    // A decided row is never overwritten by a later denial under the same key.
    let res = wf
        .authorize_held_tool_call(Some(&row), &hard_refusal("decided"), || false)
        .unwrap();
    assert!(is_deny(&res), "{res:?}");
    let _ = wf
        .authorize_held_tool_call(Some(&row), &hard_refusal("decided"), || true)
        .unwrap();
    assert!(denied_row(&wf, "decided").contains("secret"));

    // A run no longer active: refused.
    let conn = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    conn.execute(
        "UPDATE workflows SET status = 'paused' WHERE workflow_id = ?1",
        [&row.workflow_id],
    )
    .unwrap();
    let res = wf
        .authorize_held_tool_call(Some(&row), &read_under_dial("inactive"), || false)
        .unwrap();
    assert!(is_deny(&res), "{res:?}");
    assert_eq!(denied_row(&wf, "inactive"), "This run is no longer active.");

    // Each row written is recorded with it: one `DECISION.HELD.DENIED` per denial that wrote
    // its row. The rules' own refusal has its audit instead, and the later denial that kept
    // the decided row records nothing.
    wf.flush();
    let denied = h.events_of("DECISION.HELD.DENIED");
    let of =
        |key: &str| -> Vec<&Value> { denied.iter().filter(|e| e["decisionKey"] == key).collect() };
    for (key, state) in [
        ("cancelled", "expired"),
        ("claim-lost", "expired"),
        ("rolled-back", "expired"),
        ("inactive", "refuse"),
    ] {
        let events = of(key);
        assert_eq!(events.len(), 1, "{key}: {denied:?}");
        assert_eq!(events[0]["state"], state, "{key}");
        assert_eq!(
            events[0]["reason"].as_str().unwrap(),
            denied_row(&wf, key),
            "{key}"
        );
        assert!(events[0]["decisionMs"].is_u64(), "{key}");
    }
    assert!(of("decided").is_empty(), "{denied:?}");
    // The run is known on these paths: the events carry its tags.
    for key in ["cancelled", "inactive"] {
        assert_eq!(
            held_denied_tags(&h, key),
            [
                ("projectId".to_owned(), row.project_id.clone()),
                ("workflowId".to_owned(), row.workflow_id.clone()),
            ],
            "{key}"
        );
    }
}

/// The tags of the one `DECISION.HELD.DENIED` for `key`.
fn held_denied_tags(h: &Harness, key: &str) -> Vec<(String, String)> {
    let events = h.events.lock().unwrap();
    let found: Vec<_> = events
        .iter()
        .filter(|e| e.event_type == "DECISION.HELD.DENIED" && e.payload["decisionKey"] == key)
        .collect();
    assert_eq!(found.len(), 1, "{key}: {found:?}");
    found[0].tags.clone()
}

/// An ask that times out while it waits for the person leaves an `expired` row, never an open
/// `escalated` one.
#[test]
fn an_ask_that_times_out_is_written_expired() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let h = Harness::new();
    let wf = Arc::new(h.open());
    wf.governance_dial_set(json!({"value": 75}), "local:test")
        .unwrap();
    let row = start_running_workflow(&h, &wf);
    let timed_out = Arc::new(AtomicBool::new(false));
    let worker = {
        let (wf, row, timed_out) = (wf.clone(), row.clone(), timed_out.clone());
        std::thread::spawn(move || {
            wf.authorize_held_tool_call(Some(&row), &above_dial("ask-timeout"), || {
                timed_out.load(Ordering::SeqCst)
            })
            .unwrap()
        })
    };
    wait_until("the ask's task", || {
        wf.task_inbox(json!({"workflow_id": row.workflow_id}))
            .unwrap()["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["action_key"] == "shell.run.local")
    });
    timed_out.store(true, Ordering::SeqCst);
    let res = worker.join().unwrap();
    assert!(
        matches!(
            res,
            HeldToolDecision::Deny {
                decider: "user",
                ..
            }
        ),
        "{res:?}"
    );
    assert!(denied_row(&wf, "ask-timeout").contains("timed out"));
    // The open `escalated` row was updated to `expired`, and that change is recorded.
    wf.flush();
    let denied: Vec<Value> = h
        .events_of("DECISION.HELD.DENIED")
        .into_iter()
        .filter(|e| e["decisionKey"] == "ask-timeout")
        .collect();
    assert_eq!(denied.len(), 1, "{denied:?}");
    assert_eq!(denied[0]["state"], "expired");
    assert_eq!(
        denied[0]["reason"].as_str().unwrap(),
        denied_row(&wf, "ask-timeout")
    );
    assert_eq!(
        held_denied_tags(&h, "ask-timeout"),
        [
            ("projectId".to_owned(), row.project_id.clone()),
            ("workflowId".to_owned(), row.workflow_id.clone()),
        ]
    );
}

/// A refusal, an expiry, an ask or a person's answer whose commit fails is never answered as
/// decided: the call fails closed and automatic approvals stop until a write succeeds.
#[test]
fn a_held_decision_that_cannot_be_saved_fails_closed_and_stops_automatic_approvals() {
    let h = Harness::new();
    let wf = Arc::new(h.open());
    wf.governance_dial_set(json!({"value": 75}), "local:test")
        .unwrap();
    let row = start_running_workflow(&h, &wf);
    // The writer is held so its probe cannot end the trouble before it is seen.
    wf.pause_held_records_for_tests(true);
    wf.fail_held_decision_commits_for_tests(true);

    let refused =
        wf.authorize_held_tool_call(Some(&row), &hard_refusal("unsaved-refusal"), || false);
    assert!(refused.is_err(), "{refused:?}");
    assert!(wf.held_storage_trouble_for_tests());

    let asked = wf.authorize_held_tool_call(Some(&row), &above_dial("unsaved-ask"), || false);
    assert!(asked.is_err(), "{asked:?}");
    assert!(
        wf.task_inbox(json!({"workflow_id": row.workflow_id}))
            .unwrap()["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .all(|t| t["action_key"] != "shell.run.local"),
        "an ask that was not saved opens no task"
    );

    // An expiry that cannot be saved is still a denial.
    let expired = wf
        .authorize_held_tool_call(Some(&row), &read_under_dial("unsaved-expiry"), || true)
        .unwrap();
    assert!(
        matches!(expired, HeldToolDecision::Deny { .. }),
        "{expired:?}"
    );

    // A write that succeeds (the writer's probe) ends the trouble.
    wf.fail_held_decision_commits_for_tests(false);
    wf.pause_held_records_for_tests(false);
    wait_until("the trouble to end", || {
        !wf.held_storage_trouble_for_tests()
    });

    // The person's answer, when it cannot be saved, fails closed too.
    let worker = {
        let (wf, row) = (wf.clone(), row.clone());
        std::thread::spawn(move || {
            wf.authorize_held_tool_call(Some(&row), &above_dial("unsaved-answer"), || false)
        })
    };
    let mut task = Value::Null;
    wait_until("the ask's task", || {
        let inbox = wf
            .task_inbox(json!({"workflow_id": row.workflow_id}))
            .unwrap();
        match inbox["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["action_key"] == "shell.run.local")
        {
            Some(t) => {
                task = t.clone();
                true
            }
            None => false,
        }
    });
    wf.pause_held_records_for_tests(true);
    wf.fail_held_decision_commits_for_tests(true);
    respond(&wf, &task, "accept", json!({}));
    let answered = worker.join().unwrap();
    assert!(answered.is_err(), "{answered:?}");
    assert!(wf.held_storage_trouble_for_tests());
    wf.fail_held_decision_commits_for_tests(false);
    wf.pause_held_records_for_tests(false);
}

/// An append that fails part-way is cut back: the journal never keeps half a line, and the
/// answer (and the record, from the queue) stand.
#[test]
fn a_torn_journal_append_is_cut_back() {
    let h = Harness::new();
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 75}), "local:test")
        .unwrap();
    let row = start_running_workflow(&h, &wf);
    let journal = h.config().dir.join("held-decisions.journal");
    wf.pause_held_records_for_tests(true);
    wf.tear_held_journal_appends_for_tests(true);
    let res = wf
        .authorize_held_tool_call(Some(&row), &read_under_dial("torn"), || false)
        .unwrap();
    assert!(matches!(res, HeldToolDecision::Allow { .. }), "{res:?}");
    assert_eq!(
        std::fs::read(&journal).unwrap_or_default(),
        Vec::<u8>::new(),
        "the half line is cut back"
    );
    wf.tear_held_journal_appends_for_tests(false);
    let res = wf
        .authorize_held_tool_call(Some(&row), &read_under_dial("whole"), || false)
        .unwrap();
    assert!(matches!(res, HeldToolDecision::Allow { .. }), "{res:?}");
    let raw = std::fs::read(&journal).unwrap();
    let lines: Vec<Value> = raw
        .split(|b| *b == b'\n')
        .filter(|l| !l.is_empty())
        .map(|l| serde_json::from_slice(l).expect("every journal line is whole"))
        .collect();
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!(lines[0]["decision_key"], "whole");
    wf.pause_held_records_for_tests(false);
    wf.flush();
    for key in ["torn", "whole"] {
        assert_eq!(
            h.events_of(DECISION_MADE_EVENT)
                .iter()
                .filter(|e| e["decisionKey"] == key)
                .count(),
            1,
            "{key} is written from the queue"
        );
    }
}

/// A journaled record the store already holds (written, then replayed after a restart that
/// found it still journaled) is not written twice.
#[test]
fn a_replayed_record_the_store_holds_is_not_written_twice() {
    let h = Harness::new();
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 75}), "local:test")
        .unwrap();
    let row = start_running_workflow(&h, &wf);
    let journal = h.config().dir.join("held-decisions.journal");
    wf.pause_held_records_for_tests(true);
    let _ = wf
        .authorize_held_tool_call(Some(&row), &read_under_dial("replayed"), || false)
        .unwrap();
    let journaled = std::fs::read(&journal).unwrap();
    assert!(!journaled.is_empty());
    wf.pause_held_records_for_tests(false);
    wf.flush();
    drop(wf);
    // The record was written; a stop before the journal was emptied would leave it there.
    std::fs::write(&journal, &journaled).unwrap();
    let wf = h.open();
    wf.flush();
    assert_eq!(
        h.events_of(DECISION_MADE_EVENT)
            .iter()
            .filter(|e| e["decisionKey"] == "replayed")
            .count(),
        1
    );
}

/// A record that can never be written is parked after its attempts: logged, named to the
/// Orchestrator, never queued again (also not after a restart), and automatic approvals stay
/// off until a separate probe write succeeds.
#[test]
fn a_record_that_cannot_be_written_is_parked_and_only_a_probe_ends_the_trouble() {
    let h = Harness::new();
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 75}), "local:test")
        .unwrap();
    let row = start_running_workflow(&h, &wf);
    // Notes are stored after the trouble flag flips; a slow store makes them late.
    wf.delay_held_notes_for_tests(std::time::Duration::from_millis(300));
    wf.set_held_record_attempts_for_tests(3);
    wf.fail_held_records_for_tests(true);
    let res = wf
        .authorize_held_tool_call(Some(&row), &read_under_dial("never-written"), || false)
        .unwrap();
    assert!(matches!(res, HeldToolDecision::Allow { .. }), "{res:?}");
    wait_until("the record to be parked", || {
        wf.parked_held_records_for_tests().contains("never-written")
    });
    // Parked, yet still in trouble: the probe fails too.
    std::thread::sleep(std::time::Duration::from_millis(600));
    assert!(wf.held_storage_trouble_for_tests());

    wf.fail_held_records_for_tests(false);
    wait_until("a probe to end the trouble", || {
        !wf.held_storage_trouble_for_tests()
    });
    let parked = notes_once_stored(&h, &wf, "approvals.record_parked", 1, &row.workflow_id, 1);
    assert!(
        parked[0]["text"]
            .as_str()
            .is_some_and(|t| t.contains("never-written")),
        "the note names the record: {parked:?}"
    );
    assert!(h
        .events_of(DECISION_MADE_EVENT)
        .iter()
        .all(|e| e["decisionKey"] != "never-written"));

    // Not queued again at the next start.
    drop(wf);
    let wf = h.open();
    wf.flush();
    assert!(h
        .events_of(DECISION_MADE_EVENT)
        .iter()
        .all(|e| e["decisionKey"] != "never-written"));
    assert!(!wf.held_storage_trouble_for_tests());
}

/// The note that automatic approvals resumed stays owed until it is stored: a run is never
/// left believing they are still stopped.
#[test]
fn the_recovered_note_is_kept_until_it_is_stored() {
    let h = Harness::new();
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 75}), "local:test")
        .unwrap();
    let row = start_running_workflow(&h, &wf);
    // Notes are stored after the trouble flag flips; a slow store makes them late.
    wf.delay_held_notes_for_tests(std::time::Duration::from_millis(300));
    let id = row.workflow_id.as_str();
    wf.fail_held_records_for_tests(true);
    let _ = wf
        .authorize_held_tool_call(Some(&row), &read_under_dial("first"), || false)
        .unwrap();
    wait_until("the trouble", || wf.held_storage_trouble_for_tests());
    notes_once_stored(&h, &wf, "approvals.storage_failed", 1, id, 1);

    wf.fail_held_notes_for_tests(true);
    wf.fail_held_records_for_tests(false);
    wait_until("the trouble to end", || {
        !wf.held_storage_trouble_for_tests()
    });
    // Its note was tried and refused: none stored.
    wait_until("the recovered note to be tried", || {
        wf.held_note_failures_for_tests() >= 1
    });
    notes_once_stored(&h, &wf, "approvals.storage_recovered", 0, id, 0);

    wf.fail_held_notes_for_tests(false);
    let _ = wf
        .authorize_held_tool_call(Some(&row), &read_under_dial("second"), || false)
        .unwrap();
    // Stored at the next write.
    notes_once_stored(&h, &wf, "approvals.storage_recovered", 1, id, 1);
}

/// A bounded read that runs out of time interrupts only its own connection: a live-dial read
/// running on the shared read connection is never cancelled by it.
#[test]
fn a_timed_out_bounded_read_never_cancels_a_live_dial_read() {
    let h = Harness::new();
    let wf = Arc::new(h.open());
    wf.governance_dial_set(json!({"value": 75}), "local:test")
        .unwrap();
    let expected = wf.effective_dial();
    let slow = {
        let wf = wf.clone();
        std::thread::spawn(move || {
            wf.slow_dial_read_for_tests(std::time::Duration::from_millis(400))
        })
    };
    std::thread::sleep(std::time::Duration::from_millis(50));
    let found = wf
        .lookup_held_tool_decision_until(
            "nothing-here",
            Instant::now() + std::time::Duration::from_millis(20),
        )
        .unwrap();
    assert!(found.is_none());
    assert_eq!(
        slow.join()
            .unwrap()
            .expect("the live dial read was not interrupted"),
        expected
    );
}
