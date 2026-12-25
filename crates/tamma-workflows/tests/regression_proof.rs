//! #1227: after a send-back, Tamma itself proves a direct fix's new tests on the reviewed
//! revision. Real `node --test` runs in a real scratch checkout; the agent is scripted.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::Harness;
use serde_json::{json, Value};
use tamma_workflows::devruns::stages::ScriptedDevAgent;
use tamma_workflows::devruns::{coding, regression_proof as proof, DevStart, Kind};
use tamma_workflows::ports::{CommandOutcome, CommandRunner, ProcessRunner};
use tamma_workflows::Workflows;

/// The reviewed code: `half` is wrong for odd numbers, `double` is right.
const REVIEWED: &str = "exports.half = (n) => n / 2;\nexports.double = (n) => n * 2;\n";
const FIXED: &str = "exports.half = (n) => Math.floor(n / 2);\nexports.double = (n) => n * 2;\n";
const OLD_TEST: &str = "const { test } = require('node:test');\nconst assert = require('node:assert/strict');\nconst m = require('../src/math');\n\ntest('halves even numbers', () => { assert.equal(m.half(4), 2); });\n";
const FAILS_THERE: &str =
    "test('halves odd numbers down', () => { assert.equal(m.half(5), 2); });\n";
const PASSES_THERE: &str =
    "test('doubles odd numbers', () => { assert.equal(m.double(5), 10); });\n";

/// The real runner, with what it ran and where.
#[derive(Debug)]
struct Recording {
    inner: ProcessRunner,
    runs: Mutex<Vec<(PathBuf, Vec<String>)>>,
}

impl CommandRunner for Recording {
    fn run(&self, cwd: &Path, argv: &[String], timeout: Duration) -> CommandOutcome {
        self.runs
            .lock()
            .unwrap()
            .push((cwd.to_path_buf(), argv.to_vec()));
        self.inner.run(cwd, argv, timeout)
    }
}

struct Fx {
    h: Harness,
    repo: PathBuf,
    agent: Arc<ScriptedDevAgent>,
    runner: Arc<Recording>,
    limit: Duration,
    base: Option<String>,
}

fn git(repo: &Path, args: &[&str]) {
    tamma_git::Git::system()
        .unwrap()
        .cmd(repo)
        .args(args.iter().copied())
        .run()
        .unwrap();
}

fn write(repo: &Path, files: &[(&str, &str)]) {
    for (path, text) in files {
        let to = repo.join(path);
        std::fs::create_dir_all(to.parent().unwrap()).unwrap();
        std::fs::write(to, text).unwrap();
    }
}

fn with_old(more: &str) -> String {
    format!("{OLD_TEST}{more}")
}

fn fx() -> Fx {
    let (mut h, repo) = Harness::new().with_git();
    let agent = ScriptedDevAgent::new();
    let runner = Arc::new(Recording {
        inner: ProcessRunner::new(tamma_core::agent_pids::AgentPidRegistry::new()),
        runs: Mutex::default(),
    });
    h.dev_agent = Some(agent.clone());
    h.test_runner = Some(runner.clone());
    write(
        &repo,
        &[("src/math.js", REVIEWED), ("tests/math.test.js", OLD_TEST)],
    );
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "--no-verify", "-m", "reviewed"]);
    Fx {
        h,
        repo,
        agent,
        runner,
        limit: Duration::from_secs(30),
        base: None,
    }
}

impl Fx {
    fn open(&self) -> Workflows {
        let mut cfg = self.h.config();
        cfg.limits.regression_proof_timeout = self.limit;
        let events = self.h.events.clone();
        let wf = common::open_after_tutorial(
            cfg,
            Arc::new(move |e: &tamma_workflows::WorkflowEvent| {
                events.lock().unwrap().push(e.clone());
                Ok(())
            }),
        )
        .unwrap();
        wf.governance_dial_set(json!({"value": 90}), "local:test")
            .unwrap();
        wf
    }

    /// The agent's next fix turn writes `files`.
    fn fix(&self, stage: &str, files: &[(&str, &str)]) {
        let checks: Vec<Value> = coding::required_checks(stage)
            .iter()
            .map(|id| json!({"id": id, "status": "done", "evidence": "node --test: all pass"}))
            .collect();
        self.agent.on_with_files(
            Kind::Coding,
            stage,
            json!({"status": "succeeded", "checks": checks, "tests_passed": true,
                "review_approved": true, "document": "Fixed."}),
            files,
        );
    }

