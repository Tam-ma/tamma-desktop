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
use tamma_workflows::ports::{CommandOutcome, CommandRunner, PortError};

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

    fn is_confined(&self) -> bool {
        true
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

/// What a one-session run did after its session wrote `files`.
struct Ran {
    h: Harness,
    id: String,
    base_oid: String,
    repo: std::path::PathBuf,
    status: Option<String>,
    run: Value,
    sessions: usize,
}

/// The recorded base (the 7 tracked tests reading the data file, the source file), then one
/// session that writes `files`; red's and green's runs answer as the benchmark's did.
fn one_session(files: &[(&str, &str)]) -> Ran {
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
    agent.on_with_files(
        Kind::Coding,
        coding::SESSION,
        json!({"status": "succeeded", "fail_reason": "assertion", "checks": checks(coding::SESSION)}),
        files,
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
            base_oid: Some(base_oid.clone()),
            single_session: true,
            direct_fix_reason: None,
        })
        .unwrap();
    // A second session has no scripted reply: the drive may end in an error then.
    let status = wf.devrun_drive(&id).ok();
    let run = wf.devruns_get(json!({"run_id": id})).unwrap();
    let sessions = agent
        .calls()
        .into_iter()
        .filter(|c| c.kind == Kind::Coding && c.stage == coding::SESSION)
        .count();
    Ran {
        h,
        id,
        base_oid,
        repo,
        status,
        run,
        sessions,
    }
}

#[test]
fn a_data_file_base_discovery_guards_is_in_red_s_record_and_no_edit_is_reported() {
    let test_text = new_test();
    let r = one_session(&[(NEW_TEST_FILE, &test_text), (SOURCE_FILE, SOURCE_CHANGED)]);
    assert_eq!(
        r.sessions, 1,
        "the step must go on to verify after its first attempt, not be sent back"
    );
    assert_eq!(
        r.status.as_deref(),
        Some("completed"),
        "the run must complete from verify"
    );
    assert_eq!(r.run["summary"]["tests_failed"], 17, "red's measurement");
    assert_eq!(
        r.run["summary"]["tests_passed"], true,
        "green's measurement"
    );
    assert_eq!(
        std::fs::read_to_string(r.repo.join(DATA_FILE)).unwrap(),
        DATA,
        "the data file is left as the base has it"
    );
}

/// The same session also rewrites the data file the tracked tests read: that is an edit of
/// the guarded files, refused as `red_tests_edited`, and the run does not complete.
#[test]
fn a_session_that_rewrites_the_guarded_data_file_is_refused_as_red_tests_edited() {
    let test_text = new_test();
    let r = one_session(&[
        (NEW_TEST_FILE, &test_text),
        (SOURCE_FILE, SOURCE_CHANGED),
        (DATA_FILE, "[]\n"),
    ]);
    let stepped = r.h.events_of("DEVRUN.RUN.STEPPED");
    assert!(
        stepped
            .iter()
            .any(|e| e["rerunReason"] == "red_tests_edited" && e["attempt"] == 1),
        "the first attempt is sent back as red_tests_edited"
    );
    assert_ne!(r.status.as_deref(), Some("completed"));
    assert!(r.sessions >= 2, "the session runs again");
    red_first_and_refused_files_after(&facts_of(&r.h, &r.id), &r.repo, &r.base_oid);
}

/// The run's facts as Tamma stored them.
fn facts_of(h: &Harness, id: &str) -> Value {
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    let text: String = db
        .query_row(
            "SELECT facts FROM dev_run_data WHERE run_id = ?1",
            [id],
            |r| r.get(0),
        )
        .unwrap();
    serde_json::from_str(&text).unwrap()
}

/// The blob `snapshot` keeps for `path`, if it keeps one.
fn blob_in(snapshot: &Value, path: &str) -> Option<String> {
    snapshot["files"]
        .as_array()?
        .iter()
        .find(|f| f[0] == path)
        .and_then(|f| f[1].as_str())
        .map(str::to_owned)
}

