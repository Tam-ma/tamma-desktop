//! #1153: on the declarative (`adl.coding` flow) path, an edit to an existing tracked test
//! that Tamma refused (`red_tests_edited`) stayed in the worktree. A retry that changed
//! nothing passed the floors (they ran only on a changed worktree) and the run completed with
//! the edited test: a false "done". These tests hold the flow path to the native one: every
//! editing turn and `verify_gate` compare the tracked tests with the base, a refused edit is
//! put back, and nothing the person had before the run counts as an edit.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]

mod common;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use common::Harness;
use serde_json::{json, Value};
use tamma_workflows::devruns::stages::{DevAgent, DevReply, DevTurn};
use tamma_workflows::devruns::{DevStart, Kind};
use tamma_workflows::ports::{CommandOutcome, CommandRunner, PortError, TurnModels};
use tamma_workflows::shared_flows;

const ORIGINAL_TEST: &str = "test('add', () => {\n  expect(add(1, 2)).toBe(3);\n});\n";
const WEAKENED_TEST: &str = "test('add', () => {});\n";
/// The same test, re-indented by a formatter.
const REINDENTED_TEST: &str = "test('add', () => {\n    expect(add(1, 2)).toBe(3);\n});\n";
/// The same test with Windows line ends only.
const CRLF_TEST: &str = "test('add', () => {\r\n  expect(add(1, 2)).toBe(3);\r\n});\r\n";
const TEST_FILE: &str = "test/app.test.js";

#[derive(Debug)]
struct Passing;

impl CommandRunner for Passing {
    fn run(&self, _cwd: &Path, _argv: &[String], _timeout: std::time::Duration) -> CommandOutcome {
        CommandOutcome {
            exit_code: Some(0),
            output_tail: "1 passed\n".into(),
            full_output: None,
            report: None,
            timed_out: false,
        }
    }
}

/// Writes `first` over [`TEST_FILE`] on its first turn (when given), or on every turn when
/// `every_turn`; `adds` is a new test file written on the first turn, and with `commit` the
/// first turn commits what it wrote. Every other turn changes nothing. Each turn says it
/// succeeded.
#[derive(Debug)]
struct EditThenIdle {
    root: PathBuf,
    first: Option<&'static str>,
    every_turn: bool,
    adds: Option<(&'static str, &'static str)>,
    commit: bool,
    turns: AtomicUsize,
}

/// Commits everything in `repo`, as an agent's `git commit` would.
fn commit_all(repo: &Path, message: &str) {
    let git = tamma_git::Git::system().unwrap();
    git.cmd(repo).args(["add", "-A"]).run().unwrap();
    git.cmd(repo)
        .args(["commit", "-q", "--no-verify", "-m", message])
        .run()
        .unwrap();
}

impl DevAgent for EditThenIdle {
    fn turn(&self, _turn: &DevTurn) -> std::result::Result<DevReply, PortError> {
        let n = self.turns.fetch_add(1, Ordering::SeqCst);
        if n == 0 || self.every_turn {
            if let Some(text) = self.first {
                std::fs::write(self.root.join(TEST_FILE), text).unwrap();
            }
        }
        if n == 0 {
            if let Some((rel, text)) = self.adds {
                std::fs::write(self.root.join(rel), text).unwrap();
            }
            if self.commit {
                commit_all(&self.root, "the agent's change");
            }
        }
        Ok(DevReply {
            raw: json!({"status": "succeeded", "summary": "done"}).to_string(),
            provider_instance_id: Some("dev-1".into()),
            models: TurnModels::default(),
            ..Default::default()
        })
    }
}

/// build → verify → complete, as the recorded run had it.
fn build_then_verify() -> Value {
    json!([
        {
            "kind": "model",
            "stage_id": "build",
            "role": "developer",
            "brief": "Implement the change.",
            "tools": "edit",
            "on": { "succeeded": "verify", "needs_revision": "build", "failed": "escalate" }
        },
        {
            "kind": "action",
            "stage_id": "verify",
            "action": "verify_gate",
            "params": { "checks": ["test"] },
            "on": { "passed": "complete", "failed": "build" }
        }
    ])
}

struct Ran {
    status: String,
    turns: usize,
    test_now: String,
    /// The run as the Desktop shows it (`devruns_get`).
    view: Value,
    /// The run at the upgrade card, before it was answered.
    card: Option<Value>,
    /// Why the Orchestrator's answer at the upgrade card was refused (`None`: it went through).
    orc_refused: Option<String>,
    repo: PathBuf,
    h: Harness,
    _dir: tempfile::TempDir,
}

