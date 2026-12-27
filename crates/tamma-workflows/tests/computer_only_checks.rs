//! Regression tests for computer-only approval gates (`authorize_cloud_action_computer_only`),
//! used for unconfined Windows project checks (and any action that must never be auto-approved
//! by automation level, rules, Orchestrator, or a paired phone).
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

use common::Harness;
use serde_json::json;
use tamma_workflows::engine::CardSummary;
use tamma_workflows::{null_sink, Workflows};

#[test]
fn computer_only_gate_asks_at_dial_100_rejects_phone_and_orc_and_accepts_computer() {
    let (h, repo) = Harness::new().with_git();
    let wf = Arc::new(Workflows::open(h.config(), null_sink()).unwrap());
    h.seed_finished_tutorial();
    wf.governance_dial_set(json!({"value": 100, "surface": "settings"}), "local:test")
        .unwrap();

    let started = wf
        .workflow_start(
            json!({
                "definition_id": "adl.plan",
                "project_id": "proj",
                "title": "Run checks",
                "repo_path": repo.to_string_lossy(),
                "brief": "Verify Windows computer-only check gate.",
                "wait": false
            }),
            "local:test",
        )
        .unwrap();
    let wid = started["workflow_id"].as_str().unwrap().to_owned();
    let row = wf.workflow_row(&wid).unwrap();

    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_bg = cancel.clone();
    let wf_bg = wf.clone();
    let wid_bg = wid.clone();
    let responder = std::thread::spawn(move || {
        struct CancelOnDrop(Arc<AtomicBool>);
        impl Drop for CancelOnDrop {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }
        let _guard = CancelOnDrop(cancel_bg);
        for _ in 0..200 {
            let inbox = wf_bg
                .task_inbox(json!({"workflow_id": wid_bg, "state": "pending"}))
                .unwrap();
            if let Some(t) = inbox["tasks"].as_array().and_then(|a| a.first()) {
                let tid = t["task_id"].as_str().unwrap();
                let rev = t["revision"].as_i64().unwrap();

                // 1. Paired phone cannot approve -> APPROVAL_COMPUTER_ONLY, task stays open.
                let phone_err = wf_bg
                    .task_respond(
                        json!({
                            "task_id": tid,
                            "expected_revision": rev,
                            "command_id": "cmd-phone-accept",
                            "response": "accept",
                            "wait": false
                        }),
                        "device:phone-1",
                    )
                    .expect_err("phone must not approve computer-only check");
                assert_eq!(phone_err.stable_code(), Some("APPROVAL.COMPUTER_ONLY"));

                // 1b. Remote Lawh principal cannot approve -> APPROVAL_COMPUTER_ONLY, task stays open.
                let lawh_err = wf_bg
                    .task_respond(
                        json!({
                            "task_id": tid,
                            "expected_revision": rev,
                            "command_id": "cmd-lawh-accept",
                            "response": "accept",
                            "wait": false
                        }),
                        "tammad.lawh",
                    )
                    .expect_err("remote Lawh must not approve computer-only check");
                assert_eq!(lawh_err.stable_code(), Some("APPROVAL.COMPUTER_ONLY"));

                // 2. Orchestrator / agent cannot approve -> OVERRIDE_PERSON_ONLY, task stays open.
                let orc_err = wf_bg
                    .task_respond(
                        json!({
                            "task_id": tid,
                            "expected_revision": rev,
                            "command_id": "cmd-orc-accept",
                            "response": "accept",
                            "wait": false
                        }),
                        "orc:proj:1",
                    )
                    .expect_err("orchestrator must not approve computer-only check");
                assert_eq!(
                    orc_err.stable_code(),
                    Some("COMPLETION.OVERRIDE.PERSON_ONLY")
                );

                // 3. Computer principal approves cleanly.
                wf_bg
                    .task_respond(
                        json!({
                            "task_id": tid,
                            "expected_revision": rev,
                            "command_id": "cmd-local-accept",
                            "response": "accept",
                            "wait": false
                        }),
                        "local:test",
                    )
                    .unwrap();
                std::mem::forget(_guard);
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        false
    });

    let msg = "This check is not locked to the project copy on Windows. Command: cargo test";
    let allowed = wf
        .authorize_cloud_action_computer_only(
            Some(&row),
            "shell.run.local",
            "Run this project check on Windows?",
            CardSummary {
                shared: msg,
                local: msg,
                command_shared: Some("cargo test"),
                command_shared_truncated: 0,
                command_local: Some("cargo test"),
                command_local_truncated: 0,
            },
            || cancel.load(Ordering::SeqCst),
        )
        .unwrap();
    assert!(responder.join().unwrap(), "dial 100 must still ask");
    assert!(allowed, "computer approval must allow the check");

    // 4. Person rejecting the card on the computer blocks the check (returns Ok(false)).
    let cancel_rej = Arc::new(AtomicBool::new(false));
    let cancel_rej_bg = cancel_rej.clone();
    let wf_rej_bg = wf.clone();
    let wid_rej_bg = wid.clone();
    let rejecter = std::thread::spawn(move || {
        struct CancelOnDrop(Arc<AtomicBool>);
        impl Drop for CancelOnDrop {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }
        let _guard = CancelOnDrop(cancel_rej_bg);
        for _ in 0..200 {
            let inbox = wf_rej_bg
                .task_inbox(json!({"workflow_id": wid_rej_bg, "state": "pending"}))
                .unwrap();
            if let Some(t) = inbox["tasks"].as_array().and_then(|a| a.first()) {
                let tid = t["task_id"].as_str().unwrap();
                let rev = t["revision"].as_i64().unwrap();
                wf_rej_bg
                    .task_respond(
                        json!({
                            "task_id": tid,
                            "expected_revision": rev,
                            "command_id": "cmd-local-reject",
                            "response": "reject",
                            "wait": false
                        }),
                        "local:test",
                    )
                    .unwrap();
                std::mem::forget(_guard);
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        false
    });
    let rejected = wf
        .authorize_cloud_action_computer_only(
            Some(&row),
            "shell.run.local",
            "Run this project check on Windows?",
            CardSummary {
                shared: msg,
                local: msg,
                command_shared: Some("cargo test"),
                command_shared_truncated: 0,
                command_local: Some("cargo test"),
                command_local_truncated: 0,
            },
            || cancel_rej.load(Ordering::SeqCst),
        )
        .unwrap();
    assert!(rejecter.join().unwrap(), "rejection test must see a task");
    assert!(!rejected, "person rejection must block the check");

    // 5. Without a workflow or person, computer-only gate fails closed (false).
    let no_wf = wf
        .authorize_cloud_action_computer_only(
            None,
            "shell.run.local",
            "Run this project check on Windows?",
            CardSummary {
                shared: msg,
                local: msg,
                command_shared: Some("cargo test"),
                command_shared_truncated: 0,
                command_local: Some("cargo test"),
                command_local_truncated: 0,
            },
            || false,
        )
        .unwrap();
    assert!(
        !no_wf,
        "computer-only gate must fail closed without a workflow"
    );
}
