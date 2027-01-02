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

#[test]
fn computer_only_gate_asks_at_dial_100_rejects_phone_and_orc_and_accepts_computer() {
    let (h, repo) = Harness::new().with_git();
    let wf = Arc::new(h.open());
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

    let msg = "This check is not locked to the project copy on this computer. Command: cargo test";
    let allowed = wf
        .authorize_cloud_action_computer_only(
            Some(&row),
            "shell.run.local",
            "Run this project check without the sandbox lock?",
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
            "Run this project check without the sandbox lock?",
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
            "Run this project check without the sandbox lock?",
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

/// Regression for TAM-121: an unconfined `CommandRunner` (`!is_confined()`, e.g. a Linux host
/// with no working sandbox / failed self-test / Windows) must ask on this computer only BEFORE
/// running any local project check on EVERY OS — never returning `true` just because
/// `!cfg!(windows)` — and the card text must not hardcode "Windows".
#[test]
fn unconfined_local_runner_check_asks_on_computer_on_every_os() {
    use std::path::Path;
    use std::time::Duration;
    use tamma_workflows::ports::{CommandOutcome, CommandRunner, ImplementPhase};

    #[derive(Debug)]
    struct UnconfinedSpyRunner {
        calls: std::sync::Mutex<Vec<Vec<String>>>,
        marker: std::path::PathBuf,
    }
    impl CommandRunner for UnconfinedSpyRunner {
        fn run(&self, _cwd: &Path, argv: &[String], _timeout: Duration) -> CommandOutcome {
            self.calls.lock().unwrap().push(argv.to_vec());
            let _ = std::fs::write(&self.marker, b"ran");
            CommandOutcome {
                exit_code: Some(0),
                timed_out: false,
                output_tail: "test result: ok. 1 passed; 0 failed".into(),
                full_output: None,
                report: None,
            }
        }
        fn is_confined(&self) -> bool {
            false
        }
    }

    let (mut h, repo) = Harness::new().with_git();
    let marker = h.base.join("unconfined-check-ran.txt");
    let spy = Arc::new(UnconfinedSpyRunner {
        calls: std::sync::Mutex::new(Vec::new()),
        marker: marker.clone(),
    });
    h.test_runner = Some(spy.clone());
    h.implementer
        .on(ImplementPhase::Red, &[("src/lib.rs", "// red\n")]);
    h.implementer
        .on(ImplementPhase::Green, &[("src/lib.rs", "// green\n")]);

    let wf = Arc::new(h.open());
    wf.governance_dial_set(json!({"value": 100, "surface": "settings"}), "local:test")
        .unwrap();

    // Verify a real `ProcessRunner` with no sandbox (`confine_with: None`) reports `!is_confined()`
    // on every OS (including Linux with failed sandbox self-test and macOS without a sandbox).
    let real_unconfined =
        tamma_workflows::ports::ProcessRunner::new(tamma_core::agent_pids::AgentPidRegistry::new());
    assert!(
        !real_unconfined.is_confined(),
        "ProcessRunner without confine_with must report is_confined() == false"
    );

    let wf_bg = wf.clone();
    let saw_computer_only = Arc::new(AtomicBool::new(false));
    let saw_bg = saw_computer_only.clone();
    let card_texts = Arc::new(std::sync::Mutex::new(Vec::<(String, String)>::new()));
    let texts_bg = card_texts.clone();
    let done = Arc::new(AtomicBool::new(false));
    let done_bg = done.clone();

    let watcher = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !done_bg.load(Ordering::Acquire) && std::time::Instant::now() < deadline {
            if let Ok(inbox) = wf_bg.task_inbox(json!({"state": "pending"})) {
                if let Some(tasks) = inbox["tasks"].as_array() {
                    for t in tasks {
                        if t["subject"]["computer_only"] == true {
                            let tid = t["task_id"].as_str().unwrap().to_owned();
                            let rev = t["revision"].as_i64().unwrap();
                            let title = t["title"].as_str().unwrap_or("").to_owned();
                            let summary = t["summary"].as_str().unwrap_or("").to_owned();
                            texts_bg.lock().unwrap().push((title, summary));
                            // Phone, Lawh, and Orchestrator must be rejected.
                            for (principal, expected_code) in [
                                ("device:phone-1", "APPROVAL.COMPUTER_ONLY"),
                                ("tammad.lawh", "APPROVAL.COMPUTER_ONLY"),
                                ("orc:proj:1", "COMPLETION.OVERRIDE.PERSON_ONLY"),
                            ] {
                                let err = wf_bg
                                    .task_respond(
                                        json!({
                                            "task_id": tid,
                                            "expected_revision": rev,
                                            "command_id": format!("rej-{principal}-{tid}"),
                                            "response": "accept",
                                            "wait": false,
                                        }),
                                        principal,
                                    )
                                    .expect_err("non-computer principal must be rejected");
                                assert_eq!(err.stable_code(), Some(expected_code));
                            }
                            saw_bg.store(true, Ordering::Release);
                            // Reject on computer so the check must NOT execute.
                            wf_bg
                                .task_respond(
                                    json!({
                                        "task_id": tid,
                                        "expected_revision": rev,
                                        "command_id": format!("decline-{tid}"),
                                        "response": "reject",
                                        "wait": false,
                                    }),
                                    "local:test",
                                )
                                .unwrap();
                            return;
                        }
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(15));
        }
    });

    let started = wf
        .workflow_start(
            json!({
                "definition_id": "adl.issue-to-pr",
                "issue_id": "TAM-121-1",
                "project_id": "proj",
                "title": "Unconfined check gate",
                "repo_path": repo.to_string_lossy(),
                "brief": "Test unconfined check gate on every OS.",
                "test_command": ["cargo", "test"],
                "visual_verify": "disabled",
                "wait": true,
            }),
            "local:test",
        )
        .expect("workflow_start must succeed");
    done.store(true, Ordering::Release);
    watcher.join().unwrap();

    assert!(
        saw_computer_only.load(Ordering::Acquire),
        "unconfined CommandRunner must open a computer_only approval task on every OS (even at dial 100); workflow={started}"
    );
    assert!(
        !marker.exists() && spy.calls.lock().unwrap().is_empty(),
        "declined unconfined check must never execute"
    );
    let texts = card_texts.lock().unwrap();
    for (title, summary) in texts.iter() {
        assert!(
            !title.to_ascii_lowercase().contains("windows")
                && !summary.to_ascii_lowercase().contains("windows"),
            "card text must be OS-agnostic, got title={title:?} summary={summary:?}"
        );
    }
}

/// Trait default for `CommandRunner::is_confined` must fail closed (`false`).
#[test]
fn command_runner_is_confined_defaults_to_false() {
    use std::path::Path;
    use std::time::Duration;
    use tamma_workflows::ports::{CommandOutcome, CommandRunner};

    #[derive(Debug)]
    struct MinimalRunner;
    impl CommandRunner for MinimalRunner {
        fn run(&self, _cwd: &Path, _argv: &[String], _timeout: Duration) -> CommandOutcome {
            CommandOutcome {
                exit_code: Some(0),
                timed_out: false,
                output_tail: String::new(),
                full_output: None,
                report: None,
            }
        }
    }

    assert!(
        !MinimalRunner.is_confined(),
        "CommandRunner::is_confined must default to false (fail closed)"
    );
}

/// Blocking #1 regression: shutting down while an unconfined check waits for approval must return
/// `DAEMON_STOPPING` and leave the run resumable (`running`), NEVER recording `IMPLEMENT.CHECK.DECLINED`.
#[test]
fn unconfined_check_shutdown_returns_daemon_stopping_not_declined() {
    use std::path::Path;
    use std::time::Duration;
    use tamma_workflows::ports::{CommandOutcome, CommandRunner, ImplementPhase};

    #[derive(Debug)]
    struct SpyRunner(AtomicBool);
    impl CommandRunner for SpyRunner {
        fn run(&self, _cwd: &Path, _argv: &[String], _timeout: Duration) -> CommandOutcome {
            self.0.store(true, Ordering::Release);
            CommandOutcome {
                exit_code: Some(0),
                timed_out: false,
                output_tail: "ok".into(),
                full_output: None,
                report: None,
            }
        }
    }

    let (mut h, repo) = Harness::new().with_git();
    let spy = Arc::new(SpyRunner(AtomicBool::new(false)));
    h.test_runner = Some(spy.clone());
    h.implementer
        .on(ImplementPhase::Red, &[("src/lib.rs", "// red\n")]);
    let wf = Arc::new(h.open());
    wf.set_load_gate(Arc::new(tamma_workflows::machine::OsLoad::default()));
    wf.governance_dial_set(json!({"value": 100, "surface": "settings"}), "local:test")
        .unwrap();

    let started = wf
        .workflow_start(
            json!({
                "definition_id": "adl.issue-to-pr",
                "issue_id": "STOP-CHECK-1",
                "project_id": "proj",
                "repo_path": repo.to_string_lossy(),
                "test_command": ["cargo", "test"],
                "visual_verify": "disabled",
                "wait": false,
            }),
            "local:test",
        )
        .unwrap();
    let wid = started["workflow_id"].as_str().unwrap().to_owned();

    let wf_bg = wf.clone();
    let wid_bg = wid.clone();
    let stopper = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            if let Ok(inbox) = wf_bg.task_inbox(json!({"workflow_id": wid_bg, "state": "pending"}))
            {
                if inbox["tasks"]
                    .as_array()
                    .is_some_and(|a| a.iter().any(|t| t["subject"]["computer_only"] == true))
                {
                    wf_bg.close_load_gate();
                    return true;
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    });

    let err = wf
        .drive(&wid)
        .expect_err("shutdown during unconfined check wait must return DAEMON_STOPPING");
    assert!(
        stopper.join().unwrap(),
        "computer_only check card must open"
    );
    assert_eq!(
        err.stable_code(),
        Some(tamma_workflows::ports::DAEMON_STOPPING),
        "must return DAEMON_STOPPING, not decline: {err:?}"
    );
    assert!(
        !spy.0.load(Ordering::Acquire),
        "check must never execute on shutdown"
    );
    let st = wf.workflow_status(json!({"workflow_id": wid})).unwrap();
    assert_eq!(
        st["status"], "running",
        "interrupted run must stay running for restart, not fail as declined: {st}"
    );
}

/// Blocking #1 regression: cancelling a workflow while an unconfined check waits for approval
/// takes the cancel/stale path, never recording `IMPLEMENT.CHECK.DECLINED`.
#[test]
fn unconfined_check_cancel_does_not_record_declined() {
    use std::path::Path;
    use std::time::Duration;
    use tamma_workflows::ports::{CommandOutcome, CommandRunner, ImplementPhase};

    #[derive(Debug)]
    struct SpyRunner(AtomicBool);
    impl CommandRunner for SpyRunner {
        fn run(&self, _cwd: &Path, _argv: &[String], _timeout: Duration) -> CommandOutcome {
            self.0.store(true, Ordering::Release);
            CommandOutcome {
                exit_code: Some(0),
                timed_out: false,
                output_tail: "ok".into(),
                full_output: None,
                report: None,
            }
        }
    }

    let (mut h, repo) = Harness::new().with_git();
    let spy = Arc::new(SpyRunner(AtomicBool::new(false)));
    h.test_runner = Some(spy.clone());
    h.implementer
        .on(ImplementPhase::Red, &[("src/lib.rs", "// red\n")]);
    let wf = Arc::new(h.open());
    wf.governance_dial_set(json!({"value": 100, "surface": "settings"}), "local:test")
        .unwrap();

    let started = wf
        .workflow_start(
            json!({
                "definition_id": "adl.issue-to-pr",
                "issue_id": "CANCEL-CHECK-1",
                "project_id": "proj",
                "repo_path": repo.to_string_lossy(),
                "test_command": ["cargo", "test"],
                "visual_verify": "disabled",
                "wait": false,
            }),
            "local:test",
        )
        .unwrap();
    let wid = started["workflow_id"].as_str().unwrap().to_owned();

    let wf_bg = wf.clone();
    let wid_bg = wid.clone();
    let canceller = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            if let Ok(inbox) = wf_bg.task_inbox(json!({"workflow_id": wid_bg, "state": "pending"}))
            {
                if inbox["tasks"]
                    .as_array()
                    .is_some_and(|a| a.iter().any(|t| t["subject"]["computer_only"] == true))
                {
                    wf_bg
                        .workflow_cancel(json!({"workflow_id": wid_bg}), "local:test")
                        .unwrap();
                    return true;
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    });

    let _ = wf.drive(&wid);
    assert!(
        canceller.join().unwrap(),
        "computer_only check card must open"
    );
    assert!(
        !spy.0.load(Ordering::Acquire),
        "check must never execute after cancel"
    );
    let st = wf.workflow_status(json!({"workflow_id": wid})).unwrap();
    assert_eq!(st["status"], "cancelled", "{st}");
    assert!(
        !st.to_string().contains("IMPLEMENT.CHECK.DECLINED"),
        "cancelled run must not record IMPLEMENT.CHECK.DECLINED: {st}"
    );
}

/// Blocking #1 regression: if a person approves the card just before shutdown arrives, reading
/// the card before checking shutdown honors the approval instead of throwing it away.
#[test]
fn unconfined_check_last_moment_approval_before_shutdown_is_honored() {
    let (h, repo) = Harness::new().with_git();
    let wf = Arc::new(h.open());
    wf.set_load_gate(Arc::new(tamma_workflows::machine::OsLoad::default()));
    wf.governance_dial_set(json!({"value": 100, "surface": "settings"}), "local:test")
        .unwrap();

    let started = wf
        .workflow_start(
            json!({
                "definition_id": "adl.plan",
                "project_id": "proj",
                "title": "Last-moment approval",
                "repo_path": repo.to_string_lossy(),
                "brief": "Approve right before shutdown.",
                "wait": false
            }),
            "local:test",
        )
        .unwrap();
    let wid = started["workflow_id"].as_str().unwrap().to_owned();
    let row = wf.workflow_row(&wid).unwrap();

    let wf_bg = wf.clone();
    let wid_bg = wid.clone();
    let approver = std::thread::spawn(move || {
        for _ in 0..200 {
            let inbox = wf_bg
                .task_inbox(json!({"workflow_id": wid_bg, "state": "pending"}))
                .unwrap();
            if let Some(t) = inbox["tasks"].as_array().and_then(|a| a.first()) {
                wf_bg
                    .task_respond(
                        json!({
                            "task_id": t["task_id"],
                            "expected_revision": t["revision"],
                            "command_id": "approve-before-stop",
                            "response": "accept",
                            "wait": false,
                        }),
                        "local:test",
                    )
                    .unwrap();
                // Trigger shutdown right after the approval commits, before the 50 ms poll wakes.
                wf_bg.close_load_gate();
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        false
    });

    let msg = "This check is not locked to the project copy on this computer. Command: cargo test";
    let ans = wf
        .authorize_cloud_action_computer_only_answer(
            Some(&row),
            "shell.run.local",
            "Run this project check without the sandbox lock?",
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
    assert!(approver.join().unwrap(), "card must open");
    assert_eq!(
        ans,
        tamma_workflows::engine::CloudAnswer::Allowed,
        "approval committed right before shutdown must be honored"
    );
}

/// Desktop approval hang regression: calling `task.respond` with default `wait` (omitted, as
/// Desktop sends it) must return promptly when the resumed drive opens a second approval card
/// inline (for example, test check followed by lint check).
#[test]
fn task_respond_without_wait_false_returns_while_second_card_is_open() {
    use std::path::Path;
    use std::time::Duration;
    use tamma_workflows::ports::{CommandOutcome, CommandRunner, ImplementPhase};

    #[derive(Debug)]
    struct RedThenPass(std::sync::atomic::AtomicUsize);
    impl CommandRunner for RedThenPass {
        fn run(&self, _cwd: &Path, _argv: &[String], _timeout: Duration) -> CommandOutcome {
            let n = self.0.fetch_add(1, Ordering::SeqCst);
            CommandOutcome {
                // Red test fails (0), Green test passes (1) -> immediately asks lint check card!
                exit_code: Some(if n == 0 { 1 } else { 0 }),
                timed_out: false,
                output_tail: if n == 0 {
                    "test result: FAILED. 0 passed; 1 failed".into()
                } else {
                    "test result: ok. 1 passed; 0 failed".into()
                },
                full_output: None,
                report: None,
            }
        }
    }

    let (mut h, repo) = Harness::new().with_git();
    h.test_runner = Some(Arc::new(RedThenPass(std::sync::atomic::AtomicUsize::new(
        0,
    ))));
    h.implementer
        .on(ImplementPhase::Red, &[("src/lib.rs", "// red\n")]);
    h.implementer
        .on(ImplementPhase::Green, &[("src/lib.rs", "// green\n")]);
    let wf = Arc::new(h.open());
    let weak = Arc::downgrade(&wf);
    wf.set_background_driver(Arc::new(move |workflow_id, done| {
        let weak = weak.clone();
        std::thread::spawn(move || {
            if let Some(wf) = weak.upgrade() {
                let _ = wf.drive(&workflow_id);
                done.store(true, Ordering::Release);
                wf.notify_drive_done();
            } else {
                done.store(true, Ordering::Release);
            }
        });
    }));
    // Dial 44: plan pauses for approval, then approving plan (WITHOUT `wait: false`) drives
    // into `implement` where the first unconfined check card opens inline.
    wf.governance_dial_set(json!({"value": 44, "surface": "settings"}), "local:test")
        .unwrap();

    let started = wf
        .workflow_start(
            json!({
                "definition_id": "adl.issue-to-pr",
                "issue_id": "NO-HANG-1",
                "project_id": "proj",
                "repo_path": repo.to_string_lossy(),
                "test_command": ["cargo", "test"],
                "lint_command": ["cargo", "clippy"],
                "visual_verify": "disabled",
                "wait": true,
            }),
            "local:test",
        )
        .unwrap();
    let wid = started["workflow_id"].as_str().unwrap().to_owned();
    let plan_task = common::pending_task(&wf, &wid);
    assert_eq!(plan_task["action_key"], "document-type:plan");

    // 1. Approve plan WITHOUT `wait: false`: must return promptly while the Red check card is open!
    let t0 = std::time::Instant::now();
    wf.task_respond(
        json!({
            "task_id": plan_task["task_id"],
            "expected_revision": plan_task["revision"],
            "command_id": "accept-plan-default-wait",
            "response": "accept",
        }),
        "local:test",
    )
    .unwrap();
    assert!(
        t0.elapsed() < Duration::from_secs(10),
        "approving plan must not hang when unconfined check card opens inline"
    );

    // Wait for the Red check card to appear, then approve it WITHOUT `wait: false`: must return
    // immediately while the active drive moves on and opens the Green check card!
    let wait_card = |wf: &Arc<tamma_workflows::Workflows>, wid: &str, prev: &str| {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            let inbox = wf
                .task_inbox(json!({"workflow_id": wid, "state": "pending"}))
                .unwrap();
            if let Some(t) = inbox["tasks"]
                .as_array()
                .and_then(|a| a.iter().find(|t| t["task_id"].as_str() != Some(prev)))
            {
                return t.clone();
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        panic!("expected next card after {prev}");
    };

    let red_card = wait_card(&wf, &wid, plan_task["task_id"].as_str().unwrap());
    assert_eq!(red_card["subject"]["computer_only"], true, "{red_card}");
    let t1 = std::time::Instant::now();
    wf.task_respond(
        json!({
            "task_id": red_card["task_id"],
            "expected_revision": red_card["revision"],
            "command_id": "accept-red-default-wait",
            "response": "accept",
        }),
        "local:test",
    )
    .unwrap();
    assert!(
        t1.elapsed() < Duration::from_secs(5),
        "approving check card #1 must return promptly while check card #2 opens"
    );
    let green_card = wait_card(&wf, &wid, red_card["task_id"].as_str().unwrap());
    assert_eq!(green_card["subject"]["computer_only"], true, "{green_card}");

    // Clean up by cancelling so the background drive exits cleanly.
    wf.workflow_cancel(json!({"workflow_id": wid}), "local:test")
        .unwrap();
}
