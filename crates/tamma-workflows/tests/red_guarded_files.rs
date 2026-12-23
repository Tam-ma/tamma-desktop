//! The one-session tdd step of the 0.1.70 benchmark run `cod-01a2a395` (stage `tdd`), replayed
//! through the real driver: each attempt measured red (17 of 40 failing), then green (40 of
//! 40 passing), and was refused as `red_tests_edited` though no test was edited after red.
//!
//! Red's hash and snapshot were taken over the 8 test files it listed; base discovery then added
//! `data/rooms.json`, a data file the tracked tests read, to the guarded files, and the check
//! after green hashed 9. The unchanged data file read as a file the step "added".
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::*;
use serde_json::{json, Value};
use tamma_workflows::devruns::stages::ScriptedDevAgent;
use tamma_workflows::devruns::{coding, DevStart, Kind};
use tamma_workflows::ports::{CommandOutcome, CommandRunner};

/// Answers each test run in order.
#[derive(Debug, Default)]
struct QueueRunner {
    queue: Mutex<VecDeque<(i32, String)>>,
}

impl CommandRunner for QueueRunner {
    fn run(&self, _cwd: &Path, _argv: &[String], _timeout: Duration) -> CommandOutcome {
        let (code, text) = self
            .queue
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or((0, PASS.into()));
        CommandOutcome {
            exit_code: Some(code),
            timed_out: false,
            output_tail: text,
            full_output: None,
            report: None,
        }
    }
}

/// The base suite: the 23 tests the tracked files hold pass.
const BASE: &str = "test result: ok. 23 passed; 0 failed; 0 ignored";
/// Every test passes, the 17 new ones too (the benchmark's 40/40).
const PASS: &str = "test result: ok. 40 passed; 0 failed; 0 ignored";

/// Red's run: the 17 new tests in the new test file fail (the benchmark's 17/40).
fn red_run() -> String {
    let names: String = (1..=17)
        .map(|i| format!("    move::ac{i}_moves_a_booking\n"))
        .collect();
    format!("failures:\n{names}\ntest result: FAILED. 23 passed; 17 failed; 0 ignored")
}

/// The data file the tracked tests read (`data/rooms.json` in the benchmark's repository).
const DATA_FILE: &str = "data/rooms.json";
const DATA: &str = "[{\"id\":\"a\",\"name\":\"Room A\"},{\"id\":\"b\",\"name\":\"Room B\"}]\n";
/// The tracked test files of the base (the benchmark's 7 besides the new one), each reading the
/// data file through `require`, as the benchmark's suite does.
const TRACKED_TESTS: &[&str] = &[
    "test/api.test.js",
    "test/bookings.test.js",
    "test/ics.test.js",
    "test/series-api.test.js",
    "test/series.test.js",
    "test/smoke.test.js",
    "test/time.test.js",
];
const SOURCE_FILE: &str = "src/bookings.js";
const SOURCE: &str = "exports.book = function book(db, b) { return db.insert(b); };\n";
/// The session's change to the existing source file.
const SOURCE_CHANGED: &str = "exports.book = function book(db, b) { return db.insert(b); };\nexports.move = function move(db, id, to) { return db.tx(() => db.move(id, to)); };\n";
/// The new test file the session wrote.
const NEW_TEST_FILE: &str = "test/move.test.js";

fn tracked_test(name: &str) -> String {
    format!(
        "const test = require('node:test');\nconst assert = require('node:assert');\nconst rooms = require('../data/rooms.json');\ntest('{name}', () => {{\n  assert.equal(rooms.length, 2);\n}});\n"
    )
}

fn new_test() -> String {
    let mut t = String::from(
        "const test = require('node:test');\nconst assert = require('node:assert');\nconst { move } = require('../src/bookings');\n",
    );
    for i in 1..=17 {
        t.push_str(&format!(
            "test('ac{i}_moves_a_booking', () => {{\n  assert.equal(typeof move, 'function');\n}});\n"
        ));
    }
    t
}

fn git(repo: &Path, args: &[&str]) -> String {
    tamma_git::Git::system()
        .unwrap()
        .cmd(repo)
        .args(args.iter().copied())
        .run()
        .unwrap()
        .text()
}

fn commit_all(repo: &Path, msg: &str) {
    git(repo, &["add", "."]);
    git(
        repo,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-m",
            msg,
        ],
    );
}

fn checks(stage: &str) -> Value {
    json!(coding::required_checks(stage)
        .iter()
        .map(|id| json!({"id": id, "status": "done", "evidence": "ran npm test: read the output"}))
        .collect::<Vec<_>>())
}

#[test]
fn a_data_file_base_discovery_guards_is_in_red_s_record_and_no_edit_is_reported() {
    let (mut h, repo) = Harness::new().with_git();
    for (i, path) in TRACKED_TESTS.iter().enumerate() {
        let full = repo.join(path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(full, tracked_test(&format!("base_{i}"))).unwrap();
    }
    std::fs::create_dir_all(repo.join("data")).unwrap();
    std::fs::write(repo.join(DATA_FILE), DATA).unwrap();
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::write(repo.join(SOURCE_FILE), SOURCE).unwrap();
    commit_all(&repo, "base");
    let base_oid = git(&repo, &["rev-parse", "HEAD"]);

    let agent = ScriptedDevAgent::new();
    let runner = Arc::new(QueueRunner::default());
    h.dev_agent = Some(agent.clone());
    h.test_runner = Some(runner.clone());
    // One session: the new test file and the change to the existing source file, nothing after.
    let test_text = new_test();
    agent.on_with_files(
        Kind::Coding,
        coding::SESSION,
        json!({"status": "succeeded", "fail_reason": "assertion", "checks": checks(coding::SESSION)}),
        &[(NEW_TEST_FILE, &test_text), (SOURCE_FILE, SOURCE_CHANGED)],
    );
    {
        let mut q = runner.queue.lock().unwrap();
        q.push_back((0, BASE.into()));
        q.push_back((1, red_run()));
        q.push_back((0, PASS.into()));
    }

    let wf = h.open();
    wf.governance_dial_set(json!({"value": 90}), "local:test")
        .unwrap();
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
            worktree: repo.clone(),
            origin: "chat".into(),
            request_id: None,
            test_command: Some(vec!["npm".into(), "test".into()]),
            lint_command: None,
            base_oid: Some(base_oid),
            single_session: true,
            direct_fix_reason: None,
        })
        .unwrap();
    let status = wf.devrun_drive(&id).unwrap();

    let run = wf.devruns_get(json!({"run_id": id})).unwrap();
    let sessions = agent
        .calls()
        .into_iter()
        .filter(|c| c.kind == Kind::Coding && c.stage == coding::SESSION)
        .count();
    assert_eq!(
        sessions, 1,
        "the step must go on to verify after its first attempt, not be sent back: status {status}"
    );
    assert_eq!(status, "completed", "the run must complete from verify");
    assert_eq!(run["summary"]["tests_failed"], 17, "red's measurement");
    assert_eq!(run["summary"]["tests_passed"], true, "green's measurement");
    assert_eq!(
        std::fs::read_to_string(repo.join(DATA_FILE)).unwrap(),
        DATA,
        "the data file is left as the base has it"
    );
}
