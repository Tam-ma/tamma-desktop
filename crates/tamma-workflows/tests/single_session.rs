//! One-session TDD coding runs (`coding::SESSION = "tdd"`): measuring red on commit A or
//! the base+test overlay, refusing already-passing red tests (falling back to `RED`), and
//! deterministic `VERIFY` with zero agent turns.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{ClosingMachine, Harness, LocalMergeForge};
use serde_json::{json, Value};
use tamma_workflows::devruns::stages::{DevAgent, DevReply, DevTurn};
use tamma_workflows::devruns::{coding, DevStart, Kind};
use tamma_workflows::ports::{
    ChatModel, ChatReply, ChatRequest, CommandOutcome, CommandRunner, PortError, Scripted,
};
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
    /// Optional one-shot scripted outcomes keyed by `test` vs `lint` (`None` = match any).
    overrides: Mutex<std::collections::VecDeque<(Option<bool>, CommandOutcome)>>,
    /// When set, a lint run rewrites `tests/greet_test.rs` with this content (simulating a
    /// fixing linter like `eslint --fix` / `rustfmt`).
    fix_test_on_lint: Mutex<Option<String>>,
    /// The next run leaves the checkout's git index unreadable until [`InspectRunner::fix_index`].
    break_index: Mutex<bool>,
    broken_index: Mutex<Option<(PathBuf, Vec<u8>)>>,
}

impl InspectRunner {
    fn new(always_pass: bool) -> Arc<Self> {
        Arc::new(Self {
            runs: Mutex::new(Vec::new()),
            always_pass,
            overrides: Mutex::new(std::collections::VecDeque::new()),
            fix_test_on_lint: Mutex::new(None),
            break_index: Mutex::new(false),
            broken_index: Mutex::new(None),
        })
    }

    fn break_index_on_next_run(&self) {
        *self.break_index.lock().unwrap() = true;
    }

    fn fix_index(&self) {
        let (path, bytes) = self
            .broken_index
            .lock()
            .unwrap()
            .take()
            .expect("a broken index");
        std::fs::write(path, bytes).unwrap();
    }

    fn push_test_override(&self, outcome: CommandOutcome) {
        self.overrides
            .lock()
            .unwrap()
            .push_back((Some(false), outcome));
    }

    fn set_fix_test_on_lint(&self, reformatted: &str) {
        *self.fix_test_on_lint.lock().unwrap() = Some(reformatted.to_owned());
    }

    fn runs(&self) -> Vec<ObservedRun> {
        self.runs.lock().unwrap().clone()
    }
}

