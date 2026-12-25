//! #525: an account that stops partway through a task hands it to the next account, on the
//! same provider or another one, whatever the attempt had done: nothing yet, only reads, or
//! edits in the worktree. The next account finishes the task, told what was done (branch,
//! changed files, tool calls). An attempt that reached outside the worktree (pushed, posted,
//! published) is never handed over: a person reconciles it. Run on the real `ProviderHub`
//! with scripted accounts, hermetic.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use tamma_providers::clock::ManualClock;
use tamma_providers::driver::{
    CollectingSink, ErrorKind, ProviderError, ReasonCode, TurnEvent, TurnExecutionContext,
};
use tamma_providers::drivers::ScriptedFactory;
use tamma_providers::hub::TurnSpec;
use tamma_providers::usage::WindowKind;
use tamma_providers::{AmbientEnv, EventSink, HubConfig, ProviderEvent, ProviderHub};

const T0: i64 = 1_800_000_000_000;
const HOUR: i64 = 3_600_000;

struct Rig {
    _dir: tempfile::TempDir,
    factory: Arc<ScriptedFactory>,
    hub: Arc<ProviderHub>,
    events: Arc<Mutex<Vec<ProviderEvent>>>,
}

fn spec<T: serde::de::DeserializeOwned>(v: Value) -> T {
    serde_json::from_value(v).unwrap()
}

fn account(id: &str, driver: &str) -> Value {
    match driver {
        "claude" => json!({
            "instance_id": id, "driver": "claude", "account": format!("{id}@example.com"),
            "account_home": "isolated", "display_name": "Tool", "models": ["m"],
        }),
        other => json!({"instance_id": id, "driver": other, "models": ["m"]}),
    }
}

impl Rig {
    /// Account `a` (Claude) then `b` on `b_driver`, ranked for coders and reviewers.
    fn new(b_driver: &str) -> Rig {
        tamma_providers::limits::set_local_offset_secs(0);
        let dir = tempfile::tempdir().unwrap();
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink: EventSink = {
            let events = events.clone();
            Arc::new(move |e| events.lock().unwrap().push(e))
        };
        let factory = ScriptedFactory::new();
        let hub = Arc::new(
            ProviderHub::open(
                HubConfig {
                    secrets: None,
                    providers_dir: dir.path().join("providers"),
                    factory: factory.clone(),
                    clock: Arc::new(ManualClock::new(T0)),
                    ambient: AmbientEnv::Fixed(vec![("PATH".into(), "/usr/bin:/bin".into())]),
                    default_mcp_servers: Vec::new(),
                    env_secrets: Arc::new(tamma_providers::env_secrets::NoKeychain),
                    sign_in_keychain: Arc::new(tamma_providers::sign_ins::NoKeychainItems),
                },
                sink,
                tamma_core::agent_pids::AgentPidRegistry::new(),
            )
            .unwrap(),
        );
        hub.register(spec(account("a", "claude"))).unwrap();
        hub.register(spec(account("b", b_driver))).unwrap();
        let entries =
            json!([{"instance_id": "a", "model": "m"}, {"instance_id": "b", "model": "m"}]);
        for role in ["coder", "reviewer"] {
            hub.set_chain(spec(json!({"chain": {
                "id": role, "scope": {"role": role}, "entries": entries,
            }})))
            .unwrap();
        }
        Rig {
            _dir: dir,
            factory,
            hub,
            events,
        }
    }

    fn turns(&self, id: &str) -> u32 {
        self.factory.account(id).counters().turns
    }

    /// The last request `id` got, and its prompt as the agent reads it.
    fn last_prompt(&self, id: &str) -> (String, Option<String>) {
        let requests = self.factory.account(id).requests();
        let last = requests.last().expect("a request");
        (
            last.input.clone(),
            last.handoff.as_ref().map(|h| h.framed_prompt(&last.input)),
        )
    }

