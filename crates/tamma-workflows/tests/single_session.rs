//! One-session TDD coding runs (`coding::SESSION = "tdd"`): measuring red on commit A or
//! the base+test overlay, refusing already-passing red tests (falling back to `RED`), and
//! deterministic `VERIFY` with zero agent turns.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::Harness;
use serde_json::{json, Value};
use tamma_workflows::devruns::stages::{DevAgent, DevReply, DevTurn};
use tamma_workflows::devruns::{coding, DevStart, Kind};
use tamma_workflows::ports::{CommandOutcome, CommandRunner, PortError};
use tamma_workflows::Workflows;

const PASS4: &str = "test result: ok. 4 passed; 0 failed; 0 ignored";
const PASS6: &str = "test result: ok. 6 passed; 0 failed; 0 ignored";
const RED2: &str = "failures:\n    greet_test::greets\n    greet_test::greets_twice\n\ntest result: FAILED. 4 passed; 2 failed; 0 ignored";
const RED_TEST: &str = "#[test]\nfn greets() { assert_eq!(greet(), \"hi\"); }\n#[test]\nfn greets_twice() { assert_eq!(greet(), greet()); }\n";

fn ok_checks(stage: &str) -> Value {
    json!(coding::required_checks(stage)
        .iter()
        .map(|id| json!({
            "id": id,
            "status": "done",
            "evidence": "checked against the project's test run"
        }))
        .collect::<Vec<_>>())
}

fn git_run(repo: &Path, args: &[&str]) -> String {
    let git = tamma_git::Git::system().unwrap();
    git.cmd(repo)
        .args(args.iter().copied())
        .run()
        .unwrap()
        .text()
}

fn git_commit(repo: &Path, msg: &str) {
    git_run(repo, &["add", "."]);
    git_run(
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

#[derive(Debug, Clone)]
struct ObservedRun {
    argv: Vec<String>,
    cwd: PathBuf,
    has_test: bool,
    has_impl: bool,
    impl_contents: Option<String>,
}

/// Runner that inspects the actual files present in `cwd` to return realistic baseline, red,
/// green, and lint outputs (never trusting the agent's self-report).
#[derive(Debug)]
struct InspectRunner {
    runs: Mutex<Vec<ObservedRun>>,
    /// When true, tests already pass even without the implementation (red must be refused).
    always_pass: bool,
}

impl InspectRunner {
    fn new(always_pass: bool) -> Arc<Self> {
        Arc::new(Self {
            runs: Mutex::new(Vec::new()),
            always_pass,
        })
    }

    fn runs(&self) -> Vec<ObservedRun> {
        self.runs.lock().unwrap().clone()
    }
}

impl CommandRunner for InspectRunner {
    fn run(&self, cwd: &Path, argv: &[String], _timeout: Duration) -> CommandOutcome {
        let has_test = cwd.join("tests/greet_test.rs").exists();
        let impl_contents = std::fs::read_to_string(cwd.join("src/greet.rs")).ok();
        let has_impl = impl_contents
            .as_deref()
            .is_some_and(|c| c.contains("\"hi\""));
        self.runs.lock().unwrap().push(ObservedRun {
            argv: argv.to_vec(),
            cwd: cwd.to_path_buf(),
            has_test,
            has_impl,
            impl_contents: impl_contents.clone(),
        });

        if argv.iter().any(|a| a == "clippy" || a == "lint") {
            let has_lint_err = impl_contents
                .as_deref()
                .is_some_and(|c| c.contains("LINT_ERROR"));
            let (code, text) = if has_lint_err {
                (1, "error: unused import in src/greet.rs:1 (LINT_ERROR)")
            } else {
                (0, "clippy: 0 warnings, 0 errors")
            };
            return CommandOutcome {
                exit_code: Some(code),
                timed_out: false,
                output_tail: text.into(),
                full_output: None,
                report: None,
            };
        }

        let (code, text) = if !has_test {
            (0, PASS4)
        } else if has_impl || self.always_pass {
            (0, PASS6)
        } else {
            (1, RED2)
        };
        CommandOutcome {
            exit_code: Some(code),
            timed_out: false,
            output_tail: text.into(),
            full_output: None,
            report: None,
        }
    }
}

type TurnAction = Box<dyn Fn(&DevTurn) -> Result<Value, PortError> + Send + Sync>;

/// Agent that executes a scripted filesystem + git callback per turn and records every turn.
struct ActionAgent {
    turns: Mutex<Vec<DevTurn>>,
    actions: Mutex<std::collections::VecDeque<TurnAction>>,
}

impl std::fmt::Debug for ActionAgent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ActionAgent").finish()
    }
}