    /// Runs a one-session direct fix to its end.
    fn run(&self, command: Option<&[&str]>) -> (Workflows, Value) {
        self.run_as(command, true)
    }

    fn run_as(&self, command: Option<&[&str]>, single_session: bool) -> (Workflows, Value) {
        let wf = self.open();
        let id = wf
            .devrun_start(&DevStart {
                kind: Kind::Coding,
                project_id: "proj".into(),
                thread_id: None,
                work_workflow_id: "wf-none".into(),
                work_stage: "implement/devrun".into(),
                parent_run_id: None,
                request: "half() must round down.".into(),
                labels: vec!["tamma:feature".into()],
                worktree: self.repo.clone(),
                origin: "chat".into(),
                request_id: None,
                test_command: command.map(|c| c.iter().map(|s| (*s).to_owned()).collect()),
                lint_command: None,
                base_oid: self.base.clone(),
                single_session,
                direct_fix_reason: Some("diff_review".into()),
            })
            .unwrap();
        wf.devrun_drive(&id).unwrap();
        let view = wf.devruns_get(json!({"run_id": id})).unwrap();
        (wf, view)
    }

    /// The runs in a scratch checkout, by what they were asked to run.
    fn scratch_runs(&self) -> Vec<Vec<String>> {
        let repo = std::fs::canonicalize(&self.repo).unwrap();
        self.runner
            .runs
            .lock()
            .unwrap()
            .iter()
            .filter(|(cwd, _)| !cwd.starts_with(&repo) && !cwd.starts_with(&self.repo))
            .map(|(_, argv)| argv.clone())
            .collect()
    }

    fn prompts(&self) -> Vec<String> {
        self.agent.calls().into_iter().map(|c| c.prompt).collect()
    }
}

const NODE: &[&str] = &["node", "--test"];

fn seen(view: &Value) -> &Value {
    assert_eq!(view["status"], "completed", "{view}");
    &view["summary"]["regression_proof"]
}

#[test]
fn a_new_test_that_fails_only_on_the_reviewed_code_is_proven() {
    let f = fx();
    f.fix(
        coding::SESSION,
        &[
            ("src/math.js", FIXED),
            ("tests/math.test.js", &with_old(FAILS_THERE)),
        ],
    );
    let (_wf, view) = f.run(Some(NODE));
    assert_eq!(
        *seen(&view),
        json!({"code": proof::PROVEN, "proven": true, "newTests": 1, "failed": 1,
            "timedOut": 0, "stillPassing": 0, "atLeastOne": false})
    );
    // One run with the fix and one on the reviewed code, of the changed test file alone.
    let runs = f.scratch_runs();
    assert_eq!(runs.len(), 2, "{runs:?}");
    assert!(
        runs.iter()
            .all(|r| r.last().unwrap() == "tests/math.test.js"),
        "{runs:?}"
    );
    // The agent is told to write the test and to leave the proof to Tamma.
    let prompts = f.prompts();
    assert_eq!(prompts.len(), 1, "one turn");
    assert!(
        prompts[0].contains("add a regression test that fails without the fix")
            && prompts[0].contains("Do not prove the failing half yourself")
            && prompts[0].contains("say nothing yourself about whether they are proven"),
        "{}",
        prompts[0]
    );
    // The worktree is the fix's still.
    assert_eq!(
        std::fs::read_to_string(f.repo.join("src/math.js")).unwrap(),
        FIXED
    );
    // The event carries the code and counts, never a test's name.
    let measured = f.h.events_of("DEVRUN.TESTS.MEASURED");
    assert_eq!(measured[0]["regressionProof"]["code"], proof::PROVEN);
    assert!(!json!(measured).to_string().contains("halves odd"));
}