    fn of(&self, ty: &str) -> Vec<Value> {
        self.events
            .lock()
            .unwrap()
            .iter()
            .filter(|e| e.event_type == ty)
            .map(|e| e.payload.clone())
            .collect()
    }
}

/// A Git checkout on branch `step-2` with one committed file.
fn checkout() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = PathBuf::from(tamma_core::paths::simplified(
        &dir.path().canonicalize().unwrap(),
    ));
    let git = |args: &[&str]| {
        let ok = std::process::Command::new("git")
            .current_dir(&root)
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .status()
            .unwrap()
            .success();
        assert!(ok, "git {args:?}");
    };
    git(&["init", "-q", "-b", "step-2"]);
    std::fs::write(root.join("lib.rs"), "fn a() {}\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "base"]);
    (dir, root)
}

fn coder_turn(wf: &str, root: &Path, input: &str) -> TurnSpec {
    let mut s: TurnSpec = spec(json!({
        "workflow_id": wf, "project_id": "project", "role": "coder", "input": input,
    }));
    s.cwd = Some(root.to_owned());
    s
}

/// One tool call `a` makes before it stops; `None` output: the call never finished.
type Call = (&'static str, Value, Option<String>);

/// How far `a` got before it stopped.
#[derive(Clone, Copy, Debug)]
enum Progress {
    /// No tool ran.
    Nothing,
    /// Only read files.
    Reads,
    /// Edited one file, created another and ran the tests.
    Edits,
}

fn calls(progress: Progress, root: &Path) -> Vec<Call> {
    match progress {
        Progress::Nothing => Vec::new(),
        Progress::Reads => vec![
            (
                "Read",
                json!({"file_path": root.join("lib.rs")}),
                Some("fn a() {}".into()),
            ),
            ("Grep", json!({"pattern": "fn a"}), Some("lib.rs:1".into())),
        ],
        Progress::Edits => vec![
            (
                "Edit",
                json!({"file_path": root.join("lib.rs")}),
                Some(String::new()),
            ),
            (
                "Bash",
                json!({"command": "cargo test"}),
                Some("test result: ok. 3 passed".into()),
            ),
        ],
    }
}

/// Makes `a`'s next turn stream `calls` (and, for edits, change the worktree), then fail
/// with `error`.
fn a_stops_after(
    rig: &Rig,
    exec: &TurnExecutionContext,
    root: &Path,
    calls: Vec<Call>,
    error: ProviderError,
) {
    let sink = exec.sink.clone();
    let root = root.to_owned();
    rig.factory.account("a").during_next_turn(move || {
        for (i, (name, input, output)) in calls.into_iter().enumerate() {
            if name == "Edit" {
                std::fs::write(root.join("lib.rs"), "fn a() { b() }\n").unwrap();
                std::fs::write(root.join("b.rs"), "fn b() {}\n").unwrap();
            }
            let call_id = format!("call-{i}");
            sink.on_event(TurnEvent::ToolCallStarted {
                call_id: call_id.clone(),
                name: name.into(),
                input,
                tool_set: None,
            });
            if let Some(output) = output {
                sink.on_event(TurnEvent::ToolCallCompleted {
                    call_id,
                    output,
                    is_error: false,
                    exit_code: Some(0),
                });
            }
        }
    });
    rig.factory.account("a").fail_next_turn(error);
}

fn out_of_usage() -> ProviderError {
    ProviderError::quota("weekly", WindowKind::Weekly, Some(T0 + 5 * HOUR))
}

/// Claude Code's own message for a model the account cannot use, classified as the CLI
/// drivers classify it.
fn model_gone_cli() -> ProviderError {
    let e = tamma_providers::drivers::harness::classify_text(
        "There's an issue with the selected model (m). It may not exist or you may not have access to it.",
    );
    assert_eq!(e.kind, ErrorKind::ModelUnavailable, "{e:?}");
    e
}

/// Tamma stopped the turn: its tool ran a call without asking.
fn did_not_ask() -> ProviderError {
    ProviderError::refused(
        ReasonCode::ClaudeCodeDidNotAsk,
        "used a tool without asking",
    )
}

/// An HTTP 404 naming the requested model, as the HTTP drivers normalize it.
fn model_gone_404() -> ProviderError {
    ProviderError::new(
        ErrorKind::ModelUnavailable,
        "HTTP 404: The model `m` does not exist or you do not have access to it.",
    )
}

/// The account that continues is told the work was started, and what it found.
fn assert_continues(prompt: &str, progress: Progress, why: &str) {
    for told in [
        "This same request was already started by a (m)",
        why,
        "Continue the task from where it stopped, in the same working folder",
        "Do not start over",
        "Branch: step-2",
        "Never replay a prior tool-using turn",
    ] {
        assert!(prompt.contains(told), "missing {told:?} in:\n{prompt}");
    }
    let expected: &[&str] = match progress {
        Progress::Nothing => &[],
        Progress::Reads => &[
            "Files changed since the request started: none found.",
            "- Read ",
            "- Grep fn a → lib.rs:1",
        ],
        Progress::Edits => &[
            "M lib.rs",
            "?? b.rs",
            "- Edit ",
            "- Bash cargo test → test result: ok. 3 passed",
        ],
    };
    for told in expected {
        assert!(prompt.contains(told), "missing {told:?} in:\n{prompt}");
    }
}

/// A named way for `a` to stop, and what the next account is told about it.
type ErrorCase = (&'static str, fn() -> ProviderError, &'static str);

/// The whole matrix: same provider and another provider; before any tool, after reads only,
/// after edits; out of usage, a model the CLI says is gone, an HTTP 404 for the model, and a
/// turn Tamma stopped because its tool did not ask.
#[test]
fn every_stop_hands_the_task_to_the_next_account_which_finishes_it() {
    let errors: [ErrorCase; 4] = [
        ("quota", out_of_usage, "the account ran out of usage"),
        (
            "model-cli",
            model_gone_cli,
            "the account could not use its model",
        ),
        (
            "model-404",
            model_gone_404,
            "the account could not use its model",
        ),
        (
            "did-not-ask",
            did_not_ask,
            "Tamma stopped it, because its tool did not ask before a call",
        ),
    ];
    for b_driver in ["claude", "codex"] {
        for progress in [Progress::Nothing, Progress::Reads, Progress::Edits] {
            for (error_name, error, why) in errors {
                let case = format!("{b_driver}/{progress:?}/{error_name}");
                let rig = Rig::new(b_driver);
                let (_dir, root) = checkout();
                let exec = TurnExecutionContext::new(Arc::new(CollectingSink::new()));
                a_stops_after(&rig, &exec, &root, calls(progress, &root), error());

                let r = rig
                    .hub
                    .run_turn_streaming(coder_turn("wf", &root, "Implement step 2."), &exec)
                    .unwrap();

                assert_eq!(r["status"], "completed", "{case}: {r}");
                assert_eq!(r["selected"]["instance_id"], "b", "{case}: {r}");
                assert_eq!(r["reconcile_required"], Value::Null, "{case}: {r}");
                assert!(
                    r["output"].as_str().unwrap().starts_with("[b:m] done:"),
                    "{case}: {r}"
                );
                assert_eq!((rig.turns("a"), rig.turns("b")), (1, 1), "{case}");
                let (input, prompt) = rig.last_prompt("b");
                assert!(input.ends_with("Implement step 2."), "{case}: {input}");
                match progress {
                    // Nothing was done: the next account simply takes the request.
                    Progress::Nothing => assert!(
                        prompt
                            .as_deref()
                            .is_none_or(|p| !p.contains("already started")),
                        "{case}: {prompt:?}"
                    ),
                    _ => assert_continues(&prompt.unwrap(), progress, why),
                }
                if matches!(progress, Progress::Edits) {
                    // The edits stay where `a` left them, for `b` to continue from.
                    assert_eq!(
                        std::fs::read_to_string(root.join("lib.rs")).unwrap(),
                        "fn a() { b() }\n",
                        "{case}"
                    );
                    let prepared = rig.of("CONTEXT_HANDOFF.PREPARE.SUCCEEDED");
                    let continues = &prepared.last().unwrap()["continues"];
                    assert_eq!(continues["fromInstanceId"], "a", "{case}: {continues}");
                    assert_eq!(continues["branch"], "step-2", "{case}: {continues}");
                    assert_eq!(continues["filesChanged"], 2, "{case}: {continues}");
                }
            }
        }
    }
}

/// A read-only review that read files moves to a reviewer on another provider, which starts
/// the review fresh.
#[test]
fn a_read_only_review_moves_to_another_provider_after_reading_files() {
    for error in [out_of_usage(), model_gone_404()] {
        let rig = Rig::new("codex");
        let (_dir, root) = checkout();
        let exec = TurnExecutionContext::new(Arc::new(CollectingSink::new()));
        a_stops_after(&rig, &exec, &root, calls(Progress::Reads, &root), error);
        let mut review: TurnSpec = spec(json!({
            "workflow_id": "wf-review", "project_id": "project", "role": "reviewer",
            "input": "Review the diff.",
        }));
        review.cwd = Some(root.clone());
        let r = rig.hub.run_turn_streaming(review, &exec).unwrap();
        assert_eq!(r["status"], "completed", "{r}");
        assert_eq!(r["selected"]["instance_id"], "b", "{r}");
        let requests = rig.factory.account("b").requests();
        assert!(requests[0].handoff.is_none());
    }
}

/// Calls that reach outside the worktree: once one ran (or may have run), the attempt is
/// never handed to another account, which could do it again. A person reconciles it.
#[test]
fn an_attempt_that_reached_outside_the_worktree_is_never_handed_over() {
    let outside: [(&str, Option<&str>); 6] = [
        ("git push origin step-2", Some("To github.com:o/r.git")),
        ("git add -A && git commit -qm wip && git push", Some("")),
        ("gh pr create --fill", Some("https://github.com/o/r/pull/9")),
        (
            "curl -X POST https://api.example.com/v1/items -d '{}'",
            Some("{}"),
        ),
        ("npm publish", Some("+ pkg@1.0.0")),
        // A push that never finished may have landed.
        ("git push", None),
    ];
    for (command, output) in outside {
        for error in [out_of_usage(), model_gone_cli(), did_not_ask()] {
            let rig = Rig::new("codex");
            let (_dir, root) = checkout();
            let exec = TurnExecutionContext::new(Arc::new(CollectingSink::new()));
            let mut steps = calls(Progress::Edits, &root);
            steps.push((
                "Bash",
                json!({"command": command}),
                output.map(str::to_owned),
            ));
            a_stops_after(&rig, &exec, &root, steps, error);
            let r = rig
                .hub
                .run_turn_streaming(coder_turn("wf-out", &root, "Ship step 2."), &exec)
                .unwrap();
            assert_eq!(r["status"], "failed", "{command}: {r}");
            assert_eq!(r["reconcile_required"], true, "{command}: {r}");
            assert_eq!(r["reached_outside"], true, "{command}: {r}");
            assert_eq!(rig.turns("b"), 0, "{command}");
        }
    }
}

/// Commands that only read from outside (fetch, view, a plain GET) still hand over.
#[test]
fn reading_from_outside_still_hands_over() {
    for command in [
        "git fetch origin",
        "git pull --ff-only",
        "gh pr view 9 --json state",
        "gh api repos/o/r/pulls",
        "curl -sS https://example.com/health",
        "git log --oneline -3 | head",
    ] {
        let rig = Rig::new("claude");
        let (_dir, root) = checkout();
        let exec = TurnExecutionContext::new(Arc::new(CollectingSink::new()));
        a_stops_after(
            &rig,
            &exec,
            &root,
            vec![("Bash", json!({"command": command}), Some("ok".into()))],
            out_of_usage(),
        );
        let r = rig
            .hub
            .run_turn_streaming(coder_turn("wf-read", &root, "Check step 2."), &exec)
            .unwrap();
        assert_eq!(r["status"], "completed", "{command}: {r}");
        assert_eq!(r["selected"]["instance_id"], "b", "{command}: {r}");
    }
}

/// A Tamma AI step keeps its brief and output off disk (`ephemeral`). It still hands over
/// mid-work, in memory: the next account is told what was done, and nothing of it is kept.
#[test]
fn a_tamma_ai_step_hands_over_mid_work_without_keeping_anything() {
    let rig = Rig::new("codex");
    let (_dir, root) = checkout();
    let exec = TurnExecutionContext::new(Arc::new(CollectingSink::new()));
    a_stops_after(
        &rig,
        &exec,
        &root,
        calls(Progress::Edits, &root),
        out_of_usage(),
    );
    let mut step = coder_turn("brain-run-1", &root, "Secret brief: implement step 2.");
    step.ephemeral = true;
    let r = rig.hub.run_turn_streaming(step, &exec).unwrap();
    assert_eq!(r["status"], "completed", "{r}");
    assert_eq!(r["selected"]["instance_id"], "b", "{r}");
    let (_, prompt) = rig.last_prompt("b");
    assert_continues(
        &prompt.unwrap(),
        Progress::Edits,
        "the account ran out of usage",
    );
    let lineage = serde_json::to_string(&rig.hub.lineage("brain-run-1").unwrap()).unwrap();
    for kept in ["Secret brief", "cargo test", "lib.rs", "b.rs", "step-2"] {
        assert!(!lineage.contains(kept), "{kept:?} kept in {lineage}");
    }
}

/// Builds the error an account stops with.
type MakeError = fn() -> ProviderError;

/// Every file the hub keeps on disk, as text.
fn on_disk(rig: &Rig) -> String {
    fn walk(dir: &Path, out: &mut String) {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, out);
            } else if let Ok(bytes) = std::fs::read(&path) {
                let text = String::from_utf8_lossy(&bytes);
                out.push_str(&text);
            }
        }
    }
    let mut out = String::new();
    walk(rig._dir.path(), &mut out);
    out
}