/// What the agent does on its turns (see [`EditThenIdle`]).
#[derive(Clone, Copy, Default)]
struct Turns {
    first: Option<&'static str>,
    every_turn: bool,
    adds: Option<(&'static str, &'static str)>,
    commit: bool,
}

fn first(text: &'static str) -> Turns {
    Turns {
        first: Some(text),
        ..Turns::default()
    }
}

/// A repo whose `test/app.test.js` holds [`ORIGINAL_TEST`] at its commit, `before_run` written
/// over it (uncommitted) before the run starts, and a run of the flow `stages` whose agent
/// takes `turns`.
fn run(stages: Value, before_run: Option<&str>, turns: Turns) -> Ran {
    run_with(stages, before_run, turns, true, None)
}

/// An upgrade in the middle of a run. After the first drive stops at a wait, the run's facts are
/// put back as a version before the pre-run baseline left them, `edit` (when given) is written
/// over the test as such a version's refused edit stayed (and committed with `commit_edit`),
/// `adds` is a file of the person's the base does not have, and the wait is answered `retry`.
/// At the card the run then stops at, the Orchestrator tries `orc` (when given), the test is
/// made read-only with `read_only`, and the person answers `answer` (when given).
///
/// `base`: `None` keeps the run's base commit; `Some(None)` drops it, as a run that never
/// pinned one; `Some(Some(oid))` replaces it. With `at_start` the facts are rewritten before
/// the first drive instead, as a step 1 an earlier version stopped in the middle of its turn.
#[derive(Clone, Copy, Default)]
struct Upgrade {
    edit: Option<&'static str>,
    commit_edit: bool,
    adds: Option<(&'static str, &'static str)>,
    base: Option<Option<&'static str>>,
    at_start: bool,
    orc: Option<&'static str>,
    read_only: bool,
    answer: Option<&'static str>,
}

/// Rewrites the run's stored facts as a version before the pre-run baseline left them.
fn rewind_facts(db_path: &Path, run_id: &str, up: &Upgrade) {
    let db = rusqlite::Connection::open(db_path).unwrap();
    let stored: String = db
        .query_row(
            "SELECT facts FROM dev_run_data WHERE run_id = ?1",
            [run_id],
            |r| r.get(0),
        )
        .unwrap();
    let mut facts: Value = serde_json::from_str(&stored).unwrap();
    let facts_obj = facts.as_object_mut().unwrap();
    for key in [
        "pre_run_recorded",
        "dirty_before",
        "base_tracked_snapshot",
        "base_tracked_snapshot_incomplete",
    ] {
        facts_obj.remove(key);
    }
    match up.base {
        None => {}
        Some(None) => {
            facts_obj.remove("base_oid");
        }
        Some(Some(oid)) => {
            facts_obj.insert("base_oid".into(), json!(oid));
        }
    }
    if up.at_start {
        // The earlier version's turn of step 1 was stopped before it finished.
        facts_obj.insert("interrupted_step".into(), json!(1));
        facts_obj.insert("interrupted_turns".into(), json!(1));
    }
    db.execute(
        "UPDATE dev_run_data SET facts = ?1 WHERE run_id = ?2",
        rusqlite::params![facts.to_string(), run_id],
    )
    .unwrap();
}

/// Sets or clears the read-only flag of `path`.
fn set_read_only(path: &Path, read_only: bool) {
    let mut perms = std::fs::metadata(path).unwrap().permissions();
    #[allow(clippy::permissions_set_readonly_false)]
    perms.set_readonly(read_only);
    std::fs::set_permissions(path, perms).unwrap();
}

/// Answers the run's open wait with `choice` and drives it on.
fn answer(wf: &tamma_workflows::Workflows, run_id: &str, choice: &str) {
    let r = wf.devruns_get(json!({"run_id": run_id})).unwrap();
    wf.devruns_respond(
        json!({"run_id": run_id, "wait_id": r["wait"]["wait_id"], "choice": choice}),
        "local:test",
    )
    .unwrap();
    let _ = wf.devrun_drive(run_id);
}