/// The reviewed work is often not committed yet: it is the reviewed revision all the same.
#[test]
fn the_reviewed_revision_holds_the_uncommitted_work_that_was_reviewed() {
    let f = fx();
    write(
        &f.repo,
        &[("src/third.js", "exports.third = (n) => n / 3;\n")],
    );
    let test = "const { test } = require('node:test');\nconst assert = require('node:assert/strict');\nconst { third } = require('../src/third');\ntest('thirds round down', () => { assert.equal(third(4), 1); });\n";
    f.fix(
        coding::SESSION,
        &[
            (
                "src/third.js",
                "exports.third = (n) => Math.floor(n / 3);\n",
            ),
            ("tests/third.test.js", test),
        ],
    );
    let (_wf, view) = f.run(Some(NODE));
    // Without the uncommitted module the test file would not load: a build failure, no proof.
    assert_eq!(seen(&view)["code"], proof::PROVEN, "{view}");
}

#[test]
fn a_new_test_that_passes_on_both_goes_back_once_by_name_and_is_then_recorded() {
    let f = fx();
    let both = with_old(&format!("{FAILS_THERE}{PASSES_THERE}"));
    f.fix(
        coding::SESSION,
        &[("src/math.js", FIXED), ("tests/math.test.js", &both)],
    );
    // The agent keeps the test: it covers something that already worked.
    f.fix(coding::SESSION, &[]);
    let (_wf, view) = f.run(Some(NODE));
    let seen = seen(&view);
    assert_eq!(seen["code"], proof::PASSES_ON_REVIEWED);
    assert_eq!(seen["proven"], false);
    assert_eq!(seen["newTests"], 2);
    assert_eq!(seen["stillPassing"], 1);
    let prompts = f.prompts();
    assert_eq!(prompts.len(), 2, "sent back exactly once");
    assert!(
        prompts[1].contains("`doubles odd numbers`"),
        "{}",
        prompts[1]
    );
    assert!(!prompts[1].contains("`halves odd numbers down`"));
    // Nothing changed, so the second look ran nothing again.
    assert_eq!(f.scratch_runs().len(), 2);
    let stepped = f.h.events_of("DEVRUN.RUN.STEPPED");
    assert!(
        stepped
            .iter()
            .any(|e| e["rerunReason"] == proof::PASSES_ON_REVIEWED),
        "{stepped:?}"
    );
}

#[test]
fn a_sent_back_test_the_agent_corrects_is_proven() {
    let f = fx();
    f.fix(
        coding::SESSION,
        &[
            ("src/math.js", FIXED),
            ("tests/math.test.js", &with_old(PASSES_THERE)),
        ],
    );
    f.fix(
        coding::SESSION,
        &[("tests/math.test.js", &with_old(FAILS_THERE))],
    );
    let (_wf, view) = f.run(Some(NODE));
    // Judged on the revision the review saw, not on the first attempt's fix.
    assert_eq!(seen(&view)["code"], proof::PROVEN, "{view}");
    assert_eq!(f.prompts().len(), 2);
}

/// Never settles on the reviewed code (the timer keeps the process up past the limit).
const HANGS_THERE: &str = "test('odd halves are whole', async () => { while (m.half(5) !== 2) await new Promise((r) => setTimeout(r, 40000)); });\n";

#[test]
fn a_test_that_hangs_on_the_reviewed_code_is_run_alone_and_said_to_time_out() {
    let mut f = fx();
    f.limit = Duration::from_secs(8);
    f.fix(
        coding::SESSION,
        &[
            ("src/math.js", FIXED),
            ("tests/math.test.js", &with_old(HANGS_THERE)),
        ],
    );
    let started = std::time::Instant::now();
    let (_wf, view) = f.run(Some(NODE));
    let seen = seen(&view);
    assert_eq!(seen["code"], proof::PROVEN_BY_TIMEOUT, "{view}");
    assert_eq!(seen["timedOut"], 1);
    assert_eq!(seen["failed"], 0);
    // Both files' runs, then that test alone on the reviewed code and with the fix.
    let runs = f.scratch_runs();
    let alone = |r: &Vec<String>| {
        r.iter()
            .any(|a| a == "--test-name-pattern=odd halves are whole")
    };
    assert_eq!(
        runs.iter().map(alone).collect::<Vec<_>>(),
        [false, false, true, true],
        "{runs:?}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(39),
        "stopped at the limit: {:?}",
        started.elapsed()
    );
}