/// A Tamma AI step's details never reach disk or an event, even when the account that took
/// it over fails too (its handoff is then kept as unconsumed), whatever it failed with.
#[test]
fn a_tamma_ai_step_keeps_nothing_when_the_next_account_fails_too() {
    let step_details = [
        "Secret brief",
        "cargo test",
        "lib.rs",
        "b.rs",
        "step-2",
        "3 passed",
    ];
    let b_failures: [(&str, MakeError); 4] = [
        ("quota", out_of_usage),
        ("model", model_gone_cli),
        ("unknown", || ProviderError::new(ErrorKind::Unknown, "boom")),
        ("uncertain", || {
            ProviderError::new(ErrorKind::Unavailable, "session ended").uncertain()
        }),
    ];
    for (case, b_error) in b_failures {
        let rig = Rig::new("codex");
        let (_dir, root) = checkout();
        let exec = TurnExecutionContext::new(Arc::new(CollectingSink::new()));
        a_stops_after(
            &rig,
            &exec,
            &root,
            calls(Progress::Edits, &root),
            out_of_usage(),
        );
        rig.factory.account("b").fail_next_turn(b_error());
        let mut step = coder_turn("brain-run-3", &root, "Secret brief: implement step 2.");
        step.ephemeral = true;
        // As Tamma AI labels its steps: the hub would otherwise name the turn by its brief.
        step.task = Some("tamma-ai coder step 1".into());
        let r = rig.hub.run_turn_streaming(step, &exec).unwrap();
        assert_ne!(r["status"], "completed", "{case}: {r}");
        // `b` was told what `a` did…
        let (_, prompt) = rig.last_prompt("b");
        assert!(prompt.unwrap().contains("M lib.rs"), "{case}");
        // …and none of it was kept or shown.
        let lineage = rig.hub.lineage("brain-run-3").unwrap();
        assert!(lineage.runs.is_empty(), "{case}: {lineage:?}");
        for h in &lineage.handoffs {
            assert!(h.summary.is_empty(), "{case}: {h:?}");
            assert!(h.supplied_context.is_none(), "{case}: {h:?}");
            assert!(h.covered_runs.is_empty(), "{case}: {h:?}");
        }
        let disk = on_disk(&rig);
        let events = serde_json::to_string(
            &rig.events
                .lock()
                .unwrap()
                .iter()
                .map(|e| e.payload.clone())
                .collect::<Vec<_>>(),
        )
        .unwrap();
        for (i, detail) in step_details.iter().enumerate() {
            assert!(!disk.contains(detail), "{case}: step detail #{i} on disk");
            assert!(
                !events.contains(detail),
                "{case}: step detail #{i} in an event"
            );
        }
        for prepared in rig.of("CONTEXT_HANDOFF.PREPARE.SUCCEEDED") {
            assert_eq!(prepared["continues"], Value::Null, "{case}: {prepared}");
            assert_eq!(prepared["coveredRuns"], json!([]), "{case}: {prepared}");
            assert_eq!(prepared["throughOrdinal"], 0, "{case}: {prepared}");
        }
    }
}

