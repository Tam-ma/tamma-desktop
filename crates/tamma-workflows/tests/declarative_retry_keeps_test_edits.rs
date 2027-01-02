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
/// A source file with product code and inline tests, tracked at the base.
const LIB_FILE: &str = "src/lib.rs";
const LIB_RS: &str = "pub fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n\n#[cfg(test)]\nmod tests {\n    use super::*;\n\n    #[test]\n    fn adds() {\n        assert_eq!(add(1, 2), 3);\n    }\n}\n";
/// [`LIB_RS`] with its product code changed and its inline test weakened.
const LIB_RS_CHANGED: &str = "pub fn add(a: i32, b: i32) -> i32 {\n    a.wrapping_add(b)\n}\n\n#[cfg(test)]\nmod tests {\n    use super::*;\n\n    #[test]\n    fn adds() {}\n}\n";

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

    fn is_confined(&self) -> bool {
        true
    }
}

/// Writes `first` over [`TEST_FILE`] on its first turn (when given), or on every turn when
/// `every_turn`; `adds` is a new test file written on the first turn, and with `commit` the
/// first turn commits what it wrote. Every other turn changes nothing. Each turn says it
/// succeeded, and the prompt it was given is kept.
#[derive(Debug)]
struct EditThenIdle {
    root: PathBuf,
    first: Option<&'static str>,
    every_turn: bool,
    adds: Option<(&'static str, &'static str)>,
    commit: bool,
    turns: AtomicUsize,
    prompts: std::sync::Mutex<Vec<String>>,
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
    fn turn(&self, turn: &DevTurn) -> std::result::Result<DevReply, PortError> {
        self.prompts.lock().unwrap().push(turn.prompt.clone());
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
    /// The run's stored facts right after it started, before any step.
    facts_at_start: Value,
    /// The run's stored facts when the drive stopped.
    facts_at_end: Value,
    /// The prompt of each turn, in order.
    prompts: Vec<String>,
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
    /// The checkout's own settings name a hook, so Tamma's guarded git read refuses it.
    names_a_hook: bool,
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
/// over the test as such a version's refused edit stayed, and the wait is answered `retry`.
///
/// `base`: `None` keeps the run's base commit; `Some(None)` drops it, as a run that never
/// pinned one; `Some(Some(oid))` replaces it. With `at_start` the facts are rewritten before
/// the first drive instead, as a step 1 an earlier version stopped in the middle of its turn.
#[derive(Clone, Copy, Default)]
struct Upgrade {
    edit: Option<&'static str>,
    base: Option<Option<&'static str>>,
    at_start: bool,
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
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::write(repo.join(LIB_FILE), LIB_RS).unwrap();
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
    if turns.names_a_hook {
        // A hook named for no event: git never runs it, but the guarded read refuses the
        // checkout all the same.
        git.cmd(&repo)
            .args(["config", "hook.probe.command", "true"])
            .run()
            .unwrap();
    }

    let agent = Arc::new(EditThenIdle {
        root: repo.clone(),
        first: turns.first,
        every_turn: turns.every_turn,
        adds: turns.adds,
        commit: turns.commit,
        turns: AtomicUsize::new(0),
        prompts: std::sync::Mutex::new(Vec::new()),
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
    let facts_at_start = stored_facts(&db_path, &run_id);
    let early = upgrade.filter(|up| up.at_start);
    if let Some(up) = early {
        rewind_facts(&db_path, &run_id, &up);
        if let Some(text) = up.edit {
            std::fs::write(repo.join(TEST_FILE), text).unwrap();
        }
    }
    let mut status = wf.devrun_drive(&run_id).unwrap();
    if let Some(up) = upgrade {
        if !up.at_start {
            rewind_facts(&db_path, &run_id, &up);
            if let Some(text) = up.edit {
                std::fs::write(repo.join(TEST_FILE), text).unwrap();
            }
            answer(&wf, &run_id, "retry");
        }
        status = wf.devrun_status(&run_id).unwrap().unwrap().0;
    }
    let prompts = agent.prompts.lock().unwrap().clone();
    Ran {
        status,
        turns: agent.turns.load(Ordering::SeqCst),
        test_now: std::fs::read_to_string(repo.join(TEST_FILE)).unwrap(),
        view: wf.devruns_get(json!({"run_id": run_id})).unwrap(),
        facts_at_start,
        facts_at_end: stored_facts(&db_path, &run_id),
        prompts,
        repo,
        h,
        _dir: dir,
    }
}

/// The run's stored facts.
fn stored_facts(db_path: &Path, run_id: &str) -> Value {
    let db = rusqlite::Connection::open(db_path).unwrap();
    let stored: String = db
        .query_row(
            "SELECT facts FROM dev_run_data WHERE run_id = ?1",
            [run_id],
            |r| r.get(0),
        )
        .unwrap();
    serde_json::from_str(&stored).unwrap()
}

/// Whether git holds an object with exactly `text`: a copy Tamma kept (`git hash-object -w`).
fn kept_in_git(repo: &Path, text: &str) -> bool {
    let id = blob_id(repo, text);
    let git = tamma_git::Git::system().unwrap();
    git.cmd(repo)
        .args(["cat-file", "-e", &id])
        .run()
        .is_ok_and(|o| o.code == Some(0))
}

/// The id git gives a file holding exactly `text`.
fn blob_id(repo: &Path, text: &str) -> String {
    let git = tamma_git::Git::system().unwrap();
    let path = repo.join(".git").join("tamma-copy-probe");
    std::fs::write(&path, text).unwrap();
    let id = git
        .cmd(repo)
        .args(["hash-object", "--no-filters", "--"])
        .arg(&path)
        .run()
        .unwrap()
        .text();
    std::fs::remove_file(&path).unwrap();
    id.trim().to_owned()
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
    let ran = run(review_then_verify(), None, first(WEAKENED_TEST));
    assert!(
        !(ran.status == "completed" && ran.test_now != ORIGINAL_TEST),
        "verify passed with the existing test still edited"
    );
    assert_asks_the_person(&ran, "flow_escalated");
    assert_eq!(ran.turns, 1);
}

/// A read-only review, then verify: an edit the review made anyway reaches verify.
fn review_then_verify() -> Value {
    json!([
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
    ])
}

/// #1158 review 4: the post-turn floor keeps a copy of the refused edit in git before it puts
/// the test back, so the edit (it may be the person's, made in the same checkout mid-run) is
/// never lost.
#[test]
fn a_refused_edit_is_kept_as_a_copy_before_it_is_put_back() {
    let ran = run(build_then_verify(), None, first(WEAKENED_TEST));
    assert_eq!(ran.test_now, ORIGINAL_TEST, "the refused edit is put back");
    assert!(kept_in_git(&ran.repo, WEAKENED_TEST), "no copy was kept");
    // #1158 re-review 2: the refusal's note says where the copy is, whether or not the run
    // tells the project's thread. The next turn's prompt carries that note.
    let copy = format!(
        "{TEST_FILE}: git cat-file -p {}",
        blob_id(&ran.repo, WEAKENED_TEST)
    );
    assert!(ran.prompts[1].contains(&copy), "{}", ran.prompts[1]);
}

/// #1158 review 4: verify keeps a copy the same way before it puts an edit back.
#[test]
fn verify_keeps_a_copy_before_it_puts_an_edit_back() {
    let ran = run(review_then_verify(), None, first(WEAKENED_TEST));
    assert_eq!(ran.test_now, ORIGINAL_TEST, "verify put the edit back");
    assert!(kept_in_git(&ran.repo, WEAKENED_TEST), "no copy was kept");
}

/// A refused edit of a file that holds product code too is never put back whole: that would
/// take the run's product change with it, on every refusal. The file is named and left as it
/// is, and the refusal stands on every later turn, so the run never passes while the weakened
/// test stands. The edit is written on turn 1 only: turns 2 to 4 change nothing and are
/// refused all the same (#1153), each by the step's own check, never reaching verify.
#[test]
fn a_weakened_inline_test_is_refused_without_losing_the_product_change_beside_it() {
    let ran = run(
        build_then_verify(),
        None,
        Turns {
            adds: Some((LIB_FILE, LIB_RS_CHANGED)),
            ..Turns::default()
        },
    );
    let lib_now = std::fs::read_to_string(ran.repo.join(LIB_FILE)).unwrap();
    assert!(
        lib_now.contains("wrapping_add"),
        "the run's product change was put back: {lib_now}"
    );
    assert_ne!(
        ran.status, "completed",
        "the run completed with the weakened inline test"
    );
    assert_asks_the_person(&ran, "max_rounds");
    assert_eq!(ran.turns, 4, "every turn after the first changed nothing");
    // The view carries no step notes; the last step's is stored with the run.
    let notes = ran.facts_at_end["notes"].as_str().unwrap_or_default();
    assert!(
        notes.contains(&format!("Tamma left {LIB_FILE} as it is")),
        "the last turn's refusal names the file it left: {notes}"
    );
    assert!(!notes.starts_with("Verify"), "{notes}");
}

/// A mixed file a step left as it is is refused at verify too: verify names it, leaves it (the
/// product change stays), and the run never completes. The read-only review step's edit goes
/// unrefused by its own check (`read_only_mutated_worktree` fails it), so verify is the check
/// that sees it.
#[test]
fn verify_refuses_a_weakened_inline_test_and_leaves_its_product_change() {
    let ran = run(
        review_then_verify(),
        None,
        Turns {
            adds: Some((LIB_FILE, LIB_RS_CHANGED)),
            ..Turns::default()
        },
    );
    assert_ne!(ran.status, "completed", "{}", ran.view);
    let lib_now = std::fs::read_to_string(ran.repo.join(LIB_FILE)).unwrap();
    assert!(lib_now.contains("wrapping_add"), "{lib_now}");
    let notes = ran.facts_at_end["notes"].as_str().unwrap_or_default();
    assert!(notes.starts_with("Verify refused"), "{notes}");
    assert!(
        notes.contains(&format!("Tamma left {LIB_FILE} as it is")),
        "{notes}"
    );
}

/// #1158 re-review 1: in a checkout Tamma's guarded git read refuses (here its own settings
/// name a hook), the flow's checks list the run's changes with plain git instead, as before:
/// a product-only change passes the step and verify.
#[test]
fn where_the_guarded_read_is_refused_a_product_change_completes() {
    let ran = run(
        build_then_verify(),
        None,
        Turns {
            adds: Some(("app.js", "exports.add = (a, b) => b + a;\n")),
            names_a_hook: true,
            ..Turns::default()
        },
    );
    assert_eq!(ran.status, "completed", "{}", ran.view);
    assert_eq!(ran.turns, 1, "{}", ran.view);
}

/// #1158 re-review 1: in such a checkout a weakened test is still refused and put back.
#[test]
fn where_the_guarded_read_is_refused_a_weakened_test_is_still_refused() {
    let ran = run(
        build_then_verify(),
        None,
        Turns {
            first: Some(WEAKENED_TEST),
            names_a_hook: true,
            ..Turns::default()
        },
    );
    assert_eq!(ran.test_now, ORIGINAL_TEST, "the refused edit is put back");
    assert_eq!(ran.turns, 2, "one refusal, one retry: {}", ran.view);
    assert_eq!(ran.status, "completed", "{}", ran.view);
}

/// #1158 re-review 1: in such a checkout an edit committed in the same turn is still refused
/// (the plain listing adds `git diff --name-only <base> HEAD` to `git status`).
#[test]
fn where_the_guarded_read_is_refused_a_committed_weakened_test_is_still_refused() {
    let ran = run(
        build_then_verify(),
        None,
        Turns {
            first: Some(WEAKENED_TEST),
            commit: true,
            names_a_hook: true,
            ..Turns::default()
        },
    );
    assert_eq!(ran.test_now, ORIGINAL_TEST, "the refused edit is put back");
    assert_eq!(ran.turns, 2, "one refusal, one retry: {}", ran.view);
}

/// #1158 review 5: a run records the tests as they were when it starts, before any step: the
/// person's own uncommitted change is in that record, whatever step comes first.
#[test]
fn a_run_records_the_tests_as_they_were_when_it_starts() {
    let ran = run(build_then_verify(), Some(WEAKENED_TEST), Turns::default());
    let facts = &ran.facts_at_start;
    assert_eq!(facts["pre_run_recorded"], true, "{facts}");
    let dirty = facts["dirty_before"].to_string();
    assert!(dirty.contains(TEST_FILE), "{facts}");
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
            ..Turns::default()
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
            ..Turns::default()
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

/// With no base commit the tests as they were cannot be told, and HEAD is no stand-in: the run
/// stops before its first step (#1135's `no_base_commit`, Stop only), so no turn runs
/// unchecked and it never completes.
#[test]
fn with_no_base_commit_a_flow_run_stops_before_any_step() {
    let ran = run_with(build_then_verify(), None, first(WEAKENED_TEST), false, None);
    assert_at_the_stop_card(&ran, 0);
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

fn upgraded(edit: Option<&'static str>) -> Ran {
    upgraded_with(Upgrade {
        edit,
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

/// Asserts that `ran` stopped before any further turn at the card a run an earlier version
/// started gets when its tests cannot be held to what they were before it: #1135's no-base
/// card, which only stops the run. Nothing is adopted or put back.
fn assert_at_the_stop_card(ran: &Ran, turns: usize) {
    assert_eq!(ran.status, "active", "{}", ran.view);
    assert_eq!(ran.view["phase"], "human", "{}", ran.view);
    assert_eq!(
        ran.view["wait"]["reason_code"], "no_base_commit",
        "{}",
        ran.view
    );
    assert_eq!(ran.view["waiting_for_you"], true, "{}", ran.view);
    assert_eq!(choices(&ran.view), ["abort"], "{}", ran.view);
    assert_eq!(ran.turns, turns, "no turn after the card");
}

/// A run an earlier version started recorded nothing of the tests as they were. An existing
/// test that differs from the base may be an edit that version left, so it is never adopted
/// as the person's: the run stops at a card that names the file and can only be stopped.
#[test]
fn a_run_an_earlier_version_started_with_an_edited_test_can_only_be_stopped() {
    let ran = upgraded(Some(WEAKENED_TEST));
    assert_at_the_stop_card(&ran, 1);
    let question = ran.view["wait"]["question"].as_str().unwrap();
    assert!(
        question.contains(TEST_FILE),
        "the card names the file: {question}"
    );
    assert_eq!(ran.test_now, WEAKENED_TEST, "nothing is changed");
}

/// Nothing differs from the base: the baseline is recorded without a question.
#[test]
fn an_in_flight_run_with_no_test_changed_goes_on_without_asking() {
    let ran = upgraded(None);
    assert_eq!(ran.turns, 2, "the run went on");
    assert_eq!(
        ran.view["wait"]["reason_code"], "flow_escalated",
        "{}",
        ran.view
    );
    assert_eq!(ran.test_now, ORIGINAL_TEST);
}

/// H2: on a flow run on this computer, an edit committed in the same turn is no way past the
/// floor: the flow path compares the worktree with the base commit, not `git status`, so the
/// weakened test is refused and put back. (The staged and one-session paths still list changes
/// from `git status` and miss a committed edit: #1177.)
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

/// #1158 re-review F3: where the guarded read is refused, a new test the step committed is
/// found by the fallback's `git diff --name-only <base> HEAD` (`git status` shows nothing):
/// it passes on the base too, so it never reaches done.
#[test]
fn where_the_guarded_read_is_refused_committed_new_tests_that_pass_on_base_are_caught() {
    let ran = run(
        build_then_verify(),
        None,
        Turns {
            adds: Some((NEW_TEST_FILE, NEW_TEST)),
            commit: true,
            names_a_hook: true,
            ..Turns::default()
        },
    );
    assert_ne!(ran.status, "completed", "{}", ran.view);
    assert_asks_the_person(&ran, "max_rounds");
    let notes = ran.facts_at_end["notes"].as_str().unwrap_or_default();
    assert!(notes.contains("already pass on base"), "{notes}");
}

/// A run an earlier version started never takes its base from HEAD (the run may have
/// committed there): with no base commit recorded it can only be stopped.
#[test]
fn an_in_flight_run_with_no_base_commit_can_only_be_stopped() {
    let ran = upgraded_with(Upgrade {
        base: Some(None),
        ..Upgrade::default()
    });
    assert_at_the_stop_card(&ran, 1);
}

/// A step 1 an earlier version stopped in the middle of its turn: the edit its turn left is
/// never adopted silently.
#[test]
fn an_interrupted_first_step_of_an_earlier_version_can_only_be_stopped() {
    let ran = upgraded_with(Upgrade {
        edit: Some(WEAKENED_TEST),
        at_start: true,
        ..Upgrade::default()
    });
    assert_at_the_stop_card(&ran, 0);
    assert_eq!(ran.test_now, WEAKENED_TEST);
}

/// When the tests cannot be compared with the base, the card says so and only stops.
#[test]
fn a_comparison_that_fails_can_only_be_stopped() {
    let ran = upgraded_with(Upgrade {
        edit: Some(WEAKENED_TEST),
        base: Some(Some("0123456789abcdef0123456789abcdef01234567")),
        ..Upgrade::default()
    });
    assert_at_the_stop_card(&ran, 1);
    let question = ran.view["wait"]["question"].as_str().unwrap();
    assert!(question.contains("could not compare"), "{question}");
}

/// verify_gate asks the same way, before it runs anything. The flow's one turn is build's,
/// before the upgrade (a flow taking `adl.coding` must have a model stage); the retry goes
/// back to verify, which stops before it runs.
#[test]
fn the_stop_card_is_raised_from_verify_too() {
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
    assert_at_the_stop_card(&ran, 1);
    assert_eq!(ran.view["stage"], "verify", "{}", ran.view);
}

/// The card's event carries ids and codes only: no file name, no file content.
#[test]
fn the_stop_cards_event_carries_codes_only() {
    let ran = upgraded(Some(WEAKENED_TEST));
    let waits: Vec<Value> = ran
        .h
        .events_of("DEVRUN.RUN.WAITING")
        .into_iter()
        .filter(|e| e["reasonCode"] == "no_base_commit")
        .collect();
    assert_eq!(waits.len(), 1, "{waits:?}");
    let text = waits[0].to_string();
    assert!(!text.contains("app.test.js"), "{text}");
    assert!(!text.contains("expect("), "{text}");
}