/// The second test never ran, and would pass there: neither is proven by the first one's hang.
#[test]
fn a_hanging_test_proves_nothing_of_the_one_it_kept_from_running() {
    let mut f = fx();
    f.limit = Duration::from_secs(5);
    f.fix(
        coding::SESSION,
        &[
            ("src/math.js", FIXED),
            (
                "tests/math.test.js",
                &with_old(&format!("{HANGS_THERE}{PASSES_THERE}")),
            ),
        ],
    );
    let (_wf, view) = f.run(Some(NODE));
    let seen = seen(&view);
    assert_eq!(seen["code"], proof::TIMEOUT_UNCLEAR, "{view}");
    assert_eq!(seen["proven"], false);
    assert_eq!(f.scratch_runs().len(), 2);
    assert_eq!(f.prompts().len(), 1);
}

/// The person committed, or a sync moved the branch, after the run's base: what was reviewed
/// is the commit checked out then, not the base.
#[test]
fn the_reviewed_revision_is_the_commit_checked_out_then_and_not_the_runs_base() {
    let mut f = fx();
    let head = |repo: &Path| {
        tamma_git::Git::system()
            .unwrap()
            .cmd(repo)
            .args(["rev-parse", "HEAD"])
            .run()
            .unwrap()
            .text()
            .trim()
            .to_owned()
    };
    write(
        &f.repo,
        &[("src/math.js", "exports.half = (n) => n / 2;\n")],
    );
    git(&f.repo, &["commit", "-aqm", "base", "--no-verify"]);
    f.base = Some(head(&f.repo));
    write(&f.repo, &[("src/math.js", REVIEWED)]);
    git(&f.repo, &["commit", "-aqm", "double", "--no-verify"]);
    f.fix(
        coding::SESSION,
        &[
            ("src/math.js", FIXED),
            ("tests/math.test.js", &with_old(PASSES_THERE)),
        ],
    );
    f.fix(coding::SESSION, &[]);
    let (_wf, view) = f.run(Some(NODE));
    // On the base `double` is missing and the test fails; on the reviewed code it passes.
    assert_eq!(seen(&view)["code"], proof::PASSES_ON_REVIEWED, "{view}");
}

/// What the first run leaves behind, new or in a tracked file, is gone in the second.
#[test]
fn what_the_first_run_left_in_the_checkout_never_reads_as_proof() {
    let f = fx();
    write(
        &f.repo,
        &[
            (".gitignore", "left.json\nnode_modules\n"),
            ("count.txt", "0"),
        ],
    );
    git(&f.repo, &["add", "-A"]);
    git(&f.repo, &["commit", "-qm", "files", "--no-verify"]);
    write(
        &f.repo,
        &[("node_modules/dep/index.js", "module.exports = 10;\n")],
    );
    // Passes in a checkout that is as it was made; the worktree itself is left alone.
    let leaves = "const fs = require('node:fs');\ntest('starts clean', () => {\n  assert.equal(m.double(5), require('dep'));\n  if (!process.cwd().includes('baseline-')) return;\n  assert.ok(!fs.existsSync('left.json'));\n  assert.equal(fs.readFileSync('count.txt', 'utf8'), '0');\n  fs.writeFileSync('left.json', '1');\n  fs.writeFileSync('count.txt', '1');\n});\n";
    f.fix(
        coding::SESSION,
        &[
            ("src/math.js", FIXED),
            ("tests/math.test.js", &with_old(leaves)),
        ],
    );
    f.fix(coding::SESSION, &[]);
    let (_wf, view) = f.run(Some(NODE));
    assert_eq!(seen(&view)["code"], proof::PASSES_ON_REVIEWED, "{view}");
}

/// Another file's test of the same name passes on the reviewed code: the new one is not sent
/// back for it.
#[test]
fn a_same_named_test_in_another_file_sends_nothing_back() {
    let f = fx();
    let head = "const { test } = require('node:test');\nconst assert = require('node:assert/strict');\nconst m = require('../src/math');\n";
    let same = |body: &str| format!("{head}test('rounds', () => {{ {body} }});\n");
    write(
        &f.repo,
        &[("tests/other.test.js", &same("assert.equal(m.half(4), 2);"))],
    );
    git(&f.repo, &["add", "-A"]);
    git(&f.repo, &["commit", "-qm", "other", "--no-verify"]);
    f.fix(
        coding::SESSION,
        &[
            ("src/math.js", FIXED),
            ("tests/new.test.js", &same("assert.equal(m.half(5), 2);")),
        ],
    );
    // Names its files, so it is run whole.
    let (_wf, view) = f.run(Some(&[
        "node",
        "--test",
        "tests/other.test.js",
        "tests/new.test.js",
        "tests/math.test.js",
    ]));
    let seen = seen(&view);
    assert_eq!(seen["stillPassing"], 0, "{view}");
    assert_eq!(f.prompts().len(), 1, "not sent back");
    assert!(
        seen["code"] == proof::PROVEN || seen["code"] == proof::TESTS_AMBIGUOUS,
        "{view}"
    );
}

