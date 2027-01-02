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
    // Dial 84 (< unsandboxed shell level 85) asks on this computer on every OS.
    wf.governance_dial_set(json!({"value": 84, "surface": "settings"}), "local:test")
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
    // Dial 84 (< 85) so the unconfined check asks before shutdown.
    wf.governance_dial_set(json!({"value": 84, "surface": "settings"}), "local:test")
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
    // Dial 84 (< 85) so the unconfined check opens a card before cancellation.
    wf.governance_dial_set(json!({"value": 84, "surface": "settings"}), "local:test")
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

/// Desktop approval hang regression: answering a card with `wait: false` (the default sent by
/// Desktop's `task_respond` op) must return immediately while the background kicker drives into
/// the next inline approval card (for example, test check followed by lint check).
#[test]
fn task_respond_with_wait_false_returns_while_second_card_is_open() {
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
    wf.set_kicker(Arc::new(move |workflow_id| {
        let weak = weak.clone();
        std::thread::spawn(move || {
            if let Some(wf) = weak.upgrade() {
                let _ = wf.drive(&workflow_id);
            }
        });
    }));
    // Dial 44: plan pauses for approval, then approving plan with `wait: false` kicks the
    // background drive into `implement`, where the first unconfined check card opens inline.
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

    // 1. Approve plan with `wait: false`: must return immediately while the Red check card opens.
    let t0 = std::time::Instant::now();
    wf.task_respond(
        json!({
            "task_id": plan_task["task_id"],
            "expected_revision": plan_task["revision"],
            "command_id": "accept-plan-wait-false",
            "response": "accept",
            "wait": false,
        }),
        "local:test",
    )
    .unwrap();
    assert!(
        t0.elapsed() < Duration::from_secs(5),
        "approving plan with wait=false must return immediately"
    );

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
            "command_id": "accept-red-wait-false",
            "response": "accept",
            "wait": false,
        }),
        "local:test",
    )
    .unwrap();
    assert!(
        t1.elapsed() < Duration::from_secs(5),
        "approving check card #1 with wait=false must return promptly while check card #2 opens"
    );
    let green_card = wait_card(&wf, &wid, red_card["task_id"].as_str().unwrap());
    assert_eq!(green_card["subject"]["computer_only"], true, "{green_card}");

    // Clean up by cancelling so the background drive exits cleanly.
    wf.workflow_cancel(json!({"workflow_id": wid}), "local:test")
        .unwrap();
}