impl ActionAgent {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            turns: Mutex::new(Vec::new()),
            actions: Mutex::new(std::collections::VecDeque::new()),
        })
    }

    fn push(&self, f: impl Fn(&DevTurn) -> Result<Value, PortError> + Send + Sync + 'static) {
        self.actions.lock().unwrap().push_back(Box::new(f));
    }

    fn turns(&self) -> Vec<DevTurn> {
        self.turns.lock().unwrap().clone()
    }
}

impl DevAgent for ActionAgent {
    fn turn(&self, turn: &DevTurn) -> Result<DevReply, PortError> {
        self.turns.lock().unwrap().push(turn.clone());
        let action =
            self.actions.lock().unwrap().pop_front().ok_or_else(|| {
                PortError::fatal(format!("unexpected turn at stage {}", turn.stage))
            })?;
        let reply = action(turn)?;
        Ok(DevReply {
            raw: reply.to_string(),
            provider_instance_id: Some("action-agent".into()),
            models: Default::default(),
            shell: Default::default(),
        })
    }
}

fn setup(
    always_pass: bool,
) -> (
    Harness,
    PathBuf,
    Arc<ActionAgent>,
    Arc<InspectRunner>,
    Workflows,
    String,
) {
    let (mut h, repo) = Harness::new().with_git();
    let base_oid = git_run(&repo, &["rev-parse", "HEAD"]);
    let agent = ActionAgent::new();
    let runner = InspectRunner::new(always_pass);
    h.test_runner = Some(runner.clone());
    let mut cfg = h.config();
    cfg.ports.dev_agent = Some(agent.clone());
    let events = h.events.clone();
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
    (h, repo, agent, runner, wf, base_oid)
}

fn start_session(
    wf: &Workflows,
    repo: &Path,
    base_oid: &str,
    lint_command: Option<Vec<String>>,
) -> String {
    wf.devrun_start(&DevStart {
        kind: Kind::Coding,
        project_id: "proj".into(),
        thread_id: None,
        work_workflow_id: "wf-single".into(),
        work_stage: "implement/devrun".into(),
        parent_run_id: None,
        request: "Add greet() returning hi.".into(),
        labels: vec!["tamma:feature".into()],
        worktree: repo.to_path_buf(),
        origin: "chat".into(),
        request_id: None,
        test_command: Some(vec!["cargo".into(), "test".into()]),
        lint_command,
        base_oid: Some(base_oid.to_owned()),
        single_session: true,
        direct_fix_reason: None,
    })
    .unwrap()
}