/// What the benchmark kit reads: red's record is the first snapshot, and the data file as the
/// refused (or rejected) attempt left it is in a later one.
fn red_first_and_refused_files_after(facts: &Value, repo: &Path, base_oid: &str) {
    let snaps = facts["red_snapshots"].as_array().expect("snapshots kept");
    assert!(snaps.len() >= 2, "red's record and the refused files");
    assert_eq!(
        snaps[0]["sha256"], facts["red_tests_sha256"],
        "red's record is the first snapshot"
    );
    let base_blob = git(repo, &["rev-parse", &format!("{base_oid}:{DATA_FILE}")]);
    assert!(
        snaps[1..]
            .iter()
            .any(|s| blob_in(s, DATA_FILE).is_some_and(|b| b != base_blob)),
        "the data file as the attempt changed it is kept after red's record"
    );
}

/// Two sessions: green changes the tracked data file with a reason, base verification confirms
/// it, the review of a test change rejects it, and the next green puts the data file back. The
/// guarded files are red's again, so that green passes and the run completes, instead of every
/// later hash covering a file red's record never had.
#[test]
fn a_tracked_helper_edit_green_reverts_leaves_red_s_guarded_files() {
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
    let test_text = new_test();
    agent.on(
        Kind::Coding,
        coding::DESIGN,
        json!({"status": "succeeded", "document": "Design: move in one transaction.", "checks": checks(coding::DESIGN)}),
    );
    agent.on_with_files(
        Kind::Coding,
        coding::RED,
        json!({"status": "succeeded", "fail_reason": "assertion", "document": "17 failing tests.", "checks": checks(coding::RED)}),
        &[(NEW_TEST_FILE, &test_text)],
    );
    agent.on_with_files(
        Kind::Coding,
        coding::GREEN,
        json!({
            "status": "succeeded",
            "red_change_reason": "AC-3 requires a third room, Room C, so data/rooms.json lists it.",
            "checks": checks(coding::GREEN)
        }),
        &[
            (SOURCE_FILE, SOURCE_CHANGED),
            (
                DATA_FILE,
                "[{\"id\":\"a\",\"name\":\"Room A\"},{\"id\":\"b\",\"name\":\"Room B\"},{\"id\":\"c\",\"name\":\"Room C\"}]\n",
            ),
        ],
    );
    agent.on(
        Kind::Coding,
        coding::RED_REVIEW,
        json!({"status": "succeeded", "review_approved": false, "document": "Rejected: AC-3 does not ask for the fixture to change.", "checks": checks(coding::RED_REVIEW)}),
    );
    // The next green puts the data file back as the base has it.
    agent.on_with_files(
        Kind::Coding,
        coding::GREEN,
        json!({"status": "succeeded", "checks": checks(coding::GREEN)}),
        &[(SOURCE_FILE, SOURCE_CHANGED), (DATA_FILE, DATA)],
    );
    agent.on(
        Kind::Coding,
        coding::REFACTOR,
        json!({"status": "succeeded", "checks": checks(coding::REFACTOR)}),
    );
    agent.on(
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
    agent.on(
        Kind::Coding,
        coding::SELF_REVIEW,
        json!({"status": "succeeded", "review_approved": true, "document": "Diff summary: move added.", "checks": checks(coding::SELF_REVIEW)}),
    );
    {
        let mut q = runner.queue.lock().unwrap();
        q.push_back((0, BASE.into()));
        q.push_back((1, red_run()));
        q.push_back((0, PASS.into())); // green 1
                                       // Base verification: the base code fails a tracked test with the changed data file.
        q.push_back((
            1,
            "failures:\n    api::base_0\n\ntest result: FAILED. 22 passed; 1 failed; 0 ignored"
                .into(),
        ));
        // Every later run passes.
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
            request: "AC-1: Move a booking instead of cancelling and re-booking. AC-3: Room C can be booked.".into(),
            labels: vec!["tamma:feature".into()],
            worktree: repo.clone(),
            origin: "chat".into(),
            request_id: None,
            test_command: Some(vec!["npm".into(), "test".into()]),
            lint_command: None,
            base_oid: None,
            single_session: false,
            direct_fix_reason: None,
        })
        .unwrap();
    let status = wf.devrun_drive(&id).ok();
    let calls = agent.calls();
    let count = |stage: &str| {
        calls
            .iter()
            .filter(|c| c.kind == Kind::Coding && c.stage == stage)
            .count()
    };
    assert_eq!(count(coding::RED_REVIEW), 1, "the edit went to its review");
    assert_eq!(count(coding::GREEN), 2, "one green after the rejection");
    assert_eq!(
        status.as_deref(),
        Some("completed"),
        "the green that reverted the data file goes on"
    );
    red_first_and_refused_files_after(&facts_of(&h, &id), &repo, &base_oid);
}