/// A mutating MCP tool reaches outside the worktree: the attempt stops for a person. A
/// read-only one does not: the task moves on.
#[test]
fn an_mcp_tool_that_changes_something_stops_and_one_that_reads_moves_on() {
    for (tool, hands_over) in [
        ("mcp__github__create_pull_request", false),
        ("mcp__tamma__tamma_thread_send", false),
        ("mcp__linear__save_issue", false),
        ("RemoteTrigger", false),
        ("mcp__github__get_pull_request", true),
        ("mcp__tamma__tamma_issue_read", true),
    ] {
        let rig = Rig::new("codex");
        let (_dir, root) = checkout();
        let exec = TurnExecutionContext::new(Arc::new(CollectingSink::new()));
        let sink = exec.sink.clone();
        let name = tool.to_owned();
        rig.factory.account("a").during_next_turn(move || {
            sink.on_event(TurnEvent::ToolCallStarted {
                call_id: "1".into(),
                name,
                input: json!({"owner": "o", "repo": "r"}),
                tool_set: Some(tamma_providers::tool_actions::ToolSet::Claude),
            });
            sink.on_event(TurnEvent::ToolCallCompleted {
                call_id: "1".into(),
                output: "ok".into(),
                is_error: false,
                exit_code: None,
            });
        });
        rig.factory.account("a").fail_next_turn(out_of_usage());
        let r = rig
            .hub
            .run_turn_streaming(coder_turn("wf-mcp", &root, "Ship it."), &exec)
            .unwrap();
        if hands_over {
            assert_eq!(r["status"], "completed", "{tool}: {r}");
            assert_eq!(r["selected"]["instance_id"], "b", "{tool}: {r}");
        } else {
            assert_eq!(r["status"], "failed", "{tool}: {r}");
            assert_eq!(r["reached_outside"], true, "{tool}: {r}");
            assert_eq!(r["reconcile_required"], true, "{tool}: {r}");
            assert_eq!(rig.turns("b"), 0, "{tool}");
        }
    }
}