/// [`run`], in a repo with no commit when `!committed` (the run then has no base commit), with
/// an `upgrade` in the middle when given.
fn run_with(
    stages: Value,
    before_run: Option<&str>,
    turns: Turns,
    committed: bool,
    upgrade: Option<Upgrade>,
) -> Ran {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(repo.join("test")).unwrap();
    let git = tamma_git::Git::system().unwrap();
    git.cmd(&repo).args(["init"]).run().unwrap();
    for (k, v) in [
        ("user.email", "t@example.com"),
        ("user.name", "Test"),
        ("core.autocrlf", "false"),
    ] {
        git.cmd(&repo).args(["config", k, v]).run().unwrap();
    }
    std::fs::write(repo.join("app.js"), "exports.add = (a, b) => a + b;\n").unwrap();
    std::fs::write(repo.join(TEST_FILE), ORIGINAL_TEST).unwrap();
    let base_oid = committed.then(|| {
        git.cmd(&repo).args(["add", "."]).run().unwrap();
        git.cmd(&repo).args(["commit", "-m", "init"]).run().unwrap();
        String::from_utf8_lossy(
            &git.cmd(&repo)
                .args(["rev-parse", "HEAD"])
                .run()
                .unwrap()
                .stdout,
        )
        .trim()
        .to_owned()
    });
    if let Some(text) = before_run {
        std::fs::write(repo.join(TEST_FILE), text).unwrap();
    }

    let agent = Arc::new(EditThenIdle {
        root: repo.clone(),
        first: turns.first,
        every_turn: turns.every_turn,
        adds: turns.adds,
        commit: turns.commit,
        turns: AtomicUsize::new(0),
    });
    let h = Harness::new();
    let mut cfg = h.config();
    cfg.devruns.enabled = true;
    cfg.ports.dev_agent = Some(agent.clone());
    cfg.ports.runner = Arc::new(Passing);
    cfg.ports.workspace = Some(Arc::new(
        tamma_git::Workspace::open(tamma_git::WorkspaceConfig::new(dir.path().join("ws"))).unwrap(),
    ));
    let events = h.events.clone();
    let wf = common::open_after_tutorial(
        cfg,
        Arc::new(move |e: &tamma_workflows::events::WorkflowEvent| {
            events.lock().unwrap().push(e.clone());
            Ok(())
        }),
    )
    .unwrap();
    wf.confirm_caller_test_commands_for_tests();
    let doc = json!({
        "id": "adl.coding",
        "version": "2.0.0",
        "requires": { "engine": ">=3" },
        "title": "Sample coding flow",
        "description": "Synthetic engine-3 coding flow for tests.",
        "bounds": { "max_steps": 12, "max_rounds": 4, "max_review_rounds": 2 },
        "triggers": { "coding-task": { "each_start_runs": true } },
        "stages": stages,
    });
    let loaded = shared_flows::load(&[("adl.coding", &doc.to_string())]);
    assert!(loaded.broken.is_empty(), "{:?}", loaded.broken);
    wf.set_shared_flows(loaded);

    let run_id = wf
        .devrun_start(&DevStart {
            kind: Kind::Coding,
            project_id: "proj-1".into(),
            thread_id: Some("thr-1".into()),
            work_workflow_id: String::new(),
            work_stage: "impl".into(),
            request: "Add sub helper".into(),
            labels: Vec::new(),
            worktree: repo.clone(),
            origin: "chat".into(),
            test_command: Some(vec!["npm".into(), "test".into()]),
            lint_command: None,
            base_oid,
            parent_run_id: None,
            request_id: None,
            single_session: false,
            direct_fix_reason: None,
        })
        .unwrap();
    let db_path = h.config().dir.join("workflows.sqlite");
    let early = upgrade.filter(|up| up.at_start);
    if let Some(up) = early {
        rewind_facts(&db_path, &run_id, &up);
        if let Some(text) = up.edit {
            std::fs::write(repo.join(TEST_FILE), text).unwrap();
        }
    }
    let mut status = wf.devrun_drive(&run_id).unwrap();
    let (mut card, mut orc_refused) = (None, None);
    if let Some(up) = upgrade {
        if !up.at_start {
            rewind_facts(&db_path, &run_id, &up);
            if let Some(text) = up.edit {
                std::fs::write(repo.join(TEST_FILE), text).unwrap();
                if up.commit_edit {
                    commit_all(&repo, "an earlier version's edit");
                }
            }
            if let Some((rel, text)) = up.adds {
                std::fs::write(repo.join(rel), text).unwrap();
            }
            answer(&wf, &run_id, "retry");
        }
        let at = wf.devruns_get(json!({"run_id": run_id})).unwrap();
        if let Some(choice) = up.orc {
            orc_refused = wf
                .devruns_answer_as_orchestrator_for_tests(json!({
                    "run_id": run_id, "wait_id": at["wait"]["wait_id"], "choice": choice,
                }))
                .err()
                .map(|e| e.to_string());
        }
        card = Some(at);
        if up.read_only {
            set_read_only(&repo.join(TEST_FILE), true);
        }
        if let Some(choice) = up.answer {
            answer(&wf, &run_id, choice);
        }
        if up.read_only {
            set_read_only(&repo.join(TEST_FILE), false);
        }
        status = wf.devrun_status(&run_id).unwrap().unwrap().0;
    }
    Ran {
        status,
        turns: agent.turns.load(Ordering::SeqCst),
        test_now: std::fs::read_to_string(repo.join(TEST_FILE)).unwrap(),
        view: wf.devruns_get(json!({"run_id": run_id})).unwrap(),
        card,
        orc_refused,
        repo,
        h,
        _dir: dir,
    }
}