/// A project whose run with the fix reaches the limit is not timed again for the next version.
#[test]
fn a_fix_run_that_reached_the_limit_is_not_made_again() {
    let mut f = fx();
    f.limit = Duration::from_secs(2);
    let slow = "test('slow', async () => { await new Promise((r) => setTimeout(r, 4000)); assert.equal(m.half(5), 2); });\n";
    f.fix(
        coding::GREEN,
        &[
            ("src/math.js", FIXED),
            ("tests/math.test.js", &with_old(slow)),
        ],
    );
    f.fix(
        coding::REFACTOR,
        &[("src/math.js", &format!("// Halves and doubles.\n{FIXED}"))],
    );
    for stage in [coding::VERIFY, coding::SELF_REVIEW] {
        f.fix(stage, &[]);
    }
    let (_wf, view) = f.run_as(Some(NODE), false);
    assert_eq!(seen(&view)["code"], proof::FIX_RUN_TIMED_OUT, "{view}");
    assert_eq!(f.scratch_runs().len(), 1);
}

/// A test that is as slow with the fix shows nothing by reaching the limit.
#[test]
fn a_test_that_does_not_end_with_the_fix_either_is_not_proven() {
    let mut f = fx();
    f.limit = Duration::from_secs(2);
    let slow = "test('slow', async () => { await new Promise((r) => setTimeout(r, 4000)); assert.equal(m.half(5), 2); });\n";
    f.fix(
        coding::SESSION,
        &[
            ("src/math.js", FIXED),
            ("tests/math.test.js", &with_old(slow)),
        ],
    );
    let (_wf, view) = f.run(Some(NODE));
    let seen = seen(&view);
    assert_eq!(seen["code"], proof::FIX_RUN_TIMED_OUT, "{view}");
    assert_eq!(seen["proven"], false);
    assert_eq!(f.prompts().len(), 1, "it does not block");
}

#[test]
fn a_reviewed_revision_the_new_tests_cannot_load_is_not_proven_and_does_not_block() {
    let f = fx();
    let test = "const { test } = require('node:test');\nconst assert = require('node:assert/strict');\nconst { floor } = require('../src/floor');\ntest('floors', () => { assert.equal(floor(2.5), 2); });\n";
    f.fix(
        coding::SESSION,
        &[
            ("src/floor.js", "exports.floor = Math.floor;\n"),
            ("tests/floor.test.js", test),
        ],
    );
    let (_wf, view) = f.run(Some(NODE));
    let seen = seen(&view);
    assert_eq!(seen["code"], proof::REVIEWED_BUILD_FAILED, "{view}");
    assert_eq!(seen["proven"], false);
    assert_eq!(seen["failed"], 0);
    assert_eq!(f.prompts().len(), 1);
}

#[test]
fn with_no_test_command_nothing_is_run_and_nothing_is_claimed() {
    let f = fx();
    f.fix(
        coding::GREEN,
        &[
            ("src/math.js", FIXED),
            ("tests/math.test.js", &with_old(FAILS_THERE)),
        ],
    );
    for stage in [coding::REFACTOR, coding::VERIFY, coding::SELF_REVIEW] {
        f.fix(stage, &[]);
    }
    let (_wf, view) = f.run_as(None, false);
    let seen = &view["summary"]["regression_proof"];
    assert_eq!(seen["code"], proof::NO_TEST_COMMAND, "{view}");
    assert_eq!(seen["proven"], false);
    assert!(f.runner.runs.lock().unwrap().is_empty());
}