#[test]
fn red_is_measured_on_the_tests_only_commit_a() {
    let (h, repo, agent, runner, wf, base_oid) = setup(false);

    // Agent commits tests alone first (commit A), then commits the implementation (commit B).
    agent.push(|turn| {
        assert_eq!(turn.stage, coding::SESSION);
        assert!(
            turn.prompt.contains("commit A"),
            "session prompt must instruct commit A"
        );
        let root = turn.cwd.as_ref().unwrap();
        std::fs::create_dir_all(root.join("tests")).unwrap();
        std::fs::write(root.join("tests/greet_test.rs"), RED_TEST).unwrap();
        git_commit(root, "test: add failing greet tests");

        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(
            root.join("src/greet.rs"),
            "pub fn greet() -> &'static str { \"hi\" }\n",
        )
        .unwrap();
        git_commit(root, "feat: implement greet");

        Ok(json!({
            "status": "succeeded",
            "fail_reason": "assertion",
            "checks": ok_checks(coding::SESSION),
        }))
    });

    let id = start_session(&wf, &repo, &base_oid, None);
    let status = wf.devrun_drive(&id).unwrap();
    assert_eq!(status, "completed");

    let run = wf.devruns_get(json!({"run_id": id})).unwrap();
    assert_eq!(run["summary"]["tests_written"], 2, "{run}");
    assert_eq!(run["summary"]["tests_failed"], 2, "{run}");
    assert_eq!(run["summary"]["tests_passed"], true, "{run}");
    assert!(run["summary"]["red_tests_sha256"].is_string(), "{run}");

    // Runner order: 1) baseline (no test, no impl), 2) red at commit A (test, no impl, scratch),
    // 3) green at HEAD (test + impl, worktree), 4) deterministic verify at HEAD.
    let runs = runner.runs();
    assert!(runs.len() >= 4, "{runs:?}");
    assert_eq!(runs[0].argv, ["cargo", "test"]);
    assert!(
        !runs[0].has_test && !runs[0].has_impl,
        "baseline: {:?}",
        runs[0]
    );
    assert!(
        runs[1].has_test && !runs[1].has_impl && runs[1].cwd != repo,
        "red must run on commit A in a scratch checkout: {:?}",
        runs[1]
    );
    assert!(
        runs[2].has_test && runs[2].has_impl && runs[2].cwd == repo,
        "green must run on HEAD in worktree: {:?}",
        runs[2]
    );

    let measured = h.events_of("DEVRUN.TESTS.MEASURED");
    assert!(
        measured.iter().any(|e| e["redTree"] == "commit_a"),
        "expected redTree=commit_a in measured events: {measured:?}"
    );
}

#[test]
fn red_falls_back_to_overlay_when_there_is_no_tests_only_commit() {
    let (h, repo, agent, runner, wf, base_oid) = setup(false);

    // Agent commits both tests AND real implementation together in one commit (no commit A).
    agent.push(|turn| {
        assert_eq!(turn.stage, coding::SESSION);
        let root = turn.cwd.as_ref().unwrap();
        std::fs::create_dir_all(root.join("tests")).unwrap();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("tests/greet_test.rs"), RED_TEST).unwrap();
        std::fs::write(
            root.join("src/greet.rs"),
            "pub fn greet() -> &'static str { \"hi\" }\n",
        )
        .unwrap();
        git_commit(root, "feat: add greet and tests in one commit");

        Ok(json!({
            "status": "succeeded",
            "fail_reason": "assertion",
            "checks": ok_checks(coding::SESSION),
        }))
    });

    let id = start_session(&wf, &repo, &base_oid, None);
    let status = wf.devrun_drive(&id).unwrap();
    assert_eq!(status, "completed");

    let run = wf.devruns_get(json!({"run_id": id})).unwrap();
    assert_eq!(run["summary"]["tests_written"], 2, "{run}");
    assert_eq!(run["summary"]["tests_failed"], 2, "{run}");
    assert_eq!(run["summary"]["tests_passed"], true, "{run}");

    let runs = runner.runs();
    assert!(runs.len() >= 4, "{runs:?}");
    assert!(
        runs[1].has_test && !runs[1].has_impl && runs[1].cwd != repo,
        "overlay red run must have test file only (no impl): {:?}",
        runs[1]
    );
    assert!(
        runs[2].has_test && runs[2].has_impl && runs[2].cwd == repo,
        "green run must see full HEAD: {:?}",
        runs[2]
    );

    let measured = h.events_of("DEVRUN.TESTS.MEASURED");
    assert!(
        measured.iter().any(|e| e["redTree"] == "overlay"),
        "expected redTree=overlay in measured events: {measured:?}"
    );
}