// ── A refusal is verified before it stands (Tam-ma/tamma#875), through the driver ──────────
//
// Each run below is staged: it stops before green's first turn (no account for it), the run's
// stored facts are changed as a recorded run had them, and the run goes on. The guarded list
// is widened past red's record with a committed file nobody edits (as base discovery widened
// the benchmark's), so green's hash differs from red's and Tamma's check of the files decides.

/// A committed file the run never edits.
const NOTES_FILE: &str = "docs/notes.md";
const NOTES: &str = "Rooms are booked by the hour.\n";

/// How a staged run ended.
struct Staged {
    h: Harness,
    id: String,
    status: Option<String>,
    greens: usize,
    /// Every prompt the run's turns got.
    prompts: Vec<String>,
}

impl Staged {
    fn unconfirmed(&self) -> Vec<Value> {
        self.h.events_of("DEVRUN.REFUSAL.UNCONFIRMED")
    }

    fn refused_at_first_green(&self) -> bool {
        self.h
            .events_of("DEVRUN.RUN.STEPPED")
            .iter()
            .any(|e| e["rerunReason"] == "red_tests_edited" && e["attempt"] == 1)
    }

    /// The refusal stood: green ran again, nothing was said to be Tamma's fault, and the run
    /// did not complete.
    fn assert_refused(&self) {
        assert!(self.greens >= 3, "green is sent back: {}", self.greens);
        assert!(
            self.unconfirmed().is_empty(),
            "no fault of Tamma's is recorded"
        );
        assert_ne!(self.status.as_deref(), Some("completed"));
    }

    /// The step went on with no attempt spent, and Tamma's fault was recorded once.
    fn assert_went_on(&self) {
        assert_eq!(self.greens, 2, "the paused turn and one green");
        assert!(!self.refused_at_first_green(), "green is not sent back");
        assert_eq!(self.status.as_deref(), Some("completed"));
        let events = self.unconfirmed();
        assert_eq!(events.len(), 1, "one fault for the one pair of hashes");
        assert_eq!(events[0]["check"], "red_tests_edited");
        assert_eq!(events[0]["faultStage"], coding::GREEN);
        assert_eq!(
            events[0]["fileCount"], 1,
            "the file the two lists disagree on"
        );
    }
}

/// Stores the run's facts as `edit` changes them.
fn edit_facts(h: &Harness, id: &str, edit: impl FnOnce(&mut Value)) {
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    let text: String = db
        .query_row(
            "SELECT facts FROM dev_run_data WHERE run_id = ?1",
            [id],
            |r| r.get(0),
        )
        .unwrap();
    let mut facts: Value = serde_json::from_str(&text).unwrap();
    edit(&mut facts);
    db.execute(
        "UPDATE dev_run_data SET facts = ?1 WHERE run_id = ?2",
        rusqlite::params![facts.to_string(), id],
    )
    .unwrap();
}