/// The staged path (green, refactor, …) proves and sends back the same way.
#[test]
fn the_staged_direct_fix_is_proven_and_sent_back_too() {
    let f = fx();
    f.fix(
        coding::GREEN,
        &[
            ("src/math.js", FIXED),
            ("tests/math.test.js", &with_old(PASSES_THERE)),
        ],
    );
    f.fix(
        coding::GREEN,
        &[(
            "tests/math.test.js",
            &with_old(&format!("{FAILS_THERE}{PASSES_THERE}")),
        )],
    );
    for stage in [coding::REFACTOR, coding::VERIFY, coding::SELF_REVIEW] {
        f.fix(stage, &[]);
    }
    let (_wf, view) = f.run_as(Some(NODE), false);
    assert_eq!(seen(&view)["code"], proof::PASSES_ON_REVIEWED, "{view}");
    let greens = f
        .agent
        .calls()
        .iter()
        .filter(|c| c.stage == coding::GREEN)
        .count();
    assert_eq!(greens, 2, "sent back once, then recorded");
}

#[test]
fn a_fix_with_no_new_test_says_so() {
    let f = fx();
    f.fix(coding::SESSION, &[("src/math.js", FIXED)]);
    let (_wf, view) = f.run(Some(NODE));
    assert_eq!(seen(&view)["code"], proof::NO_NEW_TESTS, "{view}");
    assert_eq!(seen(&view)["proven"], false);
    assert!(f.scratch_runs().is_empty());
}

/// Tests that need something the scratch checkout lacks fail there with the fix as well: that
/// failure is no proof.
#[test]
fn a_test_that_fails_for_what_the_checkout_lacks_is_not_proven() {
    let f = fx();
    write(
        &f.repo,
        &[(".gitignore", "local.json\n"), ("local.json", "2")],
    );
    git(&f.repo, &["add", "-A"]);
    git(&f.repo, &["commit", "-q", "--no-verify", "-m", "ignore"]);
    let test = "test('halves to the local answer', () => { assert.equal(m.half(5), require('../local.json')); });\n";
    f.fix(
        coding::SESSION,
        &[
            ("src/math.js", FIXED),
            ("tests/math.test.js", &with_old(test)),
        ],
    );
    let (_wf, view) = f.run(Some(NODE));
    assert_eq!(seen(&view)["code"], proof::FIX_RUN_FAILED, "{view}");
}

/// A self-review that sends the fix back starts a new round. Its test is for a bug the first
/// fix brought in, which the code the first review saw did not have.
#[test]
fn a_round_after_a_self_review_is_judged_against_the_work_that_was_reviewed() {
    let f = fx();
    let broken = "exports.half = (n) => Math.floor(n / 2);\nexports.double = (n) => n * 3;\n";
    f.fix(
        coding::GREEN,
        &[
            ("src/math.js", broken),
            ("tests/math.test.js", &with_old(FAILS_THERE)),
        ],
    );
    let both = with_old(&format!("{FAILS_THERE}{PASSES_THERE}"));
    f.fix(
        coding::GREEN,
        &[("src/math.js", FIXED), ("tests/math.test.js", &both)],
    );
    for stage in [
        coding::REFACTOR,
        coding::VERIFY,
        coding::REFACTOR,
        coding::VERIFY,
    ] {
        f.fix(stage, &[]);
    }
    let checks: Vec<Value> = coding::required_checks(coding::SELF_REVIEW)
        .iter()
        .map(|id| json!({"id": id, "status": "done", "evidence": "read"}))
        .collect();
    f.agent.on(
        Kind::Coding,
        coding::SELF_REVIEW,
        json!({"status": "succeeded", "checks": checks, "review_approved": false,
            "review_issues": [{"id": "double", "severity": "major", "category": "acceptance",
                "summary": "double() triples"}]}),
    );
    f.fix(coding::SELF_REVIEW, &[]);
    let (_wf, view) = f.run_as(Some(NODE), false);
    let seen = seen(&view);
    assert_eq!(seen["code"], proof::PROVEN, "{view}");
    assert_eq!(seen["newTests"], 2, "both rounds' tests");
    let greens = f
        .agent
        .calls()
        .iter()
        .filter(|c| c.stage == coding::GREEN)
        .count();
    assert_eq!(greens, 2, "the second test is not sent back");
    let codes: Vec<Value> =
        f.h.events_of("DEVRUN.TESTS.MEASURED")
            .iter()
            .filter(|e| e["measuredStage"] == coding::GREEN)
            .map(|e| e["regressionProof"]["newTests"].clone())
            .collect();
    assert_eq!(codes, [json!(1), json!(1)], "each round has its own");
}
