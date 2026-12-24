//! The three loops the `v0.1.51` `roombook-move` benchmark run `cod-01a2506b` (work run
//! `wf-01a2505f`) went round for 2h18m, replayed through the real driver from the sequence its
//! store recorded:
//!
//! 1. Its second debug hand-off (`dbg-01a250a9`) ended escalated (`same_result_after_answer`),
//!    and the hand-off answered the coding run's wait with `retry` 6ms later anyway, with a
//!    made-up root cause: green ran again with nothing new to go on.
//! 2. Green ⇄ debug had no cap that held: three green waves and three debug runs, each debug run
//!    with its own step budget that never counted against the coding run's.
//! 3. Green fixed a wrong red test (`test/move-durability.test.js`, AC-10) and said why, but the
//!    test run after it hit a flaky port (`tests_not_passing`), so the reason was dropped; the
//!    next attempt passed without repeating it and was refused as `red_tests_edited`. Told to
//!    "restore the red tests", no attempt could: red's file was new and untracked, and nothing
//!    kept its bytes.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::*;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tamma_workflows::devruns::stages::ScriptedDevAgent;
use tamma_workflows::devruns::{coding, debug, DevStart, Kind};
use tamma_workflows::ports::{CommandOutcome, CommandRunner};
use tamma_workflows::Workflows;

// ---------------------------------------------------------------------------------------
// The fixture: a real git repository, the scripted agent, and a test runner that answers in
// order (passing once its queue is empty).

/// Something a run does to the worktree before it answers (a test run's own side effect).
type Hook = Box<dyn Fn() + Send>;

/// One queued run: its exit code, output, working time on the harness clock (ms), and hook.
type Queued = (i32, String, i64, Option<Hook>);

struct QueueRunner {
    /// Each run's exit code, output, how long it takes on the harness clock (ms), and what it
    /// does first.
    queue: Mutex<VecDeque<Queued>>,
    clock: Arc<tamma_providers::clock::ManualClock>,
}

impl std::fmt::Debug for QueueRunner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("QueueRunner")
    }
}

impl QueueRunner {
    fn new(clock: Arc<tamma_providers::clock::ManualClock>) -> Arc<QueueRunner> {
        Arc::new(QueueRunner {
            queue: Mutex::new(VecDeque::new()),
            clock,
        })
    }

    fn push(&self, code: i32, text: &str) {
        self.push_taking(code, text, 0);
    }

    /// The run takes `ms` of the step's working time.
    fn push_taking(&self, code: i32, text: &str, ms: i64) {
        self.queue
            .lock()
            .unwrap()
            .push_back((code, text.into(), ms, None));
    }

    /// The run first does `hook` to the worktree.
    fn push_doing(&self, code: i32, text: &str, hook: impl Fn() + Send + 'static) {
        self.queue
            .lock()
            .unwrap()
            .push_back((code, text.into(), 0, Some(Box::new(hook))));
    }
}

impl CommandRunner for QueueRunner {
    fn run(&self, _cwd: &Path, _argv: &[String], _timeout: Duration) -> CommandOutcome {
        let (code, text, ms, hook) =
            self.queue
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or((0, PASS.into(), 0, None));
        if let Some(hook) = hook {
            hook();
        }
        self.clock.advance(ms);
        CommandOutcome {
            exit_code: Some(code),
            timed_out: false,
            output_tail: text,
            full_output: None,
            report: None,
        }
    }
}

/// The run before red: the old tests pass.
const BASE: &str = "test result: ok. 4 passed; 0 failed; 0 ignored";
/// Red's run: the two new tests in the new test file fail.
const RED_RUN: &str = "failures:\n    move_durability::ac10_move_races_new_booking_exactly_one_wins_20_times\n    move_durability::ac1_move_keeps_its_length\n\ntest result: FAILED. 4 passed; 2 failed; 0 ignored";
/// Every test passes (78/78 in the benchmark; any count after red's will do).
const PASS: &str = "test result: ok. 6 passed; 0 failed; 0 ignored";
/// A green run that still fails one test.
const FAIL: &str = "failures:\n    move_durability::ac1_move_keeps_its_length\n\ntest result: FAILED. 5 passed; 1 failed; 0 ignored";
/// `seq=4`'s run: every red test passed, but an unrelated test lost its port to another one.
const FLAKY_PORT: &str = "failures:\n    api::serves_the_page\n\nError: listen EADDRINUSE: address already in use 127.0.0.1:41723\ntest result: FAILED. 5 passed; 1 failed; 0 ignored";

/// The red test file, new and untracked: AC-10's last assertion is wrong (when the move wins,
/// the racing POST gets `409` and stores nothing, so only one booking can exist).
const RED_FILE: &str = "test/move-durability.test.js";
const RED_TEST: &str = "const test = require('node:test');\nconst assert = require('node:assert');\ntest('ac10_move_races_new_booking_exactly_one_wins_20_times', async () => {\n  const { moved, posted, data } = await race();\n  assert.equal(moved.status === 200, posted.status === 409);\n  assert.equal(data.length, 2);\n});\ntest('ac1_move_keeps_its_length', async () => {\n  assert.equal(await lengthAfterMove(), 60);\n});\n";
/// Green's fix of AC-10's wrong line (the benchmark's `seq=4`).
const RED_TEST_FIXED: &str = "const test = require('node:test');\nconst assert = require('node:assert');\ntest('ac10_move_races_new_booking_exactly_one_wins_20_times', async () => {\n  const { moved, posted, data } = await race();\n  assert.equal(moved.status === 200, posted.status === 409);\n  assert.equal(data.length, moved.status === 200 ? 1 : 2);\n});\ntest('ac1_move_keeps_its_length', async () => {\n  assert.equal(await lengthAfterMove(), 60);\n});\n";
/// A weakened red test (no reason given).
const RED_TEST_WEAKENED: &str = "const test = require('node:test');\ntest('ac10_move_races_new_booking_exactly_one_wins_20_times', () => {});\ntest('ac1_move_keeps_its_length', () => {});\n";
const REASON: &str = "test/move-durability.test.js, ac10_move_races_new_booking_exactly_one_wins_20_times: the test requires exactly one of the move and the POST to win, but then asserted data.length === 2 in every round. When the move wins, the POST is refused with 409 and stores nothing.";

const CODE_FILE: &str = "src/move.js";
const CODE: &str =
    "exports.move = async function move(db, id, to) { return db.tx(() => db.move(id, to)); };\n";

struct Fx {
    h: Harness,
    repo: PathBuf,
    agent: Arc<ScriptedDevAgent>,
    runner: Arc<QueueRunner>,
}

fn fx() -> Fx {
    let (mut h, repo) = Harness::new().with_git();
    let agent = ScriptedDevAgent::new();
    let runner = QueueRunner::new(h.clock.clone());
    h.dev_agent = Some(agent.clone());
    h.test_runner = Some(runner.clone());
    Fx {
        h,
        repo,
        agent,
        runner,
    }
}

impl Fx {
    fn open(&self) -> Workflows {
        let wf = self.h.open();
        wf.governance_dial_set(json!({"value": 90}), "local:test")
            .unwrap();
        wf
    }

    fn start(&self, wf: &Workflows) -> String {
        let id = wf
            .devrun_start(&DevStart {
                kind: Kind::Coding,
                project_id: "proj".into(),
                thread_id: None,
                work_workflow_id: "wf-roombook".into(),
                work_stage: "implement/devrun".into(),
                parent_run_id: None,
                request: "Move a booking instead of cancelling and re-booking.".into(),
                labels: vec!["tamma:feature".into()],
                worktree: self.repo.clone(),
                origin: "chat".into(),
                request_id: None,
                test_command: Some(vec!["npm".into(), "test".into()]),
                lint_command: None,
                base_oid: None,
                single_session: false,
                direct_fix_reason: None,
            })
            .unwrap();
        wf.devrun_drive(&id).unwrap();
        id
    }