#[test]
fn red_tests_that_already_pass_are_refused_and_fall_back_to_red() {
    let (_h, repo, agent, _runner, wf, base_oid) = setup(true);

    // Agent writes tests that already pass on base: Tamma's own red run catches it and falls
    // back to the separate `red` stage.
    agent.push(|turn| {
        assert_eq!(turn.stage, coding::SESSION);
        let root = turn.cwd.as_ref().unwrap();
        std::fs::create_dir_all(root.join("tests")).unwrap();
        std::fs::write(root.join("tests/greet_test.rs"), RED_TEST).unwrap();
        git_commit(root, "test: add tests that already pass");

        Ok(json!({
            "status": "succeeded",
            "fail_reason": "assertion",
            "checks": ok_checks(coding::SESSION),
        }))
    });
    // The fallback `red` turn stops here with a retryable error so we can assert the stage
    // transition and refusal state cleanly.
    agent.push(|turn| {
        assert_eq!(turn.stage, coding::RED);
        assert!(
            turn.prompt.contains(coding::RED_MUST_FAIL_RULE),
            "fallback RED prompt must carry the refusal reason: {}",
            turn.prompt
        );
        Err(PortError::retryable("pause at fallback red"))
    });

    let id = start_session(&wf, &repo, &base_oid, None);
    let _ = wf.devrun_drive(&id).unwrap();

    let run = wf.devruns_get(json!({"run_id": id})).unwrap();
    assert_eq!(run["stage"], coding::RED, "{run}");
    assert_eq!(run["summary"]["red_refused"], "tests_already_pass", "{run}");
    assert_eq!(run["summary"]["tests_written"], 2, "{run}");
    assert_eq!(run["summary"]["tests_failed"], 0, "{run}");

    let stages: Vec<String> = agent.turns().into_iter().map(|t| t.stage).collect();
    assert_eq!(stages, vec![coding::SESSION, coding::RED]);
}

#[test]
fn commit_a_with_tests_and_stub_file_prefers_commit_a_over_overlay() {
    let (h, repo, agent, runner, wf, base_oid) = setup(false);

    agent.push(|turn| {
        assert_eq!(turn.stage, coding::SESSION);
        let root = turn.cwd.as_ref().unwrap();
        std::fs::create_dir_all(root.join("tests")).unwrap();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("tests/greet_test.rs"), RED_TEST).unwrap();
        std::fs::write(
            root.join("src/greet.rs"),
            "pub fn greet() -> &'static str { todo!() }\n",
        )
        .unwrap();
        git_commit(root, "test: add failing tests and todo stub");

        std::fs::write(
            root.join("src/greet.rs"),
            "pub fn greet() -> &'static str { \"hi\" }\n",
        )
        .unwrap();
        git_commit(root, "feat: implement greet");

        Ok(json!({
            "status": "succeeded",
            "fail_reason": "assertion",
            "checks": ok_checks(coding::SESSION),
        }))
    });

    let id = start_session(&wf, &repo, &base_oid, None);
    let status = wf.devrun_drive(&id).unwrap();
    assert_eq!(status, "completed");

    let runs = runner.runs();
    assert!(
        runs[1]
            .impl_contents
            .as_deref()
            .is_some_and(|c| c.contains("todo!()")),
        "commit A stub must be present in scratch checkout: {:?}",
        runs[1]
    );
    let measured = h.events_of("DEVRUN.TESTS.MEASURED");
    assert!(
        measured.iter().any(|e| e["redTree"] == "commit_a"),
        "expected redTree=commit_a for tests+stub commit: {measured:?}"
    );
}