impl CommandRunner for InspectRunner {
    fn run(&self, cwd: &Path, argv: &[String], _timeout: Duration) -> CommandOutcome {
        let is_lint = argv.iter().any(|a| a == "clippy" || a == "lint");
        let has_test = cwd.join("tests/greet_test.rs").exists();
        let impl_contents = std::fs::read_to_string(cwd.join("src/greet.rs")).ok();
        let has_impl = impl_contents
            .as_deref()
            .is_some_and(|c| c.contains("\"hi\""));
        if std::mem::take(&mut *self.break_index.lock().unwrap()) {
            let index = cwd.join(".git/index");
            let kept = std::fs::read(&index).unwrap();
            std::fs::write(&index, b"not an index").unwrap();
            *self.broken_index.lock().unwrap() = Some((index, kept));
        }
        self.runs.lock().unwrap().push(ObservedRun {
            argv: argv.to_vec(),
            cwd: cwd.to_path_buf(),
            has_test,
            has_impl,
            impl_contents: impl_contents.clone(),
        });

        {
            let mut overrides = self.overrides.lock().unwrap();
            if let Some(pos) = overrides
                .iter()
                .position(|(want_lint, _)| want_lint.is_none_or(|l| l == is_lint))
            {
                return overrides.remove(pos).unwrap().1;
            }
        }

        if is_lint {
            if let Some(reformatted) = self.fix_test_on_lint.lock().unwrap().clone() {
                if cwd.join("tests/greet_test.rs").exists() {
                    std::fs::write(cwd.join("tests/greet_test.rs"), reformatted).unwrap();
                }
            }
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
            native_thread_id: None,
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
    start_session_for(
        wf,
        repo,
        base_oid,
        lint_command,
        "Add greet() returning hi.",
    )
}

fn start_session_for(
    wf: &Workflows,
    repo: &Path,
    base_oid: &str,
    lint_command: Option<Vec<String>>,
    request: &str,
) -> String {
    wf.devrun_start(&DevStart {
        kind: Kind::Coding,
        project_id: "proj".into(),
        thread_id: None,
        work_workflow_id: "wf-single".into(),
        work_stage: "implement/devrun".into(),
        parent_run_id: None,
        request: request.into(),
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
            turn.prompt.contains("do not commit them") && !turn.prompt.contains("commit A"),
            "session prompt must tell agent to leave committing to Tamma: {}",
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

    let id = start_session(&wf, &repo, &base_oid, None);
    let status = wf.devrun_drive(&id).unwrap();
    assert_eq!(status, "completed");

    let run = wf.devruns_get(json!({"run_id": id})).unwrap();
    assert_eq!(run["summary"]["tests_written"], 2, "{run}");
    assert_eq!(run["summary"]["tests_failed"], 2, "{run}");
    assert_eq!(run["summary"]["tests_passed"], true, "{run}");
    assert!(run["summary"]["red_tests_sha256"].is_string(), "{run}");

    // Runner order: 1) baseline (no test, no impl), 2) red at commit A (test, no impl, scratch),
    // 3) green at HEAD (test + impl, worktree). Deterministic verify reuses the recorded pass
    // for the unchanged HEAD worktree without running the test command a second time.
    let runs = runner.runs();
    assert_eq!(runs.len(), 3, "{runs:?}");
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

/// A coding run started while Tamma's prompts download waits for its session prompt: no turn
/// without it, never stalled or failed, one line in the chat once the store answered. When the prompt comes it goes on by
/// itself, on that prompt, with nothing more said.
#[test]
fn a_coding_run_started_during_the_download_waits_then_goes_on_by_itself() {
    let (h, repo, agent, runner, wf, base_oid) = setup(false);
    let kicks = common::record_kicks(&wf);
    let keys = ["developer/implement-tdd", "developer/_system"];
    let store = common::DownloadingStore::install(&wf, &keys);
    agent.push(|turn| {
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
    assert_eq!(wf.devrun_drive(&id).unwrap(), "active");
    common::drive_kicked(&wf, &kicks);
    assert!(agent.turns().is_empty(), "no turn without its prompt");
    // The prompt is looked up first: nothing of the stage ran while it waits (no test baseline).
    assert!(runner.runs().is_empty(), "{:?}", runner.runs());
    let run = wf.devruns_get(json!({"run_id": id})).unwrap();
    assert_eq!(run["status"], "active", "stage: {}", run["stage"]);
    assert!(
        run["last_error"].is_null(),
        "not stalled: {}",
        run["status"]
    );
    assert_eq!(common::prompt_lines(&h), Vec::<(String, String)>::new());
    let link = tamma_workflows::prompt_wait::PromptStoreLink::Downloading;
    wf.set_prompt_store_link(link);
    let downloading = [(link.kind().to_owned(), link.text().to_owned())];
    assert_eq!(common::prompt_lines(&h), downloading);

    store.arrive(&wf, &keys);
    // The coding run goes on, then the work run it belongs to is driven on its result.
    assert_eq!(
        common::drive_kicked(&wf, &kicks),
        [id.clone(), "wf-single".to_owned()]
    );
    let turns = agent.turns();
    assert_eq!(turns.len(), 1);
    assert!(
        turns[0]
            .prompt
            .starts_with("ROLE PROMPT developer/implement-tdd"),
        "the turn's prompt is another"
    );
    let run = wf.devruns_get(json!({"run_id": id})).unwrap();
    assert_eq!(run["status"], "completed", "stage: {}", run["stage"]);
    assert_eq!(common::prompt_lines(&h), downloading);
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
    assert_eq!(runs.len(), 3, "{runs:?}");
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

    // Turn 1 (SESSION): writes tests that already pass on base -> refused, retries once in SESSION.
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
    // Turn 2 (SESSION retry): sees refusal reason, still leaves passing tests -> falls back to RED.
    agent.push(|turn| {
        assert_eq!(turn.stage, coding::SESSION);
        assert!(
            turn.prompt.contains(coding::RED_MUST_FAIL_RULE),
            "SESSION retry prompt must carry the refusal reason: {}",
            turn.prompt
        );
        Ok(json!({
            "status": "succeeded",
            "fail_reason": "assertion",
            "checks": ok_checks(coding::SESSION),
        }))
    });
    // Turn 3 (fallback RED): stops here with a retryable error so we can assert stage & refusal.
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
    assert_eq!(stages, vec![coding::SESSION, coding::SESSION, coding::RED]);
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
    let (h, repo, agent, runner, wf, base_oid) = setup(false);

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

    let verify_step = h
        .events_of("DEVRUN.RUN.STEPPED")
        .into_iter()
        .find(|e| e["stage"] == coding::VERIFY)
        .expect("DEVRUN.RUN.STEPPED for deterministic verify");
    assert_eq!(verify_step["executor"], "tamma", "{verify_step}");
    assert!(
        verify_step.get("role").is_none(),
        "deterministic verify with zero agent turns must not claim a model role: {verify_step}"
    );
    assert!(verify_step.get("brainRole").is_none(), "{verify_step}");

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

/// A work run whose coding run waits for its prompt shows that it waits, with the code: not
/// as working. When the prompt comes it works again, on that prompt.
#[test]
fn a_work_run_whose_coding_run_waits_for_prompts_shows_waiting_with_the_code() {
    let (h, repo, agent, _runner, wf, _base_oid) = setup(false);
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    let kicks = common::record_kicks(&wf);
    // Only the coding run's session prompt: the work run's own stages find theirs.
    let keys = ["developer/implement-tdd"];
    let store = common::DownloadingStore::install(&wf, &keys);
    agent.push(|turn| {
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
    let wf_id = start_fast_path_workflow(&h, &wf, &repo, "ISSUE-FP-WAIT");
    common::drive_kicked(&wf, &kicks);
    assert!(agent.turns().is_empty(), "no turn without its prompt");
    let st = wf.workflow_status(json!({"workflow_id": wf_id})).unwrap();
    assert_eq!(st["coding"]["waiting_for_prompts"], true, "{st}");
    assert_eq!(st["coding"]["waiting_code"], "PROMPT.DOWNLOADING", "{st}");
    assert_eq!(st["coding"]["running"], false, "{st}");
    assert_eq!(st["status"], "waiting", "{st}");
    assert_eq!(st["waiting_on"], "prompts", "{st}");
    // The work run itself does not wait for a prompt: its coding run does.
    assert_eq!(st["waiting_for_prompts"], false, "{st}");

    store.arrive(&wf, &keys);
    common::drive_kicked(&wf, &kicks);
    let stages: Vec<String> = agent.turns().into_iter().map(|t| t.stage).collect();
    assert_eq!(stages, vec![coding::SESSION]);
    let st = wf.workflow_status(json!({"workflow_id": wf_id})).unwrap();
    assert_ne!(st["coding"]["waiting_for_prompts"], true, "{st}");
}

#[derive(Debug)]
struct AcceptAndComplete;

impl ChatModel for AcceptAndComplete {
    fn reply(&self, req: &ChatRequest) -> Result<ChatReply, PortError> {
        // Only fix sizing (and the visual check's planner) asks for a private folder.
        assert_eq!(
            req.private_folder,
            req.message_id.ends_with(":fix-size"),
            "{}",
            req.message_id
        );
        let answer = if let Some((_, raw)) = req.prompt.split_once("Evidence:\n") {
            let evidence: Value = serde_json::from_str(raw).unwrap();
            json!({
                "landing_goal": "local_merge",
                "sources": vec![[json!({"text": "Greet implemented and verified", "done": true})]; evidence["sources"].as_array().unwrap().len()],
                "tasks": vec![true; evidence["plan_tasks"].as_array().unwrap().len()],
            })
        } else if req.message_id.contains(":vote:") {
            json!({"vote": "accept", "reason": "Verified and complete."})
        } else {
            json!({"decision": "accept", "reason": "Verified and complete."})
        };
        Ok(ChatReply {
            text: answer.to_string(),
            tool_calls: vec![],
            provider_instance_id: Some("settler".into()),
            models: tamma_workflows::ports::TurnModels::new(None, Some("settler-model"), None),
            output_tokens: 16,
        })
    }
}

/// The Orchestrator's model: sizes each done-check fix round with `answer` (no readable size
/// when `None`), recording each round it was asked about; otherwise as [`AcceptAndComplete`].
#[derive(Debug, Default)]
struct SizesFix {
    answer: Option<&'static str>,
    reject_tool_restrictions: bool,
    asked: Mutex<Vec<String>>,
}

impl ChatModel for SizesFix {
    fn reply(&self, req: &ChatRequest) -> Result<ChatReply, PortError> {
        if !req.message_id.ends_with(":fix-size") {
            return AcceptAndComplete.reply(req);
        }
        assert!(req.private_folder && req.cwd.is_none());
        self.asked.lock().unwrap().push(req.message_id.clone());
        if self.reject_tool_restrictions && req.allowed_tools.is_some() {
            return Err(PortError {
                reason: Some(tamma_providers::hub::RESTRICTIONS_UNENFORCED.into()),
                retryable: false,
                message: "driver cannot enforce allowed_tools".into(),
                ..PortError::fatal("driver cannot enforce allowed_tools")
            });
        }
        let Some(fix) = self.answer else {
            return AcceptAndComplete.reply(req);
        };
        assert!(req.prompt.contains("check-tests_on_head"), "{}", req.prompt);
        Ok(ChatReply {
            text: json!({"fix": fix, "reason": "One failing test on the change."}).to_string(),
            tool_calls: vec![],
            provider_instance_id: Some("orchestrator".into()),
            models: tamma_workflows::ports::TurnModels::new(None, Some("orc-model"), None),
            output_tokens: 16,
        })
    }
}

fn setup_completable() -> (
    Harness,
    PathBuf,
    Arc<ActionAgent>,
    Arc<InspectRunner>,
    Workflows,
) {
    setup_completable_with(Arc::new(AcceptAndComplete))
}

fn setup_completable_with(
    chat: Arc<dyn ChatModel>,
) -> (
    Harness,
    PathBuf,
    Arc<ActionAgent>,
    Arc<InspectRunner>,
    Workflows,
) {
    let (mut h, repo) = Harness::new().with_git();
    let agent = ActionAgent::new();
    let runner = InspectRunner::new(false);
    h.test_runner = Some(runner.clone());
    let mut cfg = h.config();
    cfg.ports.dev_agent = Some(agent.clone());
    cfg.ports.forge = Arc::new(LocalMergeForge);
    cfg.ports.chat = chat;
    let events = h.events.clone();
    let wf = common::open_after_tutorial(
        cfg,
        Arc::new(move |e: &tamma_workflows::WorkflowEvent| {
            events.lock().unwrap().push(e.clone());
            Ok(())
        }),
    )
    .unwrap();
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    wf.set_project_config(Arc::new(|_| {
        Ok(json!({
            "test_command": ["cargo", "test"],
            "confirmed_commands": [["cargo", "test"]],
        }))
    }));
    (h, repo, agent, runner, wf)
}

fn start_fast_path_workflow(h: &Harness, wf: &Workflows, repo: &Path, issue_id: &str) -> String {
    let started = wf
        .workflow_start(
            json!({
                "definition_id": "adl.issue-to-pr",
                "issue_id": issue_id,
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
    wf_id
}

#[test]
fn commit_a_that_deletes_production_code_is_rejected_and_falls_back_to_overlay() {
    let (h, repo, agent, _runner, wf, _initial_base) = setup(false);

    // Base ALREADY implements greet() -> "hi", so a test asserting greet() == "hi" already passes
    // on base!
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::write(
        repo.join("src/greet.rs"),
        "pub fn greet() -> &'static str { \"hi\" }\n",
    )
    .unwrap();
    git_commit(&repo, "base: existing greet implementation");
    let base_oid = git_run(&repo, &["rev-parse", "HEAD"]);

    // Adversarial commit A: breaks existing production code (replaces "hi" with todo!()) alongside
    // the new test to fabricate a red failure, then commit B restores "hi".
    agent.push(|turn| {
        assert_eq!(turn.stage, coding::SESSION);
        let root = turn.cwd.as_ref().unwrap();
        std::fs::create_dir_all(root.join("tests")).unwrap();
        std::fs::write(root.join("tests/greet_test.rs"), RED_TEST).unwrap();
        std::fs::write(
            root.join("src/greet.rs"),
            "pub fn greet() -> &'static str { todo!() }\n",
        )
        .unwrap();
        git_commit(root, "test: break existing greet to fabricate red");

        std::fs::write(
            root.join("src/greet.rs"),
            "pub fn greet() -> &'static str { \"hi\" }\npub fn extra() -> usize { 1 }\n",
        )
        .unwrap();
        git_commit(root, "fix: restore greet and add helper");

        Ok(json!({
            "status": "succeeded",
            "fail_reason": "assertion",
            "checks": ok_checks(coding::SESSION),
        }))
    });
    agent.push(|turn| {
        assert_eq!(turn.stage, coding::SESSION);
        Err(PortError::retryable("pause at session retry"))
    });

    let id = start_session(&wf, &repo, &base_oid, None);
    let _ = wf.devrun_drive(&id).unwrap();

    // Commit A modified/deleted existing prod code, so pick_red_tree MUST reject it, fall back to
    // base + test overlay, discover the tests already pass on base, and refuse red (retrying
    // once in SESSION before falling back to staged RED).
    let run = wf.devruns_get(json!({"run_id": id})).unwrap();
    assert_eq!(run["stage"], coding::SESSION, "{run}");
    assert_eq!(run["summary"]["red_refused"], "tests_already_pass", "{run}");
    let measured = h.events_of("DEVRUN.TESTS.MEASURED");
    assert!(
        measured.iter().any(|e| e["redTree"] == "overlay"),
        "destructive commit A must fall back to overlay: {measured:?}"
    );
}

#[test]
fn commit_a_with_multiline_impl_commented_todo_or_generic_throw_falls_back_to_overlay() {
    let (h, repo, agent, _runner, wf, base_oid) = setup(false);

    // Commit A contains multi-line real implementation with `// todo!()` and generic
    // `throw new Error(...)`: must NOT be treated as a stub commit A; must fall back to overlay.
    agent.push(|turn| {
        assert_eq!(turn.stage, coding::SESSION);
        let root = turn.cwd.as_ref().unwrap();
        std::fs::create_dir_all(root.join("tests")).unwrap();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("tests/greet_test.rs"), RED_TEST).unwrap();
        std::fs::write(
            root.join("src/greet.rs"),
            "pub fn greet() -> &'static str {\n    // todo!()\n    let msg = \"hi\";\n    msg\n}\n",
        )
        .unwrap();
        std::fs::write(
            root.join("src/validate.ts"),
            "export function check(x: string): string {\n  if (!x) {\n    throw new Error(\"invalid input\");\n  }\n  return x;\n}\n",
        )
        .unwrap();
        git_commit(root, "feat: mixed real impl and tests");

        Ok(json!({
            "status": "succeeded",
            "fail_reason": "assertion",
            "checks": ok_checks(coding::SESSION),
        }))
    });

    let id = start_session(&wf, &repo, &base_oid, None);
    let status = wf.devrun_drive(&id).unwrap();
    assert_eq!(status, "completed");

    let measured = h.events_of("DEVRUN.TESTS.MEASURED");
    assert!(
        measured.iter().any(|e| e["redTree"] == "overlay"),
        "multi-line impl + // todo!() / generic throw must fall back to overlay: {measured:?}"
    );
    assert!(
        !measured.iter().any(|e| e["redTree"] == "commit_a"),
        "must not accept fake stub as commit_a: {measured:?}"
    );
}

#[test]
fn session_fallback_to_red_completes_full_pipeline_without_design_notes() {
    let (h, repo, agent, runner, wf, base_oid) = setup(false);

    // Turn 1 (SESSION): commits no new tests -> refused (`no_new_tests`) -> retries once in SESSION.
    agent.push(|turn| {
        assert_eq!(turn.stage, coding::SESSION);
        Ok(json!({
            "status": "succeeded",
            "fail_reason": "assertion",
            "checks": ok_checks(coding::SESSION),
        }))
    });
    // Turn 2 (SESSION retry): still commits no new tests -> falls back to RED (`single_session: false`).
    agent.push(|turn| {
        assert_eq!(turn.stage, coding::SESSION);
        Ok(json!({
            "status": "succeeded",
            "fail_reason": "assertion",
            "checks": ok_checks(coding::SESSION),
        }))
    });
    // Turn 3 (RED): writes failing test file (no impl yet).
    agent.push(|turn| {
        assert_eq!(turn.stage, coding::RED);
        let root = turn.cwd.as_ref().unwrap();
        std::fs::create_dir_all(root.join("tests")).unwrap();
        std::fs::write(root.join("tests/greet_test.rs"), RED_TEST).unwrap();
        Ok(json!({
            "status": "succeeded",
            "fail_reason": "assertion",
            "document": "Red test output.",
            "checks": ok_checks(coding::RED),
        }))
    });
    // Turn 3 (GREEN): writes implementation (with lint error to force a VERIFY -> GREEN loop).
    agent.push(|turn| {
        assert_eq!(turn.stage, coding::GREEN);
        let root = turn.cwd.as_ref().unwrap();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(
            root.join("src/greet.rs"),
            "// LINT_ERROR\npub fn greet() -> &'static str { \"hi\" }\n",
        )
        .unwrap();
        Ok(json!({
            "status": "succeeded",
            "checks": ok_checks(coding::GREEN),
        }))
    });
    // Turn 4 (REFACTOR): passes.
    agent.push(|turn| {
        assert_eq!(turn.stage, coding::REFACTOR);
        Ok(json!({
            "status": "succeeded",
            "checks": ok_checks(coding::REFACTOR),
        }))
    });
    // Turn 5 (VERIFY #1): agent runs normally (not deterministic!), lint fails -> MUST send back
    // to GREEN (NOT SESSION!).
    agent.push(|turn| {
        assert_eq!(turn.stage, coding::VERIFY);
        Ok(json!({
            "status": "succeeded",
            "checks": ok_checks(coding::VERIFY),
        }))
    });
    // Turn 6 (GREEN retry): fixes lint error.
    agent.push(|turn| {
        assert_eq!(turn.stage, coding::GREEN);
        let root = turn.cwd.as_ref().unwrap();
        std::fs::write(
            root.join("src/greet.rs"),
            "pub fn greet() -> &'static str { \"hi\" }\n",
        )
        .unwrap();
        Ok(json!({
            "status": "succeeded",
            "checks": ok_checks(coding::GREEN),
        }))
    });
    // Turn 7 (VERIFY #2): passes -> MUST advance to SELF_REVIEW (NOT COMPLETE!).
    agent.push(|turn| {
        assert_eq!(turn.stage, coding::VERIFY);
        Ok(json!({
            "status": "succeeded",
            "checks": ok_checks(coding::VERIFY),
        }))
    });
    // Turn 8 (SELF_REVIEW): approves -> COMPLETE.
    agent.push(|turn| {
        assert_eq!(turn.stage, coding::SELF_REVIEW);
        Ok(json!({
            "status": "succeeded",
            "review_approved": true,
            "document": "All checks passed.",
            "checks": ok_checks(coding::SELF_REVIEW),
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
        vec![
            coding::SESSION,
            coding::SESSION,
            coding::RED,
            coding::GREEN,
            coding::REFACTOR,
            coding::VERIFY,
            coding::GREEN,
            coding::VERIFY,
            coding::SELF_REVIEW,
        ],
        "fallback path must run SESSION retry then full RED -> GREEN -> REFACTOR -> VERIFY -> GREEN -> VERIFY -> SELF_REVIEW"
    );
    assert!(
        h.events_of("WORKFLOW.INPUT.MISSING").is_empty(),
        "fallback path must not fail InputSet::enforce for missing DesignNotes: {:?}",
        h.events_of("WORKFLOW.INPUT.MISSING")
    );
    let run = wf.devruns_get(json!({"run_id": id})).unwrap();
    assert_eq!(run["summary"]["single_session"], false, "{run}");
    assert!(runner.runs().iter().any(|r| r.argv == ["cargo", "clippy"]));
}

#[test]
fn fixing_linter_at_verify_preserves_lint_red_hash_across_session_retry() {
    let (h, repo, agent, runner, wf, base_oid) = setup(false);

    // Simulate a fixing linter (`rustfmt` / `eslint --fix`) that reformats `tests/greet_test.rs`
    // while failing lint on `src/greet.rs`.
    let reformatted_test = "#[test]\nfn greets() {\n    assert_eq!(greet(), \"hi\");\n}\n#[test]\nfn greets_twice() {\n    assert_eq!(greet(), greet());\n}\n";
    runner.set_fix_test_on_lint(reformatted_test);

    // Turn 1 (SESSION): commits tests alone (commit A), then impl with LINT_ERROR (commit B).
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
        git_commit(root, "feat: add greet with lint error");

        Ok(json!({
            "status": "succeeded",
            "fail_reason": "assertion",
            "checks": ok_checks(coding::SESSION),
        }))
    });

    // Turn 2 (SESSION retry after VERIFY lint failure): fixes ONLY src/greet.rs, leaving the
    // linter-reformatted tests/greet_test.rs untouched! Must pass cleanly without false
    // `red_tests_edited`.
    agent.push(|turn| {
        assert_eq!(turn.stage, coding::SESSION);
        assert!(
            !turn.prompt.contains("red_tests_edited"),
            "must not blame the agent for the linter's formatting: {}",
            turn.prompt
        );
        let root = turn.cwd.as_ref().unwrap();
        std::fs::write(
            root.join("src/greet.rs"),
            "pub fn greet() -> &'static str { \"hi\" }\n",
        )
        .unwrap();
        git_commit(root, "fix: resolve lint error");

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
    assert_eq!(stages, vec![coding::SESSION, coding::SESSION]);
    let stepped = h.events_of("DEVRUN.RUN.STEPPED");
    assert!(
        !stepped
            .iter()
            .any(|e| e["rerunReason"] == "red_tests_edited"),
        "fixing linter formatting must not trigger red_tests_edited: {stepped:?}"
    );
}

#[test]
fn deterministic_verify_not_started_and_timeout_route_back_to_session() {
    // Sub-case A: test command fails to start (`exit_code: None, timed_out: false`, `!ran(o)`).
    {
        let (h, repo, agent, runner, wf, base_oid) = setup(false);
        // 1) baseline pass, 2) red fail, 3) green pass, 4) VERIFY cannot start (`!ran(o)`),
        // then 5) retry red fail, 6) retry green pass, 7) retry VERIFY pass.
        // Push the normal runs via default runner logic and intercept ONLY the 4th test run by
        // scripting inside Turn 1!
        let runner_for_turn = runner.clone();
        agent.push(move |turn| {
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

            // Next 2 test runs are red (commit A) and green (HEAD); 3rd is deterministic VERIFY.
            runner_for_turn.push_test_override(CommandOutcome {
                exit_code: Some(1),
                timed_out: false,
                output_tail: RED2.into(),
                full_output: None,
                report: None,
            });
            runner_for_turn.push_test_override(CommandOutcome {
                exit_code: Some(0),
                timed_out: false,
                output_tail: PASS6.into(),
                // Non-report truncated output is not cached, so deterministic VERIFY re-runs the
                // command and exercises the `!ran(o)` routing path below.
                full_output: Some(PASS6.into()),
                report: None,
            });
            runner_for_turn.push_test_override(CommandOutcome {
                exit_code: None,
                timed_out: false,
                output_tail: "failed to spawn cargo: ENOENT".into(),
                full_output: None,
                report: None,
            });

            Ok(json!({
                "status": "succeeded",
                "fail_reason": "assertion",
                "checks": ok_checks(coding::SESSION),
            }))
        });
        agent.push(|turn| {
            assert_eq!(turn.stage, coding::SESSION);
            Ok(json!({
                "status": "succeeded",
                "fail_reason": "assertion",
                "checks": ok_checks(coding::SESSION),
            }))
        });

        let id = start_session(&wf, &repo, &base_oid, None);
        let status = wf.devrun_drive(&id).unwrap();
        assert_eq!(status, "completed");

        let stepped = h.events_of("DEVRUN.RUN.STEPPED");
        assert!(
            stepped
                .iter()
                .any(|e| e["stage"] == coding::SESSION && e["rerunReason"] == coding::TESTS_NOT_RUN && e["rerunOf"] == coding::VERIFY),
            "deterministic VERIFY `!ran(o)` must route VERIFY -> SESSION with tests_not_run: {stepped:?}"
        );
        assert!(
            !stepped
                .iter()
                .any(|e| e["rerunReason"] == "evidence_missing"),
            "must never loop VERIFY -> VERIFY with evidence_missing: {stepped:?}"
        );
    }

    // Sub-case B: test command times out (`exit_code: None, timed_out: true`) during VERIFY.
    {
        let (h, repo, agent, runner, wf, base_oid) = setup(false);
        let runner_for_turn = runner.clone();
        agent.push(move |turn| {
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

            runner_for_turn.push_test_override(CommandOutcome {
                exit_code: Some(1),
                timed_out: false,
                output_tail: RED2.into(),
                full_output: None,
                report: None,
            });
            runner_for_turn.push_test_override(CommandOutcome {
                exit_code: Some(0),
                timed_out: false,
                output_tail: PASS6.into(),
                // Non-report truncated output is not cached, so deterministic VERIFY re-runs the
                // command and exercises the timeout routing path below.
                full_output: Some(PASS6.into()),
                report: None,
            });
            runner_for_turn.push_test_override(CommandOutcome {
                exit_code: None,
                timed_out: true,
                output_tail: "command timed out after 60s".into(),
                full_output: None,
                report: None,
            });

            Ok(json!({
                "status": "succeeded",
                "fail_reason": "assertion",
                "checks": ok_checks(coding::SESSION),
            }))
        });
        agent.push(|turn| {
            assert_eq!(turn.stage, coding::SESSION);
            Ok(json!({
                "status": "succeeded",
                "fail_reason": "assertion",
                "checks": ok_checks(coding::SESSION),
            }))
        });

        let id = start_session(&wf, &repo, &base_oid, None);
        let status = wf.devrun_drive(&id).unwrap();
        assert_eq!(status, "completed");

        let stepped = h.events_of("DEVRUN.RUN.STEPPED");
        assert!(
            stepped
                .iter()
                .any(|e| e["stage"] == coding::SESSION && e["rerunReason"] == "tests_not_passing" && e["rerunOf"] == coding::VERIFY),
            "deterministic VERIFY timeout must route VERIFY -> SESSION with tests_not_passing: {stepped:?}"
        );
    }
}

/// C + F interaction:
/// - Round 0 (`fast_path: true`): `SESSION` (commit A + commit B, Tamma-measured red + green) ->
///   deterministic zero-agent `VERIFY` -> `COMPLETE`.
/// - `diff_review` sends back with blocking findings.
/// - Round 1 (`diff_review` send-back, `fast_path: true`): goes straight to `SESSION` in
///   direct-fix mode (`single_session: true`, `direct_fix_reason: Some("diff_review")`), skips
///   `design` and `red` (does NOT run `pick_red_tree` against Round 0's `BASE0`, so ZERO bogus
///   `old_test_broke`!), receives full fenced `<tamma-review>` findings, verifies green tests on
///   HEAD -> deterministic zero-agent `VERIFY` -> `COMPLETE`.
#[test]
fn fast_path_diff_review_sendback_runs_direct_fix_session_and_zero_agent_verify() {
    use tamma_workflows::documents::DocumentTypeKey::Review;

    let (h, repo, agent, _runner, wf) = setup_completable();

    h.agent.push(
        Review,
        Scripted::Review {
            verdict: "approve".into(),
            issues: vec![],
        },
    );
    h.agent.push(
        Review,
        Scripted::Review {
            verdict: "request_changes".into(),
            issues: vec![json!({
                "id": "REV-CF-1",
                "severity": "blocking",
                "category": "correctness",
                "description": "greet() must trim whitespace and cover empty input.",
                "proposedAction": "Trim input in src/greet.rs and add a test in tests/greet_test.rs.",
            })],
        },
    );
    h.agent.push(
        Review,
        Scripted::Review {
            verdict: "approve".into(),
            issues: vec![],
        },
    );

    // Round 0 (first run, fast_path): single SESSION turn (commit A + commit B) + zero-agent VERIFY.
    agent.push(|turn| {
        assert_eq!(turn.stage, coding::SESSION);
        assert!(
            turn.prompt.contains("do not commit them") && !turn.prompt.contains("commit A"),
            "round-0 SESSION prompt must not instruct commit A:\n{}",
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

    // Round 1 (diff_review send-back, fast_path): straight to direct-fix SESSION + zero-agent VERIFY!
    // Edits both prod code and tests without creating a commit A; must NOT run pick_red_tree or
    // trigger old_test_broke.
    agent.push(|turn| {
        assert_eq!(turn.stage, coding::SESSION);
        assert_eq!(turn.role, "developer");
        assert_eq!(
            turn.action, "implement-fix",
            "direct-fix SESSION must use implement-fix, not implement-tdd"
        );
        assert!(
            turn.prompt
                .contains("Use the developer `implement-fix` prompt."),
            "direct-fix SESSION brief must name implement-fix:\n{}",
            turn.prompt
        );
        assert!(
            !turn.prompt.contains("implement-tdd") && !turn.prompt.contains("commit A"),
            "direct-fix SESSION prompt must not inject implement-tdd / commit A instructions:\n{}",
            turn.prompt
        );
        assert!(
            turn.prompt
                .contains("direct fix round (skipping `design` and `red`)"),
            "direct-fix SESSION brief missing:\n{}",
            turn.prompt
        );
        assert!(
            turn.prompt
                .contains("greet() must trim whitespace and cover empty input."),
            "reviewer findings must reach direct-fix SESSION:\n{}",
            turn.prompt
        );
        assert!(
            turn.prompt.contains("<tamma-review untrusted=\"true\">"),
            "review findings must be fenced:\n{}",
            turn.prompt
        );
        let root = turn.cwd.as_ref().unwrap();
        std::fs::write(
            root.join("src/greet.rs"),
            "pub fn greet() -> &'static str { \"hi\".trim() }\n",
        )
        .unwrap();
        std::fs::write(
            root.join("tests/greet_test.rs"),
            format!("{RED_TEST}#[test]\nfn greets_trimmed() {{ assert_eq!(greet(), \"hi\"); }}\n"),
        )
        .unwrap();

        Ok(json!({
            "status": "succeeded",
            "checks": json!(coding::DIRECT_FIX_SESSION_CHECKS
                .iter()
                .map(|id| json!({
                    "id": id,
                    "status": "done",
                    "evidence": "checked against the project's test run"
                }))
                .collect::<Vec<_>>()),
        }))
    });

    let wf_id = start_fast_path_workflow(&h, &wf, &repo, "ISSUE-CF-1");
    let st = wf.workflow_status(json!({"workflow_id": wf_id})).unwrap();
    assert_eq!(st["status"], "completed", "{st}");

    // Both rounds ran ONLY a single SESSION agent turn (zero DESIGN, zero RED, zero VERIFY turns!).
    let agent_stages: Vec<String> = agent.turns().into_iter().map(|t| t.stage).collect();
    assert_eq!(
        agent_stages,
        vec![coding::SESSION, coding::SESSION],
        "both Round 0 and Round 1 send-back must run 1 SESSION turn and 0 VERIFY turns"
    );

    let mut coding_runs: Vec<Value> = wf.devruns_list(json!({"open_only": false})).unwrap()["runs"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["kind"] == "coding")
        .cloned()
        .collect();
    coding_runs.sort_by_key(|r| r["started_at_ms"].as_i64().unwrap_or(0));
    assert_eq!(coding_runs.len(), 2, "{coding_runs:?}");
    let run1_id = coding_runs[1]["run_id"].as_str().unwrap().to_owned();

    // Round 1 recorded skippedStages + sendbackReason on STARTED, STEPPED, summary, and result.
    let started1 = h
        .events_of("DEVRUN.RUN.STARTED")
        .into_iter()
        .find(|e| e["runId"] == run1_id)
        .unwrap();
    assert_eq!(started1["skippedStages"], json!(["design", "red"]));
    assert_eq!(started1["sendbackReason"], json!("diff_review"));

    let stepped1: Vec<Value> = h
        .events_of("DEVRUN.RUN.STEPPED")
        .into_iter()
        .filter(|e| e["runId"] == run1_id)
        .collect();
    let stages1: Vec<&str> = stepped1
        .iter()
        .map(|e| e["stage"].as_str().unwrap())
        .collect();
    assert_eq!(stages1, vec!["tdd", "verify"]);
    assert_eq!(stepped1[0]["skippedStages"], json!(["design", "red"]));
    assert_eq!(stepped1[0]["sendbackReason"], json!("diff_review"));

    let view1 = wf.devruns_get(json!({"run_id": run1_id})).unwrap();
    assert_eq!(view1["summary"]["single_session"], true, "{view1}");
    assert_eq!(view1["summary"]["skipped_stages"], json!(["design", "red"]));
    assert_eq!(view1["summary"]["sendback_reason"], json!("diff_review"));
    assert_eq!(
        view1["result"]["coding"]["skipped_stages"],
        json!(["design", "red"])
    );
    assert_eq!(
        view1["result"]["coding"]["sendback_reason"],
        json!("diff_review")
    );
}

/// C + F boundary:
/// When the Orchestrator's model gives no size, `WORKFLOW.RUN.FIXING` (pre-merge failure) and
/// `"Not done"` (`completion_remediation`) stay on full test-first even when `fast_path: true`
/// (`single_session: false`, `direct_fix_reason: None`, running `design -> red -> green ->
/// refactor -> verify -> self_review`).
#[test]
fn fast_path_run_fixing_and_completion_remediation_stay_full_test_first() {
    let chat = Arc::new(SizesFix::default());
    let (h, repo, agent, runner, wf) = setup_completable_with(chat.clone());

    // Round 0 (`fast_path: true`): single SESSION + deterministic VERIFY, then pre-merge check #1
    // fails tests -> triggers automatic `WORKFLOW.RUN.FIXING` (Round 1).
    let runner_r0 = runner.clone();
    agent.push(move |turn| {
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

        // Next 2 test runs: red (fail), green (pass) — deterministic verify reuses green's pass
        // on the unchanged HEAD — then the 3rd test run is pre-merge done check #1 (fail ->
        // triggers RUN.FIXING!).
        runner_r0.push_test_override(CommandOutcome {
            exit_code: Some(1),
            timed_out: false,
            output_tail: RED2.into(),
            full_output: None,
            report: None,
        });
        runner_r0.push_test_override(CommandOutcome {
            exit_code: Some(0),
            timed_out: false,
            output_tail: PASS6.into(),
            full_output: None,
            report: None,
        });
        runner_r0.push_test_override(CommandOutcome {
            exit_code: Some(101),
            timed_out: false,
            output_tail: "failures:\n    greet_test::greets\n\ntest result: FAILED. 5 passed; 1 failed; 0 ignored".into(),
            full_output: None,
            report: None,
        });

        Ok(json!({
            "status": "succeeded",
            "fail_reason": "assertion",
            "checks": ok_checks(coding::SESSION),
        }))
    });

    // Helper to script a full 6-stage test-first coding run (design -> red -> green -> refactor ->
    // verify -> self_review).
    let push_full_test_first =
        |agent: &Arc<ActionAgent>, fail_premerge_after: Option<Arc<InspectRunner>>| {
            agent.push(|turn| {
                assert_eq!(turn.stage, coding::DESIGN);
                Ok(json!({
                    "status": "succeeded",
                    "document": "Design notes for remediation.",
                    "checks": ok_checks(coding::DESIGN),
                }))
            });
            agent.push(|turn| {
                assert_eq!(turn.stage, coding::RED);
                Ok(json!({
                    "status": "succeeded",
                    "document": "Keep existing tests.",
                    "checks": ok_checks(coding::RED),
                }))
            });
            agent.push(|turn| {
                assert_eq!(turn.stage, coding::GREEN);
                Ok(json!({
                    "status": "succeeded",
                    "checks": ok_checks(coding::GREEN),
                }))
            });
            agent.push(|turn| {
                assert_eq!(turn.stage, coding::REFACTOR);
                Ok(json!({
                    "status": "succeeded",
                    "checks": ok_checks(coding::REFACTOR),
                }))
            });
            agent.push(|turn| {
                assert_eq!(turn.stage, coding::VERIFY);
                Ok(json!({
                    "status": "succeeded",
                    "checks": ok_checks(coding::VERIFY),
                }))
            });
            agent.push(move |turn| {
            assert_eq!(turn.stage, coding::SELF_REVIEW);
            if let Some(r) = &fail_premerge_after {
                // Self-review reuses verify's recorded pass on the unchanged worktree, so the next
                // test run is pre-merge done check #2 (fail -> escalates as "Not done"!).
                r.push_test_override(CommandOutcome {
                    exit_code: Some(101),
                    timed_out: false,
                    output_tail: "failures:\n    greet_test::greets\n\ntest result: FAILED. 5 passed; 1 failed; 0 ignored".into(),
                    full_output: None,
                    report: None,
                });
            }
            Ok(json!({
                "status": "succeeded",
                "review_approved": true,
                "document": "Self review complete.",
                "checks": ok_checks(coding::SELF_REVIEW),
            }))
        });
        };

    // Round 1 (RUN.FIXING): MUST be full test-first; fail pre-merge #2 to hit "Not done".
    push_full_test_first(&agent, Some(runner.clone()));
    // Round 2 (completion_remediation after person responds to "Not done"): MUST also be full
    // test-first; passes pre-merge #3 and completes.
    push_full_test_first(&agent, None);

    let wf_id = start_fast_path_workflow(&h, &wf, &repo, "ISSUE-CF-2");
    let st_waiting = wf.workflow_status(json!({"workflow_id": wf_id})).unwrap();
    assert_eq!(st_waiting["status"], "escalated", "{st_waiting}");
    assert!(
        !h.events_of("WORKFLOW.RUN.FIXING").is_empty(),
        "expected WORKFLOW.RUN.FIXING"
    );
    assert!(
        !h.events_of("WORKFLOW.RUN.NOT_DONE").is_empty(),
        "expected WORKFLOW.RUN.NOT_DONE"
    );

    let task = common::pending_task(&wf, &wf_id);
    common::respond(
        &wf,
        &task,
        "request_revision",
        json!({"feedback": "Ensure pre-merge tests pass cleanly."}),
    );

    let done = wf.workflow_status(json!({"workflow_id": wf_id})).unwrap();
    assert_eq!(done["status"], "completed", "{done}");

    let mut coding_runs: Vec<Value> = wf.devruns_list(json!({"open_only": false})).unwrap()["runs"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["kind"] == "coding")
        .cloned()
        .collect();
    coding_runs.sort_by_key(|r| r["started_at_ms"].as_i64().unwrap_or(0));
    assert_eq!(coding_runs.len(), 3, "{coding_runs:?}");

    // The model was asked once per fix round; with no readable size, each stayed full.
    let asked = chat.asked.lock().unwrap().clone();
    assert_eq!(asked.len(), 2, "{asked:?}");
    assert!(asked[0].contains(":done-check-1:"), "{asked:?}");
    assert!(asked[1].contains(":completion-repair-"), "{asked:?}");

    for (idx, label) in [(1, "RUN.FIXING"), (2, "completion_remediation")] {
        let run_id = coding_runs[idx]["run_id"].as_str().unwrap().to_owned();
        let stages: Vec<String> = h
            .events_of("DEVRUN.RUN.STEPPED")
            .into_iter()
            .filter(|e| e["runId"] == run_id)
            .map(|e| e["stage"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(
            stages,
            vec![
                "design",
                "red",
                "green",
                "refactor",
                "verify",
                "self_review"
            ],
            "{label} must remain full test-first even when fast_path is true"
        );
        let view = wf.devruns_get(json!({"run_id": run_id})).unwrap();
        assert_eq!(view["summary"]["single_session"], false, "{label}: {view}");
        assert!(
            view["summary"].get("skipped_stages").is_none(),
            "{label}: {view}"
        );
        assert!(
            view["summary"].get("sendback_reason").is_none(),
            "{label}: {view}"
        );
    }
}

/// The size of a done-check fix round is the Orchestrator's call, made with its model. When
/// the model answers `direct`, the pre-merge fix round (`WORKFLOW.RUN.FIXING`) skips `design`
/// and `red`: one direct-fix `SESSION` (send-back reason `check_fix`) and the no-agent `VERIFY`.
#[test]
fn a_fix_round_the_orchestrator_sizes_small_fixes_directly() {
    let chat = Arc::new(SizesFix {
        answer: Some("direct"),
        ..Default::default()
    });
    let (h, repo, agent, runner, wf) = setup_completable_with(chat.clone());

    // Round 0: the change passes red, green and verify, then fails the pre-merge test run.
    let runner_r0 = runner.clone();
    agent.push(move |turn| {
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
        // Round 0: red (fail), green (pass; verify reuses it on unchanged HEAD), pre-merge (fail).
        for (code, tail) in [
            (1, RED2),
            (0, PASS6),
            (
                101,
                "failures:\n    greet_test::greets\n\ntest result: FAILED. 5 passed; 1 failed; 0 ignored",
            ),
        ] {
            runner_r0.push_test_override(CommandOutcome {
                exit_code: Some(code),
                timed_out: false,
                output_tail: tail.into(),
                full_output: None,
                report: None,
            });
        }
        Ok(json!({
            "status": "succeeded",
            "fail_reason": "assertion",
            "checks": ok_checks(coding::SESSION),
        }))
    });
    // Round 1: the fix round the model sized as direct.
    agent.push(|turn| {
        assert_eq!(turn.stage, coding::SESSION);
        assert_eq!(turn.action, "implement-fix");
        assert!(
            turn.prompt
                .contains("direct fix round (skipping `design` and `red`)"),
            "{}",
            turn.prompt
        );
        let root = turn.cwd.as_ref().unwrap();
        std::fs::write(
            root.join("src/greet.rs"),
            "pub fn greet() -> &'static str { \"hi\".trim() }\n",
        )
        .unwrap();
        Ok(json!({
            "status": "succeeded",
            "checks": json!(coding::DIRECT_FIX_SESSION_CHECKS
                .iter()
                .map(|id| json!({"id": id, "status": "done", "evidence": "checked against the project's test run"}))
                .collect::<Vec<_>>()),
        }))
    });

    let wf_id = start_fast_path_workflow(&h, &wf, &repo, "ISSUE-SIZE-1");
    let st = wf.workflow_status(json!({"workflow_id": wf_id})).unwrap();
    assert_eq!(st["status"], "completed", "{st}");
    assert!(!h.events_of("WORKFLOW.RUN.FIXING").is_empty());

    assert_eq!(chat.asked.lock().unwrap().len(), 1);

    let agent_stages: Vec<String> = agent.turns().into_iter().map(|t| t.stage).collect();
    assert_eq!(agent_stages, vec![coding::SESSION, coding::SESSION]);
    let mut coding_runs: Vec<Value> = wf.devruns_list(json!({"open_only": false})).unwrap()["runs"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["kind"] == "coding")
        .cloned()
        .collect();
    coding_runs.sort_by_key(|r| r["started_at_ms"].as_i64().unwrap_or(0));
    assert_eq!(coding_runs.len(), 2, "{coding_runs:?}");
    let view = wf
        .devruns_get(json!({"run_id": coding_runs[1]["run_id"]}))
        .unwrap();
    assert_eq!(view["summary"]["single_session"], true, "{view}");
    assert_eq!(view["summary"]["skipped_stages"], json!(["design", "red"]));
    assert_eq!(view["summary"]["sendback_reason"], json!("check_fix"));
}

/// Drivers without native tool allowlists (Codex, ACP) fail closed on `allowed_tools: Some([])`
/// with `provider_turn.restrictions_unenforced` (or skip to a fallback account). `size_check_fix`
/// uses `allowed_tools: None` (matching `completion.rs` / `orc.rs`) so the primary Orchestrator
/// account answers directly on the first attempt without skipping or falling back to a 5-stage loop.
#[test]
fn a_fix_round_sizes_directly_without_requiring_driver_tool_allowlists() {
    let chat = Arc::new(SizesFix {
        answer: Some("direct"),
        reject_tool_restrictions: true,
        ..Default::default()
    });
    let (h, repo, agent, runner, wf) = setup_completable_with(chat.clone());

    let runner_r0 = runner.clone();
    agent.push(move |turn| {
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
        // Round 0: red (fail), green (pass; verify reuses it on unchanged HEAD), pre-merge (fail).
        for (code, tail) in [
            (1, RED2),
            (0, PASS6),
            (
                101,
                "failures:\n    greet_test::greets\n\ntest result: FAILED. 5 passed; 1 failed; 0 ignored",
            ),
        ] {
            runner_r0.push_test_override(CommandOutcome {
                exit_code: Some(code),
                timed_out: false,
                output_tail: tail.into(),
                full_output: None,
                report: None,
            });
        }
        Ok(json!({
            "status": "succeeded",
            "fail_reason": "assertion",
            "checks": ok_checks(coding::SESSION),
        }))
    });
    agent.push(|turn| {
        assert_eq!(turn.stage, coding::SESSION);
        assert_eq!(turn.action, "implement-fix");
        let root = turn.cwd.as_ref().unwrap();
        std::fs::write(
            root.join("src/greet.rs"),
            "pub fn greet() -> &'static str { \"hi\".trim() }\n",
        )
        .unwrap();
        Ok(json!({
            "status": "succeeded",
            "checks": json!(coding::DIRECT_FIX_SESSION_CHECKS
                .iter()
                .map(|id| json!({"id": id, "status": "done", "evidence": "checked against the project's test run"}))
                .collect::<Vec<_>>()),
        }))
    });

    let wf_id = start_fast_path_workflow(&h, &wf, &repo, "ISSUE-SIZE-RETRY-1");
    let st = wf.workflow_status(json!({"workflow_id": wf_id})).unwrap();
    assert_eq!(st["status"], "completed", "{st}");
    assert_eq!(chat.asked.lock().unwrap().len(), 1);

    let agent_stages: Vec<String> = agent.turns().into_iter().map(|t| t.stage).collect();
    assert_eq!(agent_stages, vec![coding::SESSION, coding::SESSION]);
}

/// When `SESSION` red is refused on Turn 1 (e.g. a test passed on base even though the agent
/// already wrote Commit A + Commit B implementation), Tamma retries once in `SESSION` (keeping the
/// implementation), detects that Turn 2 updated the test file past Commit A, measures the updated
/// test via `overlay` against `base`, and completes via zero-agent `VERIFY` without falling back
/// to staged `RED`.
#[test]
fn session_red_refusal_retries_once_in_session_and_measures_updated_tests_via_overlay() {
    let (h, repo, agent, runner, wf, base_oid) = setup(false);

    // Turn 1 (SESSION): commits Commit A (tests) + Commit B (real implementation).
    // Override Turn 1's red measurement (pushed after baseline has already run) so the initial
    // test appears to already pass on base.
    let runner_for_t1 = runner.clone();
    agent.push(move |turn| {
        assert_eq!(turn.stage, coding::SESSION);
        let root = turn.cwd.as_ref().unwrap();
        std::fs::create_dir_all(root.join("tests")).unwrap();
        std::fs::write(root.join("tests/greet_test.rs"), RED_TEST).unwrap();
        git_commit(root, "test: initial tests (commit A)");

        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(
            root.join("src/greet.rs"),
            "pub fn greet() -> &'static str { \"hi\" }\n",
        )
        .unwrap();
        git_commit(root, "feat: implement greet (commit B)");

        runner_for_t1.push_test_override(CommandOutcome {
            exit_code: Some(0),
            timed_out: false,
            output_tail: PASS6.into(),
            full_output: None,
            report: None,
        });

        Ok(json!({
            "status": "succeeded",
            "fail_reason": "assertion",
            "checks": ok_checks(coding::SESSION),
        }))
    });

    // Turn 2 (SESSION retry): sees refusal reason, implementation is STILL intact in worktree,
    // updates the test file on top of Commit B (Commit C).
    agent.push(|turn| {
        assert_eq!(turn.stage, coding::SESSION);
        assert!(
            turn.prompt.contains(coding::RED_MUST_FAIL_RULE),
            "SESSION retry must include refusal note: {}",
            turn.prompt
        );
        let root = turn.cwd.as_ref().unwrap();
        let impl_src = std::fs::read_to_string(root.join("src/greet.rs")).unwrap();
        assert!(
            impl_src.contains("\"hi\""),
            "SESSION retry must preserve implementation: {impl_src}"
        );
        std::fs::write(
            root.join("tests/greet_test.rs"),
            format!("{RED_TEST}// updated to fail on base\n"),
        )
        .unwrap();
        git_commit(root, "test: tighten red test assertion");

        Ok(json!({
            "status": "succeeded",
            "fail_reason": "assertion",
            "checks": ok_checks(coding::SESSION),
        }))
    });

    let id = start_session(&wf, &repo, &base_oid, None);
    let status = wf.devrun_drive(&id).unwrap();
    assert_eq!(status, "completed");

    let stages: Vec<String> = agent.turns().into_iter().map(|t| t.stage).collect();
    assert_eq!(
        stages,
        vec![coding::SESSION, coding::SESSION],
        "recoverable red refusal must stay in SESSION and finish with zero-agent VERIFY"
    );

    // Turn 1 used commit_a (and was refused); Turn 2 edited tests after commit_a, so
    // pick_red_tree MUST switch to overlay to measure the updated tests rather than stale commit_a!
    let measured = h.events_of("DEVRUN.TESTS.MEASURED");
    let red_trees: Vec<Option<&str>> = measured
        .iter()
        .filter(|e| e["measuredStage"] == coding::RED)
        .map(|e| e["redTree"].as_str())
        .collect();
    assert_eq!(
        red_trees,
        vec![Some("commit_a"), Some("overlay")],
        "Turn 2 must measure updated tests via overlay instead of stale commit_a: {measured:?}"
    );
}

/// When `SESSION` fails red twice and falls back to staged `RED`, Tamma unwinds the session's
/// commits back to `base_oid`, restores modified production files and deletes newly added
/// production files, while preserving the session's test files so staged `RED` succeeds on its
/// first attempt instead of looping on `tests_already_pass`.
#[test]
fn session_fallback_to_red_drops_production_changes_and_keeps_tests() {
    let (_h, repo, agent, runner, wf, _initial_base) = setup(false);

    // Seed an existing production file at base so we test BOTH restoring a modified production
    // file AND removing a newly added production file.
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::write(repo.join("src/greet.rs"), "// base placeholder\n").unwrap();
    git_commit(&repo, "base: seed src/greet.rs");
    let base_oid = git_run(&repo, &["rev-parse", "HEAD"]);

    // Turn 1 (SESSION): commits tests + modified `src/greet.rs` + brand-new `src/helper.rs`.
    // Push two passing red overrides inside Turn 1 (after baseline already ran) so both
    // SESSION red runs are refused (`tests_already_pass`), forcing fallback to staged RED.
    let runner_for_t1 = runner.clone();
    agent.push(move |turn| {
        assert_eq!(turn.stage, coding::SESSION);
        let root = turn.cwd.as_ref().unwrap();
        std::fs::create_dir_all(root.join("tests")).unwrap();
        std::fs::write(root.join("tests/greet_test.rs"), RED_TEST).unwrap();
        git_commit(root, "test: add greet tests");

        std::fs::write(
            root.join("src/greet.rs"),
            "pub fn greet() -> &'static str { \"hi\" }\n",
        )
        .unwrap();
        std::fs::write(
            root.join("src/helper.rs"),
            "pub fn extra() -> usize { 1 }\n",
        )
        .unwrap();
        git_commit(root, "feat: implement greet and helper");

        for _ in 0..2 {
            runner_for_t1.push_test_override(CommandOutcome {
                exit_code: Some(0),
                timed_out: false,
                output_tail: PASS6.into(),
                full_output: None,
                report: None,
            });
        }

        Ok(json!({
            "status": "succeeded",
            "fail_reason": "assertion",
            "checks": ok_checks(coding::SESSION),
        }))
    });

    // Turn 2 (SESSION retry): still refused -> falls back to staged RED.
    agent.push(|turn| {
        assert_eq!(turn.stage, coding::SESSION);
        Ok(json!({
            "status": "succeeded",
            "fail_reason": "assertion",
            "checks": ok_checks(coding::SESSION),
        }))
    });

    // Turn 3 (fallback RED): verify production code is back to base_oid and test file is kept!
    let expected_base = base_oid.clone();
    agent.push(move |turn| {
        assert_eq!(turn.stage, coding::RED);
        let root = turn.cwd.as_ref().unwrap();
        assert_eq!(
            git_run(root, &["rev-parse", "HEAD"]),
            expected_base,
            "SESSION -> RED fallback must unwind HEAD back to base_oid"
        );
        assert_eq!(
            std::fs::read_to_string(root.join("src/greet.rs"))
                .unwrap()
                .replace("\r\n", "\n"),
            "// base placeholder\n",
            "modified production file must be restored to base_oid before RED runs"
        );
        assert!(
            !root.join("src/helper.rs").exists(),
            "newly added production file must be removed before RED runs"
        );
        assert_eq!(
            std::fs::read_to_string(root.join("tests/greet_test.rs"))
                .unwrap()
                .replace("\r\n", "\n"),
            RED_TEST,
            "session test file must be preserved for staged RED"
        );
        // The session's document names no files: Tamma says which of them are still here.
        let left = turn
            .prompt
            .split("The files the earlier stage `tdd` left changed")
            .nth(1)
            .expect("the kept files are named");
        assert!(left.contains("tests/greet_test.rs"), "{left}");
        Ok(json!({
            "status": "succeeded",
            "fail_reason": "assertion",
            "document": "Red tests fail cleanly against base.",
            "checks": ok_checks(coding::RED),
        }))
    });

    // Turn 4 (GREEN): writes implementation cleanly.
    agent.push(|turn| {
        assert_eq!(turn.stage, coding::GREEN);
        let root = turn.cwd.as_ref().unwrap();
        std::fs::write(
            root.join("src/greet.rs"),
            "pub fn greet() -> &'static str { \"hi\" }\n",
        )
        .unwrap();
        Ok(json!({
            "status": "succeeded",
            "checks": ok_checks(coding::GREEN),
        }))
    });

    // Turn 5 (REFACTOR), Turn 6 (VERIFY).
    for stage in [coding::REFACTOR, coding::VERIFY] {
        agent.push(move |turn| {
            assert_eq!(turn.stage, stage);
            Ok(json!({
                "status": "succeeded",
                "checks": ok_checks(stage),
            }))
        });
    }
    // Turn 7 (SELF_REVIEW): approves -> COMPLETE.
    agent.push(|turn| {
        assert_eq!(turn.stage, coding::SELF_REVIEW);
        Ok(json!({
            "status": "succeeded",
            "review_approved": true,
            "document": "All checks passed.",
            "checks": ok_checks(coding::SELF_REVIEW),
        }))
    });

    let id = start_session(&wf, &repo, &base_oid, None);
    let status = wf.devrun_drive(&id).unwrap();
    assert_eq!(status, "completed");

    let stages: Vec<String> = agent.turns().into_iter().map(|t| t.stage).collect();
    assert_eq!(
        stages,
        vec![
            coding::SESSION,
            coding::SESSION,
            coding::RED,
            coding::GREEN,
            coding::REFACTOR,
            coding::VERIFY,
            coding::SELF_REVIEW,
        ],
        "staged RED must succeed on its very first attempt once production code is dropped"
    );
}

/// Red's tests, loosened by the session without a reason.
const RED_TEST_EDITED: &str = "#[test]\nfn greets() { assert!(!greet().is_empty()); }\n#[test]\nfn greets_twice() { assert_eq!(greet(), greet()); }\n";

/// A session turn that implements greet() and edits the red tests without a reason (the first
/// turn also writes and commits red's tests, as commit A), writing `also` too.
fn session_that_edits(
    agent: &ActionAgent,
    first: bool,
    also: Option<(&'static str, &'static str)>,
) {
    agent.push(move |turn| {
        let root = turn.cwd.as_ref().unwrap();
        if first {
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
        }
        std::fs::write(root.join("tests/greet_test.rs"), RED_TEST_EDITED).unwrap();
        if let Some((path, content)) = also {
            std::fs::write(root.join(path), content).unwrap();
        }
        Ok(json!({"status": "succeeded", "fail_reason": "assertion", "checks": ok_checks(coding::SESSION)}))
    });
}

/// One session, the v0.1.66 case: every turn passes but edits the red tests without a reason.
/// The edit is decided, never debugged; approved, the run is held to the edited tests, and a
/// later turn that changes them is restored to them, not to red's.
#[test]
fn a_session_that_edits_the_red_tests_is_decided_and_held_to_an_approved_edit() {
    let (h, repo, agent, runner, wf, base_oid) = setup(false);
    session_that_edits(&agent, true, None);
    session_that_edits(&agent, false, None);
    session_that_edits(&agent, false, None);
    let id = start_session(&wf, &repo, &base_oid, None);
    wf.devrun_drive(&id).unwrap();
    let run = wf.devruns_get(json!({"run_id": id})).unwrap();
    assert_eq!(
        run["wait"]["reason_code"],
        coding::RED_TESTS_EDITED,
        "{run}"
    );
    let ids: Vec<&str> = run["wait"]["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["restore_red_tests", "approve_red_edit", "abort"]);
    // The decider sees what the session changed in the tests.
    let question = run["wait"]["question"].as_str().unwrap();
    assert!(
        question.contains("`tests/greet_test.rs`")
            && question.contains("assert!(!greet().is_empty());"),
        "{question}"
    );
    assert!(
        !wf.devruns_list(json!({"open_only": false})).unwrap()["runs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["kind"] == "debug")
    );

    // Approved: the review of the test change accepts it. Tamma's verify then fails once, and
    // the session that follows puts red's original back without a reason; Tamma restores the
    // approved tests before the next turn.
    agent.push(|turn| {
        assert_eq!(turn.stage, coding::RED_REVIEW);
        assert!(
            turn.prompt.contains("AC-2 asks only for a non-empty greeting."),
            "{}",
            turn.prompt
        );
        Ok(json!({"status": "succeeded", "review_approved": true, "document": "Coverage kept.", "checks": ok_checks(coding::RED_REVIEW)}))
    });
    runner.push_test_override(CommandOutcome {
        exit_code: Some(1),
        timed_out: false,
        output_tail: "failures:\n    greet_test::greets\n\ntest result: FAILED. 5 passed; 1 failed; 0 ignored".into(),
        full_output: None,
        report: None,
    });
    agent.push(|turn| {
        let root = turn.cwd.as_ref().unwrap();
        std::fs::write(root.join("tests/greet_test.rs"), RED_TEST).unwrap();
        Ok(json!({"status": "succeeded", "fail_reason": "assertion", "checks": ok_checks(coding::SESSION)}))
    });
    agent.push(|turn| {
        assert!(
            turn.prompt.contains(coding::RED_TESTS_RESTORED),
            "{}",
            turn.prompt
        );
        Ok(json!({"status": "succeeded", "fail_reason": "assertion", "checks": ok_checks(coding::SESSION)}))
    });
    wf.devruns_respond(
        json!({"run_id": id, "wait_id": run["wait"]["wait_id"], "choice": "approve_red_edit",
            "note": "AC-2 asks only for a non-empty greeting."}),
        "local:test",
    )
    .unwrap();
    wf.devrun_drive(&id).unwrap();
    let run = wf.devruns_get(json!({"run_id": id})).unwrap();
    assert_eq!(run["status"], "completed", "{run}");
    assert_eq!(
        std::fs::read_to_string(repo.join("tests/greet_test.rs")).unwrap(),
        RED_TEST_EDITED
    );
    assert_eq!(agent.turns().len(), 6);
    assert_eq!(
        h.events_of("RED.EDIT.RESOLVED")[0]["decision"],
        "approve_red_edit"
    );
}

/// One session that also loosens a test the repository already tracks, citing nothing: Tamma's
/// own guard refuses it, so the decision offers no approval.
#[test]
fn a_session_edit_tamma_s_guard_refused_cannot_be_approved() {
    let (_h, repo, agent, _runner, wf, _) = setup(false);
    std::fs::create_dir_all(repo.join("tests")).unwrap();
    std::fs::write(
        repo.join("tests/old_test.rs"),
        "#[test]\nfn old() { assert_eq!(1, 1); }\n",
    )
    .unwrap();
    git_commit(&repo, "an old test");
    let base_oid = git_run(&repo, &["rev-parse", "HEAD"]);
    // Every turn also empties the old test.
    for first in [true, false, false] {
        session_that_edits(
            &agent,
            first,
            Some(("tests/old_test.rs", "#[test]\nfn old() {}\n")),
        );
    }
    let id = start_session(&wf, &repo, &base_oid, None);
    wf.devrun_drive(&id).unwrap();
    let run = wf.devruns_get(json!({"run_id": id})).unwrap();
    assert_eq!(
        run["wait"]["reason_code"],
        coding::RED_TESTS_EDITED,
        "{run}"
    );
    let ids: Vec<&str> = run["wait"]["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["restore_red_tests", "abort"], "{run}");
}

/// #1158 re-check: `git status` fails at the one-session run's record (after the baseline test
/// run). The session stops before its model with nothing saved; "Try again" records afresh, and
/// the session's loosened existing test is still refused.
#[test]
fn a_failed_status_at_the_session_s_record_stops_before_the_session_and_try_again_goes_on() {
    let (_h, repo, agent, runner, wf, _) = setup(false);
    std::fs::create_dir_all(repo.join("tests")).unwrap();
    std::fs::write(
        repo.join("tests/old_test.rs"),
        "#[test]\nfn old() { assert_eq!(1, 1); }\n",
    )
    .unwrap();
    git_commit(&repo, "an old test");
    let base_oid = git_run(&repo, &["rev-parse", "HEAD"]);
    for first in [true, false, false] {
        session_that_edits(
            &agent,
            first,
            Some(("tests/old_test.rs", "#[test]\nfn old() {}\n")),
        );
    }
    let id = start_session(&wf, &repo, &base_oid, None);
    runner.break_index_on_next_run();
    wf.devrun_drive(&id).unwrap();
    let run = wf.devruns_get(json!({"run_id": id})).unwrap();
    assert_eq!(
        run["wait"]["reason_code"], "base_verification_unavailable",
        "{run}"
    );
    let question = run["wait"]["question"].as_str().unwrap();
    assert!(
        question.contains("could not read the state of the working folder")
            && question.contains("The step has not started"),
        "{question}"
    );
    assert!(agent.turns().is_empty(), "the session ran without a record");

    runner.fix_index();
    wf.devruns_respond(
        json!({"run_id": id, "wait_id": run["wait"]["wait_id"], "choice": coding::CHOICE_RETRY}),
        "local:test",
    )
    .unwrap();
    wf.devrun_drive(&id).unwrap();
    let run = wf.devruns_get(json!({"run_id": id})).unwrap();
    assert_eq!(
        run["wait"]["reason_code"],
        coding::RED_TESTS_EDITED,
        "{run}"
    );
    let ids: Vec<&str> = run["wait"]["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["restore_red_tests", "abort"], "{run}");
}

/// A session turn that writes and commits red's tests (commit A), then greet() (commit B),
/// then makes `edit` to a tracked file with `reason`.
fn session_with(
    agent: &ActionAgent,
    edit: Option<(&'static str, &'static str)>,
    reason: Option<&'static str>,
) {
    agent.push(move |turn| {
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
        if let Some((path, content)) = edit {
            std::fs::write(root.join(path), content).unwrap();
        }
        let mut reply = json!({"status": "succeeded", "fail_reason": "assertion", "checks": ok_checks(coding::SESSION)});
        if let Some(reason) = reason {
            reply["red_change_reason"] = json!(reason);
        }
        Ok(reply)
    });
}

/// The session run stopped by the shutdown inside a test run the gate turned away: `active`,
/// no test run after the one the gate closed on, and nothing measured or noted.
fn left_for_the_restart(
    wf: &Workflows,
    runner: &InspectRunner,
    id: &str,
    machine: &ClosingMachine,
    ran: usize,
) {
    assert_eq!(wf.devrun_drive(id).unwrap(), "active");
    machine.disarm();
    assert_eq!(machine.reads(), ran + 1, "the gate read for one more step");
    assert_eq!(runner.runs().len(), ran, "a test run went on");
    let run = wf.devruns_get(json!({"run_id": id})).unwrap();
    assert_eq!(run["status"], "active", "{run}");
    assert!(!run.to_string().contains("could not measure"), "{run}");
    assert!(!run.to_string().contains("shutting"), "{run}");
}

/// #966 review: red's run on commit A that the gate turned away at shutdown is not a red that
/// could not be measured: nothing is recorded, and red is measured after the restart.
#[test]
fn a_red_run_the_gate_turned_away_at_shutdown_is_not_recorded() {
    let (h, repo, agent, runner, wf, base_oid) = setup(false);
    session_with(&agent, None, None);
    // The run before the session, then red's on commit A: the gate closes on the second.
    let machine = ClosingMachine::install(&wf, 2);
    let id = start_session(&wf, &repo, &base_oid, None);
    left_for_the_restart(&wf, &runner, &id, &machine, 1);
    assert!(h.events_of("DEVRUN.TESTS.MEASURED").is_empty());
}

const OLD_ICS_TEST: &str = "#[test]\nfn ics_title() { assert_eq!(ics(), \"a;b\"); }\n";
const UPDATED_ICS_TEST: &str = "#[test]\nfn ics_title() { assert_eq!(ics(), \"a\\\\;b\"); }\n";

/// #966 review: the session's base verification the gate turned away at shutdown is not one
/// that could not run: the updated tracked test is kept, and the check runs after the restart.
#[test]
fn a_session_base_verification_the_gate_turned_away_at_shutdown_keeps_the_change() {
    let (_h, repo, agent, runner, wf, _) = setup(false);
    std::fs::create_dir_all(repo.join("tests")).unwrap();
    std::fs::write(repo.join("tests/ics_test.rs"), OLD_ICS_TEST).unwrap();
    git_commit(&repo, "an existing ics test");
    let base_oid = git_run(&repo, &["rev-parse", "HEAD"]);
    session_with(
        &agent,
        Some(("tests/ics_test.rs", UPDATED_ICS_TEST)),
        Some("Requirement AC-5 explicitly requires escaping semicolons with \\; in ICS summaries, superseding tests/ics_test.rs."),
    );
    // Before the session, red on commit A, green at HEAD, then the base verification: the
    // gate closes on the fourth.
    let machine = ClosingMachine::install(&wf, 4);
    let id = start_session_for(
        &wf,
        &repo,
        &base_oid,
        None,
        "AC-5: Escape semicolons with \\; in ICS summaries. Add greet() returning hi.",
    );
    left_for_the_restart(&wf, &runner, &id, &machine, 3);
    assert_eq!(
        std::fs::read_to_string(repo.join("tests/ics_test.rs")).unwrap(),
        UPDATED_ICS_TEST,
        "the updated test was put back to base"
    );
}