    /// A work run (`adl.issue-to-pr`) whose implement stage runs the coding run.
    fn start_work(&self, wf: &Workflows) -> String {
        let s = wf
            .workflow_start(
                json!({
                    "definition_id": "adl.issue-to-pr",
                    "issue_id": "ROOMBOOK-MOVE",
                    "project_id": "proj",
                    "repo_path": self.repo.to_string_lossy(),
                    "test_command": ["npm", "test"],
                    "title": "Move a booking",
                    "brief": "Move a booking instead of cancelling and re-booking.",
                    "input": {"labels": ["tamma:feature"]},
                }),
                "local:test",
            )
            .unwrap();
        s["workflow_id"].as_str().unwrap().to_owned()
    }

    fn calls(&self, kind: Kind, stage: &str) -> Vec<String> {
        self.agent
            .calls()
            .into_iter()
            .filter(|c| c.kind == kind && c.stage == stage)
            .map(|c| c.prompt)
            .collect()
    }

    fn read(&self, path: &str) -> String {
        std::fs::read_to_string(self.repo.join(path)).unwrap()
    }
}

fn get(wf: &Workflows, run: &str) -> Value {
    wf.devruns_get(json!({"run_id": run})).unwrap()
}

fn devruns(wf: &Workflows) -> Vec<Value> {
    wf.devruns_list(json!({"open_only": false})).unwrap()["runs"]
        .as_array()
        .unwrap()
        .clone()
}

fn debug_runs(wf: &Workflows) -> Vec<Value> {
    devruns(wf)
        .into_iter()
        .filter(|r| r["kind"] == "debug")
        .collect()
}

fn respond(wf: &Workflows, run: &str, choice: &str, note: Option<&str>) {
    let r = get(wf, run);
    let mut req = json!({"run_id": run, "wait_id": r["wait"]["wait_id"], "choice": choice});
    if let Some(n) = note {
        req["note"] = json!(n);
    }
    wf.devruns_respond(req, "local:test").unwrap();
}