/// Re-check #2 regression: a coding/debug child devrun asks through its parent workflow, which
/// sits in `status = 'waiting'` while the child is `status = 'active'` in `dev_runs`. Using a
/// real background start, the child's unconfined check must open a computer-only card and honor
/// approval instead of returning `NotAsked`.
#[test]
fn waiting_parent_with_active_coding_child_asks_and_honors_approval() {
    use std::time::Duration;

    let (h, repo) = Harness::new().with_git();
    let wf = Arc::new(h.open());
    let weak = Arc::downgrade(&wf);
    wf.set_kicker(Arc::new(move |workflow_id| {
        let weak = weak.clone();
        std::thread::spawn(move || {
            if let Some(wf) = weak.upgrade() {
                let _ = wf.drive(&workflow_id);
            }
        });
    }));
    // Dial 44: workflow pauses on plan so the parent sits in `waiting` (just as when waiting on
    // a coding child devrun).
    wf.governance_dial_set(json!({"value": 44, "surface": "settings"}), "local:test")
        .unwrap();
    let started = wf
        .workflow_start(
            json!({
                "definition_id": "adl.issue-to-pr",
                "issue_id": "WAIT-PARENT-CHILD-1",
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
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while std::time::Instant::now() < deadline {
        if wf.workflow_status(json!({"workflow_id": wid})).unwrap()["status"] == "waiting" {
            break;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    let parent = wf.workflow_row(&wid).unwrap();
    assert_eq!(parent.status, "waiting");

    // Without an active child devrun, a waiting parent must NOT ask (returns NotAsked).
    let msg = "This check is not locked to the project copy on this computer. Command: cargo test";
    let without_child = wf
        .authorize_cloud_action_computer_only_answer(
            Some(&parent),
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
    assert_eq!(
        without_child,
        tamma_workflows::engine::CloudAnswer::NotAsked,
        "a waiting parent with no active child devrun must return NotAsked"
    );

    // Insert an active coding child linked to `parent` via `work_workflow_id`.
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    db.execute(
        "INSERT INTO dev_runs (run_id, kind, workflow_id, engine, work_workflow_id, project_id, thread_id, wire_thread_id, origin, status, phase, stage, step_seq, waiting_for, started_at_ms, updated_at_ms)
         VALUES ('dev-child-1', 'coding', 'dev-child-1', 'local', ?1, 'proj', 'thread-1', 'thread-1', 'workflow', 'active', 'step', 'verify', 1, 'none', 1, 1)",
        rusqlite::params![wid],
    )
    .unwrap();
    drop(db);

    // Now the child asks through the waiting parent: must open a computer_only card and return Allowed!
    let wf_bg = wf.clone();
    let wid_bg = wid.clone();
    let approver = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            let inbox = wf_bg
                .task_inbox(json!({"workflow_id": wid_bg, "state": "pending"}))
                .unwrap();
            if let Some(t) = inbox["tasks"]
                .as_array()
                .and_then(|a| a.iter().find(|t| t["subject"]["computer_only"] == true))
            {
                wf_bg
                    .task_respond(
                        json!({
                            "task_id": t["task_id"],
                            "expected_revision": t["revision"],
                            "command_id": "approve-child-check",
                            "response": "accept",
                            "wait": false,
                        }),
                        "local:test",
                    )
                    .unwrap();
                return true;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        false
    });

    let with_child = wf
        .authorize_cloud_action_computer_only_answer(
            Some(&parent),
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
        approver.join().unwrap(),
        "coding child asking through waiting parent must open a computer_only card"
    );
    assert_eq!(
        with_child,
        tamma_workflows::engine::CloudAnswer::Allowed,
        "approved child check must return Allowed"
    );
}

/// Re-check #3 regression: when the daemon shuts down while a wait-in-place computer-only card
/// is pending, restart recovery (`recover()`) must retire the stale pending card so it cannot
/// block completion, and the resumed run asks fresh and finishes cleanly.
#[test]
fn restart_recovery_retires_interrupted_computer_only_card_and_reasks_cleanly() {
    use std::path::Path;
    use std::time::Duration;
    use tamma_workflows::ports::{CommandOutcome, CommandRunner, ImplementPhase};

    #[derive(Debug)]
    struct FailOnceThenPass(std::sync::atomic::AtomicUsize);
    impl CommandRunner for FailOnceThenPass {
        fn run(&self, _cwd: &Path, _argv: &[String], _timeout: Duration) -> CommandOutcome {
            let n = self.0.fetch_add(1, Ordering::SeqCst);
            CommandOutcome {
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
    h.test_runner = Some(Arc::new(FailOnceThenPass(
        std::sync::atomic::AtomicUsize::new(0),
    )));
    h.implementer
        .on(ImplementPhase::Red, &[("src/lib.rs", "// red\n")]);
    h.implementer
        .on(ImplementPhase::Green, &[("src/lib.rs", "// green\n")]);
    let wf1 = Arc::new(h.open());
    wf1.set_load_gate(Arc::new(tamma_workflows::machine::OsLoad::default()));
    // Dial 84 (< 85) so the unconfined check opens a card before shutdown.
    wf1.governance_dial_set(json!({"value": 84, "surface": "settings"}), "local:test")
        .unwrap();

    let started = wf1
        .workflow_start(
            json!({
                "definition_id": "adl.issue-to-pr",
                "issue_id": "RESTART-RETIRE-1",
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

    // Stop daemon #1 as soon as the first computer-only check card opens.
    let wf1_bg = wf1.clone();
    let wid_bg = wid.clone();
    let stopper = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            if let Ok(inbox) = wf1_bg.task_inbox(json!({"workflow_id": wid_bg, "state": "pending"}))
            {
                if let Some(t) = inbox["tasks"]
                    .as_array()
                    .and_then(|a| a.iter().find(|t| t["subject"]["computer_only"] == true))
                {
                    let tid = t["task_id"].as_str().unwrap().to_owned();
                    wf1_bg.close_load_gate();
                    return Some(tid);
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        None
    });
    let err = wf1.drive(&wid).expect_err("shutdown must stop drive");
    assert_eq!(
        err.stable_code(),
        Some(tamma_workflows::ports::DAEMON_STOPPING)
    );
    let stale_task_id = stopper
        .join()
        .unwrap()
        .expect("computer_only card must open before shutdown");
    drop(wf1);

    // Reopen on the same DB directory (simulating daemon restart) and call `recover()`.
    let wf2 = Arc::new(h.open());
    let weak = Arc::downgrade(&wf2);
    wf2.set_kicker(Arc::new(move |workflow_id| {
        let weak = weak.clone();
        std::thread::spawn(move || {
            if let Some(wf) = weak.upgrade() {
                let _ = wf.drive(&workflow_id);
            }
        });
    }));

    // Run `recover()` FIRST so it retires the stale card before any post-restart approver polls.
    wf2.recover().unwrap();
    let all_after_recover = wf2
        .task_inbox(json!({"workflow_id": wid, "state": "all", "limit": 50}))
        .unwrap();
    let stale_immediately = all_after_recover["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["task_id"].as_str() == Some(stale_task_id.as_str()))
        .expect("stale card must still exist in history");
    assert_eq!(
        stale_immediately["state"], "cancelled",
        "recover() must retire the stale pre-restart card immediately before resuming: {stale_immediately}"
    );

    // Approve every fresh computer-only card opened after restart; record IDs seen.
    let wf2_bg = wf2.clone();
    let wid_bg2 = wid.clone();
    let stop_approver = Arc::new(AtomicBool::new(false));
    let stop_bg = stop_approver.clone();
    let approver = std::thread::spawn(move || {
        let mut fresh_ids = Vec::new();
        while !stop_bg.load(Ordering::Acquire) {
            if let Ok(inbox) =
                wf2_bg.task_inbox(json!({"workflow_id": wid_bg2, "state": "pending"}))
            {
                if let Some(tasks) = inbox["tasks"].as_array() {
                    for t in tasks {
                        if t["subject"]["computer_only"] == true {
                            let tid = t["task_id"].as_str().unwrap().to_owned();
                            if !fresh_ids.contains(&tid) {
                                fresh_ids.push(tid.clone());
                                let _ = wf2_bg.task_respond(
                                    json!({
                                        "task_id": tid,
                                        "expected_revision": t["revision"],
                                        "command_id": format!("post-restart-{tid}"),
                                        "response": "accept",
                                        "wait": false,
                                    }),
                                    "local:test",
                                );
                            }
                        }
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        fresh_ids
    });

    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    while std::time::Instant::now() < deadline {
        let st = wf2.workflow_status(json!({"workflow_id": wid})).unwrap();
        if st["status"] != "running" {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    stop_approver.store(true, Ordering::Release);
    let fresh_ids = approver.join().unwrap();

    // The stale pre-restart card must be retired (cancelled), never reused, and zero pending
    // tasks may remain.
    assert!(
        !fresh_ids.contains(&stale_task_id),
        "stale pre-restart card {stale_task_id} must be retired on recover(), not answered after restart: {fresh_ids:?}"
    );
    assert!(
        !fresh_ids.is_empty(),
        "resumed run must ask fresh computer_only card(s) after restart"
    );
    let pending = wf2
        .task_inbox(json!({"workflow_id": wid, "state": "pending"}))
        .unwrap();
    let pending_tasks = pending["tasks"].as_array().unwrap();
    assert!(
        pending_tasks
            .iter()
            .all(|t| t["subject"]["inline_wait"] != true && t["subject"]["computer_only"] != true),
        "no leftover pending inline/computer_only check cards may remain after restart recovery: {pending}"
    );
    // If the fake-implementer fixture paused at `not_done`, verify no stale open card blocked
    // completion (`subject.open == {}`).
    for t in pending_tasks
        .iter()
        .filter(|t| t["subject"]["kind"] == "not_done")
    {
        assert_eq!(
            t["subject"]["open"],
            json!({}),
            "stale pre-restart card must not show up as an open blocker at completion: {t}"
        );
    }
}

/// Re-check HIGH #3: asynchronous startup `recover()` racing with a live inline card opened by
/// THIS daemon start must NOT retire the live card or turn it into a refusal.
#[test]
fn async_recovery_does_not_retire_live_inline_card_from_same_daemon_start() {
    use std::time::Duration;

    let (h, repo) = Harness::new().with_git();
    let wf = Arc::new(h.open());
    wf.governance_dial_set(json!({"value": 100, "surface": "settings"}), "local:test")
        .unwrap();
    let started = wf
        .workflow_start(
            json!({
                "definition_id": "adl.plan",
                "project_id": "proj",
                "repo_path": repo.to_string_lossy(),
                "wait": false,
            }),
            "local:test",
        )
        .unwrap();
    let wid = started["workflow_id"].as_str().unwrap().to_owned();
    let row = wf.workflow_row(&wid).unwrap();

    let wf_bg = wf.clone();
    let wid_bg = wid.clone();
    let racer = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let task = loop {
            assert!(
                std::time::Instant::now() < deadline,
                "live inline card never opened"
            );
            let inbox = wf_bg
                .task_inbox(json!({"workflow_id": wid_bg, "state": "pending"}))
                .unwrap();
            if let Some(t) = inbox["tasks"].as_array().and_then(|a| a.first()) {
                break t.clone();
            }
            std::thread::sleep(Duration::from_millis(15));
        };

        // Simulate async daemon startup `recover()` running while the live card is open.
        wf_bg.recover().unwrap();

        // The live card from THIS daemon start must still be pending!
        let still_pending = wf_bg
            .task_inbox(json!({"workflow_id": wid_bg, "state": "pending"}))
            .unwrap();
        assert!(
            still_pending["tasks"]
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t["task_id"] == task["task_id"]),
            "recover() must NOT retire a live inline card from the same daemon start: {still_pending}"
        );

        // Now approve the live card.
        wf_bg
            .task_respond(
                json!({
                    "task_id": task["task_id"],
                    "expected_revision": task["revision"],
                    "command_id": "approve-live-after-recover",
                    "response": "accept",
                    "wait": false,
                }),
                "local:test",
            )
            .unwrap();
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
    racer.join().unwrap();
    assert_eq!(
        ans,
        tamma_workflows::engine::CloudAnswer::Allowed,
        "live inline card from same daemon start must stay open across recover() and return Allowed"
    );
}

/// Regression: daemon shutdown (`close_load_gate`) must unblock any thread waiting on an
/// unanswered inline card promptly EVEN WHEN no machine-load gate is configured (`load_gate == None`).
#[test]
fn shutdown_without_load_gate_unblocks_waiting_inline_card_promptly() {
    use std::time::Duration;

    let (h, repo) = Harness::new().with_git();
    // Note: intentionally NO `set_load_gate` call — matches tests and daemons with no load gate.
    let wf = Arc::new(h.open());
    wf.governance_dial_set(json!({"value": 100, "surface": "settings"}), "local:test")
        .unwrap();
    let started = wf
        .workflow_start(
            json!({
                "definition_id": "adl.plan",
                "project_id": "proj",
                "repo_path": repo.to_string_lossy(),
                "wait": false,
            }),
            "local:test",
        )
        .unwrap();
    let wid = started["workflow_id"].as_str().unwrap().to_owned();
    let row = wf.workflow_row(&wid).unwrap();

    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let wf_waiter = wf.clone();
    let waiter = std::thread::spawn(move || {
        let msg = "This check is not locked to the project copy on this computer.";
        let res = wf_waiter.authorize_cloud_action_computer_only_answer(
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
        );
        let _ = done_tx.send(res);
    });

    // Wait until the inline card is open and unanswered.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        assert!(
            std::time::Instant::now() < deadline,
            "inline card never opened"
        );
        let inbox = wf
            .task_inbox(json!({"workflow_id": wid, "state": "pending"}))
            .unwrap();
        if inbox["tasks"]
            .as_array()
            .is_some_and(|t| t.iter().any(|c| c["subject"]["inline_wait"] == true))
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(15));
    }

    // Trigger shutdown (what `daemon.shutdown()` calls).
    wf.close_load_gate();

    let ans = done_rx
        .recv_timeout(Duration::from_secs(3))
        .expect("waiting thread must end promptly on shutdown even without a load gate")
        .unwrap();
    waiter.join().unwrap();
    assert_eq!(
        ans,
        tamma_workflows::engine::CloudAnswer::NotAsked,
        "shutdown with an unanswered inline card must return NotAsked"
    );
}

/// Regression: answering a wait-in-place (`inline_wait`) card with default `wait: true` must
/// return promptly even while a real two-check stage holds an active `DriveClaim` (`wf.drive`)
/// and immediately opens the next inline card (without `tasks.rs`'s `inline_wait` guard, the
/// first `task.respond` deadlocks in `drive_done.wait_timeout(DRIVE_WAIT)` waiting for the
/// driver, which is itself blocked on the second card).
#[test]
fn task_respond_default_wait_does_not_deadlock_on_sequential_inline_cards() {
    use std::path::Path;
    use std::time::Duration;
    use tamma_workflows::ports::{CommandOutcome, CommandRunner, ImplementPhase};

    #[derive(Debug)]
    struct FailOnceThenPass(Arc<std::sync::atomic::AtomicUsize>);
    impl CommandRunner for FailOnceThenPass {
        fn run(&self, _cwd: &Path, _argv: &[String], _timeout: Duration) -> CommandOutcome {
            let n = self.0.fetch_add(1, Ordering::SeqCst);
            CommandOutcome {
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

    let runner_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (mut h, repo) = Harness::new().with_git();
    h.test_runner = Some(Arc::new(FailOnceThenPass(runner_calls.clone())));
    h.implementer
        .on(ImplementPhase::Red, &[("src/lib.rs", "// red\n")]);
    h.implementer
        .on(ImplementPhase::Green, &[("src/lib.rs", "// green\n")]);
    let wf = Arc::new(h.open());
    // Dial 84 (< 85): `cargo test` asks once (reused on Green) and `cargo clippy` asks second.
    wf.governance_dial_set(json!({"value": 84, "surface": "settings"}), "local:test")
        .unwrap();
    let started = wf
        .workflow_start(
            json!({
                "definition_id": "adl.issue-to-pr",
                "issue_id": "INLINE-DEADLOCK-1",
                "project_id": "proj",
                "repo_path": repo.to_string_lossy(),
                "test_command": ["cargo", "test"],
                "lint_command": ["cargo", "clippy"],
                "visual_verify": "disabled",
                "wait": false,
            }),
            "local:test",
        )
        .unwrap();
    let wid = started["workflow_id"].as_str().unwrap().to_owned();

    // Hold a real `DriveClaim` by driving the two-check stage on a background thread.
    let (drive_tx, drive_rx) = std::sync::mpsc::channel();
    let wf_driver = wf.clone();
    let wid_driver = wid.clone();
    let driver = std::thread::spawn(move || {
        let _ = drive_tx.send(wf_driver.drive(&wid_driver));
    });

    // Answer every sequential inline check card (Red test, Green test, Green lint, and any
    // completion checks) omitting `wait` (default `true`) while the single `DriveClaim` stays held.
    let mut answered_ids = Vec::new();
    let overall_deadline = std::time::Instant::now() + Duration::from_secs(20);
    let drive_res = loop {
        if let Ok(res) = drive_rx.try_recv() {
            break res.unwrap();
        }
        assert!(
            std::time::Instant::now() < overall_deadline,
            "workflow drive did not finish while answering sequential inline cards: answered={}, calls={}",
            answered_ids.len(),
            runner_calls.load(Ordering::SeqCst)
        );
        let inbox = wf
            .task_inbox(json!({"workflow_id": wid, "state": "pending"}))
            .unwrap();
        let next = inbox["tasks"].as_array().and_then(|a| {
            a.iter().find(|t| {
                t["subject"]["inline_wait"] == true
                    && t["subject"]["computer_only"] == true
                    && !answered_ids
                        .iter()
                        .any(|seen| seen == t["task_id"].as_str().unwrap())
            })
        });
        let Some(task) = next.cloned() else {
            std::thread::sleep(Duration::from_millis(15));
            continue;
        };
        let tid = task["task_id"].as_str().unwrap().to_owned();
        answered_ids.push(tid.clone());
        let seq = answered_ids.len();

        let (resp_tx, resp_rx) = std::sync::mpsc::channel();
        let wf_resp = wf.clone();
        std::thread::spawn(move || {
            // Deliberately omit `wait` (defaults to true) as CLI and Desktop RPC callers do.
            let res = wf_resp.task_respond(
                json!({
                    "task_id": task["task_id"],
                    "expected_revision": task["revision"],
                    "command_id": format!("inline-held-claim-{seq}"),
                    "response": "accept",
                }),
                "local:test",
            );
            let _ = resp_tx.send(res);
        });
        let resp = resp_rx
            .recv_timeout(Duration::from_secs(3))
            .unwrap_or_else(|_| {
                panic!(
                    "task.respond #{seq} on inline_wait card deadlocked against the held DriveClaim"
                )
            })
            .unwrap();
        assert_eq!(resp["resumed"], true);
    };
    driver.join().unwrap();
    assert_ne!(drive_res, "failed", "two-check stage must not fail");
    assert!(
        answered_ids.len() >= 2,
        "expected at least 2 sequential inline check cards (cargo test once, then cargo clippy), got {}",
        answered_ids.len()
    );
    assert!(
        runner_calls.load(Ordering::SeqCst) >= 3,
        "Red test, Green test, and Green lint must all run: got {}",
        runner_calls.load(Ordering::SeqCst)
    );
}

/// Escalating a `computer_only` inline card is refused (the card is already waiting for the
/// person on this computer): the card stays open at the same revision, the run stays running,
/// and the person can still accept it normally afterward.
#[test]
fn escalate_on_computer_only_card_is_refused_and_card_stays_answerable() {
    use std::time::Duration;

    let (h, repo) = Harness::new().with_git();
    let wf = Arc::new(h.open());
    wf.governance_dial_set(json!({"value": 100, "surface": "settings"}), "local:test")
        .unwrap();
    let started = wf
        .workflow_start(
            json!({
                "definition_id": "adl.plan",
                "project_id": "proj",
                "repo_path": repo.to_string_lossy(),
                "wait": false,
            }),
            "local:test",
        )
        .unwrap();
    let wid = started["workflow_id"].as_str().unwrap().to_owned();
    let row = wf.workflow_row(&wid).unwrap();

    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let wf_waiter = wf.clone();
    let waiter = std::thread::spawn(move || {
        let msg = "Check without sandbox";
        let res = wf_waiter.authorize_cloud_action_computer_only_answer(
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
        );
        let _ = done_tx.send(res);
    });

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let card = loop {
        assert!(
            std::time::Instant::now() < deadline,
            "computer_only inline card never opened"
        );
        let inbox = wf
            .task_inbox(json!({"workflow_id": wid, "state": "pending"}))
            .unwrap();
        if let Some(t) = inbox["tasks"]
            .as_array()
            .and_then(|a| a.iter().find(|t| t["subject"]["computer_only"] == true))
        {
            break t.clone();
        }
        std::thread::sleep(Duration::from_millis(15));
    };
    let tid = card["task_id"].as_str().unwrap();
    let rev = card["revision"].as_i64().unwrap();

    // Refused from both the computer and a paired phone.
    for (principal, cmd_id) in [
        ("local:test", "esc-co-local"),
        ("device:phone-1", "esc-co-phone"),
    ] {
        let err = wf
            .task_respond(
                json!({
                    "task_id": tid,
                    "expected_revision": rev,
                    "command_id": cmd_id,
                    "response": "escalate",
                    "reason": "try escalating",
                }),
                principal,
            )
            .expect_err("escalate on computer_only card must be refused");
        assert!(
            err.message.contains("cannot be escalated"),
            "unexpected error for {principal}: {err}"
        );
    }

    // Card stays pending at the same revision, no escalation task was created, run stays running.
    let inbox_after = wf
        .task_inbox(json!({"workflow_id": wid, "state": "pending"}))
        .unwrap();
    let tasks = inbox_after["tasks"].as_array().unwrap();
    assert_eq!(
        tasks.len(),
        1,
        "no escalation task should exist: {inbox_after}"
    );
    assert_eq!(tasks[0]["task_id"], tid);
    assert_eq!(tasks[0]["revision"], rev);
    assert_eq!(
        wf.workflow_status(json!({"workflow_id": wid})).unwrap()["status"],
        "running"
    );

    // The same card at the same revision can still be answered normally.
    let accepted = wf
        .task_respond(
            json!({
                "task_id": tid,
                "expected_revision": rev,
                "command_id": "accept-co-after-refused-escalate",
                "response": "accept",
            }),
            "local:test",
        )
        .unwrap();
    assert_eq!(accepted["resumed"], true);

    let ans = done_rx
        .recv_timeout(Duration::from_secs(3))
        .expect("waiting thread must receive Allowed once card is accepted")
        .unwrap();
    waiter.join().unwrap();
    assert_eq!(ans, tamma_workflows::engine::CloudAnswer::Allowed);
}

/// Escalating a non-`computer_only` inline card preserves main's refusal semantics for the inline
/// waiter while stripping `inline_wait` and `daemon_start_id` from the cloned `user_escalation`
/// task so:
/// 1. Startup `recover()` never retires the escalation as a dead inline wait.
/// 2. Answering the escalation with default `wait` drives the workflow forward (never skipped
///    by `tasks.rs`'s `inline_wait` guard).
#[test]
fn escalated_non_computer_only_inline_card_strips_markers_and_default_wait_answer_drives_run() {
    use std::time::Duration;

    let run_case = |with_restart: bool, tag: &str| {
        let (h, repo) = Harness::new().with_git();
        let wf1 = Arc::new(h.open());
        // Dial 0 so `ask_cloud_action` opens a non-`computer_only` inline card.
        wf1.governance_dial_set(json!({"value": 0, "surface": "settings"}), "local:test")
            .unwrap();
        let started = wf1
            .workflow_start(
                json!({
                    "definition_id": "adl.plan",
                    "project_id": "proj",
                    "repo_path": repo.to_string_lossy(),
                    "wait": false,
                }),
                "local:test",
            )
            .unwrap();
        let wid = started["workflow_id"].as_str().unwrap().to_owned();
        let row = wf1.workflow_row(&wid).unwrap();

        let (wait_tx, wait_rx) = std::sync::mpsc::channel();
        let wf_waiter = wf1.clone();
        let waiter = std::thread::spawn(move || {
            let res = wf_waiter.ask_cloud_action(
                Some(&row),
                "shell.run.local",
                "Run shell command?",
                None,
                || false,
            );
            let _ = wait_tx.send(res);
        });

        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let orig_card = loop {
            assert!(
                std::time::Instant::now() < deadline,
                "{tag}: non-computer_only inline card never opened"
            );
            let inbox = wf1
                .task_inbox(json!({"workflow_id": wid, "state": "pending"}))
                .unwrap();
            if let Some(t) = inbox["tasks"]
                .as_array()
                .and_then(|a| a.iter().find(|t| t["subject"]["inline_wait"] == true))
            {
                break t.clone();
            }
            std::thread::sleep(Duration::from_millis(15));
        };
        assert_ne!(orig_card["subject"]["computer_only"], true);
        assert!(orig_card["subject"]["daemon_start_id"].is_string());

        let escalated = wf1
            .task_respond(
                json!({
                    "task_id": orig_card["task_id"],
                    "expected_revision": orig_card["revision"],
                    "command_id": format!("{tag}-escalate"),
                    "response": "escalate",
                    "reason": "person to review",
                }),
                "local:test",
            )
            .unwrap();
        let esc_task = &escalated["escalation_task"];
        assert!(
            esc_task["subject"].get("inline_wait").is_none(),
            "{tag}: user_escalation must strip inline_wait: {esc_task}"
        );
        assert!(
            esc_task["subject"].get("daemon_start_id").is_none(),
            "{tag}: user_escalation must strip daemon_start_id: {esc_task}"
        );
        assert_eq!(esc_task["subject"]["escalated_from"], orig_card["task_id"]);

        // Exact main behavior: the original inline waiter reads "escalate" as Refused.
        let waiter_ans = wait_rx
            .recv_timeout(Duration::from_secs(3))
            .expect("inline waiter must exit after escalation")
            .unwrap();
        waiter.join().unwrap();
        assert_eq!(waiter_ans, tamma_workflows::engine::CloudAnswer::Refused);
        assert_eq!(
            wf1.workflow_status(json!({"workflow_id": wid})).unwrap()["status"],
            "escalated"
        );

        let esc_task_id = esc_task["task_id"].as_str().unwrap().to_owned();
        let esc_rev = esc_task["revision"].as_i64().unwrap();

        let wf = if with_restart {
            drop(wf1);
            let wf2 = Arc::new(h.open());
            wf2.recover().unwrap();
            let pending = wf2
                .task_inbox(json!({"workflow_id": wid, "state": "pending"}))
                .unwrap();
            assert!(
                pending["tasks"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|t| t["task_id"].as_str() == Some(esc_task_id.as_str())),
                "{tag}: recover() must NOT retire escalated task {esc_task_id}: {pending}"
            );
            wf2
        } else {
            wf1
        };

        // Raise dial to 100 so driving `adl.plan` completes cleanly once the escalation is answered.
        wf.governance_dial_set(json!({"value": 100, "surface": "settings"}), "local:test")
            .unwrap();

        // Answer escalation with default `wait` omitted: must drive the workflow forward as on main
        // (accepting the `plan` stage instead of leaving the run stuck in `running` with no driver).
        let answered = wf
            .task_respond(
                json!({
                    "task_id": esc_task_id,
                    "expected_revision": esc_rev,
                    "command_id": format!("{tag}-accept"),
                    "response": "accept",
                }),
                "local:test",
            )
            .unwrap();
        assert_eq!(answered["resumed"], true);
        assert_ne!(
            answered["workflow"]["status"], "running",
            "{tag}: default-wait answer on escalation must drive workflow forward, not leave it running: {answered}"
        );
        let st = wf.workflow_status(json!({"workflow_id": wid})).unwrap();
        assert!(
            st["accepted"]["plan"].is_string(),
            "{tag}: driven workflow must actually run and accept its `plan` stage: {st}"
        );
    };

    run_case(false, "same-process");
    run_case(true, "across-restart");
}

/// While a `StageDef::Cloud` stage holds the workflow's `DriveClaim`, answering an escalated
/// action card with `wait` omitted must still match `cloud_action` (as on main) and return
/// immediately before the Cloud driver releases the claim, never blocking for `DRIVE_WAIT`.
#[test]
fn escalated_cloud_action_default_wait_answer_returns_while_cloud_drive_holds_claim() {
    use std::sync::Mutex;
    use std::time::Duration;
    use tamma_workflows::engine::WorkflowRow;
    use tamma_workflows::service::{CloudCatalogEntry, CloudCatalogResult, CloudPlanner};

    struct HoldCloudPlanner {
        started: Mutex<Option<std::sync::mpsc::Sender<WorkflowRow>>>,
        release: Arc<AtomicBool>,
    }

    impl CloudPlanner for HoldCloudPlanner {
        fn enabled(&self) -> tamma_workflows::Result<bool> {
            Ok(true)
        }
        fn validate_request(&self, _: &str) -> tamma_workflows::Result<()> {
            Ok(())
        }
        fn start(&self, row: &WorkflowRow, _: &str) -> tamma_workflows::Result<String> {
            if let Some(tx) = self.started.lock().unwrap().take() {
                let _ = tx.send(row.clone());
            }
            Ok("remote-cloud-hold".into())
        }
        fn status(&self, _: &str) -> tamma_workflows::Result<String> {
            if self.release.load(Ordering::Acquire) {
                Ok("completed".into())
            } else {
                Ok("running".into())
            }
        }
        fn cancel(&self, _: &str) -> tamma_workflows::Result<()> {
            Ok(())
        }
        fn catalog(&self) -> tamma_workflows::Result<CloudCatalogResult> {
            Ok(CloudCatalogResult::Loaded(vec![CloudCatalogEntry {
                id: "repo-audit".into(),
                title: "Repo audit".into(),
                description: None,
                workflow_version: Some("2.0.0".into()),
                tier: "full".into(),
                delivers_changes: false,
                roles: vec!["developer".into()],
                available: true,
                unavailable_reason: None,
            }]))
        }
    }

    let (h, repo) = Harness::new().with_git();
    let wf = Arc::new(h.open());
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let release = Arc::new(AtomicBool::new(false));
    wf.set_cloud_planner(Arc::new(HoldCloudPlanner {
        started: Mutex::new(Some(started_tx)),
        release: release.clone(),
    }));
    // Dial 0 so `ask_cloud_action` opens a non-`computer_only` action card on this Cloud stage.
    wf.governance_dial_set(json!({"value": 0, "surface": "settings"}), "local:test")
        .unwrap();

    let started = wf
        .workflow_start(
            json!({
                "definition_id": "tamma-ai.repo-audit",
                "project_id": "proj",
                "repo_path": repo.to_string_lossy(),
                "brief": "Audit the repo.",
                "wait": false,
            }),
            "local:test",
        )
        .unwrap();
    let wid = started["workflow_id"].as_str().unwrap().to_owned();

    // Drive the Cloud stage on a background thread so it actively holds the real `DriveClaim`.
    let wf_driver = wf.clone();
    let wid_driver = wid.clone();
    let (drive_tx, drive_rx) = std::sync::mpsc::channel();
    let driver = std::thread::spawn(move || {
        let _ = drive_tx.send(wf_driver.drive(&wid_driver));
    });

    let row = started_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("Cloud stage must start and hold the DriveClaim");

    // Open a non-`computer_only` inline action card on the running Cloud workflow.
    let wf_waiter = wf.clone();
    let (wait_tx, wait_rx) = std::sync::mpsc::channel();
    let waiter = std::thread::spawn(move || {
        let _ = wait_tx.send(wf_waiter.ask_cloud_action(
            Some(&row),
            "shell.run.local",
            "Run shell command?",
            None,
            || false,
        ));
    });

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let orig_card = loop {
        assert!(
            std::time::Instant::now() < deadline,
            "inline action card on Cloud stage never opened"
        );
        let inbox = wf
            .task_inbox(json!({"workflow_id": wid, "state": "pending"}))
            .unwrap();
        if let Some(t) = inbox["tasks"]
            .as_array()
            .and_then(|a| a.iter().find(|t| t["subject"]["inline_wait"] == true))
        {
            break t.clone();
        }
        std::thread::sleep(Duration::from_millis(15));
    };

    // Escalate the action card while the Cloud driver still holds the DriveClaim.
    let escalated = wf
        .task_respond(
            json!({
                "task_id": orig_card["task_id"],
                "expected_revision": orig_card["revision"],
                "command_id": "cloud-esc-1",
                "response": "escalate",
                "reason": "person to review",
            }),
            "local:test",
        )
        .unwrap();
    let esc_task = escalated["escalation_task"].clone();
    assert_eq!(esc_task["kind"], "action");
    assert!(esc_task["subject"].get("inline_wait").is_none());
    let waiter_ans = wait_rx
        .recv_timeout(Duration::from_secs(3))
        .expect("inline waiter must finish on escalate")
        .unwrap();
    waiter.join().unwrap();
    assert_eq!(waiter_ans, tamma_workflows::engine::CloudAnswer::Refused);

    // Answer the escalated Cloud action card with `wait` omitted BEFORE releasing the Cloud
    // DriveClaim: must return immediately via `cloud_action`, never blocking for `DRIVE_WAIT`.
    let (resp_tx, resp_rx) = std::sync::mpsc::channel();
    let wf_resp = wf.clone();
    let responder = std::thread::spawn(move || {
        let _ = resp_tx.send(wf_resp.task_respond(
            json!({
                "task_id": esc_task["task_id"],
                "expected_revision": esc_task["revision"],
                "command_id": "cloud-esc-accept",
                "response": "accept",
            }),
            "local:test",
        ));
    });

    let resp = resp_rx.recv_timeout(Duration::from_secs(3));
    // Always release the held Cloud driver so cleanup finishes even if the assertion fails.
    release.store(true, Ordering::Release);
    let _ = drive_rx.recv_timeout(Duration::from_secs(5));
    let _ = driver.join();

    let resp = resp
        .expect("default-wait answer on escalated Cloud action must return before DriveClaim is released")
        .unwrap();
    responder.join().unwrap();
    assert_eq!(resp["resumed"], true);
    assert_eq!(resp["workflow"]["status"], "running");
}

// ============================================================================
// TAM-180: Autonomy-governed & run-scoped unconfined project checks
// ============================================================================

#[derive(Debug)]
struct TestUnconfinedRunner {
    confined: bool,
}

impl tamma_workflows::ports::CommandRunner for TestUnconfinedRunner {
    fn run(
        &self,
        _cwd: &std::path::Path,
        _argv: &[String],
        _timeout: std::time::Duration,
    ) -> tamma_workflows::ports::CommandOutcome {
        tamma_workflows::ports::CommandOutcome {
            exit_code: Some(0),
            timed_out: false,
            output_tail: "ok".into(),
            full_output: None,
            report: None,
        }
    }

    fn is_confined(&self) -> bool {
        self.confined
    }
}

fn argv_vec(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|s| (*s).to_owned()).collect()
}

fn unconfined_allowed_events(h: &Harness) -> Vec<serde_json::Value> {
    h.events_of("WORKFLOW.UNCONFINED_CHECK.ALLOWED")
}

fn spawn_single_computer_responder(
    wf: Arc<tamma_workflows::Workflows>,
    wid: String,
    response: &'static str,
    cmd_id: &'static str,
) -> std::thread::JoinHandle<serde_json::Value> {
    std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            let inbox = wf
                .task_inbox(json!({"workflow_id": wid, "state": "pending"}))
                .unwrap();
            if let Some(t) = inbox["tasks"]
                .as_array()
                .and_then(|a| a.iter().find(|t| t["subject"]["unconfined_check"] == true))
            {
                let task = t.clone();
                wf.task_respond(
                    json!({
                        "task_id": task["task_id"],
                        "expected_revision": task["revision"],
                        "command_id": cmd_id,
                        "response": response,
                        "wait": false,
                    }),
                    "local:test",
                )
                .unwrap();
                return task;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("expected unconfined_check card for {wid} ({cmd_id})");
    })
}

/// Level 84 asks on the computer; level 85 (shared with `shell.run`) runs without a card,
/// and records `WORKFLOW.UNCONFINED_CHECK.ALLOWED` with `allowed_by: "level"`.
#[test]
fn tam180_level_84_asks_and_level_85_runs_without_card_and_records_history() {
    use tamma_workflows::engine::CheckAuth;

    assert_eq!(
        tamma_workflows::governance::shipped_matrix().unsandboxed_shell_level(),
        85
    );

    let (mut h, repo) = Harness::new().with_git();
    h.test_runner = Some(Arc::new(TestUnconfinedRunner { confined: false }));
    let wf = Arc::new(h.open());

    let started = wf
        .workflow_start(
            json!({
                "definition_id": "adl.plan",
                "project_id": "proj",
                "repo_path": repo.to_string_lossy(),
                "wait": false,
            }),
            "local:test",
        )
        .unwrap();
    let wid = started["workflow_id"].as_str().unwrap().to_owned();
    let row = wf.workflow_row(&wid).unwrap();

    // Level 85: runs without any card and records `allowed_by: "level"`.
    wf.governance_dial_set(json!({"value": 85, "surface": "settings"}), "local:test")
        .unwrap();
    let auth85 = wf.authorize_unconfined_check_for_tests(
        Some(&row),
        Some(&repo),
        &argv_vec(&["cargo", "test"]),
        || false,
    );
    assert_eq!(auth85, CheckAuth::Allowed);
    let all_tasks = wf
        .task_inbox(json!({"workflow_id": wid, "state": "all"}))
        .unwrap();
    assert_eq!(all_tasks["tasks"].as_array().unwrap().len(), 0);
    let evs = unconfined_allowed_events(&h);
    assert_eq!(evs.len(), 1);
    assert_eq!(evs[0]["allowed_by"], "level");
    assert_eq!(evs[0]["level"], 85);
    assert_eq!(evs[0]["dial"], 85);
    assert_eq!(evs[0]["program"], "cargo");

    // Level lowered mid-run to 84: now asks on this computer!
    wf.governance_dial_set(json!({"value": 84, "surface": "settings"}), "local:test")
        .unwrap();
    let responder = spawn_single_computer_responder(wf.clone(), wid.clone(), "accept", "acc-84");
    let auth84 = wf.authorize_unconfined_check_for_tests(
        Some(&row),
        Some(&repo),
        &argv_vec(&["cargo", "test"]),
        || false,
    );
    let card = responder.join().unwrap();
    assert_eq!(auth84, CheckAuth::Allowed);
    assert_eq!(card["subject"]["computer_only"], true);
    assert_eq!(card["subject"]["unconfined_check"], true);
    let summary = card["summary"].as_str().unwrap();
    assert!(
        summary.contains("this exact command")
            && summary.contains("rest of this run")
            && summary.contains("edits files"),
        "card summary must state run-wide scope including after edits: {summary:?}"
    );

    let evs = unconfined_allowed_events(&h);
    assert_eq!(evs.len(), 2);
    assert_eq!(evs[1]["allowed_by"], "approval");
    assert_eq!(evs[1]["dial"], 84);
    assert!(evs[1]["bookmark_id"].is_string());
}

/// One approval covers the exact argv + folder scope in the same run and its child runs,
/// while a changed argument, equal-when-joined arguments, a different folder, or a new run
/// all ask again. Also verifies secret values never appear in the run history event.
#[test]
fn tam180_grant_covers_same_and_child_run_but_reasks_on_changed_args_joined_equal_folder_or_new_run(
) {
    use tamma_workflows::engine::CheckAuth;

    let (mut h, repo) = Harness::new().with_git();
    let other_folder = h.base.join("other-folder");
    std::fs::create_dir_all(&other_folder).unwrap();
    h.test_runner = Some(Arc::new(TestUnconfinedRunner { confined: false }));
    let wf = Arc::new(h.open());
    wf.governance_dial_set(json!({"value": 84, "surface": "settings"}), "local:test")
        .unwrap();

    let root_started = wf
        .workflow_start(
            json!({
                "definition_id": "adl.plan",
                "project_id": "proj",
                "repo_path": repo.to_string_lossy(),
                "wait": false,
            }),
            "local:test",
        )
        .unwrap();
    let root_id = root_started["workflow_id"].as_str().unwrap().to_owned();
    let root_row = wf.workflow_row(&root_id).unwrap();

    let child_started = wf
        .workflow_start(
            json!({
                "definition_id": "adl.plan",
                "project_id": "proj",
                "repo_path": repo.to_string_lossy(),
                "parent_workflow_id": root_id,
                "wait": false,
            }),
            "local:test",
        )
        .unwrap();
    let child_id = child_started["workflow_id"].as_str().unwrap().to_owned();
    let child_row = wf.workflow_row(&child_id).unwrap();

    // 1. First check on root asks once and is approved.
    let cmd_a = argv_vec(&["echo", "a b", "c"]);
    let r1 = spawn_single_computer_responder(wf.clone(), root_id.clone(), "accept", "cmd-a-1");
    assert_eq!(
        wf.authorize_unconfined_check_for_tests(Some(&root_row), Some(&repo), &cmd_a, || false),
        CheckAuth::Allowed
    );
    r1.join().unwrap();

    // 2. Same command again in the same run -> no new card, allowed by prior_approval.
    assert_eq!(
        wf.authorize_unconfined_check_for_tests(Some(&root_row), Some(&repo), &cmd_a, || false),
        CheckAuth::Allowed
    );

    // 3. Same command in a child run -> no new card, allowed by prior_approval.
    assert_eq!(
        wf.authorize_unconfined_check_for_tests(Some(&child_row), Some(&repo), &cmd_a, || false),
        CheckAuth::Allowed
    );

    // 4. Lower dial mid-run to 50 -> earlier approval still covers this run!
    wf.governance_dial_set(json!({"value": 50, "surface": "settings"}), "local:test")
        .unwrap();
    assert_eq!(
        wf.authorize_unconfined_check_for_tests(Some(&root_row), Some(&repo), &cmd_a, || false),
        CheckAuth::Allowed
    );

    // 5. Raise dial mid-run to 85 -> runs by level (`allowed_by: "level"`), then back to 84.
    wf.governance_dial_set(json!({"value": 85, "surface": "settings"}), "local:test")
        .unwrap();
    assert_eq!(
        wf.authorize_unconfined_check_for_tests(Some(&root_row), Some(&repo), &cmd_a, || false),
        CheckAuth::Allowed
    );
    wf.governance_dial_set(json!({"value": 84, "surface": "settings"}), "local:test")
        .unwrap();

    // Confirm only 1 card opened so far.
    let count_cards = |wid: &str| -> usize {
        wf.task_inbox(json!({"workflow_id": wid, "state": "all", "limit": 50}))
            .unwrap()["tasks"]
            .as_array()
            .unwrap()
            .len()
    };
    assert_eq!(count_cards(&root_id), 1);

    // 6. Arguments that look equal when joined ("echo a b c") but differ as argv -> MUST ask!
    let cmd_joined_equal = argv_vec(&["echo", "a", "b c"]);
    assert_eq!(cmd_a.join(" "), cmd_joined_equal.join(" "));
    let r_joined =
        spawn_single_computer_responder(wf.clone(), root_id.clone(), "accept", "cmd-joined-eq");
    assert_eq!(
        wf.authorize_unconfined_check_for_tests(
            Some(&root_row),
            Some(&repo),
            &cmd_joined_equal,
            || false
        ),
        CheckAuth::Allowed
    );
    r_joined.join().unwrap();
    assert_eq!(count_cards(&root_id), 2);

    // 7. Changed argument -> MUST ask!
    let cmd_changed = argv_vec(&["echo", "a b", "d"]);
    let r_changed =
        spawn_single_computer_responder(wf.clone(), root_id.clone(), "accept", "cmd-changed");
    assert_eq!(
        wf.authorize_unconfined_check_for_tests(Some(&root_row), Some(&repo), &cmd_changed, || {
            false
        }),
        CheckAuth::Allowed
    );
    r_changed.join().unwrap();
    assert_eq!(count_cards(&root_id), 3);

    // 8. Different folder scope -> MUST ask!
    let r_folder =
        spawn_single_computer_responder(wf.clone(), root_id.clone(), "accept", "cmd-folder");
    assert_eq!(
        wf.authorize_unconfined_check_for_tests(
            Some(&root_row),
            Some(&other_folder),
            &cmd_a,
            || false
        ),
        CheckAuth::Allowed
    );
    r_folder.join().unwrap();
    assert_eq!(count_cards(&root_id), 4);

    // 9. New run -> MUST ask again!
    let run2_started = wf
        .workflow_start(
            json!({
                "definition_id": "adl.plan",
                "project_id": "proj",
                "repo_path": repo.to_string_lossy(),
                "wait": false,
            }),
            "local:test",
        )
        .unwrap();
    let run2_id = run2_started["workflow_id"].as_str().unwrap().to_owned();
    let run2_row = wf.workflow_row(&run2_id).unwrap();
    let r_new_run =
        spawn_single_computer_responder(wf.clone(), run2_id.clone(), "accept", "cmd-new-run");
    assert_eq!(
        wf.authorize_unconfined_check_for_tests(Some(&run2_row), Some(&repo), &cmd_a, || false),
        CheckAuth::Allowed
    );
    r_new_run.join().unwrap();
    assert_eq!(count_cards(&run2_id), 1);

    // 10. Check recorded history events: allowed_by values and no raw argument leaks.
    let marker_arg = "TAMMA_CANARY_ARG_VALUE_MUST_NOT_APPEAR_IN_EVENTS";
    let cmd_marker = argv_vec(&["echo", marker_arg]);
    wf.governance_dial_set(json!({"value": 85, "surface": "settings"}), "local:test")
        .unwrap();
    assert_eq!(
        wf.authorize_unconfined_check_for_tests(Some(&root_row), Some(&repo), &cmd_marker, || {
            false
        }),
        CheckAuth::Allowed
    );
    let evs = unconfined_allowed_events(&h);
    let reasons: Vec<&str> = evs
        .iter()
        .filter_map(|e| e["allowed_by"].as_str())
        .collect();
    assert!(reasons.contains(&"approval"), "{reasons:?}");
    assert!(reasons.contains(&"prior_approval"), "{reasons:?}");
    assert!(reasons.contains(&"level"), "{reasons:?}");
    for e in &evs {
        assert!(
            !e.to_string().contains(marker_arg),
            "event must never contain raw command arguments: {e}"
        );
    }
}

/// Deny rule wins over an earlier approval AND over dial >= 85.
/// A person's refusal covers only that one check (the next check asks again).
#[test]
fn tam180_deny_rule_beats_earlier_approval_and_refusal_covers_only_one_check() {
    use tamma_workflows::engine::CheckAuth;

    let (mut h, repo) = Harness::new().with_git();
    h.test_runner = Some(Arc::new(TestUnconfinedRunner { confined: false }));
    let wf = Arc::new(h.open());
    wf.governance_dial_set(json!({"value": 84, "surface": "settings"}), "local:test")
        .unwrap();

    let started = wf
        .workflow_start(
            json!({
                "definition_id": "adl.plan",
                "project_id": "proj",
                "repo_path": repo.to_string_lossy(),
                "wait": false,
            }),
            "local:test",
        )
        .unwrap();
    let wid = started["workflow_id"].as_str().unwrap().to_owned();
    let row = wf.workflow_row(&wid).unwrap();
    let cmd = argv_vec(&["cargo", "test"]);

    // 1. Person refuses the first check -> Declined.
    let rej = spawn_single_computer_responder(wf.clone(), wid.clone(), "reject", "rej-once");
    assert_eq!(
        wf.authorize_unconfined_check_for_tests(Some(&row), Some(&repo), &cmd, || false),
        CheckAuth::Declined
    );
    rej.join().unwrap();

    // 2. Refusal covered ONLY that one check: the next check asks again and accepts!
    let acc = spawn_single_computer_responder(wf.clone(), wid.clone(), "accept", "acc-second");
    assert_eq!(
        wf.authorize_unconfined_check_for_tests(Some(&row), Some(&repo), &cmd, || false),
        CheckAuth::Allowed
    );
    acc.join().unwrap();

    // 3. Reusing the approval works before any deny rule.
    assert_eq!(
        wf.authorize_unconfined_check_for_tests(Some(&row), Some(&repo), &cmd, || false),
        CheckAuth::Allowed
    );

    // 4. Add a deny rule on `shell.run.local` -> MUST refuse even with the earlier approval
    //    AND even if dial is raised to 100!
    wf.block_action_for_tests("shell.run.local");
    assert_eq!(
        wf.authorize_unconfined_check_for_tests(Some(&row), Some(&repo), &cmd, || false),
        CheckAuth::Declined
    );
    wf.governance_dial_set(json!({"value": 100, "surface": "settings"}), "local:test")
        .unwrap();
    assert_eq!(
        wf.authorize_unconfined_check_for_tests(Some(&row), Some(&repo), &cmd, || false),
        CheckAuth::Declined
    );
}

/// Grant survives daemon restart mid-run, remediation rounds (generation bump), and resume
/// after failure (same run keeps its approvals), while cancelling the run permanently ends it.
#[test]
fn tam180_grant_survives_restart_remediation_and_resume_after_failure_and_ends_on_cancel() {
    use tamma_workflows::engine::CheckAuth;

    let (mut h, repo) = Harness::new().with_git();
    h.test_runner = Some(Arc::new(TestUnconfinedRunner { confined: false }));
    let wf1 = Arc::new(h.open());
    wf1.governance_dial_set(json!({"value": 84, "surface": "settings"}), "local:test")
        .unwrap();

    let started = wf1
        .workflow_start(
            json!({
                "definition_id": "adl.plan",
                "project_id": "proj",
                "repo_path": repo.to_string_lossy(),
                "wait": false,
            }),
            "local:test",
        )
        .unwrap();
    let wid = started["workflow_id"].as_str().unwrap().to_owned();
    let row = wf1.workflow_row(&wid).unwrap();
    let cmd = argv_vec(&["cargo", "test"]);

    // Approve before restart.
    let acc = spawn_single_computer_responder(wf1.clone(), wid.clone(), "accept", "pre-restart");
    assert_eq!(
        wf1.authorize_unconfined_check_for_tests(Some(&row), Some(&repo), &cmd, || false),
        CheckAuth::Allowed
    );
    acc.join().unwrap();
    drop(wf1);

    // 1. Daemon restart mid-run: reopen on the same SQLite database and run `recover()` without
    // synchronously driving `adl.plan` to completion.
    let mut cfg2 = h.config();
    cfg2.resume_on_recover = false;
    let wf2 = Arc::new(
        tamma_workflows::Workflows::open(cfg2, tamma_workflows::events::null_sink()).unwrap(),
    );
    wf2.recover().unwrap();
    let row_after_restart = wf2.workflow_row(&wid).unwrap();
    assert_eq!(row_after_restart.status, "running");
    assert_eq!(
        wf2.authorize_unconfined_check_for_tests(
            Some(&row_after_restart),
            Some(&repo),
            &cmd,
            || false
        ),
        CheckAuth::Allowed,
        "approved grant must survive daemon restart mid-run without asking again"
    );
    assert_eq!(
        wf2.task_inbox(json!({"workflow_id": wid, "state": "all"}))
            .unwrap()["tasks"]
            .as_array()
            .unwrap()
            .len(),
        1,
        "no second card may open after restart"
    );

    // 2. Remediation round (same root run with a bumped generation, as `start_completion_remediation`
    // does when sending a run back for a fix): keeps the approval with no new card.
    {
        let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
        db.execute(
            "UPDATE workflows SET generation = generation + 1 WHERE workflow_id = ?1",
            rusqlite::params![wid],
        )
        .unwrap();
    }
    let row_remediation = wf2.workflow_row(&wid).unwrap();
    assert_eq!(row_remediation.generation, row_after_restart.generation + 1);
    assert_eq!(
        wf2.authorize_unconfined_check_for_tests(Some(&row_remediation), Some(&repo), &cmd, || {
            false
        }),
        CheckAuth::Allowed,
        "remediation round on the same run must keep its approval without asking again"
    );
    assert_eq!(
        wf2.task_inbox(json!({"workflow_id": wid, "state": "all"}))
            .unwrap()["tasks"]
            .as_array()
            .unwrap()
            .len(),
        1,
        "remediation round must not open a second card"
    );

    // 3. Resume after failure: the run fails, then `workflow_resume` transitions it back to
    // `running` (bumping generation). It is the same run, so it keeps its approvals.
    {
        let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
        db.execute(
            "UPDATE workflows SET status = 'failed' WHERE workflow_id = ?1",
            rusqlite::params![wid],
        )
        .unwrap();
    }
    assert_eq!(
        wf2.authorize_unconfined_check_for_tests(Some(&row_remediation), Some(&repo), &cmd, || {
            false
        }),
        CheckAuth::NotAsked,
        "failed run must not execute checks while inactive"
    );
    let _resumed = wf2
        .workflow_resume(json!({"workflow_id": wid, "wait": false}), "local:test")
        .unwrap();
    let row_resumed = wf2.workflow_row(&wid).unwrap();
    assert_eq!(row_resumed.status, "running");
    assert!(row_resumed.generation >= row_remediation.generation);
    assert_eq!(
        wf2.authorize_unconfined_check_for_tests(Some(&row_resumed), Some(&repo), &cmd, || false),
        CheckAuth::Allowed,
        "resumed run after failure is the same run and must keep its approval"
    );
    assert_eq!(
        wf2.task_inbox(json!({"workflow_id": wid, "state": "all"}))
            .unwrap()["tasks"]
            .as_array()
            .unwrap()
            .len(),
        1,
        "resuming after failure must not open a second card"
    );

    // 4. Cancelling the run permanently ends the grant (even with the pre-cancel row snapshot)
    // and `workflow_resume` rejects cancelled runs as terminal.
    wf2.workflow_cancel(json!({"workflow_id": wid}), "local:test")
        .unwrap();
    assert_eq!(
        wf2.authorize_unconfined_check_for_tests(Some(&row_resumed), Some(&repo), &cmd, || false),
        CheckAuth::NotAsked,
        "cancelled run must end the grant"
    );
    let resume_err = wf2
        .workflow_resume(json!({"workflow_id": wid, "wait": false}), "local:test")
        .expect_err("cancelled workflow must be terminal and not resumable");
    assert_eq!(resume_err.stable_code(), Some("WORKFLOW.STATE.TERMINAL"));

    // 5. While a run is `completed` (inactive), checks do not run.
    let started2 = wf2
        .workflow_start(
            json!({
                "definition_id": "adl.plan",
                "project_id": "proj",
                "repo_path": repo.to_string_lossy(),
                "wait": false,
            }),
            "local:test",
        )
        .unwrap();
    let wid2 = started2["workflow_id"].as_str().unwrap().to_owned();
    let row2 = wf2.workflow_row(&wid2).unwrap();
    let acc2 = spawn_single_computer_responder(wf2.clone(), wid2.clone(), "accept", "pre-finish");
    assert_eq!(
        wf2.authorize_unconfined_check_for_tests(Some(&row2), Some(&repo), &cmd, || false),
        CheckAuth::Allowed
    );
    acc2.join().unwrap();

    {
        let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
        db.execute(
            "UPDATE workflows SET status = 'completed' WHERE workflow_id = ?1",
            rusqlite::params![wid2],
        )
        .unwrap();
    }

    assert_eq!(
        wf2.authorize_unconfined_check_for_tests(Some(&row2), Some(&repo), &cmd, || false),
        CheckAuth::NotAsked,
        "completed run must not execute checks while inactive"
    );
}

/// Two child runs asking for the same command at the exact same time coalesce into ONE card,
/// and accepting that one card allows BOTH children to proceed.
/// Also verifies paired phone, remote Lawh, and Orchestrator are rejected on that card.
#[test]
fn tam180_two_children_at_once_share_one_card_and_reject_phone_and_orchestrator() {
    use tamma_workflows::engine::CheckAuth;

    let (mut h, repo) = Harness::new().with_git();
    h.test_runner = Some(Arc::new(TestUnconfinedRunner { confined: false }));
    let wf = Arc::new(h.open());
    wf.governance_dial_set(json!({"value": 84, "surface": "settings"}), "local:test")
        .unwrap();

    let root_id = wf
        .workflow_start(
            json!({
                "definition_id": "adl.plan",
                "project_id": "proj",
                "repo_path": repo.to_string_lossy(),
                "wait": false,
            }),
            "local:test",
        )
        .unwrap()["workflow_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let child1_id = wf
        .workflow_start(
            json!({
                "definition_id": "adl.plan",
                "project_id": "proj",
                "repo_path": repo.to_string_lossy(),
                "parent_workflow_id": root_id,
                "wait": false,
            }),
            "local:test",
        )
        .unwrap()["workflow_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let child2_id = wf
        .workflow_start(
            json!({
                "definition_id": "adl.plan",
                "project_id": "proj",
                "repo_path": repo.to_string_lossy(),
                "parent_workflow_id": root_id,
                "wait": false,
            }),
            "local:test",
        )
        .unwrap()["workflow_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let c1_row = wf.workflow_row(&child1_id).unwrap();
    let c2_row = wf.workflow_row(&child2_id).unwrap();
    let barrier = Arc::new(std::sync::Barrier::new(2));
    let cmd = argv_vec(&["cargo", "test", "--lib"]);

    let spawn_child = |row: tamma_workflows::engine::WorkflowRow,
                       wf: Arc<tamma_workflows::Workflows>,
                       repo: std::path::PathBuf,
                       barrier: Arc<std::sync::Barrier>,
                       cmd: Vec<String>| {
        std::thread::spawn(move || {
            barrier.wait();
            wf.authorize_unconfined_check_for_tests(Some(&row), Some(&repo), &cmd, || false)
        })
    };

    let t1 = spawn_child(
        c1_row,
        wf.clone(),
        repo.clone(),
        barrier.clone(),
        cmd.clone(),
    );
    let t2 = spawn_child(c2_row, wf.clone(), repo.clone(), barrier, cmd);

    // Wait for the ONE shared card to appear on the root workflow; give both threads time to
    // contend so we confirm only 1 card was ever created.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let card = loop {
        assert!(
            std::time::Instant::now() < deadline,
            "shared card never opened"
        );
        let inbox = wf
            .task_inbox(json!({"workflow_id": root_id, "state": "pending"}))
            .unwrap();
        if let Some(t) = inbox["tasks"]
            .as_array()
            .and_then(|a| a.iter().find(|t| t["subject"]["unconfined_check"] == true))
        {
            break t.clone();
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    };
    std::thread::sleep(std::time::Duration::from_millis(100));
    let all_pending = wf.task_inbox(json!({"state": "pending"})).unwrap();
    assert_eq!(
        all_pending["tasks"].as_array().unwrap().len(),
        1,
        "two concurrent children must produce exactly ONE card: {all_pending}"
    );

    let tid = card["task_id"].as_str().unwrap();
    let rev = card["revision"].as_i64().unwrap();

    // Phone, remote Lawh, and Orchestrator are all rejected on this card.
    for (principal, expected_code) in [
        ("device:phone-1", "APPROVAL.COMPUTER_ONLY"),
        ("tammad.lawh", "APPROVAL.COMPUTER_ONLY"),
        ("orc:proj:1", "COMPLETION.OVERRIDE.PERSON_ONLY"),
    ] {
        let err = wf
            .task_respond(
                json!({
                    "task_id": tid,
                    "expected_revision": rev,
                    "command_id": format!("reject-non-computer-{principal}"),
                    "response": "accept",
                    "wait": false,
                }),
                principal,
            )
            .expect_err("non-computer principal must be rejected");
        assert_eq!(err.stable_code(), Some(expected_code));
    }

    // Computer principal approves the single card -> BOTH children proceed!
    wf.task_respond(
        json!({
            "task_id": tid,
            "expected_revision": rev,
            "command_id": "accept-shared-card",
            "response": "accept",
            "wait": false,
        }),
        "local:test",
    )
    .unwrap();

    assert_eq!(t1.join().unwrap(), CheckAuth::Allowed);
    assert_eq!(t2.join().unwrap(), CheckAuth::Allowed);

    // Still only 1 card ever opened across the whole DB.
    let all = wf.task_inbox(json!({"state": "all", "limit": 50})).unwrap();
    assert_eq!(all["tasks"].as_array().unwrap().len(), 1);
    // Both children recorded their allowed check event in run history.
    assert_eq!(unconfined_allowed_events(&h).len(), 2);
}

/// A run with nobody to ask (`workflow = None` or `person = false`) follows the same level:
/// runs at >= 85 without a card, refused below 85 without opening a card.
/// Confined runners continue to allow at dial 0 without any card or unconfined event.
#[test]
fn tam180_nobody_to_ask_follows_level_and_confined_runner_unchanged() {
    use tamma_workflows::engine::CheckAuth;

    let (mut h, repo) = Harness::new().with_git();
    h.test_runner = Some(Arc::new(TestUnconfinedRunner { confined: false }));
    let wf = Arc::new(h.open());

    let started = wf
        .workflow_start(
            json!({
                "definition_id": "adl.plan",
                "project_id": "proj",
                "repo_path": repo.to_string_lossy(),
                "person": false,
                "wait": false,
            }),
            "local:test",
        )
        .unwrap();
    let wid = started["workflow_id"].as_str().unwrap().to_owned();
    let row = wf.workflow_row(&wid).unwrap();
    let cmd = argv_vec(&["cargo", "test"]);

    // Dial 84: refused for both `None` and `person: false`, with ZERO cards opened.
    wf.governance_dial_set(json!({"value": 84, "surface": "settings"}), "local:test")
        .unwrap();
    assert_eq!(
        wf.authorize_unconfined_check_for_tests(None, Some(&repo), &cmd, || false),
        CheckAuth::Declined
    );
    assert_eq!(
        wf.authorize_unconfined_check_for_tests(Some(&row), Some(&repo), &cmd, || false),
        CheckAuth::Declined
    );
    assert_eq!(
        wf.task_inbox(json!({"state": "all"})).unwrap()["tasks"]
            .as_array()
            .unwrap()
            .len(),
        0
    );

    // Dial 85: allowed for both `None` and `person: false`, with ZERO cards opened.
    wf.governance_dial_set(json!({"value": 85, "surface": "settings"}), "local:test")
        .unwrap();
    assert_eq!(
        wf.authorize_unconfined_check_for_tests(None, Some(&repo), &cmd, || false),
        CheckAuth::Allowed
    );
    assert_eq!(
        wf.authorize_unconfined_check_for_tests(Some(&row), Some(&repo), &cmd, || false),
        CheckAuth::Allowed
    );
    assert_eq!(
        wf.task_inbox(json!({"state": "all"})).unwrap()["tasks"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    assert_eq!(unconfined_allowed_events(&h).len(), 1);
    assert_eq!(unconfined_allowed_events(&h)[0]["allowed_by"], "level");

    // Confined runner at dial 0: allows immediately without any card or unconfined event.
    let (mut hc, repo_c) = Harness::new().with_git();
    hc.test_runner = Some(Arc::new(TestUnconfinedRunner { confined: true }));
    let wf_c = Arc::new(hc.open());
    wf_c.governance_dial_set(json!({"value": 0, "surface": "settings"}), "local:test")
        .unwrap();
    let wid_c = wf_c
        .workflow_start(
            json!({
                "definition_id": "adl.plan",
                "project_id": "proj",
                "repo_path": repo_c.to_string_lossy(),
                "wait": false,
            }),
            "local:test",
        )
        .unwrap()["workflow_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let row_c = wf_c.workflow_row(&wid_c).unwrap();
    assert_eq!(
        wf_c.authorize_unconfined_check_for_tests(Some(&row_c), Some(&repo_c), &cmd, || false),
        CheckAuth::Allowed
    );
    assert_eq!(unconfined_allowed_events(&hc).len(), 0);
}

/// Cancelling one of two joined children leaves the other waiting on the shared card and then
/// allows it when approved. Also verifies the `superseded` handoff race: if a card is superseded
/// while an uncancelled caller is still active, that caller re-enters open-or-join and succeeds.
#[test]
fn tam180_cancel_one_joined_child_keeps_other_waiting_and_superseded_retries() {
    use tamma_workflows::engine::CheckAuth;

    let (mut h, repo) = Harness::new().with_git();
    h.test_runner = Some(Arc::new(TestUnconfinedRunner { confined: false }));
    let wf = Arc::new(h.open());
    wf.governance_dial_set(json!({"value": 84, "surface": "settings"}), "local:test")
        .unwrap();

    let root_id = wf
        .workflow_start(
            json!({
                "definition_id": "adl.plan",
                "project_id": "proj",
                "repo_path": repo.to_string_lossy(),
                "wait": false,
            }),
            "local:test",
        )
        .unwrap()["workflow_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let child1_id = wf
        .workflow_start(
            json!({
                "definition_id": "adl.plan",
                "project_id": "proj",
                "repo_path": repo.to_string_lossy(),
                "parent_workflow_id": root_id,
                "wait": false,
            }),
            "local:test",
        )
        .unwrap()["workflow_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let child2_id = wf
        .workflow_start(
            json!({
                "definition_id": "adl.plan",
                "project_id": "proj",
                "repo_path": repo.to_string_lossy(),
                "parent_workflow_id": root_id,
                "wait": false,
            }),
            "local:test",
        )
        .unwrap()["workflow_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let c1_row = wf.workflow_row(&child1_id).unwrap();
    let c2_row = wf.workflow_row(&child2_id).unwrap();
    let c1_cancel = Arc::new(AtomicBool::new(false));
    let barrier = Arc::new(std::sync::Barrier::new(2));
    let cmd = argv_vec(&["cargo", "test", "--doc"]);

    let wf1 = wf.clone();
    let repo1 = repo.clone();
    let cmd1 = cmd.clone();
    let b1 = barrier.clone();
    let c1_flag = c1_cancel.clone();
    let t1 = std::thread::spawn(move || {
        b1.wait();
        wf1.authorize_unconfined_check_for_tests(Some(&c1_row), Some(&repo1), &cmd1, || {
            c1_flag.load(Ordering::Acquire)
        })
    });

    let wf2 = wf.clone();
    let repo2 = repo.clone();
    let cmd2 = cmd.clone();
    let t2 = std::thread::spawn(move || {
        barrier.wait();
        wf2.authorize_unconfined_check_for_tests(Some(&c2_row), Some(&repo2), &cmd2, || false)
    });

    // Wait for both children to coalesce onto ONE pending card.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let card = loop {
        assert!(
            std::time::Instant::now() < deadline,
            "shared card never opened"
        );
        let inbox = wf
            .task_inbox(json!({"workflow_id": root_id, "state": "pending"}))
            .unwrap();
        if let Some(t) = inbox["tasks"]
            .as_array()
            .and_then(|a| a.iter().find(|t| t["subject"]["unconfined_check"] == true))
        {
            break t.clone();
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    };
    // Give both children time to enter the wait loop and register their waiter guards.
    std::thread::sleep(std::time::Duration::from_millis(120));

    // Cancel child1 only: child1 returns NotAsked, while child2 keeps waiting on the same card.
    c1_cancel.store(true, Ordering::Release);
    assert_eq!(t1.join().unwrap(), CheckAuth::NotAsked);

    // Give a brief moment to verify the card was NOT prematurely retired while child2 waits.
    std::thread::sleep(std::time::Duration::from_millis(80));
    let pending = wf
        .task_inbox(json!({"workflow_id": root_id, "state": "pending"}))
        .unwrap();
    assert_eq!(
        pending["tasks"].as_array().unwrap().len(),
        1,
        "shared card must remain open while child2 is still waiting"
    );

    // Approve the card -> child2 is allowed.
    wf.task_respond(
        json!({
            "task_id": card["task_id"],
            "expected_revision": card["revision"],
            "command_id": "accept-remaining-child",
            "response": "accept",
            "wait": false,
        }),
        "local:test",
    )
    .unwrap();
    assert_eq!(t2.join().unwrap(), CheckAuth::Allowed);

    // Part B: Simulate the superseded handoff race where the card is retired right as an
    // uncancelled child is waiting on it. The child must re-enter open-or-join, open a fresh
    // card, and proceed once approved.
    let race_cmd = argv_vec(&["cargo", "check"]);
    let wf_race = wf.clone();
    let repo_race = repo.clone();
    let c2_row_race = wf.workflow_row(&child2_id).unwrap();
    let t_race = std::thread::spawn(move || {
        wf_race.authorize_unconfined_check_for_tests(
            Some(&c2_row_race),
            Some(&repo_race),
            &race_cmd,
            || false,
        )
    });

    let first_race_card = loop {
        assert!(
            std::time::Instant::now() < deadline,
            "first race card never opened"
        );
        let inbox = wf
            .task_inbox(json!({"workflow_id": root_id, "state": "pending"}))
            .unwrap();
        if let Some(t) = inbox["tasks"]
            .as_array()
            .and_then(|a| a.iter().find(|t| t["subject"]["unconfined_check"] == true))
        {
            break t.clone();
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    };
    let first_tid = first_race_card["task_id"].as_str().unwrap().to_owned();

    // Supersede the open card + bookmark directly (simulating a cancelling waiter winning the
    // handoff race).
    {
        let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
        let bm_id: String = db
            .query_row(
                "SELECT bookmark_id FROM tasks WHERE task_id = ?1",
                rusqlite::params![first_tid],
                |r| r.get(0),
            )
            .unwrap();
        db.execute(
            "UPDATE bookmarks SET closed_at = '2026-01-01T00:00:00Z', consumed_by = 'superseded', response = '{\"decision\":\"superseded\"}' WHERE bookmark_id = ?1",
            rusqlite::params![bm_id],
        )
        .unwrap();
        db.execute(
            "UPDATE tasks SET state = 'cancelled' WHERE task_id = ?1",
            rusqlite::params![first_tid],
        )
        .unwrap();
    }

    // The uncancelled child must recover by opening a fresh pending card with a new task_id.
    let retry_deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let second_race_card = loop {
        assert!(
            std::time::Instant::now() < retry_deadline,
            "uncancelled child must retry and open a fresh card after superseded race"
        );
        let inbox = wf
            .task_inbox(json!({"workflow_id": root_id, "state": "pending"}))
            .unwrap();
        if let Some(t) = inbox["tasks"].as_array().and_then(|a| {
            a.iter().find(|t| {
                t["subject"]["unconfined_check"] == true
                    && t["task_id"].as_str() != Some(first_tid.as_str())
            })
        }) {
            break t.clone();
        }
        std::thread::sleep(std::time::Duration::from_millis(15));
    };

    wf.task_respond(
        json!({
            "task_id": second_race_card["task_id"],
            "expected_revision": second_race_card["revision"],
            "command_id": "accept-after-superseded-retry",
            "response": "accept",
            "wait": false,
        }),
        "local:test",
    )
    .unwrap();
    assert_eq!(t_race.join().unwrap(), CheckAuth::Allowed);
}