/// An earlier Tamma AI step keeps nothing, so a later step on another account is handed no
/// empty digest.
#[test]
fn a_tamma_ai_step_after_a_failover_gets_no_empty_summary() {
    let rig = Rig::new("codex");
    let step = |input: &str| {
        let mut s: TurnSpec = spec(json!({
            "workflow_id": "brain-run-2", "project_id": "project", "role": "coder",
            "input": input,
        }));
        s.ephemeral = true;
        s
    };
    assert_eq!(
        rig.hub.run_turn(step("Plan.")).unwrap()["selected"]["instance_id"],
        "a"
    );
    rig.factory.account("a").fail_next_turn(out_of_usage());
    let r = rig.hub.run_turn(step("Test.")).unwrap();
    assert_eq!(r["selected"]["instance_id"], "b", "{r}");
    let requests = rig.factory.account("b").requests();
    assert!(
        requests[0].handoff.is_none(),
        "{:?}",
        requests[0].handoff.as_ref().map(|h| h.render())
    );
}

/// What carries over from an earlier run keeps the person's words, which come last in a
/// long prompt (the Orchestrator's turn ends with them), not only its opening boilerplate.
#[test]
fn the_carried_summary_keeps_the_persons_words_at_the_end_of_a_long_prompt() {
    let rig = Rig::new("claude");
    let boilerplate =
        "You are Tamma's Orchestrator. Tools: document.register, workflow.start.\n".repeat(80);
    let first = format!("{boilerplate}Person: please rename the widget to gizmo everywhere");
    let turn = |input: &str| -> Value {
        rig.hub
            .run_turn(spec(json!({
                "workflow_id": "wf-chat", "project_id": "project", "role": "coder",
                "input": input,
            })))
            .unwrap()
    };
    assert_eq!(turn(&first)["selected"]["instance_id"], "a");
    rig.factory.account("a").fail_next_turn(out_of_usage());
    assert_eq!(turn("Person: go on")["selected"]["instance_id"], "b");
    let (_, prompt) = rig.last_prompt("b");
    let prompt = prompt.expect("a handoff");
    assert!(
        prompt.contains("rename the widget to gizmo everywhere"),
        "{prompt}"
    );
    assert!(prompt.contains("You are Tamma's Orchestrator"), "{prompt}");
}