/// Red's hash of the guarded files, as Tamma computes it (one red file, LF line ends).
fn red_hash_of(content: &str) -> String {
    let mut buf = format!("{RED_FILE}\x001").into_bytes();
    buf.extend_from_slice(content.as_bytes());
    buf.push(0);
    let mut h = Sha256::new();
    h.update(&buf);
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

fn checks(stage: &str) -> Value {
    json!(coding::required_checks(stage)
        .iter()
        .map(|id| json!({"id": id, "status": "done", "evidence": "ran npm test: read the output"}))
        .collect::<Vec<_>>())
}

fn debug_checks(stage: &str) -> Value {
    let (report, _) = debug::required_checks(stage).unwrap();
    json!(report
        .iter()
        .map(|c| json!({"check": c, "status": "done", "commands": ["npm test"]}))
        .collect::<Vec<_>>())
}

/// Design, then red writes the new (untracked) test file; the runs before and after red.
fn script_design_red(f: &Fx) {
    f.agent.on(
        Kind::Coding,
        coding::DESIGN,
        json!({"status": "succeeded", "document": "Design: move in one transaction; a failed write changes nothing.", "checks": checks(coding::DESIGN)}),
    );
    f.agent.on_with_files(
        Kind::Coding,
        coding::RED,
        json!({"status": "succeeded", "fail_reason": "assertion", "document": "Two failing tests.", "checks": checks(coding::RED)}),
        &[(RED_FILE, RED_TEST)],
    );
    f.runner.push(0, BASE);
    f.runner.push(1, RED_RUN);
}

fn green(f: &Fx, files: &[(&str, &str)], reason: Option<&str>) {
    let mut reply = json!({"status": "succeeded", "checks": checks(coding::GREEN)});
    if let Some(r) = reason {
        reply["red_change_reason"] = json!(r);
    }
    f.agent
        .on_with_files(Kind::Coding, coding::GREEN, reply, files);
}

/// A green attempt whose tests fail.
fn failing_green(f: &Fx) {
    green(f, &[(CODE_FILE, CODE)], None);
    f.runner.push(1, FAIL);
}

/// Refactor, verify and self-review that go through.
fn script_rest(f: &Fx) {
    f.agent.on(
        Kind::Coding,
        coding::REFACTOR,
        json!({"status": "succeeded", "checks": checks(coding::REFACTOR)}),
    );
    f.agent.on(
        Kind::Coding,
        coding::VERIFY,
        json!({"status": "succeeded", "checks": [
            {"id": "build", "status": "done", "evidence": "npm run build: done"},
            {"id": "tests", "status": "done", "evidence": "npm test: all passed"},
            {"id": "lint", "status": "n/a", "evidence": "the project declares no linter"},
            {"id": "run", "status": "done", "evidence": "moved a booking on the page"},
            {"id": "logs", "status": "done", "evidence": "read the log: one info line"},
            {"id": "traces", "status": "n/a", "evidence": "the project has no tracing"},
            {"id": "data", "status": "done", "evidence": "read the data file back after the move"}
        ]}),
    );
    f.agent.on(
        Kind::Coding,
        coding::SELF_REVIEW,
        json!({"status": "succeeded", "review_approved": true, "document": "Diff summary: move added.", "checks": checks(coding::SELF_REVIEW)}),
    );
}

/// A debug hand-off that finds the root cause, fixes it and adds its own regression test (as
/// `dbg-01a25083` added `test/port-binding.test.js`). `question` parks it on the person at
/// intake first: a hand-off's intake never asks the person a question (its facts are Tamma's
/// own), so it parks the way a hand-off still can, its intake step failing the same way three
/// times in a row; the person's "try again" lets it go on.
fn script_debug_hunt(f: &Fx, question: bool) {
    script_debug_hunt_taking(f, question, 0);
}

/// [`script_debug_hunt`] whose fix step's test run takes `fix_ms` of working time.
fn script_debug_hunt_taking(f: &Fx, question: bool, fix_ms: i64) {
    let a = &f.agent;
    if question {
        for _ in 0..3 {
            a.on(Kind::Debug, debug::INTAKE, json!({"status": "failed"}));
        }
    }
    a.on(
        Kind::Debug,
        debug::INTAKE,
        json!({"status": "succeeded", "document": "The move test fails.", "environment": "local", "verdict": "ready"}),
    );
    a.on(
        Kind::Debug,
        debug::GATHER,
        json!({"status": "succeeded", "document": "Logs show EADDRINUSE.", "evidence": "enough", "checks": debug_checks(debug::GATHER)}),
    );
    a.on(
        Kind::Debug,
        debug::REPRODUCE,
        json!({"status": "succeeded", "document": "npm test: fails", "reproduced": true, "checks": debug_checks(debug::REPRODUCE)}),
    );
    a.on(
        Kind::Debug,
        debug::HYPOTHESIZE,
        json!({"status": "succeeded", "document": "h1: fixed port; h2: stale build.", "hypotheses": [
            {"rank": 1, "text": "tests share a fixed port", "evidence_for": "EADDRINUSE", "evidence_against": "none", "experiment": "run two servers"},
            {"rank": 2, "text": "stale build", "evidence_for": "none", "evidence_against": "clean build", "experiment": "rebuild"}
        ]}),
    );
    a.on(
        Kind::Debug,
        debug::EXPERIMENT,
        json!({"status": "succeeded", "document": "Two servers: EADDRINUSE.", "instrumentation_added": false,
            "results": [{"id": "h1", "prediction": "the second fails", "variables": 1, "result": "confirmed", "evidence": "EADDRINUSE"}]}),
    );
    a.on(
        Kind::Debug,
        debug::ROOT_CAUSE,
        json!({"status": "succeeded", "document": "ROOT CAUSE: the server listens on a fixed port.",
            "sections": ["cause", "evidence", "ruled_out", "blast_radius", "instrumentation", "observability_followups"]}),
    );
    a.on(
        Kind::Debug,
        debug::ROOT_CAUSE_REVIEW,
        json!({"status": "succeeded", "document": "The evidence confirms it.", "review_approved": true}),
    );
    a.on_with_files(
        Kind::Debug,
        debug::FIX,
        json!({"status": "succeeded", "document": "Listen on port 0.", "repro_passed": true, "checks": [
            {"check": "error_handling", "status": "done", "commands": ["npm test"]},
            {"check": "logging", "status": "done", "commands": ["npm test"]},
            {"check": "tracing", "status": "not_applicable", "commands": []},
            {"check": "regression_test", "status": "done", "commands": ["npm test"]},
            {"check": "failure_path_tests", "status": "done", "commands": ["npm test"]}
        ]}),
        &[
            ("src/server.js", "exports.listen = (app) => app.listen(0);\n"),
            (
                "test/port-binding.test.js",
                "const test = require('node:test');\ntest('two servers start side by side', () => {});\n",
            ),
        ],
    );
    a.on(
        Kind::Debug,
        debug::VERIFY,
        json!({"status": "succeeded", "document": "Repro passes; logs clean.", "repro_passed": true,
            "matches_root_cause": true, "masking": [], "checks": debug_checks(debug::VERIFY)}),
    );
    a.on(
        Kind::Debug,
        debug::REVIEW,
        json!({"status": "succeeded", "document": "Approved.", "review_approved": true}),
    );
    // Its fix step runs the tests (passing); verify reuses that verified pass on the unchanged
    // worktree instead of running the test command a second time.
    f.runner.push_taking(0, PASS, fix_ms);
}

// ---------------------------------------------------------------------------------------
// P0 (1): a debug run that escalates ends the coding run escalated, never a retry.

/// `dbg-01a250a9`: gather got the same result three times, the person answered, and it got the
/// same result again: `escalated` / `same_result_after_answer`.
fn script_debug_that_escalates(f: &Fx) {
    f.agent.on(
        Kind::Debug,
        debug::INTAKE,
        json!({"status": "succeeded", "document": "The move test fails.", "environment": "local", "verdict": "ready"}),
    );
    // No checks: the same `evidence_missing` result every time.
    for _ in 0..(debug::MAX_SAME_RESULTS + 1) {
        f.agent.on(
            Kind::Debug,
            debug::GATHER,
            json!({"status": "succeeded", "document": "Logs.", "evidence": "enough"}),
        );
    }
}

/// A debug run that ends without a root cause does not end the coding run, and green does
/// not run again the same way: nothing answers the `needs_debug` wait for the person. It goes
/// to them with its card and a note naming the debug run and how it ended; their stop ends
/// the run, answered by them.
#[test]
fn a_debug_run_that_escalates_leaves_the_coding_run_to_the_person_instead_of_retrying_green() {
    let f = fx();
    let wf = f.open();
    script_design_red(&f);
    for _ in 0..coding::DEFAULT_MAX_GREEN_ATTEMPTS {
        failing_green(&f);
    }
    script_debug_that_escalates(&f);
    // Were green to run again (the old retry), it would get this turn.
    green(&f, &[(CODE_FILE, CODE)], None);
    let id = f.start(&wf);
    let child = debug_runs(&wf)
        .pop()
        .expect("the hand-off started a debug run");
    let child_id = child["run_id"].as_str().unwrap().to_owned();
    assert_eq!(
        get(&wf, &child_id)["wait"]["reason_code"],
        debug::REPEATING,
        "{child}"
    );
    // The person tells it what to change; it gets the same result again and escalates.
    respond(
        &wf,
        &child_id,
        "more_info",
        Some("Read the server log first."),
    );
    let child = get(&wf, &child_id);
    assert_eq!(child["status"], "escalated", "{child}");
    assert_eq!(child["outcome_code"], "same_result_after_answer");

    let run = get(&wf, &id);
    assert_eq!(run["status"], "active", "status {}", run["status"]);
    assert_eq!(run["waiting_for_you"], true, "status {}", run["status"]);
    assert_eq!(run["wait"]["reason_code"], coding::NEEDS_DEBUG, "status {}", run["status"]);
    // Nothing answered the wait: no `abort`, no `retry` with a made-up root cause.
    let answered = |f: &Fx| -> Vec<Value> {
        f.h.events_of("DEVRUN.RUN.ANSWERED")
            .into_iter()
            .filter(|e| e["runId"] == id.as_str())
            .collect()
    };
    assert!(answered(&f).is_empty(), "{:?}", answered(&f));
    // Another drive does not answer it either.
    let _ = wf.devrun_drive(&id);
    assert!(answered(&f).is_empty(), "{:?}", answered(&f));
    assert_eq!(get(&wf, &id)["waiting_for_you"], true);
    // Green never ran again, and nothing re-entered it as `root_cause_given`.
    assert_eq!(
        f.calls(Kind::Coding, coding::GREEN).len(),
        coding::DEFAULT_MAX_GREEN_ATTEMPTS as usize
    );
    assert!(f
        .h
        .events_of("DEVRUN.RUN.STEPPED")
        .iter()
        .all(|e| e["rerunReason"] != "root_cause_given"));
    // The person is told, in the thread, which debug run ended and how.
    assert!(
        f.h.events_of("ORC.MESSAGE.APPENDED").iter().any(|e| {
            let t = e["text"].as_str().unwrap_or_default();
            t.contains(&child_id) && t.contains("same_result_after_answer")
        }),
        "no note named the debug run"
    );
    // Their stop ends the run, answered by them.
    let wait_id = run["wait"]["wait_id"].clone();
    wf.devruns_respond(
        json!({"run_id": id, "wait_id": wait_id, "choice": coding::CHOICE_ABORT}),
        "local:test",
    )
    .unwrap();
    let _ = wf.devrun_drive(&id);
    let done = get(&wf, &id);
    assert_eq!(done["status"], "escalated", "status {}", done["status"]);
    assert_eq!(done["answered_by"], "person", "status {}", done["status"]);
    let answered = answered(&f);
    assert_eq!(answered.len(), 1, "{} answered", answered.len());
    assert_eq!(answered[0]["choice"], coding::CHOICE_ABORT);
    assert_eq!(answered[0]["answeredBy"], "person");
}

// ---------------------------------------------------------------------------------------
// P0 (2): green ⇄ debug is capped, and debug's steps and time are the coding run's.

/// A green attempt that changes the red test without a reason, and passes. A wave of these is
/// never handed to debugging (the edit is decided instead: `devruns.rs`
/// `passing_green_that_edits_the_red_tests_goes_to_the_orchestrator_not_to_debugging`).
fn silent_red_edit(f: &Fx) {
    green(f, &[(CODE_FILE, CODE), (RED_FILE, RED_TEST_WEAKENED)], None);
    f.runner.push(0, PASS);
}

/// A wave of green attempts that edit the red test without a reason, then fail their tests: the
/// last attempt failed, so debugging takes it; its failure is mostly the edit
/// (`red_tests_edited`), which tells a second wave of it apart from failing tests.
fn edits_then_fails(f: &Fx) {
    for _ in 1..coding::DEFAULT_MAX_GREEN_ATTEMPTS {
        silent_red_edit(f);
    }
    failing_green(f);
}

#[test]
fn the_same_failure_after_a_debug_round_escalates_without_a_second_debug_run() {
    let f = fx();
    let wf = f.open();
    script_design_red(&f);
    // Wave 1: green edits the red test without a reason, then its tests fail.
    edits_then_fails(&f);
    script_debug_hunt(&f, false);
    // Wave 2, after the debug round: the same failure again.
    edits_then_fails(&f);
    let id = f.start(&wf);
    let run = get(&wf, &id);
    assert_eq!(run["status"], "escalated", "{run}");
    assert_eq!(
        run["outcome_code"],
        coding::REPEATING_DEBUG_HANDOFF,
        "status {}", run["status"]
    );
    assert_eq!(debug_runs(&wf).len(), 1, "no second debug run");
    assert_eq!(
        f.calls(Kind::Coding, coding::GREEN).len(),
        2 * coding::DEFAULT_MAX_GREEN_ATTEMPTS as usize
    );
    // Debug's own regression test is a new file: not frozen, never a red test edit.
    assert!(f.repo.join("test/port-binding.test.js").exists());
}

#[test]
fn a_third_debug_hand_off_escalates_even_for_a_new_failure() {
    let f = fx();
    let wf = f.open();
    script_design_red(&f);
    // Round 1: the tests fail.
    for _ in 0..coding::DEFAULT_MAX_GREEN_ATTEMPTS {
        failing_green(&f);
    }
    script_debug_hunt(&f, false);
    // Round 2: green edits the red test without a reason, then its tests fail.
    edits_then_fails(&f);
    script_debug_hunt(&f, false);
    // Round 3: the tests fail again (a failure other than round 2's).
    for _ in 0..coding::DEFAULT_MAX_GREEN_ATTEMPTS {
        failing_green(&f);
    }
    let id = f.start(&wf);
    let run = get(&wf, &id);
    assert_eq!(run["status"], "escalated", "{run}");
    assert_eq!(run["outcome_code"], coding::DEBUG_ROUNDS_SPENT, "{run}");
    let debugs = debug_runs(&wf);
    assert_eq!(
        debugs.len(),
        coding::MAX_DEBUG_ROUNDS as usize,
        "{debugs:?}"
    );
    assert!(debugs.iter().all(|d| d["status"] == "completed"));
}

/// The steps the coding run took on its own before the hand-off: design, red, three greens.
const OWN_STEPS: u64 = 2 + coding::DEFAULT_MAX_GREEN_ATTEMPTS as u64;

#[test]
fn a_debug_runs_steps_and_working_time_count_against_the_coding_run() {
    let f = fx();
    let wf = f.open();
    script_design_red(&f);
    for _ in 0..coding::DEFAULT_MAX_GREEN_ATTEMPTS {
        failing_green(&f);
    }
    // Debugging works two hours and a minute (its fix step's test run): past the coding
    // run's working time.
    script_debug_hunt_taking(&f, false, coding::MAX_WORK_MS + 60_000);
    green(&f, &[(CODE_FILE, CODE)], None);
    script_rest(&f);
    let id = f.start(&wf);
    let child = debug_runs(&wf).pop().unwrap();
    assert_eq!(child["status"], "completed", "{child}");
    let child_steps = child["step_seq"].as_u64().unwrap();

    // The hand-off retried with the root cause, and the time debugging worked is the coding
    // run's: it asks the person before green runs again.
    let run = get(&wf, &id);
    assert_eq!(run["status"], "active", "status {}", run["status"]);
    assert_eq!(
        run["wait"]["reason_code"],
        debug::STEP_LIMIT_REACHED,
        "status {}", run["status"]
    );
    let question = run["wait"]["question"].as_str().unwrap();
    assert!(
        question.contains("121 minutes of work, its debug runs included"),
        "{question}"
    );
    // Its steps count too: the coding run's own and the debug run's.
    assert!(
        question.contains(&format!("took {} steps", OWN_STEPS + child_steps)),
        "{question}"
    );
    assert_eq!(
        f.calls(Kind::Coding, coding::GREEN).len(),
        coding::DEFAULT_MAX_GREEN_ATTEMPTS as usize,
        "green waits for the person"
    );
    // Told to go on, it finishes; debug's new regression test never counted as a red edit.
    respond(
        &wf,
        &id,
        coding::CHOICE_MORE_INFO,
        Some("Go on with the root cause."),
    );
    let run = get(&wf, &id);
    assert_eq!(run["status"], "completed", "{run}");
    assert_eq!(run["summary"]["red_tests_sha256"], red_hash_of(RED_TEST));
    assert!(f.repo.join("test/port-binding.test.js").exists());
}

/// Time a debug run spends waiting on the person is not work: three hours at its question
/// leave the coding run's budget alone.
#[test]
fn time_a_debug_run_waits_on_the_person_is_not_charged() {
    let f = fx();
    let wf = f.open();
    script_design_red(&f);
    for _ in 0..coding::DEFAULT_MAX_GREEN_ATTEMPTS {
        failing_green(&f);
    }
    script_debug_hunt(&f, true);
    green(&f, &[(CODE_FILE, CODE)], None);
    script_rest(&f);
    let id = f.start(&wf);
    let child_id = debug_runs(&wf).pop().unwrap()["run_id"]
        .as_str()
        .unwrap()
        .to_owned();
    f.h.clock.advance(3 * 60 * 60 * 1_000);
    respond(&wf, &child_id, "more_info", None);
    assert_eq!(get(&wf, &child_id)["status"], "completed");
    let run = get(&wf, &id);
    assert_eq!(run["status"], "completed", "{run}");
}

/// The step right before the hand-off's wait is timed when it ends (not by the next step), and
/// the time between steps (a restart, a pause for account limits) never is.
#[test]
fn the_last_step_before_a_wait_is_timed_and_pauses_between_steps_are_not() {
    let f = fx();
    let wf = f.open();
    script_design_red(&f);
    failing_green(&f);
    failing_green(&f);
    // The third green's test run takes two hours and a minute; it ends in the hand-off's wait.
    green(&f, &[(CODE_FILE, CODE)], None);
    f.runner.push_taking(1, FAIL, coding::MAX_WORK_MS + 60_000);
    script_debug_hunt(&f, true);
    let id = f.start(&wf);
    assert_eq!(get(&wf, &id)["wait"]["reason_code"], coding::NEEDS_DEBUG);
    let child_id = debug_runs(&wf).pop().unwrap()["run_id"]
        .as_str()
        .unwrap()
        .to_owned();
    // Hours pass between steps (the debug run's question): not charged either.
    f.h.clock.advance(5 * 60 * 60 * 1_000);
    respond(&wf, &child_id, "more_info", None);
    let run = get(&wf, &id);
    assert_eq!(
        run["wait"]["reason_code"],
        debug::STEP_LIMIT_REACHED,
        "status {}", run["status"]
    );
    let question = run["wait"]["question"].as_str().unwrap();
    assert!(question.contains("(121 minutes of work"), "{question}");
}

#[test]
fn one_debug_round_still_has_room_to_finish() {
    let f = fx();
    let wf = f.open();
    script_design_red(&f);
    for _ in 0..coding::DEFAULT_MAX_GREEN_ATTEMPTS {
        failing_green(&f);
    }
    script_debug_hunt(&f, false);
    green(&f, &[(CODE_FILE, CODE)], None);
    script_rest(&f);
    let id = f.start(&wf);
    let run = get(&wf, &id);
    assert_eq!(run["status"], "completed", "{run}");
    assert_eq!(run["summary"]["debug_rounds"], 1);
}

// ---------------------------------------------------------------------------------------
// P0 (3): a reason survives a flaky run, and Tamma restores red tests nobody may change.

/// `seq=4` → `seq=5`: green fixes AC-10's wrong line and says why, the run after it fails on a
/// port another test held; the next attempt passes all tests without touching the test or
/// repeating the reason. It goes to the reviewer with `seq=4`'s reason.
#[test]
fn a_reason_given_before_a_flaky_run_takes_the_change_to_the_reviewer() {
    let f = fx();
    let wf = f.open();
    script_design_red(&f);
    green(
        &f,
        &[(CODE_FILE, CODE), (RED_FILE, RED_TEST_FIXED)],
        Some(REASON),
    );
    f.runner.push(1, FLAKY_PORT);
    green(&f, &[], None);
    f.runner.push(0, PASS);
    f.agent.on(
        Kind::Coding,
        coding::RED_REVIEW,
        json!({"status": "succeeded", "document": "The test was wrong; the fix keeps AC-10.", "review_approved": true}),
    );
    script_rest(&f);
    let id = f.start(&wf);
    let run = get(&wf, &id);
    assert_eq!(run["status"], "completed", "{run}");
    let reviews = f.calls(Kind::Coding, coding::RED_REVIEW);
    assert_eq!(reviews.len(), 1, "the change went to the reviewer");
    assert!(
        reviews[0].contains("asserted data.length === 2"),
        "{}",
        reviews[0]
    );
    assert_eq!(f.calls(Kind::Coding, coding::GREEN).len(), 2);
    assert!(f
        .h
        .events_of("DEVRUN.RUN.STEPPED")
        .iter()
        .all(|e| e["rerunReason"] != "red_tests_edited"));
    assert_eq!(f.read(RED_FILE), RED_TEST_FIXED);
}

/// A red test file edited without a reason: Tamma restores it (new and untracked, as red wrote
/// it) before green runs again, names it, and keeps green's code.
#[test]
fn an_unexplained_edit_of_an_untracked_red_test_is_restored_by_tamma() {
    let f = fx();
    let wf = f.open();
    script_design_red(&f);
    silent_red_edit(&f);
    // The next attempt changes nothing: the restored file passes with the code.
    green(&f, &[], None);
    f.runner.push(0, PASS);
    script_rest(&f);
    let id = f.start(&wf);
    let run = get(&wf, &id);
    assert_eq!(run["status"], "completed", "{run}");
    let greens = f.calls(Kind::Coding, coding::GREEN);
    assert_eq!(greens.len(), 2);
    assert!(
        greens[1].contains(&format!(
            "{} (`{RED_FILE}`) to their red version",
            coding::RED_TESTS_RESTORED
        )),
        "{}",
        greens[1]
    );
    assert!(!greens[1].contains(coding::RED_TESTS_EDITED_NOTE));
    // Red's exact bytes, in no commit (only marked to add, as in the benchmark: nothing in
    // git held them); green's code stays.
    assert_eq!(f.read(RED_FILE), RED_TEST);
    assert_eq!(git(&f.repo, &["ls-tree", "HEAD", "--", RED_FILE]), "");
    assert_eq!(f.read(CODE_FILE), CODE);
    assert_eq!(run["summary"]["red_tests_sha256"], red_hash_of(RED_TEST));
}

/// The reviewer rejects green's change to a red test: Tamma restores it, so green is never
/// stuck asked to restore what it cannot.
#[test]
fn a_rejected_red_test_change_is_restored_by_tamma() {
    let f = fx();
    let wf = f.open();
    script_design_red(&f);
    green(
        &f,
        &[(CODE_FILE, CODE), (RED_FILE, RED_TEST_WEAKENED)],
        Some("The race test is too strict."),
    );
    f.runner.push(0, PASS);
    f.agent.on(
        Kind::Coding,
        coding::RED_REVIEW,
        json!({"status": "succeeded", "document": "The change drops AC-10's checks.", "review_approved": false}),
    );
    green(&f, &[], None);
    f.runner.push(0, PASS);
    script_rest(&f);
    let id = f.start(&wf);
    let run = get(&wf, &id);
    assert_eq!(run["status"], "completed", "{run}");
    let greens = f.calls(Kind::Coding, coding::GREEN);
    assert_eq!(greens.len(), 2);
    assert!(
        greens[1].contains(coding::RED_TESTS_RESTORED) && greens[1].contains(RED_FILE),
        "{}",
        greens[1]
    );
    assert!(!greens[1].contains(coding::RED_CHANGE_REJECTED_NOTE));
    assert_eq!(f.read(RED_FILE), RED_TEST);
    assert_eq!(f.read(CODE_FILE), CODE);
    assert_eq!(run["summary"]["red_tests_sha256"], red_hash_of(RED_TEST));
}

/// After `seq=4`'s reason, a second edit without one is not covered by it: still
/// `red_tests_edited`, never the reviewer, and Tamma restores red's tests.
#[test]
fn a_silent_second_edit_after_a_reason_is_still_refused() {
    let f = fx();
    let wf = f.open();
    script_design_red(&f);
    green(
        &f,
        &[(CODE_FILE, CODE), (RED_FILE, RED_TEST_FIXED)],
        Some(REASON),
    );
    f.runner.push(1, FLAKY_PORT);
    // Edited again, differently, with no reason.
    silent_red_edit(&f);
    green(&f, &[], None);
    f.runner.push(0, PASS);
    script_rest(&f);
    let id = f.start(&wf);
    let run = get(&wf, &id);
    assert_eq!(run["status"], "completed", "{run}");
    assert!(f.calls(Kind::Coding, coding::RED_REVIEW).is_empty());
    let stepped: Vec<Value> =
        f.h.events_of("DEVRUN.RUN.STEPPED")
            .into_iter()
            .filter(|e| e["rerunReason"] == "red_tests_edited")
            .collect();
    assert_eq!(stepped.len(), 1, "{stepped:?}");
    let greens = f.calls(Kind::Coding, coding::GREEN);
    assert_eq!(greens.len(), 3);
    assert!(
        greens[2].contains(coding::RED_TESTS_RESTORED),
        "{}",
        greens[2]
    );
    assert_eq!(f.read(RED_FILE), RED_TEST);
    assert_eq!(run["summary"]["red_tests_sha256"], red_hash_of(RED_TEST));
}

/// Green's brief names every frozen red file, as the debug hand-off does.
#[test]
fn greens_brief_names_the_frozen_red_files() {
    let f = fx();
    let wf = f.open();
    script_design_red(&f);
    green(&f, &[(CODE_FILE, CODE)], None);
    f.runner.push(0, PASS);
    script_rest(&f);
    f.start(&wf);
    let greens = f.calls(Kind::Coding, coding::GREEN);
    assert!(
        greens[0].contains("The red tests (frozen)") && greens[0].contains(RED_FILE),
        "{}",
        greens[0]
    );
    assert!(greens[0].contains("a new test file you add is not frozen"));
}

/// Green's test run swaps a red test file for a symlink out of the worktree, and a red test's
/// folder for a symlinked one. Tamma never writes through either: it puts a real file back in
/// the symlinked file's place, leaves the file under the symlinked folder, and says so (it
/// does not claim to have restored every file).
#[cfg(unix)]
#[test]
fn red_tests_behind_symlinks_are_never_written_through() {
    const NESTED: &str = "test/nested/move-length.test.js";
    let f = fx();
    let wf = f.open();
    let outside = tempfile::tempdir().unwrap();
    let out = outside.path().to_path_buf();
    f.agent.on(
        Kind::Coding,
        coding::DESIGN,
        json!({"status": "succeeded", "document": "Design: move in one transaction.", "checks": checks(coding::DESIGN)}),
    );
    f.agent.on_with_files(
        Kind::Coding,
        coding::RED,
        json!({"status": "succeeded", "fail_reason": "assertion", "document": "Two failing tests.", "checks": checks(coding::RED)}),
        &[(RED_FILE, RED_TEST), (NESTED, RED_TEST)],
    );
    f.runner.push(0, BASE);
    f.runner.push(1, RED_RUN);
    green(&f, &[(CODE_FILE, CODE)], None);
    let (repo, o) = (f.repo.clone(), out.clone());
    f.runner.push_doing(0, PASS, move || {
        use std::os::unix::fs::symlink;
        std::fs::write(o.join("outside.test.js"), RED_TEST_WEAKENED).unwrap();
        std::fs::remove_file(repo.join(RED_FILE)).unwrap();
        symlink(o.join("outside.test.js"), repo.join(RED_FILE)).unwrap();
        std::fs::create_dir_all(o.join("nested")).unwrap();
        std::fs::write(o.join("nested/move-length.test.js"), RED_TEST_WEAKENED).unwrap();
        std::fs::remove_dir_all(repo.join("test/nested")).unwrap();
        symlink(o.join("nested"), repo.join("test/nested")).unwrap();
    });
    green(&f, &[], None);
    f.runner.push(0, PASS);
    let id = f.start(&wf);
    let greens = f.calls(Kind::Coding, coding::GREEN);
    assert!(greens.len() >= 2, "{}", get(&wf, &id));
    let note = &greens[1];
    assert!(
        note.contains(&format!("{} (`{RED_FILE}`)", coding::RED_TESTS_RESTORED)),
        "{note}"
    );
    assert!(
        note.contains(&format!("Tamma did not restore `{NESTED}`")),
        "{note}"
    );
    assert!(
        !note.contains(&format!("`{RED_FILE}`, `{NESTED}`")),
        "{note}"
    );
    // Nothing outside the worktree was written; the symlinked file is a real file again.
    assert_eq!(
        std::fs::read_to_string(out.join("outside.test.js")).unwrap(),
        RED_TEST_WEAKENED
    );
    assert_eq!(
        std::fs::read_to_string(out.join("nested/move-length.test.js")).unwrap(),
        RED_TEST_WEAKENED
    );
    let file = f.repo.join(RED_FILE);
    assert!(!std::fs::symlink_metadata(&file)
        .unwrap()
        .file_type()
        .is_symlink());
    assert_eq!(f.read(RED_FILE), RED_TEST);
}

/// Red's inline tests sit beside product code (`src/extra.rs`). Green changes that code and
/// weakens the tests without a reason: Tamma restores the plain test file, never red's copy of
/// the inline one (it would undo green's code), and names the inline file for green to fix.
#[test]
fn product_code_beside_inline_red_tests_is_never_restored_over() {
    const EXTRA: &str = "extra.rs";
    const INLINE: &str = "pub fn extra() -> u8 { 1 }\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn extra_is_two() {\n        assert_eq!(super::extra(), 2);\n    }\n}\n";
    let path = format!("src/{EXTRA}");
    let recoded = INLINE.replace("{ 1 }", "{ 2 }");
    let weakened = recoded.replace("assert_eq!(super::extra(), 2);", "");
    let f = fx();
    let wf = f.open();
    f.agent.on(
        Kind::Coding,
        coding::DESIGN,
        json!({"status": "succeeded", "document": "Design: move in one transaction.", "checks": checks(coding::DESIGN)}),
    );
    f.agent.on_with_files(
        Kind::Coding,
        coding::RED,
        json!({"status": "succeeded", "fail_reason": "assertion", "document": "Two failing tests.", "checks": checks(coding::RED)}),
        &[(RED_FILE, RED_TEST), (&path, INLINE)],
    );
    f.runner.push(0, BASE);
    f.runner.push(1, RED_RUN);
    green(
        &f,
        &[
            (CODE_FILE, CODE),
            (RED_FILE, RED_TEST_WEAKENED),
            (&path, &weakened),
        ],
        None,
    );
    f.runner.push(0, PASS);
    // The next attempt changes nothing; its test run sees the worktree as Tamma left it.
    green(&f, &[], None);
    let seen = Arc::new(Mutex::new(String::new()));
    let (repo, at, s) = (f.repo.clone(), path.clone(), seen.clone());
    f.runner.push_doing(0, PASS, move || {
        *s.lock().unwrap() = std::fs::read_to_string(repo.join(&at)).unwrap();
    });
    let _ = f.start(&wf);
    let greens = f.calls(Kind::Coding, coding::GREEN);
    assert!(greens.len() >= 2);
    let note = &greens[1];
    assert!(
        note.contains(&format!("{} (`{RED_FILE}`)", coding::RED_TESTS_RESTORED)),
        "{note}"
    );
    assert!(
        note.contains(&format!("Tamma did not restore `{path}`")),
        "{note}"
    );
    assert_eq!(
        *seen.lock().unwrap(),
        weakened,
        "green's code above the tests is kept"
    );
}

// ---------------------------------------------------------------------------------------
// End to end: the work run (`adl.issue-to-pr`) never starts another coding run on its own
// when its coding run escalated or the person stopped it.

fn coding_runs(wf: &Workflows) -> Vec<Value> {
    devruns(wf)
        .into_iter()
        .filter(|r| r["kind"] == "coding")
        .collect()
}

/// The work run waits on an escalation task for the person: it offers no accept, and no
/// second coding run (`/c1`) started.
fn assert_work_escalated(wf: &Workflows, work: &str, code: &str) -> Value {
    let runs = coding_runs(wf);
    assert_eq!(runs.len(), 1, "no continuation started: {runs:?}");
    assert_eq!(runs[0]["status"], "escalated", "{}", runs[0]);
    assert_eq!(runs[0]["outcome_code"], code, "{}", runs[0]);
    let task = pending_task(wf, work);
    assert_eq!(task["kind"], "escalation", "{task}");
    assert_eq!(task["subject"]["evidence"]["can_accept"], false, "{task}");
    assert!(
        task["title"].as_str().unwrap_or_default().contains(code),
        "{task}"
    );
    assert_ne!(status(wf, work)["status"], "completed");
    task
}

/// The debug hand-off that found no root cause sends nothing: no `abort` (ending the run is
/// the person's), no `retry`. The coding run's `needs_debug` wait stays open and is the
/// person's, with its card; the work is not done and is not escalated for them. Their stop
/// is what is sent, answered by them, and only then does the work run escalate.
#[test]
fn a_debug_hand_off_without_a_root_cause_leaves_the_decision_to_the_person() {
    let f = fx();
    let wf = f.open();
    script_design_red(&f);
    for _ in 0..coding::DEFAULT_MAX_GREEN_ATTEMPTS {
        failing_green(&f);
    }
    script_debug_that_escalates(&f);
    let work = f.start_work(&wf);
    let child = debug_runs(&wf).pop().unwrap();
    let child_id = child["run_id"].as_str().unwrap().to_owned();
    respond(
        &wf,
        &child_id,
        "more_info",
        Some("Read the server log first."),
    );
    let _ = wf.drive(&work);
    assert_eq!(get(&wf, &child_id)["status"], "escalated");
    let coding_run = coding_runs(&wf).pop().unwrap();
    let id = coding_run["run_id"].as_str().unwrap().to_owned();
    assert_eq!(coding_run["status"], "active", "status {}", coding_run["status"]);
    assert_eq!(coding_run["waiting_for_you"], true, "status {}", coding_run["status"]);
    assert!(coding_run["held_for"].is_null(), "status {}", coding_run["status"]);
    assert_eq!(
        coding_run["wait"]["reason_code"],
        coding::NEEDS_DEBUG,
        "status {}", coding_run["status"]
    );
    assert!(
        f.h.events_of("DEVRUN.RUN.ANSWERED")
            .iter()
            .all(|e| e["runId"] != id.as_str()),
        "the hand-off answered the wait"
    );
    assert_ne!(status(&wf, &work)["status"], "completed");
    assert!(
        f.h.events_of("WORKFLOW.LIFECYCLE.ESCALATED").is_empty(),
        "the work escalated before the person decided"
    );
    // The person has an open question in the main chat: what the debug run tried (names
    // only), what blocks, what Tamma recommends, and the wait's own two choices.
    let asked: Vec<String> =
        f.h.events_of("ORC.MESSAGE.APPENDED")
            .iter()
            .filter(|e| e["runId"] == id.as_str())
            .map(|e| e["text"].as_str().unwrap_or_default().to_owned())
            .filter(|t| t.contains("Debugging ended without a confirmed root cause"))
            .collect();
    assert_eq!(asked.len(), 1, "{} asked", asked.len());
    let q = &asked[0];
    for part in [
        "Tried: ",
        "Blocking: debug run ",
        "Recommended: ",
        &child_id,
        "same_result_after_answer",
        "Continue with my direction (write it as the answer) (retry)",
        "Stop the run (abort)",
    ] {
        assert!(q.contains(part), "{part} missing");
    }
    assert!(
        !q.to_lowercase().contains("root cause as"),
        "asks for a root cause"
    );
    // Another drive asks nothing more and answers nothing: no second note, no second
    // `DEVRUN.RUN.WAITING` for the wait.
    let waiting = |f: &Fx| {
        f.h.events_of("DEVRUN.RUN.WAITING")
            .iter()
            .filter(|e| e["runId"] == id.as_str() && e["reasonCode"] == coding::NEEDS_DEBUG)
            .count()
    };
    let notes = |f: &Fx| {
        f.h.events_of("ORC.MESSAGE.APPENDED")
            .iter()
            .filter(|e| e["runId"] == id.as_str())
            .filter(|e| {
                e["text"]
                    .as_str()
                    .unwrap_or_default()
                    .contains("Debugging ended without a confirmed root cause")
            })
            .count()
    };
    let (waits_before, notes_before) = (waiting(&f), notes(&f));
    assert_eq!(notes_before, 1);
    let _ = wf.drive(&work);
    let _ = wf.devrun_drive(&id);
    let _ = wf.devrun_drive(&id);
    assert_eq!(waiting(&f), waits_before, "a second WAITING for the same wait");
    assert_eq!(notes(&f), 1, "a second question for the same wait");
    assert!(f
        .h
        .events_of("DEVRUN.RUN.ANSWERED")
        .iter()
        .all(|e| e["runId"] != id.as_str()));
    // The person stops the run: that is what is sent, and the work run takes it from there.
    respond(&wf, &id, coding::CHOICE_ABORT, None);
    let _ = wf.drive(&work);
    let stopped = get(&wf, &id);
    assert_eq!(stopped["answered_by"], "person", "status {}", stopped["status"]);
    let answered: Vec<Value> =
        f.h.events_of("DEVRUN.RUN.ANSWERED")
            .into_iter()
            .filter(|e| e["runId"] == id.as_str())
            .collect();
    assert_eq!(answered.len(), 1, "{} answered", answered.len());
    assert_eq!(answered[0]["choice"], coding::CHOICE_ABORT);
    assert_eq!(answered[0]["answeredBy"], "person");
    assert_work_escalated(&wf, &work, coding::NEEDS_DEBUG);
}

/// After a debug run with no root cause, the person may go on with a direction instead: it
/// is sent as `retry` with their text, answered by them, and green runs again with it.
#[test]
fn after_a_debug_run_with_no_root_cause_the_persons_direction_goes_back_to_green() {
    let f = fx();
    let wf = f.open();
    script_design_red(&f);
    for _ in 0..coding::DEFAULT_MAX_GREEN_ATTEMPTS {
        failing_green(&f);
    }
    script_debug_that_escalates(&f);
    green(&f, &[(CODE_FILE, CODE)], None);
    script_rest(&f);
    let id = f.start(&wf);
    let child_id = debug_runs(&wf).pop().unwrap()["run_id"]
        .as_str()
        .unwrap()
        .to_owned();
    respond(
        &wf,
        &child_id,
        "more_info",
        Some("Read the server log first."),
    );
    let run = get(&wf, &id);
    assert_eq!(run["waiting_for_you"], true, "status {}", run["status"]);
    // An empty direction is asked again (refused), never sent.
    let empty =
        json!({"run_id": id, "wait_id": run["wait"]["wait_id"], "choice": coding::CHOICE_RETRY});
    assert!(wf.devruns_respond(empty, "local:test").is_err());
    // The person's text never passes for the hand-off's root-cause reference.
    let posing = json!({"run_id": id, "wait_id": run["wait"]["wait_id"], "choice": coding::CHOICE_RETRY,
        "note": format!("{}abc", coding::ROOT_CAUSE_REF)});
    assert!(wf.devruns_respond(posing, "local:test").is_err());
    let direction = "Move the booking inside one transaction.";
    respond(&wf, &id, coding::CHOICE_RETRY, Some(direction));
    let answered: Vec<Value> =
        f.h.events_of("DEVRUN.RUN.ANSWERED")
            .into_iter()
            .filter(|e| e["runId"] == id.as_str())
            .collect();
    assert_eq!(answered.len(), 1, "{} answered", answered.len());
    assert_eq!(answered[0]["choice"], coding::CHOICE_RETRY);
    assert_eq!(answered[0]["answeredBy"], "person");
    let greens = f.calls(Kind::Coding, coding::GREEN);
    assert_eq!(
        greens.len(),
        coding::DEFAULT_MAX_GREEN_ATTEMPTS as usize + 1
    );
    assert!(
        greens.last().unwrap().contains(direction),
        "green {} lacks the direction",
        greens.len()
    );
}

/// Only Tamma's own debug hand-off answers as `debug_handoff` (the one sender whose answer is
/// a root cause). An answer from outside never names its sender: one that tries is refused,
/// whether it carries a direction or the hand-off's root-cause reference.
#[test]
fn an_outside_answer_can_never_claim_to_be_the_debug_hand_off() {
    let f = fx();
    let wf = f.open();
    script_design_red(&f);
    for _ in 0..coding::DEFAULT_MAX_GREEN_ATTEMPTS {
        failing_green(&f);
    }
    script_debug_that_escalates(&f);
    let id = f.start(&wf);
    let child_id = debug_runs(&wf).pop().unwrap()["run_id"]
        .as_str()
        .unwrap()
        .to_owned();
    respond(
        &wf,
        &child_id,
        "more_info",
        Some("Read the server log first."),
    );
    let run = get(&wf, &id);
    assert_eq!(run["wait"]["reason_code"], coding::NEEDS_DEBUG, "status {}", run["status"]);
    for field in ["by", "answered_by", "answeredBy"] {
        for note in [
            "Move the booking inside one transaction.".to_owned(),
            format!("{}{}", coding::ROOT_CAUSE_REF, "a".repeat(64)),
        ] {
            let mut req = json!({"run_id": id, "wait_id": run["wait"]["wait_id"],
                "choice": coding::CHOICE_RETRY, "note": note});
            req[field] = json!("debug_handoff");
            assert!(wf.devruns_respond(req, "local:test").is_err(), "{field}");
        }
    }
    assert!(f
        .h
        .events_of("DEVRUN.RUN.ANSWERED")
        .iter()
        .all(|e| e["runId"] != id.as_str()));
    assert_eq!(
        f.calls(Kind::Coding, coding::GREEN).len(),
        coding::DEFAULT_MAX_GREEN_ATTEMPTS as usize
    );
    assert_eq!(get(&wf, &id)["waiting_for_you"], true);
}

#[test]
fn work_run_escalates_on_a_repeating_debug_hand_off_and_reject_stops_it() {
    let f = fx();
    let wf = f.open();
    script_design_red(&f);
    edits_then_fails(&f);
    script_debug_hunt(&f, false);
    edits_then_fails(&f);
    let work = f.start_work(&wf);
    let task = assert_work_escalated(&wf, &work, coding::REPEATING_DEBUG_HANDOFF);
    common::respond(&wf, &task, "reject", json!({"feedback": "Stop here."}));
    let _ = wf.drive(&work);
    assert_eq!(coding_runs(&wf).len(), 1, "reject starts no coding run");
    assert_eq!(
        status(&wf, &work)["status"],
        "rejected",
        "{}",
        status(&wf, &work)
    );
}

#[test]
fn work_run_escalates_when_debug_rounds_are_spent_and_a_revision_runs_once_with_guidance() {
    const GUIDANCE: &str = "Use one transaction for the move and the new booking.";
    let f = fx();
    let wf = f.open();
    script_design_red(&f);
    for _ in 0..coding::DEFAULT_MAX_GREEN_ATTEMPTS {
        failing_green(&f);
    }
    script_debug_hunt(&f, false);
    edits_then_fails(&f);
    script_debug_hunt(&f, false);
    for _ in 0..coding::DEFAULT_MAX_GREEN_ATTEMPTS {
        failing_green(&f);
    }
    let work = f.start_work(&wf);
    let task = assert_work_escalated(&wf, &work, coding::DEBUG_ROUNDS_SPENT);
    let designs = f.calls(Kind::Coding, coding::DESIGN).len();
    common::respond(
        &wf,
        &task,
        "request_revision",
        json!({"feedback": GUIDANCE}),
    );
    let _ = wf.drive(&work);
    // One continuation, given the person's guidance (its unscripted steps then wait on it).
    assert_eq!(coding_runs(&wf).len(), 2, "{:?}", coding_runs(&wf));
    let after = f.calls(Kind::Coding, coding::DESIGN);
    assert!(after.len() > designs);
    assert!(after[designs].contains(GUIDANCE), "{}", after[designs]);
}

#[test]
fn work_run_stops_when_the_person_stops_its_coding_run_at_the_step_limit() {
    let f = fx();
    let wf = f.open();
    script_design_red(&f);
    for _ in 0..coding::DEFAULT_MAX_GREEN_ATTEMPTS {
        failing_green(&f);
    }
    script_debug_hunt_taking(&f, false, coding::MAX_WORK_MS + 60_000);
    let work = f.start_work(&wf);
    let id = coding_runs(&wf)[0]["run_id"].as_str().unwrap().to_owned();
    let run = get(&wf, &id);
    assert_eq!(
        run["wait"]["reason_code"],
        debug::STEP_LIMIT_REACHED,
        "status {}", run["status"]
    );
    respond(&wf, &id, coding::CHOICE_ABORT, None);
    let _ = wf.drive(&work);
    let runs = coding_runs(&wf);
    assert_eq!(
        runs.len(),
        1,
        "no continuation after the person stopped it: {runs:?}"
    );
    assert_eq!(
        status(&wf, &work)["status"],
        "rejected",
        "{}",
        status(&wf, &work)
    );
}

// ---------------------------------------------------------------------------------------
// Only the Orchestrator involves the person (gridcalc v0.1.54, events 7115 and 9045): the card
// of its run's stopped coding run goes to it first, and it runs the work again with guidance.

#[test]
fn a_stopped_coding_runs_card_goes_to_the_orchestrator_which_runs_it_again_with_guidance() {
    const GUIDANCE: &str = "Use one transaction for the move and the new booking.";
    let f = fx();
    let wf = f.open();
    let woken: Arc<Mutex<Vec<String>>> = Arc::default();
    let sink = woken.clone();
    wf.set_waker(Arc::new(move |_project: String, message: String| {
        sink.lock().unwrap().push(message);
    }));
    script_design_red(&f);
    for _ in 0..coding::DEFAULT_MAX_GREEN_ATTEMPTS {
        failing_green(&f);
    }
    script_debug_hunt(&f, false);
    edits_then_fails(&f);
    script_debug_hunt(&f, false);
    for _ in 0..coding::DEFAULT_MAX_GREEN_ATTEMPTS {
        failing_green(&f);
    }
    // The Orchestrator's run: started for the person's request in chat.
    let work = wf
        .workflow_start(
            json!({
                "definition_id": "adl.issue-to-pr",
                "issue_id": "ROOMBOOK-MOVE",
                "project_id": "proj",
                "repo_path": f.repo.to_string_lossy(),
                "test_command": ["npm", "test"],
                "title": "Move a booking",
                "brief": "Move a booking instead of cancelling and re-booking.",
                "input": {"labels": ["tamma:feature"], "original_request": "Move a booking"},
            }),
            "local:test",
        )
        .unwrap()["workflow_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let runs = coding_runs(&wf);
    assert_eq!(runs.len(), 1, "{runs:?}");
    assert_eq!(runs[0]["outcome_code"], coding::DEBUG_ROUNDS_SPENT);
    // No card reached the person: the escalation is held for the Orchestrator.
    let inbox = wf.task_inbox(json!({"workflow_id": work})).unwrap();
    assert_eq!(inbox["tasks"].as_array().unwrap().len(), 0, "{inbox}");
    assert!(f
        .h
        .events_of("TASK.GATE.OPENED")
        .iter()
        .all(|e| e["kind"] != "escalation"));
    let escalated = f.h.events_of("WORKFLOW.LIFECYCLE.ESCALATED");
    assert_eq!(escalated.last().unwrap()["held_for"], "orchestrator");

    let db = rusqlite::Connection::open(f.h.config().dir.join("workflows.sqlite")).unwrap();
    let (message_id, body): (String, String) = db
        .query_row(
            "SELECT message_id, body FROM orc_messages
             WHERE channel = 'trigger' AND kind = 'run.asks' ORDER BY seq DESC LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert!(woken.lock().unwrap().contains(&message_id));
    let body: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(body["ask"]["kind"], "escalation", "{body}");
    assert_eq!(body["ask"]["flow"], "coding");
    assert_eq!(body["ask"]["reason_code"], coding::DEBUG_ROUNDS_SPENT);
    assert_eq!(
        body["ask"]["options"],
        json!(["request_revision", "reject"])
    );
    assert_eq!(body["workflow_id"], work.as_str());

    // The Orchestrator decides: run it again, with its guidance.
    let designs = f.calls(Kind::Coding, coding::DESIGN).len();
    let say = |text: &str, calls: Vec<tamma_workflows::ports::ToolCall>| {
        f.h.chat.push(tamma_workflows::ports::ChatReply {
            models: Default::default(),
            text: text.into(),
            tool_calls: calls,
            provider_instance_id: Some("scripted".into()),
            output_tokens: 1,
        });
    };
    say(
        "Running it again.",
        vec![tamma_workflows::ports::ToolCall {
            tool: "workflow.answer".into(),
            args: json!({"workflow_id": work, "choice": "request_revision", "note": GUIDANCE}),
        }],
    );
    say("I ran the coding again with a clearer plan.", vec![]);
    let out = wf.orc_wake("proj", &message_id).unwrap();
    assert_eq!(out["tool_results"][0]["status"], "completed", "{out}");
    assert_eq!(
        out["tool_results"][0]["result"]["answered_by"],
        "orchestrator"
    );
    let consumed = f.h.events_of("WORKFLOW.BOOKMARK.CONSUMED");
    let answer = consumed
        .iter()
        .rfind(|e| e["gate"] == "escalation")
        .expect("the escalation was answered");
    assert_eq!(answer["answered_by"], "orchestrator", "{answer}");
    assert_eq!(answer["decision"], "request_revision");
    // One continuation, given the Orchestrator's guidance; the person was never asked.
    assert_eq!(coding_runs(&wf).len(), 2, "{:?}", coding_runs(&wf));
    let after = f.calls(Kind::Coding, coding::DESIGN);
    assert!(after.len() > designs);
    assert!(after[designs].contains(GUIDANCE), "{}", after[designs]);
    assert!(f
        .h
        .events_of("TASK.GATE.OPENED")
        .iter()
        .all(|e| e["kind"] != "escalation"));
}
