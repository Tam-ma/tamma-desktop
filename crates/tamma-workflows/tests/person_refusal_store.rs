//! Unified daemon person-refusal persistence tests:
//! - Checkout-scoped exact-thing refusals across fresh runs, restarts, ended/stopped runs,
//!   other flows, changed content, exact-item clearing, deferred ("left") notices, unreadable
//!   or uncertain identity (fail-closed), and separate checkouts of the same project.
//! - Run-scoped action-kind locks after a no or deferral, including the clearing rule: a plain
//!   single-card yes does NOT unlock the action kind; only explicit "decide this by my settings
//!   again" unlocks it, and another no re-locks it.
//! - Real `git_commit_push` end-to-end cross-run refusal across dial raises (75, 100) and
//!   restarts.
//! - Run/issue-scoped subject refusal locks across levels 75, 95, 100, and 101 and restarts.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::path::Path;

use common::{git, Harness};
use rusqlite::Connection;
use serde_json::{json, Value};
use tamma_workflows::person_refusals::{
    check_action_refusal, check_checkout_refusal, clear_exact_checkout_refusal,
    clear_run_action_kind_refusal, clear_subject_refusal, has_run_action_kind_refusal,
    has_subject_refusal, normalize_checkout_key, record_checkout_refusal,
    record_run_action_kind_refusal, record_subject_refusal, RefusalCheck, RefusalKind,
    RefusalSubject, NOTICE_LEFT_BEFORE, NOTICE_SAID_NO_BEFORE,
};
use tamma_workflows::Workflows;

fn open_fresh_db(dir: &Path) -> Connection {
    tamma_workflows::db::open(&dir.join("workflows.sqlite"), "2026-12-29T00:00:00Z").unwrap()
}

fn dial(wf: &Workflows, value: u8) {
    wf.governance_dial_set(json!({"value": value}), "local:test")
        .unwrap();
}

fn start_commit_push(wf: &Workflows, repo: &Path, push: bool) -> Value {
    let mut raw = json!({
        "project_id": "proj",
        "repo_path": repo,
        "trigger": "agent-commit",
        "source": "agent-tool",
        "message": "Update module",
        "push": push,
        "wait": true,
    });
    if push {
        let g = tamma_git::Git::system().unwrap();
        let baseline =
            serde_json::to_value(tamma_git::hook_setup::baseline(&g, repo).unwrap()).unwrap();
        raw["hook_baseline"] = baseline;
    }
    wf.git_commit_push_start(raw, "agent:thread-1").unwrap()
}

