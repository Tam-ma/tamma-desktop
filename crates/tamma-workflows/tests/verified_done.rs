//! Verified done: a run says it is done only when the workflow itself checked it, in code,
//! and kept the evidence here. A model saying "done" never counts.
//!
//! Each gate has a passing and a failing case; the Tamma chat model in these tests always
//! claims everything asked for is done.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::path::Path;
use std::sync::Arc;

use common::{git, ClosingMachine, Harness, LocalMergeForge};
use serde_json::{json, Value};
use tamma_workflows::ports::{
    Agent, AgentOutput, AgentRequest, ChatModel, ChatReply, ChatRequest, ImplementPhase, PortError,
    ScriptedAgent,
};
use tamma_workflows::{WorkflowEvent, Workflows};

/// Tamma's chat model, claiming every item and plan task is done.
#[derive(Debug)]
struct ClaimsDone;

impl ChatModel for ClaimsDone {
    fn reply(&self, req: &ChatRequest) -> Result<ChatReply, PortError> {
        let Some((_, raw)) = req.prompt.split_once("Evidence:\n") else {
            // An Orchestrator turn: it tries to start the work again.
            return Ok(ChatReply {
                models: Default::default(),
                text: "Starting it again.".into(),
                tool_calls: vec![tamma_workflows::ports::ToolCall {
                    tool: "workflow.start".into(),
                    args: json!({"definition_id": "adl.issue-to-pr", "issue_id": "ISSUE-1"}),
                }],
                provider_instance_id: Some("scripted".into()),
                output_tokens: 1,
            });
        };
        let ev: Value = serde_json::from_str(raw).unwrap();
        let groups: Vec<Value> = ev["sources"]
            .as_array()
            .unwrap()
            .iter()
            .map(|_| json!([{"text": "Everything asked for", "done": true}]))
            .collect();
        let tasks = vec![true; ev["plan_tasks"].as_array().map_or(0, Vec::len)];
        Ok(ChatReply {
            models: Default::default(),
            text: json!({"landing_goal": "local_merge", "sources": groups, "tasks": tasks})
                .to_string(),
            tool_calls: vec![],
            provider_instance_id: Some("tamma-chat".into()),
            output_tokens: 8,
        })
    }
}

fn open(h: &Harness) -> Workflows {
    open_with_agent(h, h.agent.clone())
}

fn open_with_agent(h: &Harness, agent: Arc<dyn Agent>) -> Workflows {
    let mut cfg = h.config();
    cfg.ports.agent = agent;
    cfg.ports.chat = Arc::new(ClaimsDone);
    open_with_config(h, cfg)
}

fn open_with_config(h: &Harness, mut cfg: tamma_workflows::WorkflowsConfig) -> Workflows {
    cfg.ports.forge = Arc::new(LocalMergeForge);
    open_with_ports(h, cfg)
}

fn open_with_ports(h: &Harness, cfg: tamma_workflows::WorkflowsConfig) -> Workflows {
    let events = h.events.clone();
    let wf = common::open_after_tutorial(
        cfg,
        Arc::new(move |e: &WorkflowEvent| {
            events.lock().unwrap().push(e.clone());
            Ok(())
        }),
    )
    .unwrap();
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    wf
}

/// Commits `files` on the base branch before the run starts.
fn seed(repo: &Path, files: &[(&str, &str)]) {
    for (rel, body) in files {
        let path = repo.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }
    git(repo, &["add", "-A"]);
    git(repo, &["commit", "-q", "--no-verify", "-m", "seed"]);
}

fn db(h: &Harness) -> rusqlite::Connection {
    rusqlite::Connection::open(h.base.join("state/workflows/workflows.sqlite")).unwrap()
}

/// An approved requirements document for the work run, as the requirements stage leaves it.
fn seed_requirements(h: &Harness, doc: &str) -> Value {
    let c = db(h);
    c.execute(
        "INSERT INTO requirements_runs (run_id, workflow_id, engine, project_id, thread_id,
            wire_thread_id, origin, status, phase, stage, waiting_for, max_rounds,
            started_at_ms, updated_at_ms)
         VALUES ('req-1', 'adl.requirements', 'local', 'shop', 'orc:shop', 't', 'chat',
            'completed', 'done', 'approve', 'none', 3, 0, 0)",
        [],
    )
    .unwrap();
    c.execute(
        "INSERT INTO requirements_data (run_id, request, document) VALUES ('req-1', 'r', ?1)",
        [doc],
    )
    .unwrap();
    json!({"state": "accepted", "run_id": "req-1", "engine": "local"})
}

struct Start<'a> {
    brief: &'a str,
    test_command: Value,
    lint_command: Option<Value>,
    confirmed: Value,
    requirements: Option<Value>,
}

impl Default for Start<'_> {
    fn default() -> Self {
        Start {
            brief: "Fix pageCount.",
            test_command: json!(["cargo", "test"]),
            lint_command: None,
            confirmed: json!([["cargo", "test"]]),
            requirements: None,
        }
    }
}

fn start(h: &Harness, wf: &Workflows, repo: &Path, s: Start<'_>) -> Value {
    let (test, confirmed) = (s.test_command.clone(), s.confirmed.clone());
    wf.set_project_config(Arc::new(move |_| {
        Ok(json!({"test_command": test, "confirmed_commands": confirmed}))
    }));
    let mut params = json!({
        "definition_id": "adl.issue-to-pr",
        "issue_id": "ISSUE-DONE-1",
        "project_id": "shop",
        "repo_path": repo.to_string_lossy(),
        "brief": s.brief,
        "input": {"original_request": s.brief},
        "test_command": s.test_command,
    });
    if let Some(lint) = s.lint_command {
        params["lint_command"] = lint;
    }
    let Some(requirements) = s.requirements else {
        return wf.workflow_start(params, "local:test").unwrap();
    };
    // The approved requirements reach a run through its requirements stage; here the run
    // waits at its first gate while they are attached, then goes on.
    wf.governance_dial_set(json!({"value": 0}), "local:test")
        .unwrap();
    let started = wf.workflow_start(params, "local:test").unwrap();
    let id = id_of(&started);
    db(h).execute(
        "UPDATE workflows SET params = json_set(params, '$.requirements', json(?2)) WHERE workflow_id = ?1",
        rusqlite::params![id, requirements.to_string()],
    )
    .unwrap();
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    for _ in 0..8 {
        let inbox = wf.task_inbox(json!({"workflow_id": id})).unwrap();
        let Some(task) = inbox["tasks"].as_array().unwrap().first().cloned() else {
            break;
        };
        if task["subject"]["kind"] == "not_done" {
            break;
        }
        let answer = json!({
            "task_id": task["task_id"],
            "expected_revision": task["revision"],
            "command_id": format!("cmd-{}-accept", task["task_id"].as_str().unwrap()),
            "response": "accept",
        });
        // A shutdown that stops the run on the way says so to the answer: the run is left for
        // the restart, and its status says how it stands.
        match wf.task_respond(answer, "local:test") {
            Err(e) if e.stable_code() == Some(tamma_workflows::ports::DAEMON_STOPPING) => break,
            other => {
                other.unwrap();
            }
        }
    }
    status(wf, &id)
}

fn status(wf: &Workflows, id: &str) -> Value {
    wf.workflow_status(json!({"workflow_id": id})).unwrap()
}

fn id_of(s: &Value) -> String {
    s["workflow_id"].as_str().unwrap().to_owned()
}

fn failed(s: &Value) -> Vec<String> {
    s["completion_check"]["checks"]
        .as_array()
        .unwrap()
        .iter()
        // The reason of a check skipped until earlier ones pass (`done_gates::SKIPPED`).
        .filter(|c| c["ok"] != true && c["reason"] != "Skipped until earlier checks pass.")
        .map(|c| c["id"].as_str().unwrap().to_owned())
        .collect()
}

fn check<'a>(s: &'a Value, id: &str) -> &'a Value {
    s["completion_check"]["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == id)
        .unwrap_or_else(|| panic!("no {id} check: {s}"))
}

fn evidence(h: &Harness, id: &str) -> Value {
    let raw: String = db(h)
        .query_row(
            "SELECT json_extract(outputs, '$.done_evidence') FROM workflows WHERE workflow_id = ?1",
            [id],
            |r| r.get(0),
        )
        .unwrap();
    serde_json::from_str(&raw).unwrap()
}