/// Adds `path` to the run's guarded files and to red's list of them (not to red's snapshot).
fn guard_too(facts: &mut Value, path: &str) {
    for key in ["guarded_test_files", "red_guarded_files"] {
        let mut list: Vec<String> = facts[key]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        list.push(path.to_owned());
        list.sort();
        list.dedup();
        facts[key] = json!(list);
    }
}

/// The recorded base plus `extra` committed files; design and red as the benchmark's; a stop
/// before green's first turn, where `edit` changes the stored facts (and the worktree); then
/// `green`, and the steps after it. A green after those stops the run again.
fn staged(
    extra: &[(&str, &str)],
    edit: impl FnOnce(&mut Value, &Path),
    green: &[(&str, &str)],
) -> Staged {
    let (mut h, repo) = Harness::new().with_git();
    for (i, path) in TRACKED_TESTS.iter().enumerate() {
        let full = repo.join(path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(full, tracked_test(&format!("base_{i}"))).unwrap();
    }
    let mut files = vec![
        (DATA_FILE, DATA),
        (SOURCE_FILE, SOURCE),
        (NOTES_FILE, NOTES),
    ];
    files.extend_from_slice(extra);
    for (path, text) in files {
        let full = repo.join(path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(full, text).unwrap();
    }
    commit_all(&repo, "base");

    let agent = ScriptedDevAgent::new();
    let runner = Arc::new(QueueRunner::default());
    h.dev_agent = Some(agent.clone());
    h.test_runner = Some(runner.clone());
    let test_text = new_test();
    agent.on(
        Kind::Coding,
        coding::DESIGN,
        json!({"status": "succeeded", "document": "Design: move in one transaction.", "checks": checks(coding::DESIGN)}),
    );
    agent.on_with_files(
        Kind::Coding,
        coding::RED,
        json!({"status": "succeeded", "fail_reason": "assertion", "document": "17 failing tests.", "checks": checks(coding::RED)}),
        &[(NEW_TEST_FILE, &test_text)],
    );
    let pause = || PortError::retryable("No account for this turn now.");
    agent.fail(Kind::Coding, coding::GREEN, pause());
    agent.on_with_files(
        Kind::Coding,
        coding::GREEN,
        json!({"status": "succeeded", "checks": checks(coding::GREEN)}),
        green,
    );
    agent.fail(Kind::Coding, coding::GREEN, pause());
    script_after_green(&agent);
    {
        let mut q = runner.queue.lock().unwrap();
        q.push_back((0, BASE.into()));
        q.push_back((1, red_run()));
        // Every later run passes.
    }

    let wf = h.open();
    wf.governance_dial_set(json!({"value": 90}), "local:test")
        .unwrap();
    let id = wf.devrun_start(&staged_start(&repo)).unwrap();
    let _ = wf.devrun_drive(&id);
    let greens = |agent: &ScriptedDevAgent| {
        agent
            .calls()
            .iter()
            .filter(|c| c.kind == Kind::Coding && c.stage == coding::GREEN)
            .count()
    };
    assert_eq!(greens(&agent), 1, "the run stops at green's first turn");
    edit_facts(&h, &id, |facts| edit(facts, &repo));
    let status = wf.devrun_drive(&id).ok();
    let greens = greens(&agent);
    let prompts = agent.calls().into_iter().map(|c| c.prompt).collect();
    drop(wf);
    Staged {
        h,
        id,
        status,
        greens,
        prompts,
    }
}

fn staged_start(repo: &Path) -> DevStart {
    DevStart {
        kind: Kind::Coding,
        project_id: "proj".into(),
        thread_id: None,
        work_workflow_id: "wf-roombook".into(),
        work_stage: "implement/devrun".into(),
        parent_run_id: None,
        request: "AC-1: Move a booking instead of cancelling and re-booking.".into(),
        labels: vec!["tamma:feature".into()],
        worktree: repo.to_path_buf(),
        origin: "chat".into(),
        request_id: None,
        test_command: Some(vec!["npm".into(), "test".into()]),
        lint_command: None,
        base_oid: None,
        single_session: false,
        direct_fix_reason: None,
    }
}

fn script_after_green(agent: &ScriptedDevAgent) {
    agent.on(
        Kind::Coding,
        coding::REFACTOR,
        json!({"status": "succeeded", "checks": checks(coding::REFACTOR)}),
    );
    agent.on(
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
    agent.on(
        Kind::Coding,
        coding::SELF_REVIEW,
        json!({"status": "succeeded", "review_approved": true, "document": "Diff summary: move added.", "checks": checks(coding::SELF_REVIEW)}),
    );
}

/// The recorded fault, end to end: the stored guarded list is wider than red's record, no
/// file changed, and green goes on with no attempt spent; Tamma's fault is recorded once.
#[test]
fn a_wider_stored_list_with_unchanged_files_spends_no_attempt() {
    let r = staged(
        &[],
        |facts, _| guard_too(facts, NOTES_FILE),
        &[(SOURCE_FILE, SOURCE_CHANGED)],
    );
    r.assert_went_on();
    // The hashes differ, but no file does: Tamma writes nothing back, and no brief says it
    // restored anything.
    assert!(
        r.h.events_of("DEVRUN.RED.RESTORED").is_empty(),
        "no file was written back"
    );
    assert!(
        r.prompts
            .iter()
            .all(|p| !p.contains(coding::RED_TESTS_RESTORED)),
        "no brief says Tamma restored the tests"
    );
    let facts = facts_of(&r.h, &r.id);
    let faults = facts["refusal_faults"].as_array().unwrap();
    assert_eq!(faults.len(), 1);
    assert_eq!(faults[0]["files"], json!([NOTES_FILE]));
    assert_ne!(
        faults[0]["held_sha256"], faults[0]["step_sha256"],
        "the hashes the fault was about"
    );
}

/// A check that cannot be sure says nothing: with the start's snapshot incomplete, the
/// mismatch stands as `red_tests_edited`.
#[test]
fn a_check_that_cannot_run_leaves_the_refusal_standing() {
    let r = staged(
        &[],
        |facts, _| {
            guard_too(facts, NOTES_FILE);
            facts["base_tracked_snapshot_incomplete"] = json!(true);
        },
        &[(SOURCE_FILE, SOURCE_CHANGED)],
    );
    assert!(r.refused_at_first_green(), "refused as red_tests_edited");
    r.assert_refused();
}

/// #1158 re-check: a run an earlier version saved with an incomplete record, whose green then
/// weakens a test the record does not hold. Its state before the run cannot be told, so the
/// edit never passes; the run waits for the person, who can stop it.
#[test]
fn an_incomplete_record_never_passes_an_edited_test_and_the_run_can_be_stopped() {
    let weakened = "const test = require('node:test');\ntest('base_0', () => {});\n";
    let r = staged(
        &[],
        |facts, _| {
            facts["base_tracked_snapshot_incomplete"] = json!(true);
        },
        &[(SOURCE_FILE, SOURCE_CHANGED), (TRACKED_TESTS[0], weakened)],
    );
    assert_ne!(r.status.as_deref(), Some("completed"));
    let wf = r.h.open();
    let run = wf.devruns_get(json!({"run_id": r.id})).unwrap();
    assert_eq!(run["phase"], "human", "{run}");
    assert_eq!(
        run["wait"]["reason_code"], "base_verification_unavailable",
        "{run}"
    );
    let ids: Vec<&str> = run["wait"]["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, [coding::CHOICE_RETRY, coding::CHOICE_ABORT], "{run}");
    let question = run["wait"]["question"].as_str().unwrap();
    assert!(
        question.contains("put nothing back") && !question.contains("restored"),
        "{question}"
    );
    wf.devruns_respond(
        json!({"run_id": r.id, "wait_id": run["wait"]["wait_id"], "choice": coding::CHOICE_ABORT}),
        "local:test",
    )
    .unwrap();
    let _ = wf.devrun_drive(&r.id);
    let after = wf.devruns_get(json!({"run_id": r.id})).unwrap();
    assert_eq!(after["status"], "cancelled", "{after}");
}

/// A symlink where a guarded file was, even to a file with the same content, is never read
/// as unchanged.
#[cfg(unix)]
#[test]
fn a_symlink_in_a_guarded_file_s_place_leaves_the_refusal_standing() {
    let r = staged(
        &[("docs/copy.md", NOTES)],
        |facts, repo| {
            guard_too(facts, NOTES_FILE);
            std::fs::remove_file(repo.join(NOTES_FILE)).unwrap();
            std::os::unix::fs::symlink("copy.md", repo.join(NOTES_FILE)).unwrap();
        },
        &[(SOURCE_FILE, SOURCE_CHANGED)],
    );
    r.assert_refused();
}

/// A guarded file that was dirty when the run started, with nothing kept of it, and is gone
/// now: what it held before cannot be told, so the refusal stands.
#[test]
fn a_deleted_file_whose_state_before_is_unknown_leaves_the_refusal_standing() {
    let r = staged(
        &[],
        |facts, _| {
            guard_too(facts, "docs/scratch.md");
            let mut dirty = facts["dirty_before"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            dirty.push(json!(["docs/scratch.md", "0".repeat(64)]));
            facts["dirty_before"] = json!(dirty);
        },
        &[(SOURCE_FILE, SOURCE_CHANGED)],
    );
    r.assert_refused();
}

/// A source file with inline tests is compared by its test part, as the hash reads it: green
/// changing only its product code goes on.
#[test]
fn a_product_change_in_a_file_with_inline_tests_goes_on() {
    const INLINE: &str = "src/slots.rs";
    let before = "pub fn slots() -> u32 { 1 }\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn one_slot() {\n        assert_eq!(super::slots(), 1);\n    }\n}\n";
    let after = "pub fn slots() -> u32 {\n    1\n}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn one_slot() {\n        assert_eq!(super::slots(), 1);\n    }\n}\n";
    let r = staged(
        &[(INLINE, before)],
        // Base discovery may guard the inline-test file already: the committed notes file widen
        // the list past red's record either way, so the files are checked.
        |facts, _| {
            guard_too(facts, INLINE);
            guard_too(facts, NOTES_FILE);
        },
        &[(SOURCE_FILE, SOURCE_CHANGED), (INLINE, after)],
    );
    r.assert_went_on();
}

/// Line endings are compared as the hash reads them: red's test file rewritten with CRLF is
/// unchanged.
#[test]
fn a_test_file_rewritten_with_crlf_is_unchanged() {
    let crlf = new_test().replace('\n', "\r\n");
    let r = staged(
        &[],
        |facts, _| guard_too(facts, NOTES_FILE),
        &[(SOURCE_FILE, SOURCE_CHANGED), (NEW_TEST_FILE, &crlf)],
    );
    r.assert_went_on();
}

/// A change the review approved is no fault of Tamma's: later steps carry the approved hash,
/// and nothing is recorded as unconfirmed.
#[test]
fn an_approved_change_records_no_fault() {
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

    let agent = ScriptedDevAgent::new();
    let runner = Arc::new(QueueRunner::default());
    h.dev_agent = Some(agent.clone());
    h.test_runner = Some(runner.clone());
    let test_text = new_test();
    agent.on(
        Kind::Coding,
        coding::DESIGN,
        json!({"status": "succeeded", "document": "Design: move in one transaction.", "checks": checks(coding::DESIGN)}),
    );
    agent.on_with_files(
        Kind::Coding,
        coding::RED,
        json!({"status": "succeeded", "fail_reason": "assertion", "document": "17 failing tests.", "checks": checks(coding::RED)}),
        &[(NEW_TEST_FILE, &test_text)],
    );
    agent.on_with_files(
        Kind::Coding,
        coding::GREEN,
        json!({
            "status": "succeeded",
            "red_change_reason": "AC-3 requires a third room, Room C, so data/rooms.json lists it.",
            "checks": checks(coding::GREEN)
        }),
        &[
            (SOURCE_FILE, SOURCE_CHANGED),
            (
                DATA_FILE,
                "[{\"id\":\"a\",\"name\":\"Room A\"},{\"id\":\"b\",\"name\":\"Room B\"},{\"id\":\"c\",\"name\":\"Room C\"}]\n",
            ),
        ],
    );
    agent.on(
        Kind::Coding,
        coding::RED_REVIEW,
        json!({"status": "succeeded", "review_approved": true, "document": "Approved: AC-3 asks for Room C.", "checks": checks(coding::RED_REVIEW)}),
    );
    script_after_green(&agent);
    {
        let mut q = runner.queue.lock().unwrap();
        q.push_back((0, BASE.into()));
        q.push_back((1, red_run()));
        q.push_back((0, PASS.into())); // green
                                       // Base verification: the base code fails a tracked test with the changed data file.
        q.push_back((
            1,
            "failures:\n    api::base_0\n\ntest result: FAILED. 22 passed; 1 failed; 0 ignored"
                .into(),
        ));
    }
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 90}), "local:test")
        .unwrap();
    let mut start = staged_start(&repo);
    start.request =
        "AC-1: Move a booking instead of cancelling and re-booking. AC-3: Room C can be booked."
            .into();
    let id = wf.devrun_start(&start).unwrap();
    let status = wf.devrun_drive(&id).ok();
    let reviews = agent
        .calls()
        .iter()
        .filter(|c| c.kind == Kind::Coding && c.stage == coding::RED_REVIEW)
        .count();
    assert_eq!(reviews, 1, "the change went to its review");
    assert_eq!(status.as_deref(), Some("completed"));
    assert!(
        h.events_of("DEVRUN.REFUSAL.UNCONFIRMED").is_empty(),
        "an approved hash is no fault"
    );
}

/// A one-session run from an older Tamma that recorded no base commit.
struct NoBase {
    h: Harness,
    id: String,
    worktree: std::path::PathBuf,
    /// The commit Tamma's record of the worktree says it was made from, when Tamma made it.
    recorded: Option<String>,
    status: Option<String>,
    run: Value,
    sessions: usize,
}

/// The base of [`one_session`], the run in a worktree Tamma made from it (`managed`) or in the
/// repository itself, `committed_earlier` committed there after the worktree was made, then the
/// run's base dropped from its facts before its session, as an older Tamma kept none. The
/// session writes the new test, the source change and `session_also`.
fn one_session_without_a_base(
    managed: bool,
    committed_earlier: &[(&str, &str)],
    session_also: &[(&str, &str)],
) -> NoBase {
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
    let (worktree, recorded) = if managed {
        let rec = h
            .workspace
            .clone()
            .unwrap()
            .create(&tamma_git::CreateRequest {
                repo_path: repo.clone(),
                workflow_id: "wf-roombook".into(),
                base_ref: "HEAD".into(),
                mode: tamma_git::CheckoutMode::Branch,
                start_from_origin: false,
            })
            .unwrap();
        (
            std::fs::canonicalize(&rec.worktree_path).unwrap(),
            Some(rec.resolved_base_oid),
        )
    } else {
        (repo.clone(), None)
    };
    if !committed_earlier.is_empty() {
        for (path, text) in committed_earlier {
            let full = worktree.join(path);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(full, text).unwrap();
        }
        commit_all(&worktree, "an earlier round");
    }

    let agent = ScriptedDevAgent::new();
    let runner = Arc::new(QueueRunner::default());
    h.dev_agent = Some(agent.clone());
    h.test_runner = Some(runner.clone());
    let test_text = new_test();
    let mut files = vec![
        (NEW_TEST_FILE, test_text.as_str()),
        (SOURCE_FILE, SOURCE_CHANGED),
    ];
    files.extend_from_slice(session_also);
    agent.on_with_files(
        Kind::Coding,
        coding::SESSION,
        json!({"status": "succeeded", "fail_reason": "assertion", "checks": checks(coding::SESSION)}),
        &files,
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
            worktree: worktree.clone(),
            origin: "chat".into(),
            request_id: None,
            test_command: Some(vec!["npm".into(), "test".into()]),
            lint_command: None,
            base_oid: None,
            single_session: true,
            direct_fix_reason: None,
        })
        .unwrap();
    edit_facts(&h, &id, |facts| facts["base_oid"] = Value::Null);
    let status = wf.devrun_drive(&id).ok();
    let run = wf.devruns_get(json!({"run_id": id})).unwrap();
    let sessions = agent
        .calls()
        .into_iter()
        .filter(|c| c.kind == Kind::Coding && c.stage == coding::SESSION)
        .count();
    NoBase {
        h,
        id,
        worktree,
        recorded,
        status,
        run,
        sessions,
    }
}

/// With no base kept, the run takes the commit its worktree was made from, as Tamma's record of
/// the worktree holds it, before its session, never a later commit in the worktree: a session
/// that keeps the tracked tests goes on to complete against it, and one that weakens a tracked
/// test is sent back.
#[test]
fn a_one_session_run_without_a_base_takes_its_worktree_s_and_refuses_a_weakened_test() {
    let clean = one_session_without_a_base(true, &[("docs/later.md", "A later commit.\n")], &[]);
    assert_eq!(
        facts_of(&clean.h, &clean.id)["base_oid"].as_str(),
        clean.recorded.as_deref()
    );
    assert_eq!(clean.sessions, 1);
    assert_eq!(clean.status.as_deref(), Some("completed"));

    let weakened = "const test = require('node:test');\ntest('base_5', () => {});\n";
    let r = one_session_without_a_base(
        true,
        &[("docs/later.md", "A later commit.\n")],
        &[("test/smoke.test.js", weakened)],
    );
    let recorded = r.recorded.clone().unwrap();
    let head = git(&r.worktree, &["rev-parse", "HEAD"]);
    assert_ne!(recorded, head, "the later commit is not the base");
    assert_eq!(
        facts_of(&r.h, &r.id)["base_oid"].as_str(),
        Some(recorded.as_str()),
        "the base is the worktree's recorded one, saved"
    );
    let stepped = r.h.events_of("DEVRUN.RUN.STEPPED");
    assert!(
        stepped
            .iter()
            .any(|e| e["attempt"] == 1 && e["rerunReason"].is_string()),
        "the first attempt is sent back"
    );
    assert!(r.sessions >= 2, "the session runs again");
    assert_ne!(r.status.as_deref(), Some("completed"));
}

/// With no base kept and no record of the worktree, the run stops before its session and
/// offers only Stop.
#[test]
fn a_one_session_run_without_a_base_or_a_worktree_record_offers_only_stop() {
    let r = one_session_without_a_base(false, &[], &[]);
    assert_eq!(r.sessions, 0, "no session ran");
    assert_eq!(r.run["status"], "active");
    assert_eq!(r.run["wait"]["reason_code"], "no_base_commit");
    let choices: Vec<&str> = r.run["wait"]["options"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|o| o["id"].as_str())
        .collect();
    assert_eq!(choices, vec![coding::CHOICE_ABORT]);
    assert!(facts_of(&r.h, &r.id)["base_oid"].is_null());
}