/// (a) The recorded layout: turn 1 weakens the existing test and is refused; turn 2 changes
/// nothing. The run never completes with the weakened test: the refused edit is put back, and
/// the retry's own check against the base sees the test as it was.
#[test]
fn a_retry_that_changes_nothing_does_not_keep_an_edited_existing_test() {
    let ran = run(build_then_verify(), None, first(WEAKENED_TEST));
    assert!(
        !(ran.status == "completed" && ran.test_now != ORIGINAL_TEST),
        "the run completed (after {} turns) with the existing test still edited",
        ran.turns
    );
    assert_eq!(ran.test_now, ORIGINAL_TEST, "the refused edit is put back");
    assert_eq!(ran.status, "completed");
    assert_eq!(ran.turns, 2, "one refusal, one retry");
}

/// (a) `verify_gate` compares with the base too: an edit the editing floors did not refuse
/// (here a read-only review that wrote the test anyway) never passes verify.
#[test]
fn verify_never_passes_with_an_existing_test_edited() {
    let stages = json!([
        {
            "kind": "model",
            "stage_id": "review",
            "role": "reviewer",
            "brief": "Review the change.",
            "tools": "read_only",
            "on": { "succeeded": "verify", "failed": "verify" }
        },
        {
            "kind": "action",
            "stage_id": "verify",
            "action": "verify_gate",
            "params": { "checks": ["test"] },
            "on": { "passed": "complete", "failed": "escalate" }
        }
    ]);
    let ran = run(stages, None, first(WEAKENED_TEST));
    assert!(
        !(ran.status == "completed" && ran.test_now != ORIGINAL_TEST),
        "verify passed with the existing test still edited"
    );
    assert_asks_the_person(&ran, "flow_escalated");
    assert_eq!(ran.turns, 1);
}

/// (b) What the person had before the run is the base it is held to: their own uncommitted
/// change to the test is no edit, so the checks on every turn and at verify let it stand.
#[test]
fn the_persons_own_change_made_before_the_run_stands() {
    let ran = run(build_then_verify(), Some(WEAKENED_TEST), Turns::default());
    assert_eq!(ran.status, "completed");
    assert_eq!(ran.turns, 1, "never refused");
    assert_eq!(ran.test_now, WEAKENED_TEST, "the person's change is kept");
}

/// (c) A tool that only re-indented the test changed it, so it is refused once and put back;
/// the next turn goes on. It never loops on the same refusal.
#[test]
fn a_reformatted_test_is_put_back_once_and_the_run_goes_on() {
    let ran = run(build_then_verify(), None, first(REINDENTED_TEST));
    assert_eq!(ran.status, "completed");
    assert_eq!(ran.turns, 2, "refused once, then the run went on");
    assert_eq!(ran.test_now, ORIGINAL_TEST);
}

/// (c) Line ends alone are not an edit: nothing is refused or asked again.
#[test]
fn line_ends_alone_are_no_edit() {
    let ran = run(build_then_verify(), None, first(CRLF_TEST));
    assert_eq!(ran.status, "completed");
    assert_eq!(ran.turns, 1, "never refused");
    assert_eq!(ran.test_now, CRLF_TEST);
}