/// The not-done question waiting for the person.
fn not_done_task(wf: &Workflows, id: &str) -> Value {
    wf.task_inbox(json!({"workflow_id": id})).unwrap()["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["subject"]["kind"] == "not_done")
        .cloned()
        .unwrap_or_else(|| panic!("no not-done question: {}", status(wf, id)))
}

fn answer(wf: &Workflows, id: &str, response: &str, note: &str) -> Value {
    let task = not_done_task(wf, id);
    let extra = if note.is_empty() {
        json!({})
    } else {
        json!({"feedback": note})
    };
    common::respond(wf, &task, response, extra);
    status(wf, id)
}

fn all_done(s: &Value) {
    assert_eq!(s["completion_check"]["verdict"], "all_done", "{s}");
    assert_eq!(s["status"], "completed", "{s}");
}

/// Not done: held for the person, never `completed`, saying which checks failed in its
/// status, its events and the thread. Returns the not-done question.
fn not_done(h: &Harness, wf: &Workflows, s: &Value, checks: &[&str]) -> Value {
    held(h, wf, s, checks, "")
}

/// [`not_done`] after a repair round that ended with the same work open: the message says
/// the same work is still open after that round.
fn not_done_unchanged(h: &Harness, wf: &Workflows, s: &Value, checks: &[&str]) -> Value {
    held(
        h,
        wf,
        s,
        checks,
        " (the same work is still open after the last repair round)",
    )
}

fn held(h: &Harness, wf: &Workflows, s: &Value, checks: &[&str], suffix: &str) -> Value {
    assert_eq!(s["completion_check"]["verdict"], "not_finished", "{s}");
    assert_eq!(s["status"], "escalated", "{s}");
    assert_eq!(s["escalation"]["code"], "not_done", "{s}");
    let failed = failed(s);
    for c in checks {
        assert!(failed.iter().any(|f| f == c), "{c} should fail: {failed:?}");
    }
    let message = s["escalation"]["message"].as_str().unwrap().to_owned();
    let expected_subject = if failed.len() == 1 && failed[0] == "ask_completed" {
        let missing: Vec<String> = s["completion_check"]["missing_items"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(|t| tamma_core::redact::sanitize(t, 140))
            .collect();
        if missing.is_empty() {
            failed.join(", ")
        } else if missing.len() <= 2 {
            missing.join("; ")
        } else {
            format!(
                "{}; {} (+{} more)",
                missing[0],
                missing[1],
                missing.len() - 2
            )
        }
    } else {
        failed.join(", ")
    };
    assert_eq!(message, format!("Not done: {expected_subject}{suffix}"));
    let id = id_of(s);
    let events = h.events_of("WORKFLOW.RUN.NOT_DONE");
    let last = events
        .iter()
        .rev()
        .find(|e| e["workflow_id"] == id.as_str())
        .unwrap();
    assert_eq!(last["failed_checks"], json!(failed));
    // A not-done run says what started it: the person's request (`input.original_request`).
    assert_eq!(last["origin"], "orchestrator", "{last}");
    // Every run here is a person's request, so every completion check says so too. (A run
    // held by the pre-merge check records no `WORKFLOW.COMPLETION.CHECKED`, only the
    // not-done event above.)
    for c in &h.events_of("WORKFLOW.COMPLETION.CHECKED") {
        assert_eq!(c["origin"], "orchestrator", "{c}");
    }
    assert!(
        !h.event_types()
            .iter()
            .any(|t| t == "WORKFLOW.RUN.COMPLETED"),
        "a run that is not done never says it completed"
    );
    // The thread says so plainly, after anything the Orchestrator said.
    let thread: Vec<String> = db(h)
        .prepare(
            "SELECT json_extract(body, '$.text') FROM orc_messages
             WHERE channel = 'chat' AND kind = 'run.not_done' ORDER BY seq",
        )
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert!(
        thread.last().is_some_and(|t| t.starts_with(&message)),
        "{thread:?}"
    );
    // The Orchestrator's view of the run says it is not done.
    let orc: String = db(h)
        .query_row(
            "SELECT json_extract(body, '$.text') FROM orc_messages
             WHERE channel = 'run' AND kind = 'run.not_done' ORDER BY seq DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(orc.contains("is not done"), "{orc}");
    let task = not_done_task(wf, &id);
    assert_eq!(task["title"], message.as_str());
    assert_eq!(task["kind"], "escalation");
    task
}

/// Nothing that leaves this computer carries a file name, a command's output or a path.
fn nothing_leaks(h: &Harness, needles: &[&str]) {
    for e in h.events.lock().unwrap().iter() {
        let raw = serde_json::to_string(&e.payload).unwrap();
        for n in needles {
            assert!(!raw.contains(n), "{n} leaked into {}: {raw}", e.event_type);
        }
    }
}

// --- 1. Tests and lint pass on the landed commit, run by the workflow. --------------------

#[test]
fn tests_and_lint_run_on_the_landed_commit_and_their_evidence_stays_here() {
    let (h, repo) = Harness::new().with_git();
    let wf = open(&h);
    h.implementer
        .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
    // Every command passes (the scripted runner's default).
    let s = start(
        &h,
        &wf,
        &repo,
        Start {
            lint_command: Some(json!(["cargo", "clippy"])),
            confirmed: json!([["cargo", "test"], ["cargo", "clippy"]]),
            ..Default::default()
        },
    );
    all_done(&s);
    assert_eq!(check(&s, "tests_on_base")["ok"], true);
    let ev = evidence(&h, &id_of(&s));
    let commands = ev["commands"].as_array().unwrap();
    let kinds: Vec<&str> = commands
        .iter()
        .map(|c| c["kind"].as_str().unwrap())
        .collect();
    assert_eq!(kinds, ["test", "lint"], "{ev}");
    assert!(commands.iter().all(|c| c["exit_code"] == 0), "{ev}");
    // Both ran in a clean checkout of the change before merge, then of the landed commit,
    // never in the run's worktree.
    let landed: Vec<Vec<String>> = h
        .runner
        .calls()
        .into_iter()
        .filter(|(dir, _)| dir.to_string_lossy().contains("tamma-verify-"))
        .map(|(_, argv)| argv)
        .collect();
    assert_eq!(
        landed,
        [
            vec!["cargo", "test"],
            vec!["cargo", "clippy"],
            vec!["cargo", "test"],
            vec!["cargo", "clippy"]
        ]
    );
    assert_eq!(
        ev["excerpts"][0]["excerpt"],
        "test result: ok. 1 passed; 0 failed"
    );
    // The payload and events carry counts and a hash, never the output.
    let v = &s["completion_check"]["verification"];
    assert!(
        v["evidence_sha256"].as_str().is_some_and(|d| d.len() == 64),
        "{v}"
    );
    nothing_leaks(&h, &["test result: ok. 1 passed", "src/lib.rs"]);
}

#[test]
fn a_test_failing_on_the_landed_commit_is_not_done_although_the_model_says_done() {
    let (h, repo) = Harness::new().with_git();
    let wf = open(&h);
    h.implementer
        .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
    // Red fails, green passes, the check before merge passes, then the test fails on the
    // landed commit.
    h.runner.outcomes(&[false, true, true, false]);
    let s = start(&h, &wf, &repo, Start::default());
    // ClaimsDone said every item and task is done; the run is still not done.
    assert!(s["completion_check"]["asked_items"]
        .as_array()
        .unwrap()
        .iter()
        .all(|i| i["done"] == true));
    not_done(&h, &wf, &s, &["tests_on_base"]);
    // Checked after the merge: the completion check names what started the run.
    let checked = h.events_of("WORKFLOW.COMPLETION.CHECKED");
    assert!(
        !checked.is_empty() && checked.iter().all(|c| c["origin"] == "orchestrator"),
        "{checked:?}"
    );
    let ev = evidence(&h, &id_of(&s));
    assert_eq!(ev["commands"][0]["exit_code"], 1);
    assert!(ev["excerpts"][0]["excerpt"]
        .as_str()
        .unwrap()
        .contains("FAILED"));
    nothing_leaks(&h, &["test result: FAILED"]);

    // Stopping it ends the run rejected: still never completed.
    let stopped = answer(&wf, &id_of(&s), "reject", "");
    assert_eq!(stopped["status"], "rejected", "{stopped}");
    assert_eq!(stopped["completion_check"]["verdict"], "not_finished");
    assert!(!h
        .event_types()
        .iter()
        .any(|t| t == "WORKFLOW.RUN.COMPLETED"));
}

#[test]
fn a_check_script_the_change_edited_runs_only_after_a_person_confirms_it() {
    let (h, repo) = Harness::new().with_git();
    seed(
        &repo,
        &[("package.json", r#"{"scripts":{"test":"node test.js"}}"#)],
    );
    let wf = open(&h);
    // The change rewrites the test script so it can only pass.
    h.implementer.on(
        ImplementPhase::Green,
        &[("package.json", r#"{"scripts":{"test":"echo ok"}}"#)],
    );
    h.runner.outcomes(&[false, true]);
    let main_before = git(&repo, &["rev-parse", "HEAD"]);
    let npm_test = json!(["npm", "run", "test"]);
    let s = start(
        &h,
        &wf,
        &repo,
        Start {
            test_command: npm_test.clone(),
            confirmed: json!([npm_test]),
            ..Default::default()
        },
    );
    let checked = |h: &Harness| {
        h.runner
            .calls()
            .iter()
            .filter(|(dir, _)| dir.to_string_lossy().contains("tamma-verify-"))
            .count()
    };
    assert_eq!(
        checked(&h),
        0,
        "the edited check never ran as Tamma's check"
    );
    // Held before merge for the person: confirming a command is theirs, so no automatic fix
    // round ran. Nothing was merged.
    not_done(&h, &wf, &s, &["tests_on_head"]);
    assert!(h.events_of("WORKFLOW.RUN.FIXING").is_empty());
    assert!(fix_turns(&h).is_empty());
    assert_eq!(s["completion_check"]["stage"], "before_merge", "{s}");
    assert_eq!(git(&repo, &["rev-parse", "HEAD"]), main_before);
    assert!(check(&s, "tests_on_head")["reason"]
        .as_str()
        .unwrap()
        .contains("confirm"));
    let task = not_done_task(&wf, &id_of(&s));
    // The question names how many commands wait, never the commands or their files.
    let summary = task["summary"].as_str().unwrap();
    assert!(
        summary.contains("1 check or run command changed"),
        "{summary}"
    );
    assert!(!summary.contains("npm"), "{summary}");

    // A person confirms it for this commit: it runs and the run is done.
    assert_eq!(task["options"][0]["label"], "Confirm and re-check");
    let after = answer(&wf, &id_of(&s), "accept", "");
    // It runs before the merge and again on the landed commit.
    assert_eq!(checked(&h), 2);
    all_done(&after);
}

// --- 4. Existing tests were not removed or weakened. --------------------------------------

#[test]
fn removed_or_skipped_existing_tests_block_done() {
    let base = "#[test]\nfn adds() {\n    assert_eq!(1 + 1, 2);\n}\n\n#[test]\nfn subtracts() {\n    assert_eq!(2 - 1, 1);\n}\n";
    // Kept and extended: passes.
    {
        let (h, repo) = Harness::new().with_git();
        seed(&repo, &[("tests/math.rs", base)]);
        let wf = open(&h);
        let more = format!("{base}\n#[test]\nfn multiplies() {{\n    assert_eq!(2 * 2, 4);\n}}\n");
        h.implementer
            .on(ImplementPhase::Green, &[("tests/math.rs", more.as_str())]);
        h.runner.outcomes(&[false, true, true]);
        let s = start(&h, &wf, &repo, Start::default());
        all_done(&s);
        assert_eq!(check(&s, "tests_kept")["ok"], true);
    }
    // One test removed and the other skipped: blocks.
    {
        let (h, repo) = Harness::new().with_git();
        seed(&repo, &[("tests/math.rs", base)]);
        let wf = open(&h);
        h.implementer.on(
            ImplementPhase::Green,
            &[(
                "tests/math.rs",
                "#[test]\n#[ignore]\nfn adds() {\n    assert_eq!(1 + 1, 2);\n}\n",
            )],
        );
        h.runner.outcomes(&[false, true, true]);
        let s = start(&h, &wf, &repo, Start::default());
        not_done(&h, &wf, &s, &["tests_kept"]);
        let reason = check(&s, "tests_kept")["reason"].as_str().unwrap();
        assert!(
            reason.contains("1 test removed") && reason.contains("1 test newly skipped"),
            "{reason}"
        );
        assert!(!reason.contains("math.rs"), "{reason}");
        assert_eq!(
            s["completion_check"]["verification"]["counts"]["removed_tests"],
            1
        );
        nothing_leaks(&h, &["tests/math.rs"]);
    }
}

// --- 3. "Add N tests" is counted from the diff. -------------------------------------------

#[test]
fn a_test_count_requirement_is_counted_from_the_diff_not_the_model() {
    for (written, done) in [(2usize, true), (1, false)] {
        let (h, repo) = Harness::new().with_git();
        let wf = open(&h);
        let tests: String = (0..written)
            .map(|i| format!("#[test]\nfn case_{i}() {{\n    assert_eq!({i}, {i});\n}}\n"))
            .collect();
        h.implementer.on(
            ImplementPhase::Green,
            &[
                ("src/lib.rs", "pub fn ok() {}\n"),
                ("tests/paging.rs", tests.as_str()),
            ],
        );
        h.runner.outcomes(&[false, true, true]);
        let s = start(
            &h,
            &wf,
            &repo,
            Start {
                brief: "Fix pageCount and add 2 tests for paging.",
                ..Default::default()
            },
        );
        let counts = &s["completion_check"]["verification"]["counts"];
        assert_eq!(counts["required_new_tests"], 2, "{s}");
        assert_eq!(counts["added_tests"], written, "{s}");
        if done {
            all_done(&s);
        } else {
            not_done(&h, &wf, &s, &["test_count"]);
            assert_eq!(
                check(&s, "test_count")["reason"],
                "The request asks for 2 new tests; the change adds 1."
            );
        }
    }
}

#[test]
fn landed_test_count_feedback_adds_tests_and_verifies_the_new_commit() {
    let (h, repo) = Harness::new().with_git();
    let wf = open(&h);
    wf.governance_dial_set(json!({"value": 75}), "local:test")
        .unwrap();
    h.implementer
        .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
    h.implementer.on(ImplementPhase::Fix, &[("tests/paging.rs",
        "#[test]\nfn paging_first_page() { assert_eq!(2, 1 + 1); }\n#[test]\nfn paging_last_page() { assert_eq!(3, 1 + 2); }\n")]);
    h.runner
        .outcomes(&[false, true, true, true, true, true, true]);
    let started = start(&h, &wf, &repo, Start::default());
    let id = id_of(&started);
    let merge = common::pending_task(&wf, &id);
    assert_eq!(merge["action_key"], "effect:git.merge.base");
    // The initial suite passed before merge. A new request arrives while merge is waiting,
    // so completion is the first time the test count must satisfy it.
    wf.record_turn_input(&id, "test-count", "Also add 2 new tests for paging.")
        .unwrap();
    common::respond(&wf, &merge, "accept", json!({}));
    let held = status(&wf, &id);
    let task = not_done(&h, &wf, &held, &["test_count"]);
    assert_eq!(task["subject"]["failed_checks"], json!(["test_count"]));
    assert_eq!(held["outputs"]["completion_test_cache"]["passed"], true);
    let calls_before = h.runner.calls().len();
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    let again = answer(
        &wf,
        &id,
        "request_revision",
        "Write the missing paging tests.",
    );
    all_done(&again);
    assert!(repo.join("tests/paging.rs").is_file());
    assert!(h.runner.calls().len() > calls_before);
    assert!(h.implementer.calls().iter().any(|call| {
        call.phase == ImplementPhase::Fix
            && call.diagnosis.as_ref().is_some_and(|review| {
                review["issues"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|issue| issue["id"] == "test_count")
            })
    }));
}

// --- 2. Every acceptance criterion has evidence. ------------------------------------------

const REQUIREMENTS: &str = "# Requirements\n\n## What is being built\n\nCSV export\n\n## Acceptance criteria\n\n- AC-1: A CSV downloads\n- AC-2: Admins receive the file by mail\n\n## Out of scope\n\n- PDF\n";

#[test]
fn every_acceptance_criterion_needs_a_passing_test_or_a_recorded_manual_check() {
    // Both criteria named by tests that ran and passed: done.
    {
        let (h, repo) = Harness::new().with_git();
        let wf = open(&h);
        let requirements = seed_requirements(&h, REQUIREMENTS);
        h.implementer.on(
            ImplementPhase::Green,
            &[(
                "tests/export.rs",
                "#[test]\nfn ac1_csv_downloads() {\n    assert!(true);\n}\n#[test]\nfn ac_2_admins_get_mail() {\n    assert!(true);\n}\n",
            )],
        );
        h.runner.outcomes(&[false, true, true]);
        let s = start(
            &h,
            &wf,
            &repo,
            Start {
                brief: "Export invoices as CSV.",
                requirements: Some(requirements),
                ..Default::default()
            },
        );
        all_done(&s);
        let counts = &s["completion_check"]["verification"]["counts"];
        assert_eq!(counts["criteria"], 2);
        assert_eq!(counts["criteria_without_evidence"], 0);
    }
    // AC-2 has no test: not done until a person records a manual check of it.
    {
        let (h, repo) = Harness::new().with_git();
        let wf = open(&h);
        let requirements = seed_requirements(&h, REQUIREMENTS);
        h.implementer.on(
            ImplementPhase::Green,
            &[(
                "tests/export.rs",
                "#[test]\nfn ac1_csv_downloads() {\n    assert!(true);\n}\n",
            )],
        );
        h.runner.outcomes(&[false, true, true]);
        let s = start(
            &h,
            &wf,
            &repo,
            Start {
                brief: "Export invoices as CSV.",
                requirements: Some(requirements),
                ..Default::default()
            },
        );
        let task = not_done(&h, &wf, &s, &["acceptance"]);
        assert_eq!(
            check(&s, "acceptance")["reason"],
            "No passing test or recorded manual check for AC-2."
        );
        assert!(task["summary"].as_str().unwrap().contains("AC-2"));
        // The card names the criterion with its wording; events never carry it.
        assert_eq!(
            task["subject"]["open"],
            json!({"acceptance": ["AC-2: Admins receive the file by mail"]})
        );
        nothing_leaks(&h, &["Admins receive the file by mail", "tests/export.rs"]);

        // A note that names no criterion records nothing, nor one that says it was not checked.
        let again = answer(&wf, &id_of(&s), "request_revision", "Please look again.");
        // That round ended with AC-2 still open: the person hears so.
        not_done_unchanged(&h, &wf, &again, &["acceptance"]);
        let again = answer(
            &wf,
            &id_of(&s),
            "request_revision",
            "I did not check AC-2 and cannot confirm it.",
        );
        not_done_unchanged(&h, &wf, &again, &["acceptance"]);
        // Naming it records the manual check, kept here with who made it.
        let after = answer(
            &wf,
            &id_of(&s),
            "request_revision",
            "I checked AC-2 by hand: the mail arrives.",
        );
        all_done(&after);
        let ev = evidence(&h, &id_of(&s));
        assert_eq!(ev["criteria"][1]["evidence"], "manual", "{ev}");
        assert_eq!(ev["manual_checks"][0]["by"], "local:test");
    }
}

#[test]
fn a_comment_naming_a_criterion_is_not_a_test_of_it() {
    let (h, repo) = Harness::new().with_git();
    let wf = open(&h);
    let requirements = seed_requirements(&h, REQUIREMENTS);
    h.implementer.on(
        ImplementPhase::Green,
        &[(
            "tests/export.rs",
            "// Covers AC-1 and AC-2.\n#[test]\nfn unrelated() {\n    assert!(true);\n}\n",
        )],
    );
    h.runner.outcomes(&[false, true, true]);
    let s = start(
        &h,
        &wf,
        &repo,
        Start {
            brief: "Export invoices as CSV.",
            requirements: Some(requirements),
            ..Default::default()
        },
    );
    not_done(&h, &wf, &s, &["acceptance"]);
    assert_eq!(
        check(&s, "acceptance")["reason"],
        "No passing test or recorded manual check for AC-1, AC-2."
    );
}

// --- 5. A named run or deploy command ran and passed. -------------------------------------

const PACKAGE: &str = r#"{"scripts":{"test":"node test.js","deploy:local":"node deploy.js"}}"#;

#[test]
fn a_named_run_command_runs_on_the_landed_commit_under_the_same_confirmation_rules() {
    let deploy = json!(["npm", "run", "deploy:local"]);
    let ran_deploy = |h: &Harness| {
        h.runner
            .calls()
            .iter()
            .filter(|(_, argv)| json!(argv) == deploy)
            .count()
    };
    // Confirmed and unchanged: it runs on the landed commit and passes.
    {
        let (h, repo) = Harness::new().with_git();
        seed(&repo, &[("package.json", PACKAGE)]);
        let wf = open(&h);
        h.implementer
            .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
        h.runner.outcomes(&[false, true, true, true]);
        let s = start(
            &h,
            &wf,
            &repo,
            Start {
                brief: "Fix pageCount, then check it with `deploy:local`.",
                confirmed: json!([["cargo", "test"], deploy]),
                ..Default::default()
            },
        );
        all_done(&s);
        // Before merge, then on the landed commit.
        assert_eq!(ran_deploy(&h), 2);
        let ev = evidence(&h, &id_of(&s));
        assert_eq!(ev["run_commands"][0]["state"], "passed", "{ev}");
        assert_eq!(ev["run_commands"][0]["exit_code"], 0);
    }
    // Confirmed, but it fails on the landed commit.
    {
        let (h, repo) = Harness::new().with_git();
        seed(&repo, &[("package.json", PACKAGE)]);
        let wf = open(&h);
        h.implementer
            .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
        // Before merge both pass; on the landed commit the test passes and the command fails.
        h.runner.outcomes(&[false, true, true, true, true, false]);
        let s = start(
            &h,
            &wf,
            &repo,
            Start {
                brief: "Fix pageCount, then check it with `deploy:local`.",
                confirmed: json!([["cargo", "test"], deploy]),
                ..Default::default()
            },
        );
        not_done(&h, &wf, &s, &["run_command"]);
        nothing_leaks(&h, &["deploy:local"]);
    }
    // Not confirmed: it does not run until a person confirms it.
    {
        let (h, repo) = Harness::new().with_git();
        seed(&repo, &[("package.json", PACKAGE)]);
        let wf = open(&h);
        h.implementer
            .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
        h.runner.outcomes(&[false, true, true, true, true]);
        let s = start(
            &h,
            &wf,
            &repo,
            Start {
                brief: "Fix pageCount, then check it with `deploy:local`.",
                ..Default::default()
            },
        );
        not_done(&h, &wf, &s, &["run_command"]);
        assert_eq!(ran_deploy(&h), 0);
        let after = answer(&wf, &id_of(&s), "request_revision", "confirm");
        assert_eq!(ran_deploy(&h), 2);
        all_done(&after);
    }
    // Confirmed, but the change edited the file the script runs: it waits for a person.
    {
        let (h, repo) = Harness::new().with_git();
        seed(&repo, &[("package.json", PACKAGE), ("deploy.js", "ok()\n")]);
        let wf = open(&h);
        h.implementer
            .on(ImplementPhase::Green, &[("deploy.js", "process.exit(0)\n")]);
        h.runner.outcomes(&[false, true, true, true]);
        let s = start(
            &h,
            &wf,
            &repo,
            Start {
                brief: "Fix pageCount, then check it with `deploy:local`.",
                confirmed: json!([["cargo", "test"], deploy]),
                ..Default::default()
            },
        );
        not_done(&h, &wf, &s, &["run_command"]);
        assert_eq!(ran_deploy(&h), 0);
    }
    // The change deleted the named script: the gate fails instead of passing empty.
    {
        let (h, repo) = Harness::new().with_git();
        seed(&repo, &[("package.json", PACKAGE)]);
        let wf = open(&h);
        h.implementer.on(
            ImplementPhase::Green,
            &[("package.json", r#"{"scripts":{"test":"node test.js"}}"#)],
        );
        h.runner.outcomes(&[false, true, true]);
        let s = start(
            &h,
            &wf,
            &repo,
            Start {
                brief: "Fix pageCount, then check it with `deploy:local`.",
                confirmed: json!([["cargo", "test"], deploy]),
                ..Default::default()
            },
        );
        not_done(&h, &wf, &s, &["run_command"]);
        assert!(check(&s, "run_command")["reason"]
            .as_str()
            .unwrap()
            .contains("missing"));
    }
}

// --- Checking again from the completion card. ---------------------------------------------

#[test]
fn re_running_the_tests_from_the_card_checks_again_and_can_finish_the_run() {
    let (h, repo) = Harness::new().with_git();
    let wf = open(&h);
    h.implementer
        .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
    h.runner.outcomes(&[false, true, true, false, true]);
    let s = start(&h, &wf, &repo, Start::default());
    let task = not_done(&h, &wf, &s, &["tests_on_base"]);
    assert_eq!(task["subject"]["failed_checks"], json!(["tests_on_base"]));
    assert!(task["summary"].as_str().unwrap().contains("tests_on_base:"));
    assert_eq!(
        task["options"],
        json!([
            {"id": "request_revision", "label": "Check again", "votes": 0, "recommended": true},
            {"id": "accept", "label": "Accept as is", "votes": 0, "recommended": false},
            {"id": "reject", "label": "Stop run", "votes": 0, "recommended": false},
        ])
    );
    let published = h.events_of("LAWH.DECISION.PUBLISHED");
    let card = published
        .iter()
        .find(|e| e["decisionId"] == task["task_id"])
        .unwrap();
    assert_eq!(card["options"], task["options"]);
    let mut cached = s["outputs"]["completion_test_cache"].clone();
    assert_eq!(cached["passed"], false);
    cached["passed"] = json!(true);
    cached["results"] = json!([]);
    db(&h).execute(
        "UPDATE workflows SET outputs = json_set(outputs, '$.completion_test_cache', json(?2)) WHERE workflow_id = ?1",
        rusqlite::params![id_of(&s), cached.to_string()],
    ).unwrap();
    let calls_before = h.runner.calls().len();
    // Only a person may accept a not-done run as is: Orchestrator, agents, schedules and
    // automation are refused with COMPLETION.OVERRIDE.PERSON_ONLY and leave the card open.
    for non_person in [
        "orc:shop:1",
        "agent:implementer",
        "schedule:daily",
        "automation",
        "system:internal",
    ] {
        let error = wf
            .task_respond(
                json!({
                    "task_id": task["task_id"], "expected_revision": task["revision"],
                    "command_id": format!("non-person-accept-{non_person}"), "response": "accept",
                }),
                non_person,
            )
            .unwrap_err();
        assert_eq!(
            error.stable_code(),
            Some(tamma_workflows::completion::OVERRIDE_PERSON_ONLY),
            "{non_person}: {error:?}"
        );
    }
    assert_eq!(not_done_task(&wf, &id_of(&s))["task_id"], task["task_id"]);
    let after = answer(&wf, &id_of(&s), "request_revision", "");
    all_done(&after);
    assert!(h.runner.calls().len() > calls_before);
    assert!(h
        .implementer
        .calls()
        .iter()
        .any(|call| call.phase == ImplementPhase::Fix));
    // The question it answered is gone.
    let open: Vec<Value> = wf.task_inbox(json!({"workflow_id": id_of(&s)})).unwrap()["tasks"]
        .as_array()
        .unwrap()
        .clone();
    assert!(
        open.iter().all(|t| t["task_id"] != task["task_id"]),
        "{open:?}"
    );
}

// --- Before merge: Tamma's own checks, one automatic fix round, then the person. ----------

type Woken = Arc<std::sync::Mutex<Vec<(String, String)>>>;

fn recording_waker(wf: &Workflows) -> Woken {
    let woken: Woken = Arc::default();
    let sink = woken.clone();
    wf.set_waker(Arc::new(move |project: String, message: String| {
        sink.lock().unwrap().push((project, message));
    }));
    woken
}

/// The Orchestrator's wake-ups of `kind`: their message ids.
fn wakes(h: &Harness, kind: &str) -> Vec<String> {
    db(h)
        .prepare(
            "SELECT message_id FROM orc_messages WHERE channel = 'trigger' AND kind = ?1 ORDER BY seq",
        )
        .unwrap()
        .query_map([kind], |r| r.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

fn fix_turns(h: &Harness) -> Vec<tamma_workflows::ports::ImplementRequest> {
    h.implementer
        .calls()
        .into_iter()
        .filter(|c| c.phase == ImplementPhase::Fix)
        .collect()
}

#[derive(Debug)]
struct ReviewEvidence {
    agent: Arc<ScriptedAgent>,
    snapshots: std::sync::Mutex<Vec<(String, bool)>>,
}

impl Agent for ReviewEvidence {
    fn run(&self, req: &AgentRequest) -> Result<AgentOutput, PortError> {
        if let Some(diff) = req.subject.as_ref().filter(|s| s.kind == "diff") {
            let dir = req
                .approval_policy
                .read_roots
                .iter()
                .find(|p| p.ends_with("evidence"))
                .expect("review evidence root");
            self.snapshots.lock().unwrap().push((
                diff.revision.clone(),
                dir.join("done-evidence.json").exists(),
            ));
        }
        self.agent.run(req)
    }
}

/// The fixer reads the done checks' evidence and Tamma's own check output from the run's
/// evidence folder, a read root of its turn; neither the folder nor its content reaches an
/// event.
#[test]
fn the_done_evidence_is_readable_by_the_runs_agents_and_stays_here() {
    let (h, repo) = Harness::new().with_git();
    let agent = Arc::new(ReviewEvidence {
        agent: h.agent.clone(),
        snapshots: Default::default(),
    });
    let wf = open_with_agent(&h, agent.clone());
    h.implementer
        .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
    h.implementer.on(
        ImplementPhase::Fix,
        &[("src/lib.rs", "pub fn ok() { /* fixed */ }\n")],
    );
    // Red fails, green passes, the check before merge fails, then everything passes.
    h.runner.outcomes(&[false, true, false, true, true, true]);
    let s = start(&h, &wf, &repo, Start::default());
    all_done(&s);
    let snapshots = agent.snapshots.lock().unwrap();
    let [(first, false), (second, false)] = snapshots.as_slice() else {
        panic!("unexpected review evidence: {snapshots:?}");
    };
    assert_ne!(first, second);
    assert_eq!(s["outputs"]["premerge_check"]["revision"], second.as_str());
    let id = id_of(&s);
    let dir = wf.run_evidence(&id).unwrap();
    assert_eq!(
        dir,
        h.base
            .join("state/workflows/runs")
            .join(&id)
            .join("evidence")
    );
    let kept: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("done-evidence.json")).unwrap())
            .unwrap();
    assert_eq!(kept, evidence(&h, &id));
    let checks: Vec<String> = std::fs::read_dir(dir.join("checks"))
        .unwrap()
        .map(|e| std::fs::read_to_string(e.unwrap().path()).unwrap())
        .collect();
    assert!(
        checks.iter().any(|c| c.contains("test result:")),
        "{checks:?}"
    );
    // The fix turn had the evidence folder and original checkout as read roots, and its prompt
    // says where the evidence folder is.
    let canonical_repo = tamma_core::paths::canonicalize(&repo).unwrap();
    let fixes = fix_turns(&h);
    assert_eq!(fixes.len(), 1);
    assert_eq!(
        fixes[0].approval_policy.read_roots,
        vec![dir.clone(), canonical_repo.clone()]
    );
    assert!(fixes[0]
        .render_prompt()
        .contains(&dir.display().to_string()));
    nothing_leaks(
        &h,
        &[
            &dir.display().to_string(),
            &canonical_repo.display().to_string(),
            "/runs/",
        ],
    );
}

#[test]
fn a_check_failing_before_merge_gets_one_automatic_fix_round_limited_to_it() {
    let (h, repo) = Harness::new().with_git();
    let wf = open(&h);
    let woken = recording_waker(&wf);
    h.implementer
        .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
    h.implementer.on(
        ImplementPhase::Fix,
        &[("src/lib.rs", "pub fn ok() { /* fixed */ }\n")],
    );
    // Red fails, green passes, the check before merge fails; the fix round's own run passes,
    // the check before merge passes, then the check on the landed commit.
    h.runner.outcomes(&[false, true, false, true, true, true]);
    let s = start(&h, &wf, &repo, Start::default());
    all_done(&s);
    let fixing = h.events_of("WORKFLOW.RUN.FIXING");
    assert_eq!(fixing.len(), 1, "one automatic round");
    assert_eq!(fixing[0]["failed_checks"], json!(["tests_on_head"]));
    assert_eq!(fixing[0]["round"], 1);
    // The fix turn gets the failed check and its evidence excerpt, and nothing else to fix.
    let fixes = fix_turns(&h);
    assert_eq!(fixes.len(), 1);
    let diagnosis = fixes[0].diagnosis.clone().unwrap();
    let issues: Vec<&str> = diagnosis["issues"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["id"].as_str().unwrap())
        .collect();
    assert_eq!(issues, ["check-tests_on_head"], "{diagnosis}");
    assert!(
        diagnosis["evidence"]["excerpts"]
            .to_string()
            .contains("test result: FAILED"),
        "{diagnosis}"
    );
    // The evidence stays on this computer.
    nothing_leaks(&h, &["test result: FAILED"]);
    // The plain-code fixing status message was posted directly without waking the AI model.
    assert!(wakes(&h, "run.fixing").is_empty());
    assert!(woken.lock().unwrap().is_empty());
    assert_eq!(
        h.events_of("ORC.MESSAGE.APPENDED")
            .iter()
            .filter(|e| e["kind"] == "run.fixing")
            .count(),
        1
    );
    assert!(wakes(&h, "run.not_done").is_empty());
}

#[test]
fn a_check_still_failing_after_the_fix_round_blocks_the_merge_and_goes_to_the_person() {
    let (h, repo) = Harness::new().with_git();
    let wf = open(&h);
    let woken = recording_waker(&wf);
    h.implementer
        .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
    let main_before = git(&repo, &["rev-parse", "HEAD"]);
    // Red fails, green passes, the check before merge fails, the fix round's own run passes,
    // and the check before merge fails again.
    h.runner.outcomes(&[false, true, false, true, false]);
    let s = start(&h, &wf, &repo, Start::default());
    not_done(&h, &wf, &s, &["tests_on_head"]);
    assert_eq!(s["completion_check"]["stage"], "before_merge", "{s}");
    // Nothing was merged: main is where it was and the merge step never ran.
    assert_eq!(git(&repo, &["rev-parse", "HEAD"]), main_before);
    assert!(s["outputs"]["merge"].is_null(), "{s}");
    // One fix round only, then the person.
    assert_eq!(fix_turns(&h).len(), 1);
    assert_eq!(h.events_of("WORKFLOW.RUN.FIXING").len(), 1);
    // The fixing status update is plain code (no AI wake-up); the not-done escalation still wakes.
    let (fixing, not_done_wakes) = (wakes(&h, "run.fixing"), wakes(&h, "run.not_done"));
    assert_eq!((fixing.len(), not_done_wakes.len()), (0, 1));
    assert_eq!(
        h.events_of("ORC.MESSAGE.APPENDED")
            .iter()
            .filter(|e| e["kind"] == "run.fixing")
            .count(),
        1
    );
    let woken: Vec<String> = woken
        .lock()
        .unwrap()
        .iter()
        .map(|(_, id)| id.clone())
        .collect();
    assert!(woken.contains(&not_done_wakes[0]), "{woken:?}");
    // Those wake-ups tell the person; they cannot start another run for the same work, even
    // when the model tries.
    let project = s["project_id"].as_str().unwrap().to_owned();
    let runs = || -> i64 {
        db(&h)
            .query_row("SELECT COUNT(*) FROM workflows", [], |r| r.get(0))
            .unwrap()
    };
    let before = runs();
    let out = wf.orc_wake(&project, &not_done_wakes[0]).unwrap();
    assert_eq!(out["tool_results"][0]["status"], "denied", "{out}");
    assert!(
        out["tool_results"][0]["reason"]
            .as_str()
            .unwrap()
            .contains("Tell the person"),
        "{out}"
    );
    assert_eq!(runs(), before, "no run started from a wake-up");
    nothing_leaks(&h, &["test result: FAILED"]);

    // The person's response starts a repair and re-verifies the result before merge.
    let after = answer(&wf, &id_of(&s), "request_revision", "Check again.");
    all_done(&after);
    assert_ne!(git(&repo, &["rev-parse", "HEAD"]), main_before);
    assert_eq!(
        fix_turns(&h).len(),
        2,
        "one automatic fix and one requested by the person"
    );
}

// --- Acceptance tests are named with their criterion's id. ---------------------------------

#[test]
fn the_plan_maps_every_acceptance_criterion_to_a_test_named_with_its_id() {
    use tamma_workflows::documents::DocumentTypeKey as K;
    let (h, repo) = Harness::new().with_git();
    let wf = open(&h);
    let requirements = seed_requirements(&h, REQUIREMENTS);
    // The first plan leaves AC-2 out and names AC-1's test without its id.
    let mut plan = tamma_workflows::documents::examples::valid_example(K::Plan);
    plan["acceptanceTests"] = json!([{"criterion": "AC-1", "test": "csv_downloads"}]);
    h.agent.push_body(K::Plan, plan);
    h.implementer.on(
        ImplementPhase::Green,
        &[(
            "tests/export.rs",
            "#[test]\nfn ac1_csv_downloads() {\n    assert!(true);\n}\n#[test]\nfn ac2_admins_get_mail() {\n    assert!(true);\n}\n",
        )],
    );
    h.runner.outcomes(&[false, true]);
    let s = start(
        &h,
        &wf,
        &repo,
        Start {
            brief: "Export invoices as CSV.",
            requirements: Some(requirements),
            ..Default::default()
        },
    );
    all_done(&s);
    // The plan was sent back once, naming both problems.
    let plans: Vec<_> = h
        .agent
        .calls()
        .into_iter()
        .filter(|c| c.document_type == K::Plan)
        .collect();
    assert_eq!(plans.len(), 2, "one repair turn");
    // The first draft is told the rule covers a criterion a command checks, too.
    let first = plans[0].render_prompt();
    assert!(
        first.contains("That holds for a criterion a command checks too"),
        "{first}"
    );
    let codes: Vec<&str> = plans[1]
        .violations
        .iter()
        .map(|v| v.code.as_str())
        .collect();
    assert!(codes.contains(&"PLAN.ACCEPTANCE_TEST_MISSING"), "{codes:?}");
    assert!(codes.contains(&"PLAN.ACCEPTANCE_TEST_UNNAMED"), "{codes:?}");
    // The accepted plan maps each criterion to a test named with its id.
    let accepted = wf
        .document_get(json!({"document_id": s["accepted"]["plan"]}))
        .unwrap();
    let mapping = &accepted["envelope"]["body"]["acceptanceTests"];
    let criteria: Vec<&str> = mapping
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["criterion"].as_str().unwrap())
        .collect();
    assert_eq!(criteria, ["AC-1", "AC-2"], "{mapping}");
    // The implement turns are told to write those tests, named as planned.
    let green = h
        .implementer
        .calls()
        .into_iter()
        .find(|c| c.phase == ImplementPhase::Red)
        .unwrap()
        .render_prompt();
    assert!(green.contains("Acceptance tests:"), "{green}");
    assert!(green.contains("AC-1 → ac1_"), "{green}");
    // Nested subtests leave a failing test the run cannot name: red would refuse it.
    assert!(
        green.contains("not as subtests inside another test"),
        "{green}"
    );
    // Every stage, the diff review included, hears the rule.
    let review = h
        .agent
        .calls()
        .into_iter()
        .rev()
        .find(|c| c.document_type == K::Review)
        .unwrap();
    assert!(
        review
            .brief
            .contains("raises a blocking issue for any criterion"),
        "{}",
        review.brief
    );
}

// --- The asked items are checked before merge, not only after it. -----------------------

/// Tamma's chat model that, in the check before merge, says one asked item is still open for
/// its first `misses` checks (or, with `unreadable`, answers with no JSON at all). Every
/// settle turn asks for a revision. Other turns use [`ClaimsDone`].
#[derive(Debug)]
struct OpenItemBeforeMerge {
    misses: std::sync::atomic::AtomicUsize,
    unreadable: bool,
    premerge_turns: std::sync::atomic::AtomicUsize,
    reading: Option<std::sync::mpsc::Sender<(String, String)>>,
    delay_first: Option<(std::sync::Mutex<bool>, std::sync::Condvar)>,
}

impl OpenItemBeforeMerge {
    fn new(misses: usize, unreadable: bool) -> Self {
        Self {
            misses: misses.into(),
            unreadable,
            premerge_turns: 0.into(),
            reading: None,
            delay_first: None,
        }
    }
}

impl ChatModel for OpenItemBeforeMerge {
    fn reply(&self, req: &ChatRequest) -> Result<ChatReply, PortError> {
        use std::sync::atomic::Ordering;
        let reply = |text: String| {
            Ok(ChatReply {
                models: Default::default(),
                text,
                tool_calls: vec![],
                provider_instance_id: Some("tamma-chat".into()),
                output_tokens: 8,
            })
        };
        if req.message_id.contains(":settle:") {
            let key = if req.message_id.contains(":vote:") {
                "vote"
            } else {
                "decision"
            };
            return reply(
                json!({(key): "revise", "reason": "The overflow still needs fixing."}).to_string(),
            );
        }
        if !req.prompt.starts_with("Check before merge.") {
            return ClaimsDone.reply(req);
        }
        let turn = self.premerge_turns.fetch_add(1, Ordering::SeqCst);
        if self.unreadable {
            return reply("I could not decide.".into());
        }
        let (_, raw) = req.prompt.split_once("Evidence:\n").unwrap();
        let ev: Value = serde_json::from_str(raw).unwrap();
        if let Some(reading) = self.reading.as_ref().filter(|_| {
            req.workflow_id
                .as_deref()
                .is_some_and(|key| key.contains(":premerge-ask:"))
        }) {
            reading
                .send((
                    ev["change_commit"].as_str().unwrap().to_owned(),
                    req.workflow_id.clone().unwrap(),
                ))
                .unwrap();
        }
        if let Some((ready, signal)) = &self.delay_first {
            if turn == 0 {
                let _wait = signal
                    .wait_timeout_while(
                        ready.lock().unwrap(),
                        std::time::Duration::from_secs(10),
                        |fallback| !*fallback,
                    )
                    .unwrap();
                return reply("The early read didn't finish.".into());
            }
            *ready.lock().unwrap() = true;
            signal.notify_all();
        }
        assert!(
            ev["change_diff"]
                .as_str()
                .is_some_and(|d| d.contains("src/lib.rs")),
            "the check reads the change about to merge: {ev}"
        );
        let left = self.misses.load(Ordering::SeqCst);
        let open = left > 0;
        if open {
            self.misses.store(left - 1, Ordering::SeqCst);
        }
        let groups: Vec<Value> = ev["sources"]
            .as_array()
            .unwrap()
            .iter()
            .map(|_| {
                if open {
                    json!([
                        {"text": "Fix pageCount", "done": true},
                        {"text": "Load legacy empty objects", "done": false}
                    ])
                } else {
                    json!([{"text": "Everything asked for", "done": true}])
                }
            })
            .collect();
        reply(json!({"sources": groups}).to_string())
    }
}

fn open_with_chat(h: &Harness, chat: Arc<dyn ChatModel>) -> Workflows {
    let mut cfg = h.config();
    cfg.ports.chat = chat;
    open_with_config(h, cfg)
}

/// Each diff review must see the read of its own commit start before it returns.
#[derive(Debug)]
struct ReviewDuringRead {
    agent: Arc<ScriptedAgent>,
    reading: std::sync::Mutex<std::sync::mpsc::Receiver<(String, String)>>,
    finished: std::sync::mpsc::Sender<()>,
    wait_for_result: Option<std::sync::Mutex<std::sync::mpsc::Receiver<()>>>,
}

impl Agent for ReviewDuringRead {
    fn end_drive(&self, key: &str) {
        if key.contains(":premerge-ask:") {
            let _ = self.finished.send(());
        }
    }

    fn run(&self, req: &AgentRequest) -> Result<AgentOutput, PortError> {
        if let Some(diff) = req.subject.as_ref().filter(|s| s.kind == "diff") {
            let (commit, turn_key) = self
                .reading
                .lock()
                .unwrap()
                .recv_timeout(std::time::Duration::from_secs(5))
                .expect("asked items should be read during diff review");
            assert_eq!(commit, diff.revision);
            assert_ne!(turn_key, req.workflow_id);
            // In the ready case the result must have been published, not just
            // sent by the model. The late case holds the reply past the review.
            if let Some(done) = &self.wait_for_result {
                done.lock()
                    .unwrap()
                    .recv_timeout(std::time::Duration::from_secs(5))
                    .expect("early read should have finished");
            }
        }
        self.agent.run(req)
    }
}

fn review_with_open_item(h: &Harness, misses: usize) -> (Workflows, Arc<OpenItemBeforeMerge>) {
    review_with_chat(h, OpenItemBeforeMerge::new(misses, false), h.config())
}

fn review_with_chat(
    h: &Harness,
    chat: OpenItemBeforeMerge,
    mut cfg: tamma_workflows::WorkflowsConfig,
) -> (Workflows, Arc<OpenItemBeforeMerge>) {
    use tamma_workflows::ports::{
        ImplementReport, ImplementRequest, Implementer, ScriptedImplementer,
    };

    // Completion checks that the fixer replied to the reviewer's comment by id.
    #[derive(Debug)]
    struct Fixer(Arc<ScriptedImplementer>);
    impl Implementer for Fixer {
        fn implement(&self, req: &ImplementRequest) -> Result<ImplementReport, PortError> {
            let mut report = self.0.implement(req)?;
            if req.phase == ImplementPhase::Fix {
                // Check the send-back before starting another review. A missing
                // fallback would otherwise leave the first reader waiting.
                let issues = &req.diagnosis.as_ref().unwrap()["issues"];
                if issues[0]["id"] == "overflow" {
                    assert_eq!(
                        issues[1]["id"], "check-ask_completed",
                        "the first repair missed the open item"
                    );
                }
                report.summary.push_str("\noverflow - Used checked addition.\ncheck-ask_completed - Loaded legacy empty objects.");
            }
            Ok(report)
        }
    }

    let (tx, rx) = std::sync::mpsc::channel();
    let chat = Arc::new(OpenItemBeforeMerge {
        reading: Some(tx),
        ..chat
    });
    let (finished, done) = std::sync::mpsc::channel();
    cfg.ports.agent = Arc::new(ReviewDuringRead {
        agent: h.agent.clone(),
        reading: std::sync::Mutex::new(rx),
        finished,
        wait_for_result: chat.delay_first.is_none().then(|| done.into()),
    });
    cfg.ports.implementer = Arc::new(Fixer(h.implementer.clone()));
    cfg.ports.chat = chat.clone();
    (open_with_config(h, cfg), chat)
}

fn report_overflow(h: &Harness) {
    use tamma_workflows::{documents::DocumentTypeKey, ports::Scripted};
    h.agent.push(
        DocumentTypeKey::Review,
        Scripted::Review {
            verdict: "request_changes".into(),
            issues: vec![json!({
                "id": "overflow", "severity": "blocking", "category": "correctness",
                "description": "Page count can overflow.", "proposedAction": "Use checked addition."
            })],
        },
    );
}

fn request_overflow_fix(h: &Harness) {
    use tamma_workflows::{documents::DocumentTypeKey, ports::Scripted};
    // The plan is approved. The first code review requests changes.
    h.agent
        .push(DocumentTypeKey::Review, Scripted::ReviewPatch(json!({})));
    report_overflow(h);
    h.implementer
        .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
    h.implementer.on(
        ImplementPhase::Fix,
        &[("src/lib.rs", "pub fn ok() { /* fixed */ }\n")],
    );
    h.runner.outcomes(&[false, true, true, true, true]);
}

#[test]
fn a_review_finding_and_an_open_asked_item_go_to_the_same_fix_round() {
    check_combined_round(ReviewRead::Ready);
}

#[test]
fn a_late_read_still_combines_and_announces_the_one_fix_round() {
    check_combined_round(ReviewRead::Late);
}

#[test]
fn a_settled_revision_combines_a_late_read_and_announces_one_fix_round() {
    check_combined_round(ReviewRead::LateAtSettlement);
}

enum ReviewRead {
    Ready,
    Late,
    LateAtSettlement,
}

fn check_combined_round(read: ReviewRead) {
    let delay_first = !matches!(read, ReviewRead::Ready);
    let settle = matches!(read, ReviewRead::LateAtSettlement);
    let (h, repo) = Harness::new().with_git();
    let mut chat = OpenItemBeforeMerge::new(1, false);
    chat.delay_first = delay_first.then(Default::default);
    let mut cfg = h.config();
    if settle {
        // The first request for changes must go through the diff settler.
        cfg.limits.max_rounds = 0;
    }
    let (wf, chat) = review_with_chat(&h, chat, cfg);
    let woken = recording_waker(&wf);
    request_overflow_fix(&h);
    let s = start(&h, &wf, &repo, Start::default());
    all_done(&s);
    if settle {
        let settled = h.events_of("DOCUMENT.REVIEW.SETTLED");
        assert_eq!(settled.len(), 1);
        assert_eq!(settled[0]["decision"], "revise");
        assert_eq!(settled[0]["needs_person"], false);
    }
    let fixes = fix_turns(&h);
    assert_eq!(fixes.len(), 1);
    let issues = fixes[0].diagnosis.as_ref().unwrap()["issues"]
        .as_array()
        .unwrap();
    assert_eq!(issues.len(), 2, "{issues:?}");
    assert_eq!(issues[0]["id"], "overflow");
    assert_eq!(issues[1]["id"], "check-ask_completed");
    assert!(issues[1]["description"]
        .as_str()
        .unwrap()
        .contains("Load legacy empty objects"));
    assert_eq!(
        chat.premerge_turns
            .load(std::sync::atomic::Ordering::SeqCst),
        if delay_first { 3 } else { 2 }
    );
    assert_eq!(s["outputs"]["fix_rounds"], 1);
    let fixing = h.events_of("WORKFLOW.RUN.FIXING");
    assert_eq!(fixing.len(), 1);
    assert_eq!(fixing[0]["failed_checks"], json!(["ask_completed"]));
    assert_eq!(fixing[0]["round"], 1);
    assert!(wakes(&h, "run.fixing").is_empty());
    assert!(woken.lock().unwrap().is_empty());
    assert_eq!(
        h.events_of("ORC.MESSAGE.APPENDED")
            .iter()
            .filter(|e| e["kind"] == "run.fixing")
            .count(),
        1
    );
}

#[test]
fn a_second_review_sendback_for_the_same_open_item_does_not_announce_another_round() {
    let (h, repo) = Harness::new().with_git();
    let (wf, _) = review_with_open_item(&h, 2);
    request_overflow_fix(&h);
    report_overflow(&h);
    h.implementer.on(
        ImplementPhase::Fix,
        &[("src/lib.rs", "pub fn ok() { /* fixed again */ }\n")],
    );
    let s = start(&h, &wf, &repo, Start::default());
    all_done(&s);
    let fixes = fix_turns(&h);
    assert_eq!(fixes.len(), 2);
    for fix in fixes {
        let issues = &fix.diagnosis.as_ref().unwrap()["issues"];
        assert_eq!(issues[0]["id"], "overflow");
        assert_eq!(issues[1]["id"], "check-ask_completed");
    }
    assert_eq!(s["outputs"]["fix_rounds"], 1);
    assert_eq!(h.events_of("WORKFLOW.RUN.FIXING").len(), 1);
    assert!(wakes(&h, "run.fixing").is_empty());
    assert_eq!(
        h.events_of("ORC.MESSAGE.APPENDED")
            .iter()
            .filter(|e| e["kind"] == "run.fixing")
            .count(),
        1
    );
}

#[test]
fn an_item_still_open_after_a_combined_fix_does_not_get_a_second_round() {
    let (h, repo) = Harness::new().with_git();
    let (wf, _) = review_with_open_item(&h, usize::MAX);
    request_overflow_fix(&h);
    let s = start(&h, &wf, &repo, Start::default());
    not_done(&h, &wf, &s, &["ask_completed"]);
    assert_eq!(s["completion_check"]["stage"], "before_merge");
    assert_eq!(fix_turns(&h).len(), 1);
    assert!(s["outputs"]["push"].is_null());
}

#[test]
fn an_asked_item_still_open_before_merge_goes_back_to_the_implementer_not_to_the_merge() {
    let (h, repo) = Harness::new().with_git();
    let (wf, chat) = review_with_open_item(&h, 1);
    h.implementer
        .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
    h.implementer.on(
        ImplementPhase::Fix,
        &[("src/lib.rs", "pub fn ok() { /* legacy */ }\n")],
    );
    // Red fails, green passes, the check before merge passes its commands (the asked items
    // don't), the fix round's own run passes, the check before merge passes, then the check
    // on the landed commit.
    h.runner.outcomes(&[false, true, true, true, true, true]);
    let s = start(&h, &wf, &repo, Start::default());
    all_done(&s);
    let fixing = h.events_of("WORKFLOW.RUN.FIXING");
    assert_eq!(fixing.len(), 1, "one automatic round: {fixing:?}");
    assert_eq!(fixing[0]["failed_checks"], json!(["ask_completed"]));
    // The fix turn is told which asked item is open.
    let fixes = fix_turns(&h);
    assert_eq!(fixes.len(), 1);
    let diagnosis = fixes[0].diagnosis.clone().unwrap();
    let issue = &diagnosis["issues"][0];
    assert_eq!(issue["id"], "check-ask_completed", "{diagnosis}");
    assert!(
        issue["description"]
            .as_str()
            .unwrap()
            .contains("Load legacy empty objects"),
        "{diagnosis}"
    );
    // The fix round's event records the open item; the fixed change then passed the check
    // before merge, and the person was never asked.
    let premerge = h.events_of("WORKFLOW.PREMERGE.CHECKED");
    assert_eq!(premerge.len(), 1, "{premerge:?}");
    assert_eq!(premerge[0]["passed"], true, "{premerge:?}");
    assert!(wakes(&h, "run.not_done").is_empty());
    assert!(h.events_of("WORKFLOW.RUN.NOT_DONE").is_empty());
    assert_eq!(
        chat.premerge_turns
            .load(std::sync::atomic::Ordering::SeqCst),
        2,
        "checked once per head"
    );
}

#[test]
fn a_failing_check_and_an_open_asked_item_go_to_the_one_fix_round_together() {
    // Seen in a benchmark run: another check failed before merge, so the asked items were not
    // checked; the one fix round fixed that check only, and the asked item found after it had
    // no round left. Both must reach the same fix round.
    let (h, repo) = Harness::new().with_git();
    let chat = Arc::new(OpenItemBeforeMerge::new(1, false));
    let wf = open_with_chat(&h, chat.clone());
    h.implementer
        .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
    h.implementer.on(
        ImplementPhase::Fix,
        &[("src/lib.rs", "pub fn ok() { /* legacy */ }\n")],
    );
    // Red fails, green passes, the check before merge fails its commands (and the asked items
    // are open), the fix round's own run passes, the check before merge passes, then the check
    // on the landed commit.
    h.runner.outcomes(&[false, true, false, true, true, true]);
    let s = start(&h, &wf, &repo, Start::default());
    all_done(&s);
    let fixing = h.events_of("WORKFLOW.RUN.FIXING");
    assert_eq!(fixing.len(), 1, "one automatic round: {fixing:?}");
    let failed = fixing[0]["failed_checks"].as_array().unwrap().clone();
    assert!(failed.len() >= 2, "{failed:?}");
    assert!(failed.contains(&json!("ask_completed")), "{failed:?}");
    let fixes = fix_turns(&h);
    assert_eq!(fixes.len(), 1);
    let diagnosis = fixes[0].diagnosis.clone().unwrap();
    assert!(
        diagnosis["issues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["id"] == "check-ask_completed"),
        "{diagnosis}"
    );
    assert!(h.events_of("WORKFLOW.RUN.NOT_DONE").is_empty());
}

#[test]
fn an_asked_item_still_open_after_the_fix_round_blocks_the_merge_and_goes_to_the_person() {
    let (h, repo) = Harness::new().with_git();
    let wf = open_with_chat(&h, Arc::new(OpenItemBeforeMerge::new(usize::MAX, false)));
    h.implementer
        .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
    let main_before = git(&repo, &["rev-parse", "HEAD"]);
    h.runner.outcomes(&[false, true, true, true, true]);
    let s = start(&h, &wf, &repo, Start::default());
    not_done(&h, &wf, &s, &["ask_completed"]);
    assert_eq!(s["completion_check"]["stage"], "before_merge", "{s}");
    assert_eq!(
        git(&repo, &["rev-parse", "HEAD"]),
        main_before,
        "nothing merged"
    );
    assert!(s["outputs"]["merge"].is_null(), "{s}");
    assert_eq!(
        fix_turns(&h).len(),
        1,
        "one automatic round, then the person"
    );
}

#[test]
fn an_unreadable_reply_before_merge_does_not_hold_the_merge() {
    let (h, repo) = Harness::new().with_git();
    let chat = Arc::new(OpenItemBeforeMerge::new(0, true));
    let wf = open_with_chat(&h, chat.clone());
    h.implementer
        .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
    h.runner.outcomes(&[false, true, true, true]);
    let s = start(&h, &wf, &repo, Start::default());
    // The check after merge still reads the asked items; plain non-JSON prose before merge
    // falls back without holding the merge (whereas malformed JSON assessments fail closed).
    all_done(&s);
    assert_eq!(
        chat.premerge_turns
            .load(std::sync::atomic::Ordering::SeqCst),
        2,
        "an unreadable early reply must fall back to the usual check"
    );
    assert!(h.events_of("WORKFLOW.RUN.FIXING").is_empty());
}

#[test]
fn a_slow_early_read_delays_the_normal_check_only_up_to_the_limit_and_shares_no_turn_key() {
    #[derive(Debug)]
    struct SlowRead {
        keys: std::sync::Mutex<Vec<String>>,
        fallback: std::sync::Condvar,
    }

    impl ChatModel for SlowRead {
        fn reply(&self, req: &ChatRequest) -> Result<ChatReply, PortError> {
            if req.prompt.starts_with("Check before merge.") {
                let mut keys = self.keys.lock().unwrap();
                keys.push(req.workflow_id.clone().unwrap());
                if keys.len() == 1 {
                    let (_keys, timeout) = self
                        .fallback
                        .wait_timeout_while(keys, std::time::Duration::from_secs(15), |k| {
                            k.len() == 1
                        })
                        .unwrap();
                    assert!(
                        !timeout.timed_out(),
                        "push waited past the limit for the early read"
                    );
                } else {
                    self.fallback.notify_all();
                }
            }
            ClaimsDone.reply(req)
        }
    }

    let (h, repo) = Harness::new().with_git();
    let chat = Arc::new(SlowRead {
        keys: Default::default(),
        fallback: Default::default(),
    });
    let mut cfg = h.config();
    cfg.ports.chat = chat.clone();
    cfg.limits.early_read_wait = std::time::Duration::from_millis(200);
    let wf = open_with_config(&h, cfg);
    h.implementer
        .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
    h.runner.outcomes(&[false, true, true, true]);
    all_done(&start(&h, &wf, &repo, Start::default()));
    let keys = chat.keys.lock().unwrap();
    assert_eq!(keys.len(), 2);
    assert_ne!(keys[0], keys[1]);
}

#[test]
fn push_uses_the_early_read_of_the_same_change_instead_of_starting_again() {
    // i36a: review finished before the read it started; push stopped that read and
    // read again from the start, which took two more minutes.
    type Stops = Arc<(std::sync::Mutex<Vec<String>>, std::sync::Condvar)>;

    #[derive(Debug)]
    struct RecordStops {
        agent: Arc<ScriptedAgent>,
        stops: Stops,
    }

    impl Agent for RecordStops {
        fn cancel(&self, workflow: &str) {
            let (stopped, signal) = &*self.stops;
            stopped.lock().unwrap().push(workflow.to_owned());
            signal.notify_all();
            self.agent.cancel(workflow);
        }

        fn run(&self, req: &AgentRequest) -> Result<AgentOutput, PortError> {
            self.agent.run(req)
        }
    }

    #[derive(Debug)]
    struct LateRead {
        keys: std::sync::Mutex<Vec<String>>,
        stops: Stops,
    }

    impl ChatModel for LateRead {
        fn reply(&self, req: &ChatRequest) -> Result<ChatReply, PortError> {
            if req.prompt.starts_with("Check before merge.") {
                let key = req.workflow_id.clone().unwrap();
                self.keys.lock().unwrap().push(key.clone());
                // Still reading when review ends and push starts: finish after 3 s
                // unless push stops this read first.
                let (stopped, signal) = &*self.stops;
                drop(
                    signal
                        .wait_timeout_while(
                            stopped.lock().unwrap(),
                            std::time::Duration::from_secs(3),
                            |s| !s.contains(&key),
                        )
                        .unwrap(),
                );
            }
            ClaimsDone.reply(req)
        }
    }

    let (h, repo) = Harness::new().with_git();
    let stops: Stops = Default::default();
    let chat = Arc::new(LateRead {
        keys: Default::default(),
        stops: stops.clone(),
    });
    let mut cfg = h.config();
    cfg.ports.chat = chat.clone();
    cfg.ports.agent = Arc::new(RecordStops {
        agent: h.agent.clone(),
        stops: stops.clone(),
    });
    let wf = open_with_config(&h, cfg);
    h.implementer
        .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
    h.runner.outcomes(&[false, true, true, true]);
    all_done(&start(&h, &wf, &repo, Start::default()));
    let keys = chat.keys.lock().unwrap();
    assert_eq!(
        keys.len(),
        1,
        "push read again instead of using the early read: {keys:?}"
    );
    assert!(keys[0].ends_with(":premerge-ask:review"), "{keys:?}");
    assert!(
        !stops.0.lock().unwrap().contains(&keys[0]),
        "push stopped the early read"
    );
}

// Gridcalc. Both formulas are requested, but only one is also an input. Mutating
// the other formula's expected value fails the test, as it would in the real suite.
const SORT_TEST: &str = "test('ac1_sort', () => {\n  const out = sort({ D4: '=B4*C4' });\n  assert.equal(out.D4, '=B4*C4');\n  assert.equal(out.D2, '=B2*C2');\n});\n";
const CARRIED: &str = "WORKFLOW.COMPLETION.OVERRIDE_CARRIED";

#[derive(Debug)]
struct SortRunner(Arc<tamma_workflows::ports::ScriptedRunner>);

impl tamma_workflows::ports::CommandRunner for SortRunner {
    fn run(
        &self,
        cwd: &Path,
        argv: &[String],
        timeout: std::time::Duration,
    ) -> tamma_workflows::ports::CommandOutcome {
        let mut result = self.0.run(cwd, argv, timeout);
        if let Ok(test) = std::fs::read_to_string(cwd.join("test/sort.test.js")) {
            if !test.contains("out.D2, '=B2*C2'")
                || !(test.contains("out.D4, '=B4*C4'") || test.contains("out.D4, expected"))
            {
                result.exit_code = Some(1);
                result.output_tail = "test result: FAILED. 0 passed; 1 failed".into();
            }
        }
        result
    }

    fn is_confined(&self) -> bool {
        self.0.is_confined()
    }
}

fn sort_run() -> (Harness, std::path::PathBuf) {
    sort_run_with(SORT_TEST)
}

/// A sort run whose test file is `test`.
fn sort_run_with(test: &str) -> (Harness, std::path::PathBuf) {
    let (mut h, repo) = Harness::new().with_git();
    h.test_runner = Some(Arc::new(SortRunner(h.runner.clone())));
    h.implementer.on(
        ImplementPhase::Green,
        &[
            ("src/lib.rs", "pub fn sort() {}\n"),
            ("test/sort.test.js", test),
        ],
    );
    h.runner.outcomes(&[false]);
    (h, repo)
}

fn wait_for_formula(h: &Harness, wf: &Workflows, repo: &Path) -> String {
    let requirements = seed_requirements(
        h,
        "# Requirements\n\n## Acceptance criteria\n\n- AC-1: Show exactly '=B4*C4' and '=B2*C2' after sorting.\n",
    );
    let held = start(
        h,
        wf,
        repo,
        Start {
            requirements: Some(requirements),
            ..Start::default()
        },
    );
    let id = id_of(&held);
    assert_eq!(held["status"], "escalated", "{held}");
    assert_eq!(failed(&held), ["exact_strings"]);
    assert!(
        fix_turns(h).is_empty(),
        "an open item must not trigger a fix until acceptance"
    );
    let proofs = &evidence(h, &id)["exact_proofs"];
    assert_eq!(proofs[0]["verdict"], "input_also_holds", "{proofs}");
    assert_eq!(proofs[1]["verdict"], "proven", "{proofs}");
    wf.workflow_ask_person(&json!({"workflow_id": id})).unwrap();
    id
}

/// #966 review: the mutation sweep of a completion check that the load gate turned away at
/// shutdown is not a failed check: the run is left as it is, and checked after the restart.
#[test]
fn a_sweep_the_gate_turned_away_at_shutdown_is_checked_after_the_restart() {
    let (h, repo) = sort_run();
    let wf = open(&h);
    wf.set_load_gate(Arc::new(common::CalmMachine));
    wf.close_load_gate();
    let requirements = seed_requirements(
        &h,
        "# Requirements\n\n## Acceptance criteria\n\n- AC-1: Show exactly '=B4*C4' and '=B2*C2' after sorting.\n",
    );
    let stopped = start(
        &h,
        &wf,
        &repo,
        Start {
            requirements: Some(requirements),
            ..Start::default()
        },
    );
    let id = id_of(&stopped);
    assert_eq!(stopped["status"], "running", "{stopped}");
    // The stop returns before the check is recorded.
    assert!(stopped["completion_check"].is_null(), "{stopped}");
    let kept: Option<String> = db(&h)
        .query_row(
            "SELECT json_extract(outputs, '$.done_evidence') FROM workflows WHERE workflow_id = ?1",
            [&id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(kept, None, "nothing was checked");
    drop(wf);

    let wf = open(&h);
    wf.recover().unwrap();
    let held = status(&wf, &id);
    assert_eq!(held["status"], "escalated", "{held}");
    assert_eq!(failed(&held), ["exact_strings"]);
    let proofs = &evidence(&h, &id)["exact_proofs"];
    assert_eq!(proofs[1]["verdict"], "proven", "{proofs}");
}

/// #966 review and re-review: whichever sweep the shutdown stops, the check is not failed: the
/// run is left running for the restart, and no heavy step runs after the stopped one. The test
/// holds both formulas only in what it expects, so the check before merge proves them with a
/// sweep and the run goes on, unheld, to the completion check on the landed commit, which
/// reads the gate for its own sweep (reusing the proofs). Every heavy step is stopped in turn;
/// the stops that hit a sweep are told apart by whether any mutation was recorded yet.
#[test]
fn every_sweep_the_gate_turns_away_at_shutdown_leaves_its_check_for_the_restart() {
    let test = SORT_TEST.replace("D4: '=B4*C4'", "D4: 'x'");
    let (mut before_merge, mut landed) = (0, 0);
    for at in 1.. {
        let (h, repo) = sort_run_with(&test);
        let wf = open(&h);
        let machine = ClosingMachine::install(&wf, at);
        let requirements = seed_requirements(
            &h,
            "# Requirements\n\n## Acceptance criteria\n\n- AC-1: Show exactly '=B4*C4' and '=B2*C2' after sorting.\n",
        );
        let run = start(
            &h,
            &wf,
            &repo,
            Start {
                requirements: Some(requirements),
                ..Start::default()
            },
        );
        machine.disarm();
        if machine.reads() < at {
            // The run made fewer heavy steps than `at`: each one was stopped once.
            all_done(&run);
            break;
        }
        assert_eq!(
            machine.reads(),
            at,
            "a heavy step ran after the shutdown: {at}"
        );
        assert_eq!(run["status"], "running", "step {at}: {run}");
        // A stopped step returns before its check is recorded: nothing failed, nothing kept.
        assert!(run["completion_check"].is_null(), "step {at}: {run}");
        // The stop is the first closed event: the gate is closed for good after it.
        let swept = h
            .events_of(tamma_workflows::machine::HELD_EVENT)
            .iter()
            .find(|e| e["outcome"] == "closed")
            .is_some_and(|e| e["step"] == "mutation_run");
        if swept {
            if h.events_of("WORKFLOW.EXACT_STRING.MUTATED").is_empty() {
                before_merge += 1;
            } else {
                landed += 1;
            }
        }
    }
    assert!(
        before_merge >= 1,
        "the check before merge's sweep was never stopped"
    );
    assert!(landed >= 1, "the landed check's sweep was never stopped");
}

#[test]
fn the_same_input_formula_carries_after_the_asked_item_fix() {
    let (h, repo) = sort_run();
    let (wf, chat) = review_with_open_item(&h, 1);
    h.implementer.on(
        ImplementPhase::Fix,
        &[("src/lib.rs", "pub fn sort() { /* fixed */ }\n")],
    );
    let id = wait_for_formula(&h, &wf, &repo);
    let done = answer(&wf, &id, "accept", "Checked the formula.");
    all_done(&done);
    let original = h.events_of(tamma_workflows::completion::OVERRIDE_EVENT);
    let carried = h.events_of(CARRIED);
    assert_eq!(original.len(), 1);
    assert_eq!(carried.len(), 1);
    assert_eq!(carried[0]["from_revision"], original[0]["revision"]);
    assert_eq!(carried[0]["revision"], done["outputs"]["implement"]["head"]);
    assert_ne!(carried[0]["revision"], original[0]["revision"]);
    for key in [
        "workflow_id",
        "generation",
        "bookmark_id",
        "principal",
        "overridden_checks",
    ] {
        assert_eq!(carried[0][key], original[0][key], "{key}");
    }
    assert!(!carried[0].to_string().contains("=B4*C4"));
    assert_eq!(
        done["completion_check"]["overridden_checks"],
        json!(["exact_strings"])
    );
    assert_eq!(
        done["completion_check"]["overrides"][0]["bookmark_id"],
        original[0]["bookmark_id"]
    );
    let fixes = h.events_of("WORKFLOW.RUN.FIXING");
    assert_eq!(fixes.len(), 1);
    assert_eq!(fixes[0]["failed_checks"], json!(["ask_completed"]));
    assert_eq!(
        chat.premerge_turns
            .load(std::sync::atomic::Ordering::SeqCst),
        2,
        "one read per head"
    );
    let events = h.event_types();
    let at = |name| events.iter().position(|e| e == name).unwrap();
    assert!(at(tamma_workflows::completion::OVERRIDE_EVENT) < at("WORKFLOW.RUN.FIXING"));
    assert!(at("WORKFLOW.RUN.FIXING") < at(CARRIED));
}

#[test]
fn a_different_input_formula_needs_another_decision() {
    let (h, repo) = sort_run();
    let (wf, _) = review_with_open_item(&h, 1);
    let other = SORT_TEST.replace("D4: '=B4*C4'", "D2: '=B2*C2'");
    h.implementer
        .on(ImplementPhase::Fix, &[("test/sort.test.js", &other)]);
    let id = wait_for_formula(&h, &wf, &repo);
    let held = answer(&wf, &id, "accept", "");
    assert_eq!(held["status"], "escalated", "{held}");
    assert_eq!(failed(&held), ["exact_strings"]);
    let proofs = &evidence(&h, &id)["exact_proofs"];
    assert_eq!(proofs[0]["verdict"], "proven", "{proofs}");
    assert_eq!(proofs[1]["verdict"], "input_also_holds", "{proofs}");
    assert!(h.events_of(CARRIED).is_empty());
}

#[test]
fn an_unproven_literal_in_the_fixed_code_needs_another_decision() {
    let (h, repo) = sort_run();
    let (wf, _) = review_with_open_item(&h, 1);
    h.implementer.on(
        ImplementPhase::Fix,
        &[("src/formula.js", "export const value = '=B4*C4';\n")],
    );
    let id = wait_for_formula(&h, &wf, &repo);
    let held = answer(&wf, &id, "accept", "");
    assert_eq!(held["status"], "escalated", "{held}");
    assert_eq!(failed(&held), ["exact_strings"]);
    assert_eq!(
        evidence(&h, &id)["exact_proofs"][0]["verdict"],
        "not_proven"
    );
    assert!(h.events_of(CARRIED).is_empty());
}

#[test]
fn a_missing_formula_after_the_fix_needs_another_decision() {
    let (h, repo) = sort_run();
    let (wf, _) = review_with_open_item(&h, 1);
    let missing = SORT_TEST.replace("'=B4*C4'", "expected");
    h.implementer
        .on(ImplementPhase::Fix, &[("test/sort.test.js", &missing)]);
    let id = wait_for_formula(&h, &wf, &repo);
    let held = answer(&wf, &id, "accept", "");
    assert_eq!(held["status"], "escalated", "{held}");
    assert_eq!(failed(&held), ["exact_strings"]);
    assert_eq!(evidence(&h, &id)["exact_proofs"][0]["verdict"], "not_found");
    assert!(h.events_of(CARRIED).is_empty());
}

#[test]
fn another_open_item_after_the_fix_prevents_carrying_the_formula() {
    let (h, repo) = sort_run();
    let (wf, _) = review_with_open_item(&h, 2);
    h.implementer.on(
        ImplementPhase::Fix,
        &[("src/lib.rs", "pub fn sort() { /* tried */ }\n")],
    );
    let id = wait_for_formula(&h, &wf, &repo);
    let held = answer(&wf, &id, "accept", "");
    assert_eq!(held["status"], "escalated", "{held}");
    assert_eq!(failed(&held), ["exact_strings", "ask_completed"]);
    assert!(h.events_of(CARRIED).is_empty());
}

#[test]
fn a_changed_request_during_the_formula_wait_discards_a_ready_read() {
    let (h, repo) = sort_run();
    let (wf, chat) = review_with_open_item(&h, 1);
    let id = wait_for_formula(&h, &wf, &repo);
    db(&h)
        .execute(
            "INSERT INTO completion_inputs (workflow_id, input_id, text, created_at)
         VALUES (?1, 'later', 'Only sort visible rows.', '2026-12-13')",
            [&id],
        )
        .unwrap();
    let done = answer(&wf, &id, "accept", "");
    all_done(&done);
    assert!(
        fix_turns(&h).is_empty(),
        "the old request alone had an open item"
    );
    assert_eq!(
        chat.premerge_turns
            .load(std::sync::atomic::Ordering::SeqCst),
        2
    );
}

/// Make the review reply unusable so the gate must start a read of its own.
/// Only that turn reports an open item. A duplicate read would lose the gap.
#[derive(Debug)]
struct FormulaReader {
    agent: Arc<ScriptedAgent>,
    implementer: Arc<tamma_workflows::ports::ScriptedImplementer>,
    commits: std::sync::Mutex<Vec<String>>,
    finished: std::sync::mpsc::Sender<()>,
    review_done: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
    started: std::sync::mpsc::Sender<String>,
    release: std::sync::mpsc::Sender<()>,
    wait: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
    stopped: std::sync::Mutex<Vec<String>>,
}

impl Agent for FormulaReader {
    fn run(&self, req: &AgentRequest) -> Result<AgentOutput, PortError> {
        if req.subject.as_ref().is_some_and(|s| s.kind == "diff") {
            self.review_done
                .lock()
                .unwrap()
                .recv_timeout(std::time::Duration::from_secs(10))
                .unwrap();
        }
        self.agent.run(req)
    }

    fn end_drive(&self, key: &str) {
        if key.contains(":premerge-ask:") {
            let _ = self.finished.send(());
        }
    }

    fn cancel(&self, key: &str) {
        if key.contains(":premerge-ask") {
            self.stopped.lock().unwrap().push(key.to_owned());
            let _ = self.release.send(());
            assert!(
                self.implementer
                    .calls()
                    .iter()
                    .all(|c| c.phase != ImplementPhase::Fix),
                "stop the old reader before the checkout is edited"
            );
        }
    }
}

impl ChatModel for FormulaReader {
    fn reply(&self, req: &ChatRequest) -> Result<ChatReply, PortError> {
        if req.prompt.starts_with("Check before merge.") {
            let (_, raw) = req.prompt.split_once("Evidence:\n").unwrap();
            let data: Value = serde_json::from_str(raw).unwrap();
            let turn = {
                let mut commits = self.commits.lock().unwrap();
                commits.push(data["change_commit"].as_str().unwrap().to_owned());
                commits.len()
            };
            if turn == 1 {
                return Err(PortError::retryable("Missing review read"));
            }
            if turn == 2 {
                self.started.send(req.workflow_id.clone().unwrap()).unwrap();
                self.wait
                    .lock()
                    .unwrap()
                    .recv_timeout(std::time::Duration::from_secs(20))
                    .unwrap();
                return OpenItemBeforeMerge::new(1, false).reply(req);
            }
        }
        ClaimsDone.reply(req)
    }
}

fn waiting_read(h: &Harness, repo: &Path) -> (Workflows, String, Arc<FormulaReader>, String) {
    let (started, reading) = std::sync::mpsc::channel();
    let (release, wait) = std::sync::mpsc::channel();
    let (finished, review_done) = std::sync::mpsc::channel();
    let reader = Arc::new(FormulaReader {
        agent: h.agent.clone(),
        implementer: h.implementer.clone(),
        commits: Default::default(),
        finished,
        review_done: review_done.into(),
        started,
        release,
        wait: wait.into(),
        stopped: Default::default(),
    });
    let mut cfg = h.config();
    cfg.ports.agent = reader.clone();
    cfg.ports.chat = reader.clone();
    let wf = open_with_config(h, cfg);
    h.implementer.on(
        ImplementPhase::Fix,
        &[("src/lib.rs", "pub fn sort() { /* fixed */ }\n")],
    );
    let id = wait_for_formula(h, &wf, repo);
    let key = reading
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("read starts before the person answers");
    assert!(h
        .events_of(tamma_workflows::completion::OVERRIDE_EVENT)
        .is_empty());
    (wf, id, reader, key)
}

#[test]
fn accepting_the_formula_uses_the_in_flight_read_then_reads_the_fixed_head() {
    let (h, repo) = sort_run();
    let (wf, id, reader, _) = waiting_read(&h, &repo);
    let calls = h.runner.calls().len();
    let done = std::thread::scope(|scope| {
        let accept = scope.spawn(|| answer(&wf, &id, "accept", ""));
        // Keep the read in flight through acceptance and the new command check.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while h.runner.calls().len() == calls {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(
            h.events_of(tamma_workflows::completion::OVERRIDE_EVENT)
                .len(),
            1
        );
        assert!(reader
            .review_done
            .lock()
            .unwrap()
            .recv_timeout(std::time::Duration::from_millis(300))
            .is_err());
        reader.release.send(()).unwrap();
        accept.join().unwrap()
    });
    all_done(&done);
    assert!(reader.stopped.lock().unwrap().is_empty());
    assert_eq!(
        h.events_of("WORKFLOW.RUN.FIXING")[0]["failed_checks"],
        json!(["ask_completed"])
    );
    let commits = reader.commits.lock().unwrap();
    assert_eq!(commits.len(), 3, "{commits:?}");
    assert_eq!(commits[0], commits[1]);
    assert_ne!(commits[1], commits[2]);
    assert_eq!(commits[2], done["outputs"]["implement"]["head"]);
}

#[test]
fn cancelling_while_the_formula_waits_stops_the_read() {
    let (h, repo) = sort_run();
    let (wf, id, reader, key) = waiting_read(&h, &repo);
    wf.workflow_cancel(json!({"workflow_id": id}), "local:test")
        .unwrap();
    assert_eq!(reader.stopped.lock().unwrap().as_slice(), [key]);
    assert_eq!(status(&wf, &id)["status"], "cancelled");
    assert!(h.events_of("WORKFLOW.RUN.FIXING").is_empty());
}

#[test]
fn sending_the_formula_back_discards_the_old_read() {
    let (h, repo) = sort_run();
    let (wf, id, reader, key) = waiting_read(&h, &repo);
    let held = answer(&wf, &id, "request_revision", "Check the setup again.");
    assert_eq!(failed(&held), ["exact_strings"]);
    assert_eq!(reader.stopped.lock().unwrap().as_slice(), [key]);
    wf.workflow_ask_person(&json!({"workflow_id": id})).unwrap();
    let done = answer(&wf, &id, "accept", "");
    all_done(&done);
    let fixes = h.events_of("WORKFLOW.RUN.FIXING");
    assert_eq!(fixes.len(), 1, "only the person's send-back: {fixes:?}");
    assert_eq!(fixes[0]["failed_checks"], json!(["exact_strings"]));
    let commits = reader.commits.lock().unwrap();
    assert_ne!(commits[1], commits[2]);
    assert_eq!(commits[2], done["outputs"]["implement"]["head"]);
}

/// How long the checkout-lifetime tests wait for the run's next step (the diff review starting,
/// the read starting, cleanup finishing). The test waits on the step itself; this only bounds a
/// run that has stopped. The fallback case reaches its diff review after a fix round: 2.4 s
/// alone and up to 8.7 s beside the other tests of this file (load average 20 to 35). In a
/// workspace run at a load average near 120 it went past the old 20 s.
const STEP_WAIT: std::time::Duration = std::time::Duration::from_secs(120);

/// The diff reviewer waits until cancelled or released by the test.
#[derive(Debug)]
struct ReviewHeldUntilCancel {
    agent: Arc<ScriptedAgent>,
    reviewing: std::sync::Mutex<std::sync::mpsc::Sender<()>>,
    cancelled: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
    cancel_tx: Option<std::sync::mpsc::Sender<()>>,
    stopped: std::sync::Mutex<Vec<String>>,
}

impl Agent for ReviewHeldUntilCancel {
    fn cancel(&self, workflow: &str) {
        self.stopped.lock().unwrap().push(workflow.to_owned());
        if let Some(tx) = &self.cancel_tx {
            let _ = tx.send(());
        }
    }
    fn run(&self, req: &AgentRequest) -> Result<AgentOutput, PortError> {
        if req.subject.as_ref().is_some_and(|s| s.kind == "diff") {
            self.reviewing.lock().unwrap().send(()).unwrap();
            let _ = self.cancelled.lock().unwrap().recv_timeout(STEP_WAIT);
        }
        self.agent.run(req)
    }
}

/// Hold the early read, or fail it and hold the ordinary read instead.
#[derive(Debug)]
struct HeldRead {
    fallback: bool,
    started: std::sync::mpsc::Sender<(String, std::path::PathBuf)>,
    finish: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
    cwd_still_there_at_end: std::sync::Mutex<Option<bool>>,
}

impl ChatModel for HeldRead {
    fn reply(&self, req: &ChatRequest) -> Result<ChatReply, PortError> {
        if req.prompt.starts_with("Check before merge.") {
            let early = req
                .workflow_id
                .as_deref()
                .unwrap()
                .contains(":premerge-ask:");
            if early && self.fallback {
                return Err(PortError::retryable("The early turn failed."));
            }
            if !early && !self.fallback {
                return ClaimsDone.reply(req);
            }
            self.started
                .send((req.workflow_id.clone().unwrap(), req.cwd.clone().unwrap()))
                .unwrap();
            let _ = self.finish.lock().unwrap().recv_timeout(STEP_WAIT);
            *self.cwd_still_there_at_end.lock().unwrap() =
                Some(req.cwd.as_deref().is_some_and(Path::exists));
        }
        ClaimsDone.reply(req)
    }
}

#[test]
fn a_cancelled_run_does_not_remove_the_checkout_under_a_running_early_read() {
    check_checkout_lifetime(CheckoutCase::Cancel);
}

#[test]
fn cancellation_stops_the_early_read_before_the_foreground_driver_returns() {
    check_checkout_lifetime(CheckoutCase::CancelWhileReviewHeld);
}

#[test]
fn cancellation_stops_the_fallback_read_during_a_review_sendback() {
    check_checkout_lifetime(CheckoutCase::CancelFallback);
}

#[test]
fn a_failed_run_cleans_up_after_the_early_read_exits() {
    check_checkout_lifetime(CheckoutCase::Fail);
}

#[test]
fn a_merged_run_cleans_up_after_the_early_read_exits() {
    check_checkout_lifetime(CheckoutCase::Merge);
}

#[test]
fn a_deferred_checkout_removal_failure_is_visible_on_the_merged_run() {
    check_checkout_lifetime(CheckoutCase::DirtyAfterMerge);
}

enum CheckoutCase {
    Cancel,
    CancelWhileReviewHeld,
    CancelFallback,
    Fail,
    Merge,
    DirtyAfterMerge,
}

fn check_checkout_lifetime(case: CheckoutCase) {
    use tamma_workflows::ports::{EffectRequest, Forge, NoForge};
    use CheckoutCase::*;
    let expected = match case {
        Cancel | CancelWhileReviewHeld | CancelFallback => "cancelled",
        Fail => "failed",
        Merge | DirtyAfterMerge => "completed",
    };
    let fallback = matches!(case, CancelFallback);
    // Include the checkout id so a successful merge, like the real forge, removes it.
    #[derive(Debug)]
    struct MergeWithCheckout;
    impl Forge for MergeWithCheckout {
        fn skip(&self, req: &EffectRequest) -> Result<Option<Value>, PortError> {
            LocalMergeForge.skip(req)
        }
        fn perform(&self, req: &EffectRequest) -> Result<Value, PortError> {
            let mut receipt = LocalMergeForge.perform(req)?;
            receipt["worktree_id"] = json!(req.worktree_id);
            Ok(receipt)
        }
        fn reconcile(&self, _: &str) -> Option<Value> {
            None
        }
        fn try_has_remote(&self, _repo: &std::path::Path) -> Result<bool, PortError> {
            Ok(false)
        }
    }

    let (h, repo) = Harness::new().with_git();
    let (reviewing_tx, reviewing_rx) = std::sync::mpsc::channel();
    let (cancel_tx, cancel_rx) = std::sync::mpsc::channel();
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let (finish_tx, finish_rx) = std::sync::mpsc::channel();
    let chat = Arc::new(HeldRead {
        fallback,
        started: started_tx,
        finish: finish_rx.into(),
        cwd_still_there_at_end: None.into(),
    });
    let mut cfg = h.config();
    let agent = Arc::new(ReviewHeldUntilCancel {
        agent: h.agent.clone(),
        reviewing: reviewing_tx.into(),
        cancelled: cancel_rx.into(),
        cancel_tx: (!matches!(case, CancelWhileReviewHeld)).then(|| cancel_tx.clone()),
        stopped: Default::default(),
    });
    cfg.ports.agent = agent.clone();
    // These cases test who stops the early read and when its checkout goes, so push
    // does not wait for it.
    cfg.limits.early_read_wait = std::time::Duration::ZERO;
    cfg.ports.forge = if expected == "failed" {
        Arc::new(NoForge)
    } else {
        Arc::new(MergeWithCheckout)
    };
    cfg.ports.chat = chat.clone();
    let wf = Arc::new(open_with_ports(&h, cfg));
    if fallback {
        request_overflow_fix(&h);
    } else {
        h.implementer
            .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
        h.runner.outcomes(&[false, true, true, true]);
    }
    let run = {
        let wf = wf.clone();
        let repo = repo.clone();
        std::thread::spawn(move || {
            wf.set_project_config(Arc::new(|_| {
                Ok(json!({"test_command": ["cargo", "test"], "confirmed_commands": [["cargo", "test"]]}))
            }));
            wf.workflow_start(
                json!({
                    "definition_id": "adl.issue-to-pr",
                    "issue_id": "ISSUE-DONE-1",
                    "project_id": "shop",
                    "repo_path": repo.to_string_lossy(),
                    "brief": "Fix pageCount.",
                    "input": {"original_request": "Fix pageCount."},
                    "test_command": ["cargo", "test"],
                }),
                "local:test",
            )
        })
    };
    let t = STEP_WAIT;
    reviewing_rx
        .recv_timeout(t)
        .expect("the diff review started");
    if fallback {
        cancel_tx.send(()).unwrap();
    }
    let (key, cwd) = started_rx
        .recv_timeout(t)
        .expect("the read started in the run's checkout");
    assert!(cwd.exists());
    let id: String = db(&h)
        .query_row("SELECT workflow_id FROM workflows", [], |r| r.get(0))
        .unwrap();
    if expected == "cancelled" {
        wf.workflow_cancel(json!({"workflow_id": id}), "local:test")
            .unwrap();
        if matches!(case, CancelWhileReviewHeld) {
            // Keep the reviewer in its turn so cleanup on driver exit cannot
            // supply the cancellation we expect from workflow_cancel itself.
            assert!(!run.is_finished());
            let stopped = agent.stopped.lock().unwrap().contains(&key);
            cancel_tx.send(()).unwrap();
            assert!(
                stopped,
                "the early read was not stopped while the reviewer was held"
            );
        }
    } else {
        cancel_tx.send(()).unwrap();
    }
    // Only the fallback runs on the foreground driver.
    if fallback {
        assert!(cwd.exists());
        finish_tx.send(()).unwrap();
    }
    let result = run.join().unwrap().unwrap();
    assert_eq!(result["status"], expected, "{result}");
    assert!(
        agent.stopped.lock().unwrap().contains(&key),
        "the read must receive cancellation on its own key"
    );
    // A change after the merge makes real Git cleanup refuse removal. Driver exit
    // processes the checkout before the run's deferred temporary folder cleanup.
    let tmp = h.base.join("state/workflows/runs").join(&id).join("tmp");
    let retained = cwd.join("local-note.txt");
    if matches!(case, DirtyAfterMerge) {
        std::fs::write(&retained, "Keep this change").unwrap();
        std::fs::create_dir_all(&tmp).unwrap();
    }
    // The read's turn is still in flight: its checkout must still be there, or the turn
    // must have been stopped first.
    if !fallback {
        assert!(
            cwd.exists(),
            "the {expected} run's checkout was removed under a model turn still reading it"
        );
        finish_tx.send(()).unwrap();
    }
    let deadline = std::time::Instant::now() + t;
    let cleanup_pending = || match case {
        DirtyAfterMerge => tmp.exists(),
        _ => {
            cwd.exists()
                || (expected == "cancelled" && h.events_of("WORKFLOW.CLEANUP.RECORDED").is_empty())
        }
    };
    while cleanup_pending() {
        assert!(
            std::time::Instant::now() < deadline,
            "checkout cleanup did not finish"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(*chat.cwd_still_there_at_end.lock().unwrap(), Some(true));
    if matches!(case, DirtyAfterMerge) {
        assert_eq!(
            std::fs::read_to_string(retained).unwrap(),
            "Keep this change"
        );
        let saved = status(&wf, &id);
        all_done(&saved);
        let cleanup = &saved["escalation"]["cleanup"];
        assert_eq!(cleanup["outcome"], "kept", "{cleanup}");
        assert!(cleanup["message"]
            .as_str()
            .unwrap()
            .contains("Cleanup needs attention"));
        assert!(cleanup["error"]
            .as_str()
            .unwrap()
            .contains("uncommitted changes"));
        let history = h.events_of("WORKFLOW.CLEANUP.RECORDED");
        assert_eq!(history.len(), 1);
        assert_eq!(history[0]["status"], "completed");
        assert_eq!(history[0]["message"], cleanup["message"]);
        assert!(!history[0].to_string().contains(cwd.to_str().unwrap()));
    }
}

// --- The read after merge reuses the read before merge of the same code. -------------------

/// [`ClaimsDone`], counting the turns of the check before merge and of the one after it.
#[derive(Debug, Default)]
struct CountsChecks {
    premerge: std::sync::atomic::AtomicUsize,
    completion: std::sync::atomic::AtomicUsize,
    /// Answer the check before merge in the older shape: items only, no plan tasks or goal.
    items_only_before_merge: bool,
}

impl ChatModel for CountsChecks {
    fn reply(&self, req: &ChatRequest) -> Result<ChatReply, PortError> {
        use std::sync::atomic::Ordering;
        let key = req.workflow_id.as_deref().unwrap_or_default();
        // The read before merge runs during review (`:premerge-ask:review`) or at push.
        if key.contains(":premerge-ask") {
            self.premerge.fetch_add(1, Ordering::SeqCst);
            if self.items_only_before_merge {
                let (_, raw) = req.prompt.split_once("Evidence:\n").unwrap();
                let ev: Value = serde_json::from_str(raw).unwrap();
                let groups: Vec<Value> = ev["sources"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|_| json!([{"text": "Everything asked for", "done": true}]))
                    .collect();
                return Ok(ChatReply {
                    models: Default::default(),
                    text: json!({"sources": groups}).to_string(),
                    tool_calls: vec![],
                    provider_instance_id: Some("tamma-chat".into()),
                    output_tokens: 8,
                });
            }
        } else if key.ends_with(":completion") {
            self.completion.fetch_add(1, Ordering::SeqCst);
        }
        ClaimsDone.reply(req)
    }
}

#[test]
fn the_check_after_merge_reuses_the_read_before_merge_when_the_merged_code_is_the_same() {
    use std::sync::atomic::Ordering;
    let (h, repo) = Harness::new().with_git();
    let chat = Arc::new(CountsChecks::default());
    let wf = open_with_chat(&h, chat.clone());
    h.implementer
        .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
    h.runner.outcomes(&[false, true, true, true, true]);
    let s = start(&h, &wf, &repo, Start::default());
    all_done(&s);
    assert_eq!(chat.premerge.load(Ordering::SeqCst), 1, "{s}");
    assert_eq!(
        chat.completion.load(Ordering::SeqCst),
        0,
        "the merged code was read before merge; no second read: {s}"
    );
    assert_eq!(check(&s, "ask_completed")["ok"], true, "{s}");
}

#[test]
fn the_check_after_merge_reads_again_when_the_read_before_merge_left_out_plan_tasks() {
    use std::sync::atomic::Ordering;
    let (h, repo) = Harness::new().with_git();
    let chat = Arc::new(CountsChecks {
        items_only_before_merge: true,
        ..Default::default()
    });
    let wf = open_with_chat(&h, chat.clone());
    h.implementer
        .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
    h.runner.outcomes(&[false, true, true, true, true]);
    let s = start(&h, &wf, &repo, Start::default());
    all_done(&s);
    assert_eq!(chat.completion.load(Ordering::SeqCst), 1, "{s}");
}

#[derive(Debug, Clone, Copy)]
enum JudgeBehavior {
    Approve,
    ApproveWithLocalActions,
    ApproveMissingLocalActions,
    ApproveWithToolCall,
    Reject,
    Error,
    Malformed,
    Empty,
    Raw(&'static str),
}

#[derive(Debug)]
struct CustomAskChat {
    items: Vec<Value>,
    judge: JudgeBehavior,
    ask_sessions: std::sync::Mutex<Vec<Option<String>>>,
    judge_calls: std::sync::Mutex<Vec<(Option<String>, Value)>>,
}

impl CustomAskChat {
    fn new(items: Vec<Value>, judge: JudgeBehavior) -> Self {
        Self {
            items,
            judge,
            ask_sessions: std::sync::Mutex::new(Vec::new()),
            judge_calls: std::sync::Mutex::new(Vec::new()),
        }
    }

    fn judge_calls(&self) -> Vec<(Option<String>, Value)> {
        self.judge_calls.lock().unwrap().clone()
    }

    fn ask_sessions(&self) -> Vec<Option<String>> {
        self.ask_sessions.lock().unwrap().clone()
    }
}

impl ChatModel for CustomAskChat {
    fn reply(&self, req: &ChatRequest) -> Result<ChatReply, PortError> {
        if let Some((_, raw)) = req
            .prompt
            .starts_with("Independent outside-verification check.")
            .then(|| req.prompt.split_once("Data:\n"))
            .flatten()
        {
            let data: Value = serde_json::from_str(raw).unwrap();
            self.judge_calls
                .lock()
                .unwrap()
                .push((req.workflow_id.clone(), data));
            let (text, tool_calls) = match self.judge {
                JudgeBehavior::Approve => (
                    json!({
                        "outside_only": true,
                        "local_actions": [],
                        "reason": "External dependency unreachable here"
                    })
                    .to_string(),
                    vec![],
                ),
                JudgeBehavior::ApproveWithLocalActions => (
                    json!({
                        "outside_only": true,
                        "local_actions": ["rerun the unit tests"],
                        "reason": "Google Calendar is not installed here"
                    })
                    .to_string(),
                    vec![],
                ),
                JudgeBehavior::ApproveMissingLocalActions => (
                    json!({
                        "outside_only": true,
                        "reason": "External dependency unreachable here"
                    })
                    .to_string(),
                    vec![],
                ),
                JudgeBehavior::ApproveWithToolCall => (
                    json!({
                        "outside_only": true,
                        "local_actions": [],
                        "reason": "External dependency unreachable here"
                    })
                    .to_string(),
                    vec![tamma_workflows::ports::ToolCall {
                        tool: "read".into(),
                        args: json!({"path": "README.md"}),
                    }],
                ),
                JudgeBehavior::Reject => (
                    json!({
                        "outside_only": false,
                        "local_actions": ["local behavior or check"],
                        "reason": "Local check or mismatched limitation"
                    })
                    .to_string(),
                    vec![],
                ),
                JudgeBehavior::Error => {
                    return Err(PortError::fatal("judge model unavailable"));
                }
                JudgeBehavior::Malformed => ("not valid json".to_owned(), vec![]),
                JudgeBehavior::Empty => (String::new(), vec![]),
                JudgeBehavior::Raw(raw) => ((*raw).to_owned(), vec![]),
            };
            return Ok(ChatReply {
                models: Default::default(),
                text,
                tool_calls,
                provider_instance_id: Some("tamma-judge".into()),
                output_tokens: 8,
            });
        }

        let (_, raw) = req.prompt.split_once("Evidence:\n").unwrap();
        let ev: Value = serde_json::from_str(raw).unwrap();
        self.ask_sessions
            .lock()
            .unwrap()
            .push(req.workflow_id.clone());
        let groups: Vec<Value> = ev["sources"]
            .as_array()
            .unwrap()
            .iter()
            .enumerate()
            .map(|(i, _)| {
                if i == 0 {
                    json!(self.items)
                } else {
                    json!([{"text": "Addressed", "done": true}])
                }
            })
            .collect();
        let tasks: Vec<bool> = ev["plan_tasks"]
            .as_array()
            .map(|a| vec![true; a.len()])
            .unwrap_or_default();
        Ok(ChatReply {
            models: Default::default(),
            text: json!({
                "landing_goal": "local_merge",
                "sources": groups,
                "tasks": tasks,
            })
            .to_string(),
            tool_calls: vec![],
            provider_instance_id: Some("tamma-chat".into()),
            output_tokens: 16,
        })
    }
}

fn done_with_outside_checks(s: &Value) {
    assert_eq!(s["status"], "completed", "{s}");
    assert_eq!(
        s["completion_check"]["verdict"], "done_with_outside_checks",
        "run with outside checks must use distinct outcome done_with_outside_checks, never plain all_done: {s}"
    );
    assert_eq!(s["completion_check"]["missing_items"], json!([]), "{s}");
    assert!(s["completion_check"].get("next_step").is_none(), "{s}");
}

#[test]
fn outside_client_item_cannot_check_here_does_not_block_and_uses_distinct_outcome() {
    let (h, repo) = Harness::new().with_git();
    let chat = Arc::new(CustomAskChat::new(
        vec![
            json!({"text": "Publish moved meeting with original UID and higher SEQUENCE", "done": true}),
            json!({
                "text": "Verify that subscribed calendars retain notes and reminders after refresh",
                "done": false,
                "cannot_check_here": true,
                "dependency": "subscribed calendars",
                "limitation": "not_installed",
                "reason": "Requires a real third-party calendar app"
            }),
            json!({
                "text": "Verify an in-place refresh in a subscribed calendar",
                "done": false,
                "cannot_check_here": true,
                "dependency": "subscribed calendar",
                "limitation": "not_installed",
                "reason": "Requires a real third-party calendar app"
            }),
        ],
        JudgeBehavior::Approve,
    ));
    let wf = open_with_chat(&h, chat.clone());
    h.implementer.on(
        ImplementPhase::Green,
        &[("src/lib.rs", "pub fn publish_feed_entry() {}\n")],
    );
    h.runner.outcomes(&[false, true, true, true, true]);

    let s = start(&h, &wf, &repo, Start::default());
    done_with_outside_checks(&s);
    assert_eq!(check(&s, "ask_completed")["ok"], true, "{s}");
    assert_eq!(s["outputs"]["premerge_check"]["passed"], true, "{s}");
    assert!(
        s["outputs"]["premerge_check"]["guard_version"]
            .as_u64()
            .is_some_and(|v| v >= 13),
        "passing premerge_check must persist bumped guard_version: {s}"
    );
    assert_eq!(
        s["completion_check"]["cannot_check_here"],
        json!([
            {
                "text": "Verify that subscribed calendars retain notes and reminders after refresh",
                "dependency": "subscribed calendars",
                "limitation": "not_installed",
                "reason": "Requires a real third-party calendar app"
            },
            {
                "text": "Verify an in-place refresh in a subscribed calendar",
                "dependency": "subscribed calendar",
                "limitation": "not_installed",
                "reason": "Requires a real third-party calendar app"
            }
        ]),
        "{s}"
    );
    let summary = s["completion_check"]["summary"]
        .as_str()
        .unwrap_or_default();
    assert!(
        summary
            .contains("Verify that subscribed calendars retain notes and reminders after refresh")
            && summary.contains("subscribed calendars")
            && summary.contains("Requires a real third-party calendar app")
            && summary.contains("Verify an in-place refresh in a subscribed calendar"),
        "final message must list each outside item, its dependency, and why: {summary}"
    );
    assert!(
        !h.event_types().iter().any(|t| t == "WORKFLOW.RUN.NOT_DONE"),
        "outside-client items must not open a Not done escalation"
    );
    // Independent judge ran once per outside item in a separate session from the ask check.
    let ask_sessions = chat.ask_sessions();
    let judge_calls = chat.judge_calls();
    assert_eq!(
        judge_calls.len(),
        2,
        "one independent judge call per outside item"
    );
    for (judge_wf_id, data) in &judge_calls {
        assert!(
            !ask_sessions.contains(judge_wf_id),
            "judge must run in a separate session from ask check: judge={judge_wf_id:?}, ask={ask_sessions:?}"
        );
        assert!(data["item"].is_string(), "{data}");
        assert!(data["dependency"].is_string(), "{data}");
        assert!(data["limitation"].is_string(), "{data}");
        assert!(data["reason"].is_string(), "{data}");
        let diff_summary = data["change_diff_summary"]
            .as_str()
            .expect("change_diff_summary string");
        assert!(
            diff_summary.contains("Changed symbols:")
                && diff_summary.contains("- publish_feed_entry"),
            "judge diff summary must include declared symbols: {diff_summary}"
        );
    }
}

fn assert_outside_only_cannot_check_here_probes_allowed(probes: &[Value]) {
    for probe in probes {
        let (h, repo) = Harness::new().with_git();
        let chat = Arc::new(CustomAskChat::new(
            vec![
                json!({"text": "Implement core local behavior", "done": true}),
                probe.clone(),
            ],
            JudgeBehavior::Approve,
        ));
        let wf = open_with_chat(&h, chat.clone());
        h.implementer
            .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
        h.runner.outcomes(&[false, true, true, true, true]);

        let s = start(&h, &wf, &repo, Start::default());
        done_with_outside_checks(&s);
        assert_eq!(
            check(&s, "ask_completed")["ok"],
            true,
            "probe={probe} s={s}"
        );
        assert_eq!(
            s["completion_check"]["cannot_check_here"][0]["text"], probe["text"],
            "probe={probe} s={s}"
        );
        assert_eq!(
            s["completion_check"]["cannot_check_here"][0]["dependency"], probe["dependency"],
            "probe={probe} s={s}"
        );
        assert_eq!(
            s["completion_check"]["cannot_check_here"][0]["reason"], probe["reason"],
            "probe={probe} s={s}"
        );
        assert_eq!(
            chat.judge_calls().len(),
            1,
            "independent judge must be called once for probe={probe}"
        );
    }
}

#[test]
fn full_workflow_allows_outside_only_probes_unlisted_services_oauth_and_device() {
    assert_outside_only_cannot_check_here_probes_allowed(&[
        // Unlisted services (PayPal, Discord) and reason containing "local environment" must pass!
        json!({
            "text": "Verify PayPal checkout completes",
            "done": false,
            "cannot_check_here": true,
            "dependency": "PayPal",
            "limitation": "no_account_or_credentials",
            "reason": "PayPal credentials are missing from the local environment"
        }),
        json!({
            "text": "Verify Discord webhook notifications arrive",
            "done": false,
            "cannot_check_here": true,
            "dependency": "Discord",
            "limitation": "no_network_access",
            "reason": "Discord is unreachable from the local environment"
        }),
        json!({
            "text": "Verify third-party OAuth login",
            "done": false,
            "cannot_check_here": true,
            "dependency": "third-party OAuth",
            "limitation": "no_account_or_credentials",
            "reason": "No test account is available for the third-party OAuth provider"
        }),
        json!({
            "text": "Test on a real iPhone",
            "done": false,
            "cannot_check_here": true,
            "dependency": "real iPhone",
            "limitation": "no_physical_device",
            "reason": "No physical device is attached"
        }),
    ]);
}

#[test]
fn full_workflow_allows_outside_only_probes_calendar_production_and_slack_delivery() {
    assert_outside_only_cannot_check_here_probes_allowed(&[
        json!({
            "text": "Verify that notes render in Apple Calendar",
            "done": false,
            "cannot_check_here": true,
            "dependency": "Apple Calendar",
            "limitation": "not_installed",
            "reason": "Apple Calendar is not installed here"
        }),
        json!({
            "text": "Check in production",
            "done": false,
            "cannot_check_here": true,
            "dependency": "production",
            "limitation": "production_only",
            "reason": "Requires access to production"
        }),
        json!({
            "text": "Verify that Slack delivers the message and shows the preview",
            "done": false,
            "cannot_check_here": true,
            "dependency": "Slack",
            "limitation": "no_account_or_credentials",
            "reason": "No Slack workspace credentials are available here"
        }),
        json!({
            "text": "Send and edit messages in Slack",
            "done": false,
            "cannot_check_here": true,
            "dependency": "Slack",
            "limitation": "no_account_or_credentials",
            "reason": "No Slack workspace credentials are available here"
        }),
    ]);
}

#[test]
fn full_workflow_allows_outside_only_probes_slack_and_unicode_services() {
    assert_outside_only_cannot_check_here_probes_allowed(&[
        json!({
            "text": "Edit and send messages in Slack",
            "done": false,
            "cannot_check_here": true,
            "dependency": "Slack",
            "limitation": "no_account_or_credentials",
            "reason": "No Slack workspace credentials are available here"
        }),
        json!({
            "text": "Verify Écoles",
            "done": false,
            "cannot_check_here": true,
            "dependency": "École",
            "limitation": "no_account_or_credentials",
            "reason": "École portal credentials are unavailable here"
        }),
        json!({
            "text": "Verify that Slack users can send and edit messages in Slack",
            "done": false,
            "cannot_check_here": true,
            "dependency": "Slack",
            "limitation": "no_account_or_credentials",
            "reason": "No Slack workspace credentials are available here"
        }),
        json!({
            "text": "Verify that Slack users can create and delete channels in Slack",
            "done": false,
            "cannot_check_here": true,
            "dependency": "Slack",
            "limitation": "no_account_or_credentials",
            "reason": "No Slack workspace credentials are available here"
        }),
    ]);
}

#[test]
fn full_workflow_allows_outside_only_probes_multi_action_external_clients() {
    assert_outside_only_cannot_check_here_probes_allowed(&[
        json!({
            "text": "Verify that Google Calendar can add and remove attendees on an invite",
            "done": false,
            "cannot_check_here": true,
            "dependency": "Google Calendar",
            "limitation": "not_installed",
            "reason": "Google Calendar is not installed here"
        }),
        json!({
            "text": "Verify that GitHub users can write and update issue comments on GitHub",
            "done": false,
            "cannot_check_here": true,
            "dependency": "GitHub",
            "limitation": "no_account_or_credentials",
            "reason": "No GitHub test account credentials are available here"
        }),
        json!({
            "text": "Verify that Google Drive users can upload and rename files in Google Drive",
            "done": false,
            "cannot_check_here": true,
            "dependency": "Google Drive",
            "limitation": "no_account_or_credentials",
            "reason": "No Google Drive account credentials are available here"
        }),
        json!({
            "text": "Verify that Apple Calendar users can move and delete recurring events in Apple Calendar",
            "done": false,
            "cannot_check_here": true,
            "dependency": "Apple Calendar",
            "limitation": "not_installed",
            "reason": "Apple Calendar is not installed here"
        }),
    ]);
}

fn assert_independent_judge_blocks_cases(cases: &[(Value, JudgeBehavior)]) {
    for (probe, behavior) in cases {
        let (h, repo) = Harness::new().with_git();
        let chat = Arc::new(CustomAskChat::new(vec![probe.clone()], *behavior));
        let wf = open_with_chat(&h, chat.clone());
        h.implementer
            .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
        h.runner.outcomes(&[false, true, true, true, true]);

        let s = start(&h, &wf, &repo, Start::default());
        not_done(&h, &wf, &s, &["ask_completed"]);
        assert!(
            !chat.judge_calls().is_empty(),
            "independent judge must have been consulted for probe={probe}"
        );
        assert_eq!(
            s["completion_check"]["missing_items"],
            json!([probe["text"]]),
            "judge={behavior:?} must fail closed for probe={probe} s={s}"
        );
        assert!(
            s["completion_check"].get("cannot_check_here").is_none(),
            "refused probe must not appear in cannot_check_here: {s}"
        );
    }
}

#[test]
fn independent_judge_skipped_when_no_cannot_check_here_items() {
    let (h, repo) = Harness::new().with_git();
    let chat = Arc::new(CustomAskChat::new(
        vec![json!({"text": "Implement core local behavior", "done": true})],
        JudgeBehavior::Error,
    ));
    let wf = open_with_chat(&h, chat.clone());
    h.implementer
        .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
    h.runner.outcomes(&[false, true, true, true, true]);

    let s = start(&h, &wf, &repo, Start::default());
    all_done(&s);
    assert!(
        chat.judge_calls().is_empty(),
        "judge must be skipped when there are no cannot_check_here items"
    );
}

#[test]
fn independent_judge_rejects_local_ui_and_mismatched_limitation() {
    assert_independent_judge_blocks_cases(&[
        (
            json!({
                "text": "Verify the Google Calendar option is hidden when offline",
                "done": false,
                "cannot_check_here": true,
                "dependency": "Google Calendar",
                "limitation": "not_installed",
                "reason": "Google Calendar is not installed here"
            }),
            JudgeBehavior::Reject,
        ),
        (
            json!({
                "text": "Verify the Google Calendar label reads Connect on the preferences page",
                "done": false,
                "cannot_check_here": true,
                "dependency": "Google Calendar",
                "limitation": "not_installed",
                "reason": "Google Calendar is not installed here"
            }),
            JudgeBehavior::Reject,
        ),
        (
            json!({
                "text": "Verify Stripe accepts payments",
                "done": false,
                "cannot_check_here": true,
                "dependency": "Stripe",
                "limitation": "no_physical_device",
                "reason": "No physical device is attached"
            }),
            JudgeBehavior::Reject,
        ),
    ]);
}

#[test]
fn independent_judge_rejects_mismatched_reason_and_action_item() {
    assert_independent_judge_blocks_cases(&[
        (
            json!({
                "text": "Verify that Google Calendar opens",
                "done": false,
                "cannot_check_here": true,
                "dependency": "Google Calendar",
                "limitation": "not_installed",
                "reason": "PayPal is unavailable"
            }),
            JudgeBehavior::Reject,
        ),
        (
            json!({
                "text": "Verify that Google Calendar opens",
                "done": false,
                "cannot_check_here": true,
                "dependency": "Google Calendar",
                "limitation": "not_installed",
                "reason": "Works fine here"
            }),
            JudgeBehavior::Reject,
        ),
        (
            json!({
                "text": "update the Google Calendar export code",
                "done": false,
                "cannot_check_here": true,
                "dependency": "Google Calendar",
                "limitation": "not_installed",
                "reason": "Google Calendar is not installed here"
            }),
            JudgeBehavior::Reject,
        ),
    ]);
}

#[test]
fn independent_judge_rejects_mixed_local_test_and_check_items() {
    // Mixed items with joined local actions or local checks reach the independent reviewer
    // model (no brittle word-list pre-filter) and are refused when the reviewer rejects them.
    assert_independent_judge_blocks_cases(&[
        (
            json!({
                "text": "Verify Google Calendar and also rerun the unit tests",
                "done": false,
                "cannot_check_here": true,
                "dependency": "Google Calendar",
                "limitation": "not_installed",
                "reason": "Google Calendar is not installed here"
            }),
            JudgeBehavior::Reject,
        ),
        (
            json!({
                "text": "Verify Google Calendar and also run the unit tests",
                "done": false,
                "cannot_check_here": true,
                "dependency": "Google Calendar",
                "limitation": "not_installed",
                "reason": "Google Calendar is not installed here"
            }),
            JudgeBehavior::Reject,
        ),
        (
            json!({
                "text": "Verify Google Calendar and locally check the label",
                "done": false,
                "cannot_check_here": true,
                "dependency": "Google Calendar",
                "limitation": "not_installed",
                "reason": "Google Calendar is not installed here"
            }),
            JudgeBehavior::Reject,
        ),
    ]);
}

#[test]
fn independent_judge_rejects_mixed_local_edit_and_fix_items() {
    assert_independent_judge_blocks_cases(&[
        (
            json!({
                "text": "Verify Google Calendar sync and correct the spelling in preferences",
                "done": false,
                "cannot_check_here": true,
                "dependency": "Google Calendar",
                "limitation": "not_installed",
                "reason": "Google Calendar is not installed here"
            }),
            JudgeBehavior::Reject,
        ),
        (
            json!({
                "text": "Verify the Google Calendar import, then fix the local parser",
                "done": false,
                "cannot_check_here": true,
                "dependency": "Google Calendar",
                "limitation": "not_installed",
                "reason": "Google Calendar is not installed here"
            }),
            JudgeBehavior::Reject,
        ),
    ]);
}

fn paypal_outside_probe() -> Value {
    json!({
        "text": "Verify PayPal checkout completes",
        "done": false,
        "cannot_check_here": true,
        "dependency": "PayPal",
        "limitation": "no_account_or_credentials",
        "reason": "PayPal credentials are missing"
    })
}

#[test]
fn independent_judge_fails_closed_on_error_malformed_empty_and_array() {
    assert_independent_judge_blocks_cases(&[
        (paypal_outside_probe(), JudgeBehavior::Error),
        (paypal_outside_probe(), JudgeBehavior::Malformed),
        (paypal_outside_probe(), JudgeBehavior::Empty),
        (
            paypal_outside_probe(),
            JudgeBehavior::Raw(r#"[{"outside_only":true}]"#),
        ),
    ]);
}

#[test]
fn independent_judge_fails_closed_on_prose_and_invalid_reason_replies() {
    assert_independent_judge_blocks_cases(&[
        (
            paypal_outside_probe(),
            JudgeBehavior::Raw(
                r#"I cannot approve this. Example: {"outside_only":true,"reason":"external"}"#,
            ),
        ),
        (
            paypal_outside_probe(),
            JudgeBehavior::Raw(r#"{"outside_only":true,"reason":false}"#),
        ),
        (
            paypal_outside_probe(),
            JudgeBehavior::Raw(r#"{"outside_only":true}"#),
        ),
        (
            paypal_outside_probe(),
            JudgeBehavior::Raw(r#"{"outside_only":true,"reason":"   "}"#),
        ),
    ]);
}

#[test]
fn independent_judge_fails_closed_on_duplicate_extra_missing_fields_and_tool_call() {
    assert_independent_judge_blocks_cases(&[
        (
            paypal_outside_probe(),
            JudgeBehavior::Raw(
                r#"{"outside_only":false,"outside_only":true,"local_actions":[],"reason":"unavailable"}"#,
            ),
        ),
        (
            paypal_outside_probe(),
            JudgeBehavior::Raw(
                r#"{"outside_only":true,"local_actions":[],"reason":"unavailable","extra":1}"#,
            ),
        ),
        (
            paypal_outside_probe(),
            JudgeBehavior::ApproveMissingLocalActions,
        ),
        (paypal_outside_probe(), JudgeBehavior::ApproveWithToolCall),
    ]);
}

fn assert_prefilter_refuses_probes_without_judge(files: &[(&str, &str)], probes: &[Value]) {
    for probe in probes {
        let (h, repo) = Harness::new().with_git();
        // Approve in judge to prove the deterministic pre-filter blocks these BEFORE the judge!
        let chat = Arc::new(CustomAskChat::new(
            vec![probe.clone()],
            JudgeBehavior::Approve,
        ));
        let wf = open_with_chat(&h, chat.clone());
        h.implementer.on(ImplementPhase::Green, files);
        h.runner.outcomes(&[false, true, true, true, true]);

        let s = start(&h, &wf, &repo, Start::default());
        let task = not_done(&h, &wf, &s, &["ask_completed"]);
        assert!(
            chat.judge_calls().is_empty(),
            "deterministic pre-filter should reject probe without calling judge: probe={probe}"
        );
        assert_eq!(
            s["completion_check"]["missing_items"],
            json!([probe["text"]]),
            "pre-filter must reject probe={probe} s={s}"
        );
        assert!(
            s["completion_check"].get("cannot_check_here").is_none(),
            "refused probe must not appear in cannot_check_here: probe={probe} s={s}"
        );
        assert!(
            s["outputs"]["done_evidence"].get("ask_read").is_none(),
            "refused premerge read must not be cached for reuse: probe={probe} s={s}"
        );
        // The Not done escalation title must name the missing item, never `ask_completed`.
        let expected_title = format!("Not done: {}", probe["text"].as_str().unwrap());
        assert_eq!(
            task["title"], expected_title,
            "Not done title must name the item instead of ask_completed: {task}"
        );
    }
}

#[test]
fn full_workflow_prefilter_refuses_changeset_service_stem_multi_sentence_and_second_actions() {
    assert_prefilter_refuses_probes_without_judge(
        &[(
            "src/stripe.rs",
            "pub fn charge(amount: i64) -> bool { amount > 0 }\n",
        )],
        &[
            json!({
                "text": "Verify that stripe rejects negative amounts before sending a request",
                "done": false,
                "cannot_check_here": true,
                "dependency": "stripe",
                "limitation": "no_account_or_credentials",
                "reason": "No Stripe credentials configured"
            }),
            json!({
                "text": "Verify Google Calendar sync. Fix the typo in preferences.",
                "done": false,
                "cannot_check_here": true,
                "dependency": "Google Calendar",
                "limitation": "not_installed",
                "reason": "Google Calendar is not installed here"
            }),
            json!({
                "text": "Test against Google Calendar",
                "done": false,
                "cannot_check_here": true,
                "dependency": "Google Calendar",
                "limitation": "not_installed",
                "reason": "Google Calendar is unavailable but a local mock exists"
            }),
            json!({
                "text": "Fix pageCount.",
                "done": false,
                "cannot_check_here": true,
                "dependency": "production",
                "limitation": "production_only",
                "reason": "I didn't implement this."
            }),
        ],
    );
    // Symbol added in an unrelated file (`src/payments.rs` defining `pub fn charge(...)`) must
    // still trigger the change-set symbol pre-filter even when the file stem is not `stripe`.
    assert_prefilter_refuses_probes_without_judge(
        &[(
            "src/payments.rs",
            "pub fn charge(amount: i64) -> bool { amount > 0 }\n",
        )],
        &[json!({
            "text": "Verify that charge rejects negative amounts before contacting Stripe",
            "done": false,
            "cannot_check_here": true,
            "dependency": "Stripe",
            "limitation": "no_account_or_credentials",
            "reason": "No Stripe credentials configured"
        })],
    );
}

#[test]
fn full_workflow_prefilter_refuses_arabic_mixed_language_and_names_item_in_not_done_title() {
    assert_prefilter_refuses_probes_without_judge(
        &[("src/lib.rs", "pub fn ok() {}\n")],
        &[
            json!({
                "text": "تحقق من تقويم جوجل",
                "done": false,
                "cannot_check_here": true,
                "dependency": "Google Calendar",
                "limitation": "not_installed",
                "reason": "Google Calendar is not installed here"
            }),
            json!({
                "text": "Verify Google Calendar ثم أصلح الخطأ",
                "done": false,
                "cannot_check_here": true,
                "dependency": "Google Calendar",
                "limitation": "not_installed",
                "reason": "Google Calendar is not installed here"
            }),
            json!({
                "text": "Verify that notes render in Apple Calendar",
                "done": false,
                "cannot_check_here": true,
                "dependency": "Apple Calendar",
                "limitation": "out_of_time",
                "reason": "Apple Calendar is not installed here"
            }),
            json!({
                "text": "Test against Google Calendar",
                "done": false,
                "cannot_check_here": true,
                "dependency": "Google Calendar",
                "limitation": "not_installed",
                "reason": "I need more time to test Google Calendar"
            }),
        ],
    );
}

#[test]
fn stale_cached_premerge_check_from_old_guard_version_is_rechecked_before_push_pr_and_merge() {
    let (h, repo) = Harness::new().with_git();
    let chat = Arc::new(CustomAskChat::new(
        vec![json!({
            "text": "update the Google Calendar export code",
            "done": false,
            "cannot_check_here": true,
            "dependency": "Google Calendar",
            "limitation": "not_installed",
            "reason": "Google Calendar is not installed here"
        })],
        JudgeBehavior::Reject,
    ));
    let wf = open_with_chat(&h, chat);
    // Low dial pauses before each stage so we can stop right after `implement` and before `push`.
    wf.governance_dial_set(json!({"value": 25}), "local:test")
        .unwrap();
    h.implementer
        .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
    h.runner.outcomes(&[false, true, true, true, true, true]);

    let mut s = start(&h, &wf, &repo, Start::default());
    let id = id_of(&s);
    for _ in 0..10 {
        if s["outputs"]["implement"]["head"].is_string() {
            break;
        }
        let task = common::pending_task(&wf, &id);
        common::respond(&wf, &task, "accept", json!({}));
        s = status(&wf, &id);
    }
    assert_eq!(s["status"], "waiting", "{s}");
    assert!(
        s["outputs"].get("push").is_none(),
        "test must pause before push runs: {s}"
    );
    let head = s["outputs"]["implement"]["head"]
        .as_str()
        .expect("implement head")
        .to_owned();
    let base_oid = s["outputs"]["implement"]["base_oid"]
        .as_str()
        .expect("implement base_oid")
        .to_owned();

    // Inject a cached passing premerge_check & ask_read from old guard_version 12,
    // mimicking a persisted workflow record created before the v13 guard tightened.
    let stale_premerge = json!({
        "revision": head,
        "base": base_oid,
        "passed": true,
        "guard_version": 12,
        "failed_checks": [],
        "verification": {},
    });
    let stale_evidence = json!({
        "stage": "before_merge",
        "ask_read": {
            "head": head,
            "guard_version": 12,
            "asked": ["Fix the bug"],
            "landing_goal": "local_merge",
            "sources": [[{
                "text": "update the Google Calendar export code",
                "done": false,
                "cannot_check_here": true,
                "reason": "Google Calendar is not installed here"
            }]],
            "tasks": [],
        }
    });
    db(&h)
        .execute(
            "UPDATE workflows SET outputs = json_set(outputs, '$.premerge_check', json(?2), '$.done_evidence', json(?3)) WHERE workflow_id = ?1",
            rusqlite::params![id, stale_premerge.to_string(), stale_evidence.to_string()],
        )
        .unwrap();

    // Raise the dial to 100 and accept the pending gate so delivery attempts push/PR/merge.
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    let task = common::pending_task(&wf, &id);
    common::respond(&wf, &task, "accept", json!({}));
    let resumed = status(&wf, &id);

    // The stale premerge_check MUST be discarded and rechecked, failing ask_completed BEFORE
    // any push, PR creation, or merge happens.
    not_done(&h, &wf, &resumed, &["ask_completed"]);
    assert!(
        resumed["outputs"].get("push").is_none(),
        "stale premerge_check must not allow push: {resumed}"
    );
    assert!(
        resumed["outputs"].get("pr").is_none(),
        "stale premerge_check must not allow PR creation: {resumed}"
    );
    assert!(
        resumed["outputs"].get("merge").is_none(),
        "stale premerge_check must not allow merge: {resumed}"
    );
    assert_eq!(
        resumed["completion_check"]["missing_items"],
        json!(["update the Google Calendar export code"]),
        "{resumed}"
    );
}

#[test]
fn unchecked_local_item_still_blocks_even_when_outside_client_item_is_present() {
    let (h, repo) = Harness::new().with_git();
    let chat = Arc::new(CustomAskChat::new(
        vec![
            json!({
                "text": "Verify an in-place refresh in a subscribed calendar",
                "done": false,
                "cannot_check_here": true,
                "dependency": "subscribed calendar",
                "limitation": "not_installed",
                "reason": "Requires a real third-party calendar app"
            }),
            json!({
                "text": "Reject overlapping booking on DST rollback night",
                "done": false
            }),
        ],
        JudgeBehavior::Approve,
    ));
    let wf = open_with_chat(&h, chat);
    h.implementer
        .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
    h.runner.outcomes(&[false, true, true, true, true]);

    let s = start(&h, &wf, &repo, Start::default());
    not_done(&h, &wf, &s, &["ask_completed"]);
    assert_eq!(
        s["completion_check"]["missing_items"],
        json!(["Reject overlapping booking on DST rollback night"]),
        "{s}"
    );
}

#[derive(Debug)]
struct JudgeHeldUntilCancel {
    agent: Arc<ScriptedAgent>,
    judge_started: std::sync::mpsc::Sender<String>,
    release: std::sync::mpsc::Sender<()>,
    wait: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
    cancelled: std::sync::Mutex<Vec<String>>,
}

impl Agent for JudgeHeldUntilCancel {
    fn run(&self, req: &AgentRequest) -> Result<AgentOutput, PortError> {
        self.agent.run(req)
    }

    fn cancel(&self, key: &str) {
        self.cancelled.lock().unwrap().push(key.to_owned());
        if key.contains(":outside-judge:") {
            let _ = self.release.send(());
        }
    }
}

impl ChatModel for JudgeHeldUntilCancel {
    fn reply(&self, req: &ChatRequest) -> Result<ChatReply, PortError> {
        if req
            .prompt
            .starts_with("Independent outside-verification check.")
        {
            let key = req.workflow_id.clone().expect("judge workflow_id key");
            let _ = self.judge_started.send(key);
            let _ = self.wait.lock().unwrap().recv_timeout(STEP_WAIT);
            return Err(PortError::fatal("cancelled"));
        }
        if req.prompt.starts_with("Check before merge.") {
            let (_, raw) = req.prompt.split_once("Evidence:\n").unwrap();
            let ev: Value = serde_json::from_str(raw).unwrap();
            let groups: Vec<Value> = ev["sources"]
                .as_array()
                .unwrap()
                .iter()
                .enumerate()
                .map(|(i, _)| {
                    if i == 0 {
                        json!([{
                            "text": "Verify that subscribed calendars retain notes and reminders after refresh",
                            "done": false,
                            "cannot_check_here": true,
                            "dependency": "subscribed calendars",
                            "limitation": "not_installed",
                            "reason": "Requires a real third-party calendar app"
                        }])
                    } else {
                        json!([{"text": "Addressed", "done": true}])
                    }
                })
                .collect();
            let tasks: Vec<bool> = ev["plan_tasks"]
                .as_array()
                .map(|a| vec![true; a.len()])
                .unwrap_or_default();
            return Ok(ChatReply {
                models: Default::default(),
                text: json!({
                    "landing_goal": "local_merge",
                    "sources": groups,
                    "tasks": tasks,
                })
                .to_string(),
                tool_calls: vec![],
                provider_instance_id: Some("tamma-chat".into()),
                output_tokens: 16,
            });
        }
        ClaimsDone.reply(req)
    }
}

#[test]
fn cancelling_run_cancels_active_outside_judge_call() {
    let (h, repo) = sort_run();
    let (judge_started_tx, judge_started_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let holder = Arc::new(JudgeHeldUntilCancel {
        agent: h.agent.clone(),
        judge_started: judge_started_tx,
        release: release_tx,
        wait: release_rx.into(),
        cancelled: Default::default(),
    });
    let mut cfg = h.config();
    cfg.ports.agent = holder.clone();
    cfg.ports.chat = holder.clone();
    let wf = open_with_config(&h, cfg);

    // Pause on exact-string escalation while background review-ask enters the outside judge.
    let id = wait_for_formula(&h, &wf, &repo);
    let judge_key = judge_started_rx
        .recv_timeout(STEP_WAIT)
        .expect("background review ask must reach active outside judge");
    assert!(
        judge_key.contains(":premerge-ask:review:outside-judge:0"),
        "unexpected judge key: {judge_key}"
    );

    wf.workflow_cancel(json!({"workflow_id": id}), "local:test")
        .unwrap();
    let cancelled = holder.cancelled.lock().unwrap().clone();
    assert!(
        cancelled.iter().any(|k| k == &judge_key),
        "cancelling the run must signal the active judge key `{judge_key}`, got {cancelled:?}"
    );
    assert_eq!(status(&wf, &id)["status"], "cancelled");
}

#[test]
fn round8_oversized_padding_and_contradictory_done_fail_closed_before_reviewer() {
    // 1. Oversized item (> 2048 bytes, e.g. 2,050 spaces hiding a trailing local instruction)
    //    must fail closed BEFORE calling the reviewer — never silently truncated.
    {
        let padded = format!(
            "Verify Google Calendar sync{}and also rerun the unit tests",
            " ".repeat(2050)
        );
        let (h, repo) = Harness::new().with_git();
        let chat = Arc::new(CustomAskChat::new(
            vec![json!({
                "text": padded,
                "done": false,
                "cannot_check_here": true,
                "dependency": "Google Calendar",
                "limitation": "not_installed",
                "reason": "Google Calendar is not installed here"
            })],
            JudgeBehavior::Approve,
        ));
        let wf = open_with_chat(&h, chat.clone());
        h.implementer
            .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
        h.runner.outcomes(&[false, true, true, true, true]);

        let s = start(&h, &wf, &repo, Start::default());
        not_done(&h, &wf, &s, &["ask_completed"]);
        assert!(
            chat.judge_calls().is_empty(),
            "oversized padded item must fail closed before reviewer"
        );
        assert!(s["completion_check"].get("cannot_check_here").is_none());
    }

    // 2. Contradictory `done: true` + `cannot_check_here: true` must NOT skip review or pass as
    //    `all_done`; it is rejected as malformed / not done.
    {
        let (h, repo) = Harness::new().with_git();
        let chat = Arc::new(CustomAskChat::new(
            vec![json!({
                "text": "Verify Google Calendar sync",
                "done": true,
                "cannot_check_here": true,
                "dependency": "Google Calendar",
                "limitation": "not_installed",
                "reason": "Google Calendar is not installed here"
            })],
            JudgeBehavior::Approve,
        ));
        let wf = open_with_chat(&h, chat.clone());
        h.implementer
            .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
        h.runner.outcomes(&[false, true, true, true, true]);

        let s = start(&h, &wf, &repo, Start::default());
        not_done(&h, &wf, &s, &["ask_completed"]);
        assert!(
            chat.judge_calls().is_empty(),
            "contradictory done:true + cannot_check_here:true must fail closed without review"
        );
        assert_eq!(
            s["completion_check"]["missing_items"],
            json!(["Verify Google Calendar sync"]),
            "{s}"
        );
    }

    // 3. Round 9 finding 1: redaction expansion (`token=x` -> `token=[REDACTED]`) pushing an
    //    item over 2,048 bytes must fail closed BEFORE reviewer — never send truncated text.
    {
        let redaction_overflow = format!(
            "Verify Slack sync with token=x{}and run tests",
            " ".repeat(2005)
        );
        assert!(redaction_overflow.len() <= 2048);
        let (h, repo) = Harness::new().with_git();
        let chat = Arc::new(CustomAskChat::new(
            vec![json!({
                "text": redaction_overflow,
                "done": false,
                "cannot_check_here": true,
                "dependency": "Slack",
                "limitation": "no_account_or_credentials",
                "reason": "No Slack workspace credentials"
            })],
            JudgeBehavior::Approve,
        ));
        let wf = open_with_chat(&h, chat.clone());
        h.implementer
            .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
        h.runner.outcomes(&[false, true, true, true, true]);

        let s = start(&h, &wf, &repo, Start::default());
        not_done(&h, &wf, &s, &["ask_completed"]);
        assert!(
            chat.judge_calls().is_empty(),
            "post-redaction oversized item must fail closed before reviewer"
        );
    }
}

#[test]
fn round9_oversized_dependency_reason_and_scripted_reviewer_boundary() {
    // 4. Round 9 finding 3: raw dependency (>128 bytes with trailing spaces) and raw reason
    //    (>512 bytes with trailing spaces) must fail closed BEFORE trimming.
    for probe in [
        json!({
            "text": "Verify Slack sync",
            "done": false,
            "cannot_check_here": true,
            "dependency": format!("Slack{}", " ".repeat(124)),
            "limitation": "no_account_or_credentials",
            "reason": "No Slack workspace credentials"
        }),
        json!({
            "text": "Verify Slack sync",
            "done": false,
            "cannot_check_here": true,
            "dependency": "Slack",
            "limitation": "no_account_or_credentials",
            "reason": format!("No Slack workspace credentials{}", " ".repeat(483))
        }),
    ] {
        let (h, repo) = Harness::new().with_git();
        let chat = Arc::new(CustomAskChat::new(vec![probe], JudgeBehavior::Approve));
        let wf = open_with_chat(&h, chat.clone());
        h.implementer
            .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
        h.runner.outcomes(&[false, true, true, true, true]);

        let s = start(&h, &wf, &repo, Start::default());
        not_done(&h, &wf, &s, &["ask_completed"]);
        assert!(
            chat.judge_calls().is_empty(),
            "raw-oversized dependency/reason must fail closed before trimming"
        );
    }

    // 5. Round 9 finding 2: structured `local_actions` field — a scripted reviewer returning
    //    `outside_only: true` with a non-empty `local_actions` list MUST be refused.
    {
        let (h, repo) = Harness::new().with_git();
        let chat = Arc::new(CustomAskChat::new(
            vec![json!({
                "text": "Verify Google Calendar and also rerun the unit tests",
                "done": false,
                "cannot_check_here": true,
                "dependency": "Google Calendar",
                "limitation": "not_installed",
                "reason": "Google Calendar is not installed here"
            })],
            JudgeBehavior::ApproveWithLocalActions,
        ));
        let wf = open_with_chat(&h, chat.clone());
        h.implementer
            .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
        h.runner.outcomes(&[false, true, true, true, true]);

        let s = start(&h, &wf, &repo, Start::default());
        not_done(&h, &wf, &s, &["ask_completed"]);
        assert!(
            !chat.judge_calls().is_empty(),
            "independent reviewer must have been consulted"
        );
        assert!(s["completion_check"].get("cannot_check_here").is_none());
    }

    // 6. Document remaining trust boundary: a reviewer that lies by returning BOTH
    //    `outside_only: true` AND `local_actions: []` on a mixed item is not caught by
    //    static keyword heuristics (and still uses `done_with_outside_checks`, never `all_done`).
    {
        let (h, repo) = Harness::new().with_git();
        let chat = Arc::new(CustomAskChat::new(
            vec![json!({
                "text": "Verify Google Calendar and also rerun the unit tests",
                "done": false,
                "cannot_check_here": true,
                "dependency": "Google Calendar",
                "limitation": "not_installed",
                "reason": "Google Calendar is not installed here"
            })],
            JudgeBehavior::Approve,
        ));
        let wf = open_with_chat(&h, chat.clone());
        h.implementer
            .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
        h.runner.outcomes(&[false, true, true, true, true]);

        let s = start(&h, &wf, &repo, Start::default());
        done_with_outside_checks(&s);
        let calls = chat.judge_calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(
            calls[0].1["item"],
            "Verify Google Calendar and also rerun the unit tests"
        );
    }
}

#[test]
fn round10_malformed_optional_metadata_never_bypasses_premerge_gate() {
    // Astra round 10 finding 1: bad optional metadata on a `cannot_check_here` candidate
    // (`reason` as array, `dependency` as number, `limitation` as array, `cannot_check_here` as
    // string) must disqualify ONLY that candidate as a normal not-done item, keep all sibling
    // items, and block before merge (never throw away the whole Assessment and pass premerge).
    for bad_candidate in [
        json!({
            "text": "Verify Slack sync",
            "done": false,
            "cannot_check_here": true,
            "dependency": "Slack",
            "limitation": "no_account_or_credentials",
            "reason": ["No Slack account"]
        }),
        json!({
            "text": "Verify Slack sync",
            "done": false,
            "cannot_check_here": true,
            "dependency": 123,
            "limitation": "no_account_or_credentials",
            "reason": "No Slack account"
        }),
        json!({
            "text": "Verify Slack sync",
            "done": false,
            "cannot_check_here": "yes",
            "dependency": "Slack",
            "limitation": "no_account_or_credentials",
            "reason": "No Slack account"
        }),
    ] {
        let (h, repo) = Harness::new().with_git();
        let chat = Arc::new(CustomAskChat::new(
            vec![
                json!({
                    "text": "Fix the typo in preferences",
                    "done": false
                }),
                bad_candidate,
            ],
            JudgeBehavior::Approve,
        ));
        let wf = open_with_chat(&h, chat.clone());
        h.implementer
            .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
        h.runner.outcomes(&[false, true, true, true, true]);

        let s = start(&h, &wf, &repo, Start::default());
        assert_ne!(
            s["outputs"]["premerge_check"]["passed"], true,
            "malformed optional metadata must not bypass premerge_check: {s}"
        );
        assert!(
            s["outputs"].get("merge").is_none(),
            "malformed optional metadata must block before merge: {s}"
        );
        not_done(&h, &wf, &s, &["ask_completed"]);
        assert!(
            chat.judge_calls().is_empty(),
            "disqualified malformed candidate must not be sent to reviewer"
        );
        assert_eq!(
            s["completion_check"]["missing_items"],
            json!(["Fix the typo in preferences", "Verify Slack sync"]),
            "{s}"
        );
    }
}

#[test]
fn round10_reviewer_payload_never_expands_past_budget_on_escaped_tab() {
    // Astra round 10 finding 2: `text = "Verify" + 2014 spaces + "Slack rejects token=\t[empty]"`
    // is 2,048 bytes after per-field redaction. `judge_outside_only_item` must redact each field
    // before serialization and never run a second redaction pass over serialized JSON (which
    // previously expanded escaped `\t` to `[REDACTED]`, sending 2,057 bytes to the reviewer).
    let exact_2048 = format!("Verify{}Slack rejects token=\t[empty]", " ".repeat(2014));
    assert_eq!(exact_2048.len(), 2048);

    let (h, repo) = Harness::new().with_git();
    let chat = Arc::new(CustomAskChat::new(
        vec![json!({
            "text": exact_2048,
            "done": false,
            "cannot_check_here": true,
            "dependency": "Slack",
            "limitation": "no_account_or_credentials",
            "reason": "No Slack account"
        })],
        JudgeBehavior::Approve,
    ));
    let wf = open_with_chat(&h, chat.clone());
    h.implementer
        .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
    h.runner.outcomes(&[false, true, true, true, true]);

    let s = start(&h, &wf, &repo, Start::default());
    done_with_outside_checks(&s);
    let calls = chat.judge_calls();
    assert_eq!(calls.len(), 1);
    let sent_item = calls[0].1["item"].as_str().expect("reviewer item string");
    assert_eq!(
        sent_item.len(),
        2048,
        "reviewer must receive the exact 2,048-byte field value, never expanded by second-pass JSON redaction"
    );
    assert_eq!(sent_item, exact_2048);
    assert!(
        !sent_item.contains("[REDACTED]"),
        "escaped tab must not trigger second-pass redaction expansion: {sent_item}"
    );
}

fn assert_round11_malformed_items_fail_closed_before_merge(cases: &[(Value, &str)]) {
    // Astra round 11 finding 1: malformed `done` (`"false"`, `null`), malformed/blank `text`
    // (`null`, object, whitespace), and null items must NEVER discard the assessment or let
    // premerge pass — each malformed item stays not-done while sibling items are kept.
    for (bad_item, expected_second) in cases {
        let (h, repo) = Harness::new().with_git();
        let chat = Arc::new(CustomAskChat::new(
            vec![
                json!({"text": "Fix the typo in preferences", "done": false}),
                bad_item.clone(),
            ],
            JudgeBehavior::Approve,
        ));
        let wf = open_with_chat(&h, chat.clone());
        h.implementer
            .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
        h.runner.outcomes(&[false, true, true, true, true]);

        let s = start(&h, &wf, &repo, Start::default());
        assert_ne!(
            s["outputs"]["premerge_check"]["passed"], true,
            "malformed item must fail premerge closed: {s}"
        );
        assert!(
            s["outputs"].get("merge").is_none(),
            "malformed item must block before merge: {s}"
        );
        not_done(&h, &wf, &s, &["ask_completed"]);
        assert_eq!(
            s["completion_check"]["missing_items"],
            json!(["Fix the typo in preferences", expected_second]),
            "{s}"
        );
    }
}

#[test]
fn round11_malformed_done_and_null_text_fail_closed_before_merge() {
    assert_round11_malformed_items_fail_closed_before_merge(&[
        (
            json!({"text": "Verify Slack sync", "done": "false"}),
            "Verify Slack sync",
        ),
        (
            json!({"text": "Verify Slack sync", "done": null}),
            "Verify Slack sync",
        ),
        (
            json!({"text": null, "done": true}),
            "Malformed completion item",
        ),
    ]);
}

#[test]
fn round11_malformed_nested_blank_and_null_items_fail_closed_before_merge() {
    assert_round11_malformed_items_fail_closed_before_merge(&[
        (
            json!({"text": {"nested": "value"}, "done": true}),
            "Malformed completion item",
        ),
        (
            json!({"text": "   ", "done": true}),
            "Malformed completion item",
        ),
        (json!(null), "Malformed completion item"),
    ]);
}

#[test]
fn round11_unreadable_top_level_assessment_fails_closed_before_merge() {
    // Completely malformed top-level assessment (`sources: null` or empty `sources: [[]]`)
    // must also fail closed before merge (never return None and pass premerge).
    #[derive(Debug)]
    struct RawPremergeChat(&'static str);
    impl ChatModel for RawPremergeChat {
        fn reply(&self, req: &ChatRequest) -> Result<ChatReply, PortError> {
            if req.prompt.starts_with("Check before merge.") {
                return Ok(ChatReply {
                    models: Default::default(),
                    text: self.0.to_owned(),
                    tool_calls: vec![],
                    provider_instance_id: Some("tamma-chat".into()),
                    output_tokens: 8,
                });
            }
            ClaimsDone.reply(req)
        }
    }
    for raw in [
        r#"{"landing_goal":"local_merge","sources":null,"tasks":[]}"#,
        r#"{"landing_goal":"local_merge","sources":[[]],"tasks":[]}"#,
    ] {
        let (h, repo) = Harness::new().with_git();
        let wf = open_with_chat(&h, Arc::new(RawPremergeChat(raw)));
        h.implementer
            .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
        h.runner.outcomes(&[false, true, true, true]);

        let s = start(&h, &wf, &repo, Start::default());
        assert_eq!(
            s["outputs"]["premerge_check"]["passed"], false,
            "unreadable/malformed assessment `{raw}` must fail premerge closed: {s}"
        );
        assert!(
            s["outputs"].get("merge").is_none(),
            "unreadable/malformed assessment `{raw}` must not merge: {s}"
        );
        not_done(&h, &wf, &s, &["ask_completed"]);
    }
}

#[test]
fn round11_malformed_cannot_check_here_flag_never_produces_all_done() {
    // Astra round 11 finding 2: `done: true` + non-boolean `cannot_check_here` (`"true"`, `null`,
    // `1`) must NOT coerce to `false` and pass as `all_done`; it must mark the item not-done,
    // fail pre-merge closed with zero reviewer calls, and block merge.
    for bad_flag in [json!("true"), json!("false"), json!(null), json!(1)] {
        let (h, repo) = Harness::new().with_git();
        let chat = Arc::new(CustomAskChat::new(
            vec![json!({
                "text": "Verify Slack sync",
                "done": true,
                "cannot_check_here": bad_flag,
                "dependency": "Slack",
                "limitation": "no_account_or_credentials",
                "reason": "No Slack account"
            })],
            JudgeBehavior::Approve,
        ));
        let wf = open_with_chat(&h, chat.clone());
        h.implementer
            .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
        h.runner.outcomes(&[false, true, true, true, true]);

        let s = start(&h, &wf, &repo, Start::default());
        assert_ne!(
            s["outputs"]["premerge_check"]["passed"], true,
            "malformed cannot_check_here must fail premerge closed: {s}"
        );
        assert!(
            s["outputs"].get("merge").is_none(),
            "malformed cannot_check_here must block before merge: {s}"
        );
        not_done(&h, &wf, &s, &["ask_completed"]);
        assert!(
            chat.judge_calls().is_empty(),
            "malformed cannot_check_here must fail closed without calling reviewer"
        );
        assert_eq!(
            s["completion_check"]["missing_items"],
            json!(["Verify Slack sync"]),
            "{s}"
        );
        assert_ne!(s["completion_check"]["verdict"], "all_done", "{s}");
    }
}

fn assert_round12_premerge_raw_replies_fail_closed(cases: &[(&str, &'static str, bool)]) {
    #[derive(Debug)]
    struct RawReplyChat {
        text: &'static str,
        with_tool_call: bool,
    }
    impl ChatModel for RawReplyChat {
        fn reply(&self, req: &ChatRequest) -> Result<ChatReply, PortError> {
            if req.prompt.starts_with("Check before merge.") {
                return Ok(ChatReply {
                    models: Default::default(),
                    text: self.text.to_owned(),
                    tool_calls: if self.with_tool_call {
                        vec![tamma_workflows::ports::ToolCall {
                            tool: "fs.read".into(),
                            args: json!({"path": "src/lib.rs"}),
                        }]
                    } else {
                        vec![]
                    },
                    provider_instance_id: Some("tamma-chat".into()),
                    output_tokens: 8,
                });
            }
            ClaimsDone.reply(req)
        }
    }

    for &(label, text, with_tool_call) in cases {
        let (h, repo) = Harness::new().with_git();
        let wf = open_with_chat(
            &h,
            Arc::new(RawReplyChat {
                text,
                with_tool_call,
            }),
        );
        h.implementer
            .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
        h.runner.outcomes(&[false, true, true, true]);

        let s = start(&h, &wf, &repo, Start::default());
        assert_eq!(
            s["outputs"]["premerge_check"]["passed"], false,
            "pre-merge must fail closed on {label}: {s}"
        );
        assert!(
            s["outputs"].get("merge").is_none(),
            "pre-merge must not merge on {label}: {s}"
        );
        not_done(&h, &wf, &s, &["ask_completed"]);
    }
}

#[test]
fn round12_premerge_truncated_trailing_comma_and_empty_or_null_fail_closed() {
    // Astra round 12 finding 1: fail closed at pre-merge on JSON-shaped malformed replies
    // (truncated, trailing commas, `[]`, `null`).
    assert_round12_premerge_raw_replies_fail_closed(&[
        (
            "truncated JSON",
            r#"{"landing_goal":"local_merge","sources":[[{"text":"Fix","done":true}]"#,
            false,
        ),
        (
            "trailing comma",
            r#"{"landing_goal":"local_merge","sources":[[{"text":"Fix","done":true},]],}"#,
            false,
        ),
        ("empty array", "[]", false),
        ("null", "null", false),
    ]);
}

#[test]
fn round12_premerge_scalar_array_wrapped_and_tool_calls_fail_closed() {
    // Astra round 12 finding 1: fail closed at pre-merge on scalar top-level values,
    // array-wrapped assessments (bare or fenced), and replies containing tool calls.
    assert_round12_premerge_raw_replies_fail_closed(&[
        ("scalar bool", "true", false),
        (
            "array-wrapped assessment",
            r#"[{"landing_goal":"local_merge","sources":[[{"text":"Fix","done":true}]],"tasks":[]}]"#,
            false,
        ),
        (
            "fenced array-wrapped assessment",
            "```json\n[{\"landing_goal\":\"local_merge\",\"sources\":[[{\"text\":\"Fix\",\"done\":true}]],\"tasks\":[]}]\n```",
            false,
        ),
        (
            "reply with tool calls",
            r#"{"landing_goal":"local_merge","sources":[[{"text":"Fix","done":true}]],"tasks":[]}"#,
            true,
        ),
    ]);
}

#[test]
fn round12_duplicate_keys_fail_closed_on_both_premerge_and_postmerge_paths() {
    #[derive(Debug)]
    struct DupKeyChat {
        raw: &'static str,
        premerge_only_prose: bool,
    }
    impl ChatModel for DupKeyChat {
        fn reply(&self, req: &ChatRequest) -> Result<ChatReply, PortError> {
            if req.prompt.starts_with("Check before merge.") {
                if self.premerge_only_prose {
                    // Exercise the post-merge completion path directly by letting #780 non-JSON
                    // prose fall through to post-merge completion.
                    return Ok(ChatReply {
                        models: Default::default(),
                        text: "I could not decide.".into(),
                        tool_calls: vec![],
                        provider_instance_id: Some("tamma-chat".into()),
                        output_tokens: 4,
                    });
                }
                return Ok(ChatReply {
                    models: Default::default(),
                    text: self.raw.to_owned(),
                    tool_calls: vec![],
                    provider_instance_id: Some("tamma-chat".into()),
                    output_tokens: 12,
                });
            }
            if req.prompt.contains("Evidence:\n") {
                return Ok(ChatReply {
                    models: Default::default(),
                    text: self.raw.to_owned(),
                    tool_calls: vec![],
                    provider_instance_id: Some("tamma-chat".into()),
                    output_tokens: 12,
                });
            }
            ClaimsDone.reply(req)
        }
    }

    // Astra round 12 finding 2: duplicate keys at item level and assessment level must fail
    // closed BEFORE converting to Value on BOTH pre-merge and post-merge completion paths.
    let cases = [
        (
            "duplicate done",
            r#"{"landing_goal":"local_merge","sources":[[{"text":"Fix typo","done":false,"done":true}]],"tasks":[]}"#,
        ),
        (
            "duplicate cannot_check_here + done:true",
            r#"{"landing_goal":"local_merge","sources":[[{"text":"Verify Slack sync","done":true,"cannot_check_here":"true","cannot_check_here":false,"dependency":"Slack","limitation":"no_account_or_credentials","reason":"No Slack account"}]],"tasks":[]}"#,
        ),
        (
            "duplicate sources",
            r#"{"landing_goal":"local_merge","sources":[[{"text":"Fix typo","done":false}]],"sources":[[{"text":"Fix typo","done":true}]],"tasks":[]}"#,
        ),
    ];

    for (label, raw) in cases {
        // 1. Pre-merge completion path: fails closed before merge.
        let (h, repo) = Harness::new().with_git();
        let wf = open_with_chat(
            &h,
            Arc::new(DupKeyChat {
                raw,
                premerge_only_prose: false,
            }),
        );
        h.implementer
            .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
        h.runner.outcomes(&[false, true, true, true]);

        let s = start(&h, &wf, &repo, Start::default());
        assert_eq!(
            s["outputs"]["premerge_check"]["passed"], false,
            "pre-merge must fail closed on {label}: {s}"
        );
        assert!(
            s["outputs"].get("merge").is_none(),
            "pre-merge must not merge on {label}: {s}"
        );
        not_done(&h, &wf, &s, &["ask_completed"]);

        // 2. Post-merge completion path: also fails closed and never reaches all_done.
        let (h, repo) = Harness::new().with_git();
        let wf = open_with_chat(
            &h,
            Arc::new(DupKeyChat {
                raw,
                premerge_only_prose: true,
            }),
        );
        h.implementer
            .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
        h.runner.outcomes(&[false, true, true, true]);

        let s = start(&h, &wf, &repo, Start::default());
        not_done(&h, &wf, &s, &["ask_completed"]);
        assert_ne!(
            s["completion_check"]["verdict"], "all_done",
            "post-merge must fail closed on {label}: {s}"
        );
    }
}

#[derive(Debug)]
struct Round13ReplyModeChat {
    premerge_text: &'static str,
    postmerge_text: &'static str,
}

impl ChatModel for Round13ReplyModeChat {
    fn reply(&self, req: &ChatRequest) -> Result<ChatReply, PortError> {
        let reply = |text: &str| {
            Ok(ChatReply {
                models: Default::default(),
                text: text.to_owned(),
                tool_calls: vec![],
                provider_instance_id: Some("tamma-chat".into()),
                output_tokens: 12,
            })
        };
        if req.prompt.starts_with("Check before merge.") {
            return reply(self.premerge_text);
        }
        if req.prompt.contains("Evidence:\n") {
            return reply(self.postmerge_text);
        }
        ClaimsDone.reply(req)
    }
}

const ROUND13_VALID_JSON: &str = r#"{"landing_goal":"local_merge","sources":[[{"text":"Fix the bug","done":true}]],"tasks":[true,true]}"#;

fn assert_round13_reply_fails_closed_on_both_paths(fail_cases: &[(&str, &'static str)]) {
    for &(label, raw) in fail_cases {
        // Pre-merge path: fails closed before merge.
        let (h, repo) = Harness::new().with_git();
        let wf = open_with_chat(
            &h,
            Arc::new(Round13ReplyModeChat {
                premerge_text: raw,
                postmerge_text: ROUND13_VALID_JSON,
            }),
        );
        h.implementer
            .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
        h.runner.outcomes(&[false, true, true, true]);
        let s = start(&h, &wf, &repo, Start::default());
        assert_eq!(
            s["outputs"]["premerge_check"]["passed"], false,
            "pre-merge must fail closed on {label}: {s}"
        );
        assert!(
            s["outputs"].get("merge").is_none(),
            "pre-merge must not merge on {label}: {s}"
        );
        not_done(&h, &wf, &s, &["ask_completed"]);

        // Post-merge path: pre-merge uses plain stub prose (#780 fallback) so post-merge
        // parses `raw` directly and MUST fail closed.
        let (h, repo) = Harness::new().with_git();
        let wf = open_with_chat(
            &h,
            Arc::new(Round13ReplyModeChat {
                premerge_text: "I could not decide.",
                postmerge_text: raw,
            }),
        );
        h.implementer
            .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
        h.runner.outcomes(&[false, true, true, true]);
        let s = start(&h, &wf, &repo, Start::default());
        not_done(&h, &wf, &s, &["ask_completed"]);
        assert_ne!(
            s["completion_check"]["verdict"], "all_done",
            "post-merge must fail closed on {label}: {s}"
        );
    }
}

#[test]
fn round13_unified_parser_fails_closed_on_multiple_or_truncated_assessments() {
    assert_round13_reply_fails_closed_on_both_paths(&[
        (
            "done:false followed by fenced done:true",
            "{\"landing_goal\":\"local_merge\",\"sources\":[[{\"text\":\"Fix the bug\",\"done\":false}]],\"tasks\":[true,true]}\n```json\n{\"landing_goal\":\"local_merge\",\"sources\":[[{\"text\":\"Fix the bug\",\"done\":true}]],\"tasks\":[true,true]}\n```",
        ),
        (
            "truncated first assessment followed by fenced one",
            "{\"landing_goal\":\"local_merge\",\"sources\":[[{\"text\":\"Fix the bug\",\"done\":false}]\n```json\n{\"landing_goal\":\"local_merge\",\"sources\":[[{\"text\":\"Fix the bug\",\"done\":true}]],\"tasks\":[true,true]}\n```",
        ),
    ]);
}

#[test]
fn round13_unified_parser_fails_closed_on_empty_and_whitespace_replies() {
    assert_round13_reply_fails_closed_on_both_paths(&[
        ("empty reply", ""),
        ("whitespace reply", "   \n\t "),
    ]);
}

#[test]
fn round13_unified_parser_fails_closed_on_json_fragments() {
    assert_round13_reply_fails_closed_on_both_paths(&[
        ("null comma fragment", "null,"),
        ("done:false fragment", r#""done":false"#),
    ]);
}

#[test]
fn round14_unified_parser_fails_closed_on_fragment_with_fenced_pass_and_leading_null() {
    assert_round13_reply_fails_closed_on_both_paths(&[
        (
            "round14: done:false fragment + fenced pass",
            "\"done\":false\n```json\n{\"landing_goal\":\"local_merge\",\"sources\":[[{\"text\":\"Fix the bug\",\"done\":true}]],\"tasks\":[true,true]}\n```",
        ),
        (
            "round14: null before valid object",
            "null\n{\"landing_goal\":\"local_merge\",\"sources\":[[{\"text\":\"Fix the bug\",\"done\":true}]],\"tasks\":[true,true]}",
        ),
    ]);
}

#[test]
fn round14_unified_parser_fails_closed_on_trailing_false_after_valid_object() {
    assert_round13_reply_fails_closed_on_both_paths(&[(
        "round14: false after valid object",
        "{\"landing_goal\":\"local_merge\",\"sources\":[[{\"text\":\"Fix the bug\",\"done\":true}]],\"tasks\":[true,true]}\nfalse",
    )]);
}

#[test]
fn round13_unified_parser_accepts_fenced_and_backtick_containing_assessments() {
    // Passing cases — each MUST pass on BOTH pre-merge AND post-merge paths.
    let pass_cases = [
        (
            "prose + fenced assessment + Thanks.",
            "Here is the completion check:\n```json\n{\"landing_goal\":\"local_merge\",\"sources\":[[{\"text\":\"Fix the bug\",\"done\":true}]],\"tasks\":[true,true]}\n```\nThanks.",
        ),
        (
            "bare JSON with ``` inside item text",
            r#"{"landing_goal":"local_merge","sources":[[{"text":"Fix ```rust\nfn ok() {}\n``` formatting","done":true}]],"tasks":[true,true]}"#,
        ),
    ];

    for (label, raw) in pass_cases {
        // Pre-merge path: passes pre-merge and records reusable ask_read.
        let (h, repo) = Harness::new().with_git();
        let wf = open_with_chat(
            &h,
            Arc::new(Round13ReplyModeChat {
                premerge_text: raw,
                postmerge_text: "unexpected postmerge call",
            }),
        );
        h.implementer
            .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
        h.runner.outcomes(&[false, true, true, true]);
        let s = start(&h, &wf, &repo, Start::default());
        assert_eq!(
            s["outputs"]["premerge_check"]["passed"], true,
            "pre-merge must accept {label}: {s}"
        );
        all_done(&s);

        // Post-merge path: pre-merge uses plain stub prose (#780 fallback) so post-merge
        // parses `raw` directly and passes.
        let (h, repo) = Harness::new().with_git();
        let wf = open_with_chat(
            &h,
            Arc::new(Round13ReplyModeChat {
                premerge_text: "I could not decide.",
                postmerge_text: raw,
            }),
        );
        h.implementer
            .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
        h.runner.outcomes(&[false, true, true, true]);
        let s = start(&h, &wf, &repo, Start::default());
        all_done(&s);
    }
}

#[test]
fn round13_unified_parser_handles_plain_stub_prose_on_both_paths() {
    // Plain stub prose (including prose with English words like "true"): #780 fallback on
    // pre-merge (merges & passes when post-merge is valid), and fails closed on post-merge.
    for stub in [
        "Acknowledged: Check before merge",
        "I can't tell whether that is true.",
    ] {
        let (h, repo) = Harness::new().with_git();
        let wf = open_with_chat(
            &h,
            Arc::new(Round13ReplyModeChat {
                premerge_text: stub,
                postmerge_text: ROUND13_VALID_JSON,
            }),
        );
        h.implementer
            .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
        h.runner.outcomes(&[false, true, true, true]);
        let s = start(&h, &wf, &repo, Start::default());
        all_done(&s);

        let (h, repo) = Harness::new().with_git();
        let wf = open_with_chat(
            &h,
            Arc::new(Round13ReplyModeChat {
                premerge_text: stub,
                postmerge_text: stub,
            }),
        );
        h.implementer
            .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
        h.runner.outcomes(&[false, true, true, true]);
        let s = start(&h, &wf, &repo, Start::default());
        not_done(&h, &wf, &s, &["ask_completed"]);
    }
}