#[test]
fn verify_makes_zero_agent_turns() {
    let (_h, repo, agent, runner, wf, base_oid) = setup(false);

    // Script ONLY a single SESSION turn; any VERIFY turn would panic/error in ActionAgent.
    agent.push(|turn| {
        assert_eq!(turn.stage, coding::SESSION);
        let root = turn.cwd.as_ref().unwrap();
        std::fs::create_dir_all(root.join("tests")).unwrap();
        std::fs::write(root.join("tests/greet_test.rs"), RED_TEST).unwrap();
        git_commit(root, "test: add failing greet tests");

        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(
            root.join("src/greet.rs"),
            "pub fn greet() -> &'static str { \"hi\" }\n",
        )
        .unwrap();
        git_commit(root, "feat: implement greet");

        Ok(json!({
            "status": "succeeded",
            "fail_reason": "assertion",
            "checks": ok_checks(coding::SESSION),
        }))
    });

    let id = start_session(
        &wf,
        &repo,
        &base_oid,
        Some(vec!["cargo".into(), "clippy".into()]),
    );
    let status = wf.devrun_drive(&id).unwrap();
    assert_eq!(status, "completed");

    let turns = agent.turns();
    assert_eq!(turns.len(), 1, "expected exactly 1 agent turn: {turns:?}");
    assert_eq!(turns[0].stage, coding::SESSION);
    assert!(
        !turns.iter().any(|t| t.stage == coding::VERIFY),
        "VERIFY must make zero agent turns"
    );

    let run = wf.devruns_get(json!({"run_id": id})).unwrap();
    assert_eq!(run["summary"]["tests_passed"], true, "{run}");
    assert_eq!(run["summary"]["lint_passed"], true, "{run}");
    assert!(
        runner.runs().iter().any(|r| r.argv == ["cargo", "clippy"]),
        "deterministic verify must run the configured lint command"
    );
}

#[test]
fn lint_failure_at_verify_sends_work_back_to_session() {
    let (_h, repo, agent, runner, wf, base_oid) = setup(false);

    // Attempt 1: tests + impl pass, but impl carries a lint violation.
    agent.push(|turn| {
        assert_eq!(turn.stage, coding::SESSION);
        let root = turn.cwd.as_ref().unwrap();
        std::fs::create_dir_all(root.join("tests")).unwrap();
        std::fs::write(root.join("tests/greet_test.rs"), RED_TEST).unwrap();
        git_commit(root, "test: add failing greet tests");

        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(
            root.join("src/greet.rs"),
            "// LINT_ERROR\npub fn greet() -> &'static str { \"hi\" }\n",
        )
        .unwrap();
        git_commit(root, "feat: implement greet with lint error");

        Ok(json!({
            "status": "succeeded",
            "fail_reason": "assertion",
            "checks": ok_checks(coding::SESSION),
        }))
    });

    // Attempt 2: sent back to SESSION with the exact lint failure output; fixes lint while
    // leaving the frozen red test untouched.
    agent.push(|turn| {
        assert_eq!(turn.stage, coding::SESSION);
        assert!(
            turn.prompt
                .contains("unused import in src/greet.rs:1 (LINT_ERROR)"),
            "retry SESSION prompt must carry the exact lint failure output:\n{}",
            turn.prompt
        );
        let root = turn.cwd.as_ref().unwrap();
        std::fs::write(
            root.join("src/greet.rs"),
            "pub fn greet() -> &'static str { \"hi\" }\n",
        )
        .unwrap();
        git_commit(root, "fix: resolve clippy lint warning");

        Ok(json!({
            "status": "succeeded",
            "fail_reason": "assertion",
            "checks": ok_checks(coding::SESSION),
        }))
    });

    let id = start_session(
        &wf,
        &repo,
        &base_oid,
        Some(vec!["cargo".into(), "clippy".into()]),
    );
    let status = wf.devrun_drive(&id).unwrap();
    assert_eq!(status, "completed");

    let stages: Vec<String> = agent.turns().into_iter().map(|t| t.stage).collect();
    assert_eq!(
        stages,
        vec![coding::SESSION, coding::SESSION],
        "lint failure at deterministic VERIFY must send work back to SESSION with zero VERIFY turns"
    );

    let lint_runs: Vec<_> = runner
        .runs()
        .into_iter()
        .filter(|r| r.argv == ["cargo", "clippy"])
        .collect();
    assert_eq!(
        lint_runs.len(),
        2,
        "lint runs once per VERIFY: {lint_runs:?}"
    );

    let run = wf.devruns_get(json!({"run_id": id})).unwrap();
    assert_eq!(run["summary"]["tests_passed"], true, "{run}");
    assert_eq!(run["summary"]["lint_passed"], true, "{run}");
}