/// Asserts that the run waits for the person at `reason` with the test as it was at the base,
/// and never completed.
fn assert_asks_the_person(ran: &Ran, reason: &str) {
    assert_ne!(ran.status, "completed", "{}", ran.view);
    assert_eq!(ran.status, "active", "{}", ran.view);
    assert_eq!(ran.view["phase"], "human", "{}", ran.view);
    assert_eq!(ran.view["wait"]["reason_code"], reason, "{}", ran.view);
    assert_eq!(ran.view["waiting_for_you"], true, "{}", ran.view);
    assert_eq!(ran.test_now, ORIGINAL_TEST, "the refused edit is put back");
}

/// An agent that edits the existing test on every turn never gets the edit approved by a
/// retry, and never loops: the recorded flow sends `needs_revision` back to `build` by name, so
/// the flow's `max_rounds` (4) ends it at a question to the person after four turns.
#[test]
fn an_edit_repeated_every_turn_ends_at_a_question_to_the_person() {
    let ran = run(
        build_then_verify(),
        None,
        Turns {
            first: Some(WEAKENED_TEST),
            every_turn: true,
            adds: None,
            commit: false,
        },
    );
    assert_asks_the_person(&ran, "max_rounds");
    assert_eq!(ran.turns, 4, "one turn per round, up to max_rounds");
}

/// The same with no route for `needs_revision`: the stage's attempts (3 by default) are spent
/// and the step escalates to a question.
#[test]
fn an_edit_repeated_every_turn_spends_the_stages_attempts_then_asks() {
    let mut stages = build_then_verify();
    stages[0]["on"] = json!({ "succeeded": "verify", "failed": "escalate" });
    let ran = run(
        stages,
        None,
        Turns {
            first: Some(WEAKENED_TEST),
            every_turn: true,
            adds: None,
            commit: false,
        },
    );
    assert_asks_the_person(&ran, "flow_escalated");
    assert_eq!(ran.turns, 3, "the stage's three attempts");
}

const NEW_TEST_FILE: &str = "test/sub.test.js";
/// A new test the base passes too: the test runner here passes everything.
const NEW_TEST: &str = "test('sub', () => {\n  expect(1).toBe(1);\n});\n";

/// A new test that passes on the base proves nothing. Turn 1 adds one and is refused
/// (`new_tests_pass_on_base`); later turns change nothing. Verify runs the new tests on the
/// base too, so the run never completes on them: it ends at the flow's `max_rounds`.
#[test]
fn a_retry_that_changes_nothing_never_completes_with_new_tests_that_pass_on_base() {
    let ran = run(
        build_then_verify(),
        None,
        Turns {
            adds: Some((NEW_TEST_FILE, NEW_TEST)),
            ..Turns::default()
        },
    );
    assert_ne!(
        ran.status, "completed",
        "the run completed (after {} turns) with new tests that pass on the base",
        ran.turns
    );
    assert_asks_the_person(&ran, "max_rounds");
    assert_eq!(
        ran.turns, 4,
        "refused by the floor once, then by verify each round"
    );
}

/// A refused edit is put back to what the person had before the run, never to the commit: their
/// own uncommitted change to the test survives the run's refused edit of it.
#[test]
fn a_refused_edit_is_put_back_to_the_persons_version_not_the_commit() {
    let ran = run(
        build_then_verify(),
        Some(WEAKENED_TEST),
        first(REINDENTED_TEST),
    );
    assert_eq!(ran.status, "completed", "{}", ran.view);
    assert_eq!(ran.turns, 2, "refused once, then the run went on");
    assert_eq!(
        ran.test_now, WEAKENED_TEST,
        "the person's change is what is put back"
    );
}

/// With no base commit the tests as they were cannot be told, and HEAD is no stand-in: an
/// editing step's floors cannot run, so the step fails (`floor_unavailable`) and the flow asks
/// the person (`flow_escalated`). It never completes unchecked.
#[test]
fn with_no_base_commit_an_editing_step_cannot_be_checked_and_asks() {
    let ran = run_with(build_then_verify(), None, first(WEAKENED_TEST), false, None);
    assert_ne!(ran.status, "completed", "{}", ran.view);
    assert_eq!(ran.status, "active", "{}", ran.view);
    assert_eq!(ran.view["phase"], "human", "{}", ran.view);
    assert_eq!(
        ran.view["wait"]["reason_code"], "flow_escalated",
        "{}",
        ran.view
    );
    assert_eq!(ran.view["waiting_for_you"], true, "{}", ran.view);
    assert_eq!(ran.turns, 1);
}