/// A switch scheduled with no context hands the next turn no empty handoff block.
#[test]
fn a_scheduled_switch_with_no_context_injects_nothing() {
    let rig = Rig::new("codex");
    rig.hub
        .switch_route(tamma_providers::hub::SwitchRouteSpec {
            workflow_id: "wf-switch".into(),
            project_id: "project".into(),
            role: "coder".into(),
            stage_id: None,
            target_instance_id: Some("b".into()),
            target_model: Some("m".into()),
            next_fallback: false,
            allow_outside_fallback: false,
            authorized_kind: None,
            context: None,
        })
        .unwrap();
    let r = rig
        .hub
        .run_turn(spec(json!({
            "workflow_id": "wf-switch", "project_id": "project", "role": "coder",
            "input": "Work.",
        })))
        .unwrap();
    assert_eq!(r["selected"]["instance_id"], "b", "{r}");
    let requests = rig.factory.account("b").requests();
    assert!(
        requests[0].handoff.is_none(),
        "{:?}",
        requests[0].handoff.as_ref().map(|h| h.render())
    );
}

/// A turn whose tool may have acted outside the project unasked goes to the person, whether it
/// worked or reviewed; and its account gets no more work.
#[test]
fn an_unasked_call_that_may_have_left_the_project_waits_for_the_person() {
    for role in ["developer", "reviewer"] {
        let rig = Rig::new("claude");
        let (_dir, root) = checkout();
        let exec = TurnExecutionContext::new(Arc::new(CollectingSink::new()));
        let steps = calls(Progress::Reads, &root);
        a_stops_after(&rig, &exec, &root, steps, did_not_ask().uncertain());
        let turn = |wf: &str| {
            let mut turn: TurnSpec = spec(json!({
                "workflow_id": wf, "project_id": "project", "role": role, "input": "Go on.",
            }));
            turn.cwd = Some(root.clone());
            turn
        };
        let r = rig.hub.run_turn_streaming(turn("wf"), &exec).unwrap();
        assert_eq!(r["status"], "failed", "{role}: {r}");
        assert_eq!(r["reconcile_required"], true, "{role}: {r}");
        assert_eq!(rig.turns("b"), 0, "{role}");
        let r = rig.hub.run_turn_streaming(turn("wf-2"), &exec).unwrap();
        assert_eq!(r["selected"]["instance_id"], "b", "{role}: {r}");
    }
}