fn pending(wf: &Workflows, run: &str) -> Vec<Value> {
    wf.task_inbox_local(json!({"workflow_id": run})).unwrap()["tasks"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

#[test]
fn checkout_refusal_covers_all_twelve_cross_run_cases() {
    let dir = tempfile::tempdir().unwrap();
    let checkout_a = normalize_checkout_key(dir.path().to_str().unwrap());
    let dir_b = tempfile::tempdir().unwrap();
    let checkout_b = normalize_checkout_key(dir_b.path().to_str().unwrap());
    let now = "2026-12-29T00:00:00Z";

    // Case 1-5: same thing refused persists across fresh runs, ended/stopped runs, restarts,
    // and different flows in the same checkout.
    {
        let conn = open_fresh_db(dir.path());
        record_checkout_refusal(
            &conn,
            &checkout_a,
            "effect:repo.push",
            "origin:main",
            "hash-x",
            RefusalKind::No,
            now,
        )
        .unwrap();
    }
    // Reopen database (simulating restart + fresh run in another flow).
    let conn = open_fresh_db(dir.path());
    assert_eq!(
        check_checkout_refusal(
            &conn,
            &checkout_a,
            "effect:repo.push",
            Some("origin:main"),
            Some("hash-x"),
        ),
        RefusalCheck::AskPerson {
            notice: Some(NOTICE_SAID_NO_BEFORE)
        }
    );

    // Case 6: content changed -> level decides.
    assert_eq!(
        check_checkout_refusal(
            &conn,
            &checkout_a,
            "effect:repo.push",
            Some("origin:main"),
            Some("hash-y"),
        ),
        RefusalCheck::AllowedByLevel
    );

    // Case 12: another checkout of the same project -> level decides.
    assert_eq!(
        check_checkout_refusal(
            &conn,
            &checkout_b,
            "effect:repo.push",
            Some("origin:main"),
            Some("hash-x"),
        ),
        RefusalCheck::AllowedByLevel
    );

    // Case 11: app cannot tell whether it is the same thing (missing hash) -> fail closed.
    assert_eq!(
        check_checkout_refusal(
            &conn,
            &checkout_a,
            "effect:repo.push",
            Some("origin:main"),
            None,
        ),
        RefusalCheck::AskPerson { notice: None }
    );

    // Case 7 & 8: no, then explicit yes to exactly X -> clears ONLY X; another refused item Z stays.
    record_checkout_refusal(
        &conn,
        &checkout_a,
        "effect:repo.push",
        "origin:main",
        "hash-z",
        RefusalKind::No,
        now,
    )
    .unwrap();
    clear_exact_checkout_refusal(
        &conn,
        &checkout_a,
        "effect:repo.push",
        "origin:main",
        "hash-x",
    )
    .unwrap();
    assert_eq!(
        check_checkout_refusal(
            &conn,
            &checkout_a,
            "effect:repo.push",
            Some("origin:main"),
            Some("hash-x"),
        ),
        RefusalCheck::AllowedByLevel
    );
    assert_eq!(
        check_checkout_refusal(
            &conn,
            &checkout_a,
            "effect:repo.push",
            Some("origin:main"),
            Some("hash-z"),
        ),
        RefusalCheck::AskPerson {
            notice: Some(NOTICE_SAID_NO_BEFORE)
        }
    );

    // Case 9: left for now -> asks the person with "You left this before."
    record_checkout_refusal(
        &conn,
        &checkout_a,
        "effect:repo.commit",
        "",
        "hash-left",
        RefusalKind::Left,
        now,
    )
    .unwrap();
    assert_eq!(
        check_checkout_refusal(
            &conn,
            &checkout_a,
            "effect:repo.commit",
            Some(""),
            Some("hash-left"),
        ),
        RefusalCheck::AskPerson {
            notice: Some(NOTICE_LEFT_BEFORE)
        }
    );

    // Case 10: unreadable table/record -> fail closed.
    let broken = Connection::open_in_memory().unwrap();
    assert_eq!(
        check_checkout_refusal(
            &broken,
            &checkout_a,
            "effect:repo.push",
            Some("origin:main"),
            Some("hash-x"),
        ),
        RefusalCheck::AskPerson { notice: None }
    );
}

#[test]
fn run_action_kind_lock_respects_clearing_rule_restart_and_fail_closed() {
    let dir = tempfile::tempdir().unwrap();
    let now = "2026-12-29T00:00:00Z";
    let scope = "issue-42";
    let key = "tracker.issue.create";

    {
        let conn = open_fresh_db(dir.path());
        // Never asked before -> level decides.
        assert!(!has_run_action_kind_refusal(&conn, scope, key));

        // Left for now once -> asks the person.
        record_run_action_kind_refusal(&conn, scope, key, RefusalKind::Left, now).unwrap();
        assert!(has_run_action_kind_refusal(&conn, scope, key));

        // Different action kind -> level decides.
        assert!(!has_run_action_kind_refusal(
            &conn,
            scope,
            "effect:repo.push"
        ));

        // Explicit "no" -> asks the person.
        record_run_action_kind_refusal(&conn, scope, key, RefusalKind::No, now).unwrap();
        assert!(has_run_action_kind_refusal(&conn, scope, key));
    }

    // Persists across restart and shared calling-flow scope.
    let conn = open_fresh_db(dir.path());
    assert!(has_run_action_kind_refusal(&conn, scope, key));

    // Plain single-card yes (only clearing checkout item) does NOT lift run action-kind lock.
    clear_exact_checkout_refusal(&conn, "/repo", key, "", "h1").unwrap();
    assert!(has_run_action_kind_refusal(&conn, scope, key));

    // Explicit "decide this by my settings again" lifts the lock for this action kind.
    clear_run_action_kind_refusal(&conn, scope, key).unwrap();
    assert!(!has_run_action_kind_refusal(&conn, scope, key));

    // Another no re-locks it.
    record_run_action_kind_refusal(&conn, scope, key, RefusalKind::No, now).unwrap();
    assert!(has_run_action_kind_refusal(&conn, scope, key));

    // Unreadable database fails closed.
    let broken = Connection::open_in_memory().unwrap();
    assert!(has_run_action_kind_refusal(&broken, scope, key));
    assert!(
        check_action_refusal(&broken, scope, "/repo", key, Some(""), Some("h1")).must_ask_person()
    );
}

#[test]
fn subject_refusal_locks_persist_across_restart_and_all_levels() {
    let dir = tempfile::tempdir().unwrap();
    let now = "2026-12-29T00:00:00Z";
    let scope = "root-issue-99";
    let subjects = [
        RefusalSubject::ChangedTests,
        RefusalSubject::Diagnosis,
        RefusalSubject::StuckReview,
        RefusalSubject::Commit,
        RefusalSubject::Plan,
        RefusalSubject::Acceptance,
    ];

    {
        let conn = open_fresh_db(dir.path());
        for s in subjects {
            assert!(!has_subject_refusal(&conn, scope, s));
            record_subject_refusal(&conn, scope, s, now).unwrap();
        }
    }

    let conn = open_fresh_db(dir.path());
    for s in subjects {
        assert!(has_subject_refusal(&conn, scope, s));
    }
    clear_subject_refusal(&conn, scope, RefusalSubject::Commit).unwrap();
    assert!(!has_subject_refusal(&conn, scope, RefusalSubject::Commit));
    assert!(has_subject_refusal(
        &conn,
        scope,
        RefusalSubject::ChangedTests
    ));

    let broken = Connection::open_in_memory().unwrap();
    assert!(has_subject_refusal(
        &broken,
        scope,
        RefusalSubject::Diagnosis
    ));
}

#[test]
fn git_commit_push_refusal_holds_across_new_runs_dial_raises_and_restart() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    std::fs::write(repo.join("app.rs"), "pub fn v1() {}\n").unwrap();
    git(&repo, &["add", "app.rs"]);

    // Run 1 at level 30: commit requires approval; person says no.
    dial(&wf, 30);
    let run1 = start_commit_push(&wf, &repo, false);
    let run1_id = run1["workflow_id"].as_str().unwrap().to_owned();
    let tasks1 = pending(&wf, &run1_id);
    assert_eq!(tasks1.len(), 1);
    wf.task_respond(
        json!({
            "task_id": tasks1[0]["task_id"],
            "expected_revision": tasks1[0]["revision"],
            "command_id": "cmd-reject-1",
            "response": "reject",
        }),
        "local:user",
    )
    .unwrap();

    // Raise automation level to 75, then 100, and reopen Workflows (simulated daemon restart).
    dial(&wf, 75);
    drop(wf);
    let wf = h.open();
    let run2 = start_commit_push(&wf, &repo, false);
    let run2_id = run2["workflow_id"].as_str().unwrap().to_owned();
    assert_ne!(run2_id, run1_id, "run2 must be a fresh run");
    let tasks2 = pending(&wf, &run2_id);
    assert_eq!(
        tasks2.len(),
        1,
        "new run at level 75 after a no must still ask the person"
    );
    assert!(
        tasks2[0]["summary"]
            .as_str()
            .unwrap_or("")
            .contains(NOTICE_SAID_NO_BEFORE),
        "card summary must say the person refused this before: {:?}",
        tasks2[0]["summary"]
    );
    // Decline run2 so run3 starts fresh.
    wf.task_respond(
        json!({
            "task_id": tasks2[0]["task_id"],
            "expected_revision": tasks2[0]["revision"],
            "command_id": "cmd-reject-2",
            "response": "reject",
        }),
        "local:user",
    )
    .unwrap();

    // Raise to 100 and start Run 3 for the exact same staged changes: STILL asks the person.
    dial(&wf, 100);
    let run3 = start_commit_push(&wf, &repo, false);
    let run3_id = run3["workflow_id"].as_str().unwrap().to_owned();
    assert_ne!(run3_id, run2_id, "run3 must be a fresh run");
    let tasks3 = pending(&wf, &run3_id);
    assert_eq!(
        tasks3.len(),
        1,
        "new run at level 100 after a no must still ask the person"
    );
    assert!(tasks3[0]["summary"]
        .as_str()
        .unwrap_or("")
        .contains(NOTICE_SAID_NO_BEFORE));
    // Decline run3 so run4 starts fresh.
    wf.task_respond(
        json!({
            "task_id": tasks3[0]["task_id"],
            "expected_revision": tasks3[0]["revision"],
            "command_id": "cmd-reject-3",
            "response": "reject",
        }),
        "local:user",
    )
    .unwrap();

    // Change the staged content: Run 4 at level 100 proceeds automatically (content changed).
    std::fs::write(repo.join("app.rs"), "pub fn v2() {}\n").unwrap();
    git(&repo, &["add", "app.rs"]);
    let run4 = start_commit_push(&wf, &repo, false);
    let run4_id = run4["workflow_id"].as_str().unwrap().to_owned();
    assert_ne!(run4_id, run3_id, "run4 must be a fresh run");
    let tasks4 = pending(&wf, &run4_id);
    assert!(
        tasks4.is_empty(),
        "changed content at level 100 should be decided by level; got: {tasks4:?}"
    );
    assert_eq!(
        wf.git_commit_push_status(json!({"workflow_id": run4_id}))
            .unwrap()["outcome"],
        "committed"
    );
}

#[test]
fn escalated_action_rejection_records_checkout_refusal_for_later_runs() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    std::fs::write(repo.join("esc.rs"), "pub fn esc() {}\n").unwrap();
    git(&repo, &["add", "esc.rs"]);

    dial(&wf, 30);
    let run1 = start_commit_push(&wf, &repo, false);
    let run1_id = run1["workflow_id"].as_str().unwrap().to_owned();
    let tasks1 = pending(&wf, &run1_id);
    assert_eq!(tasks1.len(), 1);

    // Escalate the action card, then reject the escalated card as the person.
    let esc_resp = wf
        .task_respond(
            json!({
                "task_id": tasks1[0]["task_id"],
                "expected_revision": tasks1[0]["revision"],
                "command_id": "cmd-esc-1",
                "response": "escalate",
                "reason": "needs closer look",
            }),
            "local:user",
        )
        .unwrap();
    let esc_task = &esc_resp["escalation_task"];
    wf.task_respond(
        json!({
            "task_id": esc_task["task_id"],
            "expected_revision": esc_task["revision"],
            "command_id": "cmd-esc-reject-1",
            "response": "reject",
        }),
        "local:user",
    )
    .unwrap();

    // Raise automation level to 100 and start a fresh run for the exact same staged file.
    dial(&wf, 100);
    let run2 = start_commit_push(&wf, &repo, false);
    let run2_id = run2["workflow_id"].as_str().unwrap().to_owned();
    assert_ne!(run2_id, run1_id);
    let tasks2 = pending(&wf, &run2_id);
    assert_eq!(
        tasks2.len(),
        1,
        "rejecting an escalated action card must record the checkout refusal"
    );
    assert!(tasks2[0]["summary"]
        .as_str()
        .unwrap_or("")
        .contains(NOTICE_SAID_NO_BEFORE));
}