/// One build stage that stops at a question after every turn, so a run can be upgraded at it.
fn build_then_ask() -> Value {
    json!([{
        "kind": "model",
        "stage_id": "build",
        "role": "developer",
        "brief": "Implement the change.",
        "tools": "edit",
        "on": { "succeeded": "escalate", "needs_revision": "build", "failed": "escalate" }
    }])
}

fn upgraded(edit: Option<&'static str>, answer: Option<&'static str>) -> Ran {
    upgraded_with(Upgrade {
        edit,
        answer,
        ..Upgrade::default()
    })
}

fn upgraded_with(up: Upgrade) -> Ran {
    run_with(build_then_ask(), None, Turns::default(), true, Some(up))
}

/// The ids of the choices the run's open wait offers.
fn choices(view: &Value) -> Vec<String> {
    view["wait"]["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["id"].as_str().unwrap().to_owned())
        .collect()
}

/// Asserts that `ran` stopped at the upgrade card before any further turn, offering `offered`.
fn assert_at_the_upgrade_card(ran: &Ran, offered: &[&str], turns: usize) {
    assert_eq!(ran.status, "active", "{}", ran.view);
    assert_eq!(ran.view["phase"], "human", "{}", ran.view);
    assert_eq!(
        ran.view["wait"]["reason_code"], "unrecorded_test_changes",
        "{}",
        ran.view
    );
    assert_eq!(ran.view["waiting_for_you"], true, "{}", ran.view);
    assert_eq!(choices(&ran.view), offered, "{}", ran.view);
    assert_eq!(ran.turns, turns, "no turn before the person answers");
}

/// A run in flight when Tamma was upgraded has no pre-run baseline. An existing test that
/// differs from the base may be an edit an earlier version left, so it is never adopted as the
/// person's: the run asks the person, with the file named, before another turn.
#[test]
fn an_in_flight_run_with_an_edited_test_asks_the_person_before_going_on() {
    let ran = upgraded(Some(WEAKENED_TEST), None);
    assert_eq!(ran.status, "active", "{}", ran.view);
    assert_eq!(ran.view["phase"], "human", "{}", ran.view);
    assert_eq!(
        ran.view["wait"]["reason_code"], "unrecorded_test_changes",
        "{}",
        ran.view
    );
    assert_eq!(ran.view["waiting_for_you"], true, "{}", ran.view);
    assert_eq!(
        choices(&ran.view),
        ["keep_as_mine", "restore_tests", "abort"],
        "{}",
        ran.view
    );
    let question = ran.view["wait"]["question"].as_str().unwrap();
    assert!(
        question.contains(TEST_FILE),
        "the card names the file: {question}"
    );
    assert!(
        question.contains("keeps a copy"),
        "the card says a restore loses nothing: {question}"
    );
    assert_eq!(ran.turns, 1, "no turn before the person answers");
    assert_eq!(
        ran.test_now, WEAKENED_TEST,
        "nothing is changed before the answer"
    );
}

/// "Restore them": the files go back to the base and the run goes on.
#[test]
fn restoring_at_the_upgrade_card_puts_the_tests_back_and_goes_on() {
    let ran = upgraded(Some(WEAKENED_TEST), Some("restore_tests"));
    assert_eq!(ran.test_now, ORIGINAL_TEST);
    assert_eq!(ran.turns, 2, "the run went on");
    assert_eq!(
        ran.view["wait"]["reason_code"], "flow_escalated",
        "{}",
        ran.view
    );
}

/// "Keep them as mine": the change becomes the person's baseline; it is never refused or put
/// back after that.
#[test]
fn keeping_at_the_upgrade_card_makes_the_change_the_persons() {
    let ran = upgraded(Some(WEAKENED_TEST), Some("keep_as_mine"));
    assert_eq!(ran.test_now, WEAKENED_TEST);
    assert_eq!(ran.turns, 2, "the run went on");
    assert_eq!(
        ran.view["wait"]["reason_code"], "flow_escalated",
        "{}",
        ran.view
    );
}

/// Nothing differs from the base: the baseline is recorded without a question.
#[test]
fn an_in_flight_run_with_no_test_changed_goes_on_without_asking() {
    let ran = upgraded(None, None);
    assert_eq!(ran.turns, 2, "the run went on");
    assert_eq!(
        ran.view["wait"]["reason_code"], "flow_escalated",
        "{}",
        ran.view
    );
    assert_eq!(ran.test_now, ORIGINAL_TEST);
}

/// H1: the upgrade card is the person's alone. The Orchestrator's answer is refused and the card
/// stays open, unanswered.
#[test]
fn the_orchestrator_cannot_answer_the_upgrade_card() {
    let ran = upgraded_with(Upgrade {
        edit: Some(WEAKENED_TEST),
        orc: Some("keep_as_mine"),
        ..Upgrade::default()
    });
    assert!(
        ran.orc_refused.is_some(),
        "the Orchestrator answered: {}",
        ran.view
    );
    let card = ran.card.as_ref().unwrap();
    assert_eq!(
        ran.view["wait"]["wait_id"], card["wait"]["wait_id"],
        "{}",
        ran.view
    );
    assert_at_the_upgrade_card(&ran, &["keep_as_mine", "restore_tests", "abort"], 1);
    // `answered_by` is the run's last answer: the person's `retry` before the card.
    assert_eq!(ran.view["answered_by"], "person", "{}", ran.view);
    assert_eq!(ran.test_now, WEAKENED_TEST);
}

/// H2: an edit committed in the same turn is no way past the floor: the existing test is
/// compared from the base commit to the worktree, so the weakened test is refused and put back.
#[test]
fn an_edit_committed_in_the_same_turn_is_refused_and_put_back() {
    let ran = run(
        build_then_verify(),
        None,
        Turns {
            first: Some(WEAKENED_TEST),
            commit: true,
            ..Turns::default()
        },
    );
    assert!(
        !(ran.status == "completed" && ran.test_now != ORIGINAL_TEST),
        "the run completed (after {} turns) with the weakened test committed",
        ran.turns
    );
    assert_eq!(ran.test_now, ORIGINAL_TEST, "the refused edit is put back");
    assert_eq!(ran.turns, 2, "one refusal, one retry");
}

/// H2: new tests a step committed are still the run's: verify runs them on the base, and a
/// test the base passes too never reaches done.
#[test]
fn new_tests_that_pass_on_base_are_caught_after_a_commit_step() {
    let ran = run(
        build_then_verify(),
        None,
        Turns {
            adds: Some((NEW_TEST_FILE, NEW_TEST)),
            commit: true,
            ..Turns::default()
        },
    );
    assert_ne!(
        ran.status, "completed",
        "the run completed (after {} turns) with committed new tests that pass on the base",
        ran.turns
    );
    assert_asks_the_person(&ran, "max_rounds");
    assert_eq!(ran.turns, 4);
}

const MY_TEST_FILE: &str = "test/mine.test.js";

/// M3: "Restore them" never deletes. The weakened tracked test goes back to the base; a test
/// file of the person's that the base does not have stays as it is (and is not adopted as
/// theirs: verify still runs it on the base).
#[test]
fn restore_keeps_the_persons_new_test_file_and_puts_back_a_weakened_tracked_test() {
    let ran = upgraded_with(Upgrade {
        edit: Some(WEAKENED_TEST),
        adds: Some((MY_TEST_FILE, NEW_TEST)),
        answer: Some("restore_tests"),
        ..Upgrade::default()
    });
    let card = ran.card.as_ref().unwrap();
    let question = card["wait"]["question"].as_str().unwrap();
    assert!(question.contains(MY_TEST_FILE), "{question}");
    assert_eq!(ran.test_now, ORIGINAL_TEST, "the tracked test is put back");
    assert_eq!(
        std::fs::read_to_string(ran.repo.join(MY_TEST_FILE)).unwrap(),
        NEW_TEST,
        "the file the base does not have is kept"
    );
    assert_eq!(ran.turns, 2, "the run went on");
    assert_eq!(
        ran.view["wait"]["reason_code"], "flow_escalated",
        "{}",
        ran.view
    );
}

/// M4: a run in flight never takes its base from HEAD (the run may have committed there): with
/// no base commit recorded it asks, and only keeping or stopping is offered.
#[test]
fn an_in_flight_run_with_no_base_commit_asks_instead_of_using_head() {
    let ran = upgraded_with(Upgrade {
        base: Some(None),
        ..Upgrade::default()
    });
    assert_at_the_upgrade_card(&ran, &["keep_as_mine", "abort"], 1);
    let question = ran.view["wait"]["question"].as_str().unwrap();
    assert!(question.contains("no base commit"), "{question}");
}

/// A step 1 an earlier version stopped in the middle of its turn counts as in flight: the edit
/// its turn left is asked about, never adopted silently.
#[test]
fn an_interrupted_first_step_asks_before_adopting_its_edit() {
    let ran = upgraded_with(Upgrade {
        edit: Some(WEAKENED_TEST),
        at_start: true,
        ..Upgrade::default()
    });
    assert_at_the_upgrade_card(&ran, &["keep_as_mine", "restore_tests", "abort"], 0);
    assert_eq!(ran.test_now, WEAKENED_TEST);
}

/// "Keep them as mine" keeps everything that differs from the base, an edit committed by an
/// earlier version included: it is not refused or put back on the next turn.
#[test]
fn keeping_at_the_upgrade_card_keeps_committed_edits_too() {
    let ran = upgraded_with(Upgrade {
        edit: Some(WEAKENED_TEST),
        commit_edit: true,
        answer: Some("keep_as_mine"),
        ..Upgrade::default()
    });
    assert_eq!(ran.test_now, WEAKENED_TEST);
    assert_eq!(ran.turns, 2, "the run went on without a refusal");
    assert_eq!(
        ran.view["wait"]["reason_code"], "flow_escalated",
        "{}",
        ran.view
    );
}

/// When the tests cannot be compared with the base, the card says so and offers keeping or
/// stopping: a restore that cannot work is not offered, so the card cannot loop.
#[test]
fn a_comparison_that_fails_asks_with_keep_or_stop() {
    let ran = upgraded_with(Upgrade {
        edit: Some(WEAKENED_TEST),
        base: Some(Some("0123456789abcdef0123456789abcdef01234567")),
        ..Upgrade::default()
    });
    assert_at_the_upgrade_card(&ran, &["keep_as_mine", "abort"], 1);
    let question = ran.view["wait"]["question"].as_str().unwrap();
    assert!(question.contains("could not compare"), "{question}");
}

/// A test that could not be put back is asked about again; nothing is adopted.
#[test]
fn a_test_that_could_not_be_restored_is_asked_about_again() {
    let ran = upgraded_with(Upgrade {
        edit: Some(WEAKENED_TEST),
        read_only: true,
        answer: Some("restore_tests"),
        ..Upgrade::default()
    });
    let card = ran.card.as_ref().unwrap();
    assert_ne!(
        ran.view["wait"]["wait_id"], card["wait"]["wait_id"],
        "asked again"
    );
    assert_at_the_upgrade_card(&ran, &["keep_as_mine", "restore_tests", "abort"], 1);
    assert_eq!(ran.test_now, WEAKENED_TEST);
}

/// verify_gate at the upgrade asks the same way, before it runs anything. The flow's one turn
/// is build's, before the upgrade (a flow taking `adl.coding` must have a model stage); the
/// retry goes back to verify, which asks before it runs.
#[test]
fn the_upgrade_card_is_raised_from_verify_too() {
    let mut stages = build_then_verify();
    stages[1]["on"] = json!({ "passed": "escalate", "failed": "escalate" });
    let ran = run_with(
        stages,
        None,
        Turns::default(),
        true,
        Some(Upgrade {
            edit: Some(WEAKENED_TEST),
            ..Upgrade::default()
        }),
    );
    assert_at_the_upgrade_card(&ran, &["keep_as_mine", "restore_tests", "abort"], 1);
    assert_eq!(ran.view["stage"], "verify", "{}", ran.view);
}

/// The card's event carries ids and codes only: no file name, no file content.
#[test]
fn the_upgrade_cards_event_carries_codes_only() {
    let ran = upgraded(Some(WEAKENED_TEST), None);
    let waits: Vec<Value> = ran
        .h
        .events_of("DEVRUN.RUN.WAITING")
        .into_iter()
        .filter(|e| e["reasonCode"] == "unrecorded_test_changes")
        .collect();
    assert_eq!(waits.len(), 1, "{waits:?}");
    let text = waits[0].to_string();
    assert!(!text.contains("app.test.js"), "{text}");
    assert!(!text.contains("expect("), "{text}");
}