#[test]
fn fast_path_param_starts_single_session_with_implement_tdd_prompt() {
    let (h, repo, agent, _runner, wf, _base_oid) = setup(false);

    // Start a workflow paused before implement, set params.fast_path = true (as PR E does),
    // then let it advance into implement: it must launch a one-session coding run at `tdd`.
    agent.push(|turn| {
        assert_eq!(turn.stage, coding::SESSION);
        assert_eq!(turn.role, "developer");
        assert_eq!(turn.action, "implement-tdd");
        assert!(
            turn.prompt
                .contains("Implement the task test-first in a single session."),
            "built-in implement-tdd prompt cell must be composed into the turn:\n{}",
            turn.prompt
        );
        let root = turn.cwd.as_ref().unwrap();
        std::fs::create_dir_all(root.join("tests")).unwrap();
        std::fs::write(root.join("tests/greet_test.rs"), RED_TEST).unwrap();
        git_commit(root, "test: add failing greet tests");

        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(
            root.join("src/greet.rs"),
            "pub fn greet() -> &'static str { \"hi\" }\n",
        )
        .unwrap();
        git_commit(root, "feat: implement greet");

        Ok(json!({
            "status": "succeeded",
            "fail_reason": "assertion",
            "checks": ok_checks(coding::SESSION),
        }))
    });

    // Start a workflow with `wait: false` (so it creates the row without driving yet), set
    // `params.fast_path = true` (as PR E does), then drive it into `implement`: it must launch
    // a one-session coding run at `tdd` with the built-in `implement-tdd` prompt cell.
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    let started = wf
        .workflow_start(
            json!({
                "definition_id": "adl.issue-to-pr",
                "issue_id": "ISSUE-FP-1",
                "project_id": "proj",
                "repo_path": repo.to_string_lossy(),
                "test_command": ["cargo", "test"],
                "title": "Add greet helper",
                "brief": "Add greet() returning hi.",
                "wait": false,
            }),
            "local:test",
        )
        .unwrap();
    let wf_id = started["workflow_id"].as_str().unwrap().to_owned();
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    db.execute(
        "UPDATE workflows SET params = json_set(params, '$.fast_path', json('true')) WHERE workflow_id = ?1",
        [&wf_id],
    )
    .unwrap();
    drop(db);

    wf.drive(&wf_id).unwrap();

    // Verify a one-session coding run ran at `tdd` with zero VERIFY turns.
    let st = wf.workflow_status(json!({"workflow_id": wf_id})).unwrap();
    let drs = wf.devruns_list(json!({"open_only": false})).unwrap();
    let stages: Vec<String> = agent.turns().into_iter().map(|t| t.stage).collect();
    assert_eq!(
        stages,
        vec![coding::SESSION],
        "fast_path workflow must run a single SESSION turn and zero VERIFY turns\nstatus={st}\ndevruns={drs}"
    );

    let recorded = h.events_of("WORKFLOW.INPUTS.RECORDED");
    assert!(
        recorded
            .iter()
            .any(|e| e["definition_id"] == "adl.coding" && e["stage_key"] == "tdd"),
        "expected WORKFLOW.INPUTS.RECORDED for adl.coding tdd: {recorded:?}"
    );
}
