//! Regression suite for the "work until done" invariant, benchmark root-cause fixes,
//! and server wire-contract sync:
//! - Work continues until done; only explicit person cancellation or all agent accounts
//!   being out of usage limits (`WAITING_FOR_LIMITS`) stops progress.
//! - Unconfirmed test commands are NEVER executed (even when `person: false` or declined),
//!   yet runs still proceed to completion instead of rejecting at `implement`.
//! - Coding/debug devruns exceed old retry/debug/step caps and keep working until green;
//!   a debug hand-off that confirms a root cause retries green (one that ends without one
//!   escalates the coding run: see `roombook_v0151_devruns.rs`); devrun `blocked` never falsely claims
//!   "ended without a change" or rejects the parent workflow.
//! - Requirements `Verdict::Escalate` / `needsPerson` never cancels parent work; stale
//!   `earlier.open_points` are not re-injected when settled; `WRITE` prompt forbids placing
//!   requested features into `outOfScope`.
//! - Ambiguity assessment explicitly states internal threshold `0.5` with `may_ask_person: false`,
//!   and `recommendation: "escalate"` routes concrete ambiguities through clarification.
//! - Invalid/empty reviews retry repair and settle with plain-English titles/summaries.
//! - Cloud runs poll `"awaiting_human"` without failing and restart cleanly on `"expired"`
//!   (`unknown_instance` retention pruning), preserving local state and incrementing continuations.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{
    assert_ended, design_brief, drive_to_end, git, pending_task, respond, status, Harness,
};
use serde_json::{json, Value};
use tamma_workflows::devruns::stages::ScriptedDevAgent;
use tamma_workflows::devruns::{
    coding, debug, DevAdvance, DevBackend, DevDecision, DevStart, Kind, StartSpec, StepReceipt,
};
use tamma_workflows::documents::{examples::valid_example, DocumentTypeKey as K};
use tamma_workflows::engine::WorkflowRow;
use tamma_workflows::ports::{
    Agent, AgentOutput, AgentRequest, CommandOutcome, CommandRunner, ImplementPhase, PortError,
    Scripted,
};
use tamma_workflows::requirements::stages::{RequirementsModel, RequirementsTurn};
use tamma_workflows::requirements::{ReqWait, RunContext, WaitChoice};
use tamma_workflows::service::CloudPlanner;
use tamma_workflows::Result;

// ---------------------------------------------------------------------------------------
// Helpers

#[derive(Debug, Default)]
struct SeqRunner {
    queue: Mutex<VecDeque<(i32, String)>>,
    calls: Mutex<Vec<Vec<String>>>,
}

impl SeqRunner {
    fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn push(&self, code: i32, text: &str) {
        self.queue.lock().unwrap().push_back((code, text.into()));
    }
}

impl CommandRunner for SeqRunner {
    fn run(&self, _cwd: &Path, argv: &[String], _timeout: Duration) -> CommandOutcome {
        let count = {
            let mut calls = self.calls.lock().unwrap();
            calls.push(argv.to_vec());
            calls.len()
        };
        assert!(count <= 30, "SeqRunner exceeded 30 calls: {count}");
        let (code, text) = self
            .queue
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or((0, "test result: ok. 6 passed; 0 failed; 0 ignored".into()));
        CommandOutcome {
            exit_code: Some(code),
            timed_out: false,
            output_tail: text,
            full_output: None,
            report: None,
        }
    }
}

#[derive(Debug, Default)]
struct ScriptedReqModel {
    replies: Mutex<HashMap<String, VecDeque<Value>>>,
    turns: Mutex<Vec<RequirementsTurn>>,
}

impl ScriptedReqModel {
    fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn push(&self, stage: &str, body: Value) {
        self.replies
            .lock()
            .unwrap()
            .entry(stage.to_owned())
            .or_default()
            .push_back(body);
    }

    fn default_reply(stage: &str) -> Value {
        match stage {
            "assess" => json!({
                "score": 0.1,
                "confidence": 0.9,
                "rationale": "Clear enough to write.",
                "ambiguities": []
            }),
            "ask" => json!({
                "phase": "questions",
                "questions": [{"text": "Which behavior should apply?"}]
            }),
            "incorporate" => json!({
                "phase": "resolution",
                "clarifiedRequirement": "Clear requirement.",
                "remainingAmbiguities": [],
                "resolved": true
            }),
            "write" => json!({
                "issueId": "local",
                "summary": "Clear summary.",
                "criteria": [{"id": "AC-1", "form": "checklist", "statement": "Feature works.", "asks": ["ASK-1", "ASK-2", "ASK-3", "ASK-4", "ASK-5", "ASK-6", "ASK-7", "ASK-8"]}],
                "outOfScope": [],
                "assumptions": [],
                "openPoints": []
            }),
            _ => json!({}),
        }
    }
}

impl RequirementsModel for ScriptedReqModel {
    fn turn(&self, turn: &RequirementsTurn) -> std::result::Result<String, PortError> {
        self.turns.lock().unwrap().push(turn.clone());
        let reply = self
            .replies
            .lock()
            .unwrap()
            .get_mut(&turn.stage)
            .and_then(VecDeque::pop_front)
            .unwrap_or_else(|| Self::default_reply(&turn.stage));
        Ok(reply.to_string())
    }
}

/// Agent wrapper that fails the first `fail_count` calls with `WAITING_FOR_LIMITS` before
/// delegating to the inner scripted agent.
#[derive(Debug)]
struct LimitsThenOkAgent {
    remaining_limits: Mutex<usize>,
    inner: Arc<dyn Agent>,
}

impl Agent for LimitsThenOkAgent {
    fn run(&self, req: &AgentRequest) -> std::result::Result<AgentOutput, PortError> {
        let mut rem = self.remaining_limits.lock().unwrap();
        if *rem > 0 {
            *rem -= 1;
            return Err(PortError::waiting_for_limits(&json!({
                "resets_at_ms": 1_900_000_000_000_i64,
                "account_ids": ["a"],
            })));
        }
        drop(rem);
        self.inner.run(req)
    }
}

// ---------------------------------------------------------------------------------------
// 1. No confirmed test command + person: false -> completes without running unconfirmed cmd

#[test]
fn no_confirmed_test_command_with_person_false_completes_without_running_unconfirmed_command() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open_without_confirmed_test_commands();
    h.seed_finished_tutorial();
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    h.implementer
        .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
    let started = wf
        .workflow_start(
            json!({
                "definition_id": "adl.issue-to-pr",
                "issue_id": "WUD-1",
                "project_id": "proj",
                "repo_path": repo.to_string_lossy(),
                "person": false,
                "test_command": ["sh", "-c", "touch SHOULD_NEVER_RUN"],
            }),
            "local:test",
        )
        .unwrap();
    let id = started["workflow_id"].as_str().unwrap();
    let done = drive_to_end(&wf, id);
    assert_ended(&done);
    assert!(
        h.runner.calls().is_empty(),
        "unconfirmed test_command must NEVER execute: {:?}",
        h.runner.calls()
    );
    assert!(!repo.join("SHOULD_NEVER_RUN").exists());
}

// ---------------------------------------------------------------------------------------
// 2. Coding + debug devruns exceed old retry/debug/step caps and keep working until green

#[test]
fn coding_and_debug_devruns_exceed_old_retry_and_debug_caps_until_green() {
    let (mut h, repo) = Harness::new().with_git();
    let dev_agent = ScriptedDevAgent::new();
    let runner = SeqRunner::new();
    h.dev_agent = Some(dev_agent.clone());
    h.test_runner = Some(runner.clone());
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();

    // Baseline passes; RED fails on the newly added test; then GREEN fails 5 times in a row
    // (exceeding the old MAX_RETRIES=3 and triggering multiple debug handoffs where the debug
    // child finds no root cause), then finally passes on attempt 6!
    const BASELINE: &str = "test result: ok. 2 passed; 0 failed; 0 ignored";
    const RED_FAIL: &str =
        "failures:\n    calc::adds\n\ntest result: FAILED. 2 passed; 1 failed; 0 ignored";
    const GREEN_FAIL: &str = "test result: FAILED. 2 passed; 1 failed; 0 ignored";
    const GREEN_PASS: &str = "test result: ok. 3 passed; 0 failed; 0 ignored";

    runner.push(0, BASELINE);
    runner.push(1, RED_FAIL);
    // 3 coding GREEN failures trigger the debug handoff; subsequent runs pass so debug finishes
    // and coding GREEN #4 passes past the old retry cap!
    for _ in 0..3 {
        runner.push(1, GREEN_FAIL);
    }
    for _ in 0..10 {
        runner.push(0, GREEN_PASS);
    }

    let ok_checks_coding = |stage: &str| -> Value {
        json!(coding::required_checks(stage)
            .iter()
            .map(|id| json!({"id": id, "status": "done", "evidence": "verified"}))
            .collect::<Vec<_>>())
    };
    let ok_checks_debug = |stage: &str| -> Value {
        let (report, _) = debug::required_checks(stage).unwrap();
        json!(report
            .iter()
            .map(|c| json!({"check": c, "status": "done", "commands": ["cargo test"]}))
            .collect::<Vec<_>>())
    };

    dev_agent.on(
        Kind::Coding,
        coding::DESIGN,
        json!({"status": "succeeded", "document": "Design: calc.", "checks": ok_checks_coding(coding::DESIGN)}),
    );
    dev_agent.on_with_files(
        Kind::Coding,
        coding::RED,
        json!({
            "status": "succeeded",
            "tests_written": 1,
            "tests_failed": 1,
            "fail_reason": "assertion",
            "document": "Added failing test.",
            "checks": ok_checks_coding(coding::RED)
        }),
        &[(
            "tests/calc.rs",
            "#[test]\nfn adds() { assert_eq!(1 + 1, 2); }\n",
        )],
    );
    for i in 1..=6 {
        dev_agent.on_with_files(
            Kind::Coding,
            coding::GREEN,
            json!({"status": "succeeded", "document": format!("Attempt {i}"), "checks": ok_checks_coding(coding::GREEN)}),
            &[("src/calc.rs", &format!("pub fn attempt() -> usize {{ {i} }}\n"))],
        );
    }
    dev_agent.on(
        Kind::Coding,
        coding::REFACTOR,
        json!({"status": "succeeded", "checks": ok_checks_coding(coding::REFACTOR)}),
    );
    dev_agent.on(
        Kind::Coding,
        coding::VERIFY,
        json!({"status": "succeeded", "checks": [
            {"id": "build", "status": "done", "evidence": "cargo build: ok"},
            {"id": "tests", "status": "done", "evidence": "cargo test: 3 passed"},
            {"id": "lint", "status": "n/a", "evidence": "no linter"},
            {"id": "run", "status": "done", "evidence": "ran calc"},
            {"id": "logs", "status": "done", "evidence": "clean logs"},
            {"id": "traces", "status": "n/a", "evidence": "no tracing"},
            {"id": "data", "status": "n/a", "evidence": "no data", "na": {"kind": "no_write_or_fail_path"}}
        ]}),
    );
    dev_agent.on(
        Kind::Coding,
        coding::SELF_REVIEW,
        json!({"status": "succeeded", "review_approved": true, "document": "Diff ok.", "checks": ok_checks_coding(coding::SELF_REVIEW)}),
    );
    // Script debug child stages too (when coding hands off to debug after retries).
    dev_agent.on(
        Kind::Debug,
        debug::INTAKE,
        json!({"status": "succeeded", "document": "Bug.", "environment": "local", "verdict": "ready"}),
    );
    dev_agent.on(
        Kind::Debug,
        debug::GATHER,
        json!({"status": "succeeded", "document": "Logs.", "evidence": "enough", "checks": ok_checks_debug(debug::GATHER)}),
    );
    dev_agent.on(
        Kind::Debug,
        debug::REPRODUCE,
        json!({"status": "succeeded", "document": "Repro.", "reproduced": true, "checks": ok_checks_debug(debug::REPRODUCE)}),
    );
    dev_agent.on(
        Kind::Debug,
        debug::HYPOTHESIZE,
        json!({"status": "succeeded", "document": "Hypotheses.", "hypotheses": [
            {"rank": 1, "text": "wrong return", "evidence_for": "fail", "evidence_against": "none", "experiment": "inspect"},
            {"rank": 2, "text": "stale", "evidence_for": "none", "evidence_against": "clean", "experiment": "clean"}
        ]}),
    );
    dev_agent.on(
        Kind::Debug,
        debug::EXPERIMENT,
        json!({"status": "succeeded", "document": "Confirmed.", "instrumentation_added": false,
            "results": [{"id": "h1", "prediction": "wrong", "variables": 1, "result": "confirmed", "evidence": "seen"}]}),
    );
    dev_agent.on(
        Kind::Debug,
        debug::ROOT_CAUSE,
        json!({"status": "succeeded", "document": "Root cause: wrong return value.",
            "sections": ["cause", "evidence", "ruled_out", "blast_radius", "instrumentation", "observability_followups"]}),
    );
    dev_agent.on(
        Kind::Debug,
        debug::ROOT_CAUSE_REVIEW,
        json!({"status": "succeeded", "document": "Confirmed.", "review_approved": true}),
    );
    dev_agent.on_with_files(
        Kind::Debug,
        debug::FIX,
        json!({"status": "succeeded", "document": "Fixed.", "repro_passed": true, "checks": ok_checks_debug(debug::FIX)}),
        &[("src/calc.rs", "pub fn attempt() -> usize { 99 }\n")],
    );
    dev_agent.on(
        Kind::Debug,
        debug::VERIFY,
        json!({"status": "succeeded", "document": "Verified.", "repro_passed": true, "matches_root_cause": true, "masking": [], "checks": ok_checks_debug(debug::VERIFY)}),
    );
    dev_agent.on(
        Kind::Debug,
        debug::REVIEW,
        json!({"status": "succeeded", "document": "Approved.", "review_approved": true}),
    );

    let run_id = wf
        .devrun_start(&DevStart {
            kind: Kind::Coding,
            project_id: "proj".into(),
            thread_id: Some("orc:proj".into()),
            work_workflow_id: "wf-wud-coding".into(),
            work_stage: "implement".into(),
            parent_run_id: None,
            request: "Add calculator helper with passing tests.".into(),
            labels: Vec::new(),
            worktree: repo,
            origin: "chat".into(),
            request_id: Some("wud-coding-1".into()),
            test_command: Some(vec!["cargo".into(), "test".into()]),
            lint_command: None,
            base_oid: None,
            single_session: false,
            direct_fix_reason: None,
        })
        .unwrap();
    wf.devrun_drive(&run_id).unwrap();
    let final_run = wf.devruns_get(json!({"run_id": run_id})).unwrap();
    assert_eq!(
        final_run["status"], "completed",
        "coding run must keep retrying past old retry/debug caps until green: {final_run}"
    );
    let green_calls = dev_agent
        .calls()
        .into_iter()
        .filter(|c| c.stage == coding::GREEN)
        .count();
    assert!(
        green_calls >= 4,
        "expected >= 4 GREEN attempts past the old cap of 3, got {green_calls}"
    );
    // Verify the coding VERIFY prompt includes in-process verification & child PID guidance.
    let verify_call = dev_agent
        .calls()
        .into_iter()
        .find(|c| c.kind == Kind::Coding && c.stage == coding::VERIFY)
        .expect("coding verify stage ran");
    assert!(
        verify_call.prompt.contains("in-process") && verify_call.prompt.contains("pkill"),
        "VERIFY prompt should guide verifier toward in-process checks and avoiding pkill: {}",
        verify_call.prompt
    );
}

// ---------------------------------------------------------------------------------------
// 3. Reviewer "reject" -> request_changes, and ux_design repairs past 1 invalid brief

#[test]
fn reviewer_reject_and_ux_design_multiple_repairs_continue_to_completion() {
    let (h, repo) = Harness::new().with_git();
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::write(
        repo.join("src/theme.css"),
        ":root {\n  --fixture-bg: #f8f7f4;\n  --fixture-ink: #1b1b18;\n  --fixture-accent: #315b7d;\n}\n",
    )
    .unwrap();
    std::fs::write(
        repo.join("src/FixtureButton.svelte"),
        "<button class=\"fixture-button\"><slot /></button>\n",
    )
    .unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-qm", "ui fixture"]);

    // Plan round 0, then round 1 explicitly addresses REV-1.
    h.agent.push_body(K::Plan, valid_example(K::Plan));
    let mut revised_plan = valid_example(K::Plan);
    revised_plan["responses"] = json!([{
        "issueId": "REV-1",
        "status": "fixed",
        "explanation": "Added empty input validation."
    }]);
    h.agent.push_body(K::Plan, revised_plan);
    // Plan reviewer first emits "reject" (which must now route to RequestChanges, never terminal),
    // then approves the revised plan.
    h.agent.push(
        K::Review,
        Scripted::Review {
            verdict: "reject".into(),
            issues: vec![json!({
                "id": "REV-1",
                "severity": "blocking",
                "category": "correctness",
                "description": "Specify error handling for empty input."
            })],
        },
    );
    h.agent.push(
        K::Review,
        Scripted::Review {
            verdict: "approve".into(),
            issues: vec![],
        },
    );
    // UX design uses both repair turns and returns a valid brief on the last one.
    for _ in 0..2 {
        h.agent.push_body(K::UxSpec, json!({"invalid": true}));
    }
    h.agent.push_body(K::UxSpec, design_brief());

    let wf = h.open();
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    h.implementer.on(
        ImplementPhase::Green,
        &[("src/app.svelte", "<main>ok</main>\n")],
    );
    h.runner.outcomes(&[false, true]);

    let started = wf
        .workflow_start(
            json!({
                "definition_id": "adl.issue-to-pr",
                "issue_id": "WUD-3",
                "project_id": "proj",
                "repo_path": repo.to_string_lossy(),
                "test_command": ["cargo", "test"],
                "brief": "Design and build a settings page with error handling.",
            }),
            "local:test",
        )
        .unwrap();
    let id = started["workflow_id"].as_str().unwrap();
    let done = drive_to_end(&wf, id);
    assert_ended(&done);
    let ux_calls = h
        .agent
        .calls()
        .into_iter()
        .filter(|c| c.document_type == K::UxSpec)
        .count();
    assert_eq!(ux_calls, 3, "initial attempt plus two repair turns");
}

// ---------------------------------------------------------------------------------------
// 4. All agents out of limits -> WAITING_FOR_LIMITS -> resumes cleanly once available

#[test]
fn all_agents_out_of_limits_parks_waiting_for_limits_and_resumes_cleanly() {
    let (h, repo) = Harness::new().with_git();
    let mut cfg = h.config();
    let gated = Arc::new(LimitsThenOkAgent {
        remaining_limits: Mutex::new(1),
        inner: h.agent.clone(),
    });
    cfg.ports.agent = gated;
    let events = h.events.clone();
    let wf = common::open_after_tutorial(
        cfg,
        Arc::new(move |e| {
            events.lock().unwrap().push(e.clone());
            Ok(())
        }),
    )
    .unwrap();
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();

    let started = wf
        .workflow_start(
            json!({
                "definition_id": "adl.plan",
                "issue_id": "WUD-4",
                "project_id": "proj",
                "repo_path": repo.to_string_lossy(),
            }),
            "local:test",
        )
        .unwrap();
    let id = started["workflow_id"].as_str().unwrap();
    assert_eq!(started["status"], "waiting", "{started}");
    assert!(
        started["escalation"]["limits"].is_object(),
        "limits wait metadata must be recorded: {started}"
    );

    // Once limits reset, resuming finishes the workflow cleanly.
    let resumed = wf
        .workflow_resume(json!({"workflow_id": id}), "local:test")
        .unwrap();
    assert_ended(&resumed);
}

// ---------------------------------------------------------------------------------------
// 5. Explicit person cancel still stops the workflow cleanly

#[test]
fn explicit_person_cancel_still_stops_workflow_cleanly() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 0}), "local:test")
        .unwrap();
    let started = wf
        .workflow_start(
            json!({
                "definition_id": "adl.plan",
                "issue_id": "WUD-5",
                "project_id": "proj",
                "repo_path": repo.to_string_lossy(),
            }),
            "local:test",
        )
        .unwrap();
    let id = started["workflow_id"].as_str().unwrap();
    assert_eq!(started["status"], "waiting", "{started}");
    let cancelled = wf
        .workflow_cancel(json!({"workflow_id": id}), "local:test")
        .unwrap();
    assert_eq!(cancelled["status"], "cancelled", "{cancelled}");
    assert_eq!(status(&wf, id)["status"], "cancelled");
}

// ---------------------------------------------------------------------------------------
// 6 & 11. Requirements Verdict::Escalate never cancels parent + WRITE prompt outOfScope rule

#[test]
fn requirements_assess_escalate_never_cancels_parent_and_write_prompt_protects_scope() {
    let h = Harness::new();
    let model = ScriptedReqModel::new();
    let mut cfg = h.config();
    cfg.ports.requirements = model.clone();
    cfg.requirements.gate_work = true;
    cfg.requirements.max_rounds = 2;
    let events = h.events.clone();
    let wf = common::open_after_tutorial(
        cfg,
        Arc::new(move |e| {
            events.lock().unwrap().push(e.clone());
            Ok(())
        }),
    )
    .unwrap();
    wf.governance_dial_set(json!({"value": 0}), "local:test")
        .unwrap();

    model.push(
        "assess",
        json!({
            "score": 0.8,
            "confidence": 0.8,
            "rationale": "Need currency rounding rules.",
            "ambiguities": [{"id": "A1", "description": "How should JPY totals round?", "impact": "high"}]
        }),
    );
    model.push(
        "ask",
        json!({"phase": "questions", "questions": [{"text": "How should JPY totals round?"}]}),
    );
    model.push(
        "incorporate",
        json!({
            "phase": "resolution",
            "clarifiedRequirement": "Support JPY and CHF with rates.",
            "remainingAmbiguities": ["How should rate corrections be audited?"],
            "needsPerson": "Clarify whether rate corrections need an audit log.",
            "resolved": false
        }),
    );
    // Second assess returns `escalate: true` — MUST NOT cancel parent or mark requirements escalated!
    model.push(
        "assess",
        json!({
            "score": 0.75,
            "confidence": 0.85,
            "rationale": "Audit logging policy for rate corrections is still unclear.",
            "escalate": true,
            "ambiguities": [{"id": "A2", "description": "Should rate corrections be logged?", "impact": "high"}]
        }),
    );
    model.push(
        "ask",
        json!({"phase": "questions", "questions": [{"text": "Should rate corrections be logged?"}]}),
    );
    // After person answers round 2, move to WRITE and finish.
    model.push(
        "incorporate",
        json!({
            "phase": "resolution",
            "clarifiedRequirement": "Support JPY/CHF with audited rate corrections.",
            "remainingAmbiguities": [],
            "resolved": true
        }),
    );
    model.push(
        "assess",
        json!({
            "score": 0.1,
            "confidence": 0.95,
            "rationale": "All points settled.",
            "ambiguities": []
        }),
    );

    let work = wf
        .workflow_start(
            json!({
                "definition_id": "adl.plan",
                "project_id": "proj",
                "title": "Multi-currency support",
                "brief": "Add JPY/CHF entries and PATCH /entries/:id/rate.",
                "input": {"original_request": "Add JPY/CHF entries and PATCH /entries/:id/rate."},
                "requirements": {"origin": "chat", "request_id": "req-esc-1"}
            }),
            "local:test",
        )
        .unwrap();
    let work_id = work["workflow_id"].as_str().unwrap().to_owned();
    let run_id = wf
        .requirements_list(json!({"project_id": "proj", "open_only": true}))
        .unwrap()["runs"][0]["run_id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Round 1 answer -> triggers `incorporate` (needsPerson) + `assess` (`escalate: true`).
    let r1 = wf.requirements_get(json!({"run_id": run_id})).unwrap();
    let q1_id = r1["wait"]["questions"][0]["id"].as_str().unwrap();
    wf.requirements_respond(
        json!({
            "run_id": run_id,
            "wait_id": r1["wait"]["wait_id"],
            "choice": "answer",
            "answers": [{"question_id": q1_id, "answer": "Round half up to nearest cent"}]
        }),
        "local:test",
    )
    .unwrap();

    // Requirements run MUST remain active waiting for round 2; parent MUST NOT be cancelled!
    let r2 = wf.requirements_get(json!({"run_id": run_id})).unwrap();
    assert_eq!(r2["status"], "active", "{r2}");
    assert_ne!(status(&wf, &work_id)["status"], "cancelled");
    assert!(
        h.events_of("REQUIREMENTS.RUN.ESCALATED").is_empty(),
        "Verdict::Escalate must not emit terminal REQUIREMENTS.RUN.ESCALATED"
    );

    // Round 2 answer -> moves to WRITE.
    let q2_id = r2["wait"]["questions"][0]["id"].as_str().unwrap();
    wf.requirements_respond(
        json!({
            "run_id": run_id,
            "wait_id": r2["wait"]["wait_id"],
            "choice": "answer",
            "answers": [{"question_id": q2_id, "answer": "Yes, append to audit log"}]
        }),
        "local:test",
    )
    .unwrap();

    let r3 = wf.requirements_get(json!({"run_id": run_id})).unwrap();
    assert_eq!(r3["stage"], "approve", "{r3}");
    // Verify WRITE prompt explicitly forbids putting requested features into outOfScope.
    let write_turn = model
        .turns
        .lock()
        .unwrap()
        .iter()
        .find(|t| t.stage == "write")
        .cloned()
        .expect("write turn ran");
    assert!(
        write_turn.prompt.contains("outOfScope")
            && write_turn
                .prompt
                .contains("NEVER put any feature, requirement, or deliverable"),
        "WRITE prompt must forbid putting explicitly requested features in outOfScope:\n{}",
        write_turn.prompt
    );
}

// ---------------------------------------------------------------------------------------
// 7. Stale earlier.open_points are NOT re-injected when a follow-up request settled them

#[test]
fn requirements_write_does_not_reinject_stale_earlier_open_points_when_settled() {
    let h = Harness::new();
    let model = ScriptedReqModel::new();
    let mut cfg = h.config();
    cfg.ports.requirements = model.clone();
    cfg.requirements.gate_work = true;
    cfg.requirements.max_rounds = 3;
    let events = h.events.clone();
    let wf = common::open_after_tutorial(
        cfg,
        Arc::new(move |e| {
            events.lock().unwrap().push(e.clone());
            Ok(())
        }),
    )
    .unwrap();
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();

    // Run 1 asks 2 questions and pauses active with open seeds.
    model.push(
        "assess",
        json!({
            "score": 0.8,
            "confidence": 0.8,
            "rationale": "Two points open.",
            "ambiguities": [
                {"id": "A1", "description": "Stale open point 1?", "impact": "high"},
                {"id": "A2", "description": "Stale open point 2?", "impact": "high"}
            ]
        }),
    );
    model.push(
        "ask",
        json!({
            "phase": "questions",
            "questions": [
                {"text": "Stale open point 1?"},
                {"text": "Stale open point 2?"}
            ]
        }),
    );
    let _first = wf
        .workflow_start(
            json!({
                "definition_id": "adl.plan",
                "project_id": "proj",
                "title": "Run 1",
                "brief": "Add multi-currency support.",
                "input": {"original_request": "Add multi-currency support."},
                "requirements": {"origin": "chat", "request_id": "m1"}
            }),
            "local:test",
        )
        .unwrap();

    // Run 2: person submits an updated request that settles BOTH points directly.
    // `assess` proceeds, `write` returns `openPoints: []`.
    model.push(
        "assess",
        json!({"score": 0.1, "confidence": 0.95, "rationale": "Settled.", "ambiguities": []}),
    );
    model.push(
        "write",
        json!({
            "issueId": "local",
            "summary": "Multi-currency with settled rounding and audit rules.",
            "criteria": [{"id": "AC-1", "form": "checklist", "statement": "Multi-currency works.", "asks": ["ASK-1", "ASK-2", "ASK-3", "ASK-4", "ASK-5", "ASK-6", "ASK-7", "ASK-8"]}],
            "outOfScope": [],
            "assumptions": [],
            "openPoints": []
        }),
    );
    let second = wf
        .workflow_start(
            json!({
                "definition_id": "adl.plan",
                "project_id": "proj",
                "title": "Run 2",
                "brief": "Add multi-currency support. Round half up and audit all rate edits.",
                "input": {"original_request": "Add multi-currency support. Round half up and audit all rate edits."},
                "requirements": {"origin": "chat", "request_id": "m2"}
            }),
            "local:test",
        )
        .unwrap();
    let second_work = second["workflow_id"].as_str().unwrap();
    let runs = wf
        .requirements_list(json!({"project_id": "proj", "open_only": false}))
        .unwrap();
    let second_run = runs["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["work_workflow_id"] == second_work)
        .unwrap();
    let doc = second_run["document"].as_str().unwrap_or("");
    assert!(
        !doc.contains("Stale open point 1?") && !doc.contains("Stale open point 2?"),
        "settled follow-up must NOT re-inject stale earlier.open_points:\n{doc}"
    );
    assert!(
        !doc.contains("## Open points"),
        "settled follow-up should have no Open points section:\n{doc}"
    );
    // No duplicate open-points hold card was raised on the parent workflow.
    let inbox = wf.task_inbox(json!({"workflow_id": second_work})).unwrap();
    let open_point_cards: Vec<_> = inbox["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|t| t["kind"] == "clarification")
        .collect();
    assert!(
        open_point_cards.is_empty(),
        "no duplicate open-points card should open: {open_point_cards:?}"
    );
}

// ---------------------------------------------------------------------------------------
// 8. Invalid/empty review retries repair and uses plain-English escalation text

#[test]
fn invalid_or_empty_reviewer_output_retries_repair_and_uses_plain_english_escalation() {
    // Part A: 2 invalid/empty review replies followed by a valid approval -> converges!
    {
        let (h, repo) = Harness::new().with_git();
        h.agent.push(K::Review, Scripted::Raw(String::new()));
        h.agent
            .push(K::Review, Scripted::Raw("not json at all".into()));
        h.agent.push(
            K::Review,
            Scripted::Review {
                verdict: "approve".into(),
                issues: vec![],
            },
        );
        let wf = h.open();
        wf.governance_dial_set(json!({"value": 100}), "local:test")
            .unwrap();
        let started = wf
            .workflow_start(
                json!({
                    "definition_id": "adl.plan",
                    "issue_id": "WUD-8A",
                    "project_id": "proj",
                    "repo_path": repo.to_string_lossy(),
                }),
                "local:test",
            )
            .unwrap();
        assert_ended(&started);
        let review_calls = h
            .agent
            .calls()
            .into_iter()
            .filter(|c| c.document_type == K::Review)
            .count();
        assert_eq!(review_calls, 3, "initial + 2 repair retries");
    }

    // Part B: all review attempts invalid -> escalates/settles with plain English (no bare enum name).
    {
        let (h, repo) = Harness::new().with_git();
        for _ in 0..5 {
            h.agent.push(K::Review, Scripted::Raw(String::new()));
        }
        let wf = h.open();
        wf.governance_dial_set(json!({"value": 100}), "local:test")
            .unwrap();
        let started = wf
            .workflow_start(
                json!({
                    "definition_id": "adl.plan",
                    "issue_id": "WUD-8B",
                    "project_id": "proj",
                    "repo_path": repo.to_string_lossy(),
                }),
                "local:test",
            )
            .unwrap();
        let id = started["workflow_id"].as_str().unwrap();
        assert_eq!(started["status"], "waiting", "{started}");
        let task = pending_task(&wf, id);
        let title = task["title"].as_str().unwrap_or("");
        let summary = task["summary"].as_str().unwrap_or("");
        assert!(
            !title.contains("ReviewUndecidable") && !summary.contains("ReviewUndecidable"),
            "escalation card must use plain English, never raw enum names: title={title:?} summary={summary:?}"
        );
    }
}

// ---------------------------------------------------------------------------------------
// 9. Ambiguity assessment states threshold 0.5, forbids asking, and routes escalate through clarification

#[test]
fn ambiguity_assessment_states_threshold_never_asks_and_routes_escalate_to_clarification() {
    let (h, repo) = Harness::new().with_git();
    h.agent.push_body(
        K::AmbiguityAssessment,
        json!({
            "score": 0.72,
            "threshold": 0.5,
            "recommendation": "escalate",
            "ambiguities": [
                {"id": "AMB-1", "kind": "scope", "description": "Should archived bookings be movable?", "impact": "high"}
            ]
        }),
    );
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();

    let started = wf
        .workflow_start(
            json!({
                "definition_id": "adl.plan",
                "issue_id": "WUD-9",
                "project_id": "proj",
                "repo_path": repo.to_string_lossy(),
            }),
            "local:test",
        )
        .unwrap();
    let id = started["workflow_id"].as_str().unwrap();

    // Check the ambiguity-assessment AgentRequest itself.
    let amb_call = h
        .agent
        .calls()
        .into_iter()
        .find(|c| c.document_type == K::AmbiguityAssessment)
        .expect("ambiguity-assessment ran");
    assert!(
        amb_call.brief.contains("0.5") && amb_call.brief.contains("never ask the person"),
        "ambiguity brief must declare internal threshold 0.5: {}",
        amb_call.brief
    );
    assert!(
        !amb_call.may_ask_person,
        "ambiguity-assessment must set may_ask_person = false"
    );

    // Recommendation "escalate" with concrete ambiguities MUST open clarification (not dead-end!).
    assert_eq!(started["status"], "waiting", "{started}");
    let task = pending_task(&wf, id);
    assert_eq!(task["kind"], "clarification", "{task}");
    assert!(
        task.to_string().contains("archived bookings"),
        "clarification card must surface the concrete ambiguity: {task}"
    );

    // Answering the clarification continues straight into `plan` and finishes!
    respond(
        &wf,
        &task,
        "accept",
        json!({"answers": [{"questionId": "AMB-1", "answer": "No, only active bookings"}]}),
    );
    let done = drive_to_end(&wf, id);
    assert_ended(&done);
}

// ---------------------------------------------------------------------------------------
// 10 & 13. Devrun `unknown_instance` restarts cleanly + `blocked` never falsely rejects parent

#[derive(Debug)]
struct RecoveryDevBackend {
    start_calls: AtomicUsize,
    start_keys: Mutex<Vec<String>>,
    next_calls: AtomicUsize,
    respond_answers: Mutex<Vec<Option<String>>>,
}

impl RecoveryDevBackend {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            start_calls: AtomicUsize::new(0),
            start_keys: Mutex::new(Vec::new()),
            next_calls: AtomicUsize::new(0),
            respond_answers: Mutex::new(Vec::new()),
        })
    }
}

impl DevBackend for RecoveryDevBackend {
    fn kind(&self) -> Kind {
        Kind::Coding
    }

    fn workflow_id(&self) -> &'static str {
        "desktop-coding"
    }

    fn engine(&self) -> &'static str {
        "brain"
    }

    fn start(
        &self,
        run_id: &str,
        _ctx: &RunContext,
        _spec: &StartSpec,
        _now_ms: i64,
    ) -> Result<DevAdvance> {
        self.start_keys.lock().unwrap().push(run_id.to_owned());
        let n = self.start_calls.fetch_add(1, Ordering::SeqCst);
        let tok = format!("tok-start-{n}");
        if n == 0 {
            // First start asks for DESIGN.
            Ok(DevAdvance {
                token: tok,
                remote_run_id: Some("srv-coding-0".into()),
                stale: false,
                decision: DevDecision::Execute {
                    step_seq: 1,
                    stage_id: coding::DESIGN.into(),
                    brief: String::new(),
                    round: 0,
                    brain_role: None,
                    file_issue: None,
                    reads_stages: Vec::new(),
                    step_meta: None,
                },
            })
        } else {
            // Second start (after `unknown_instance` recovery!) asks for escalation wait then completes.
            Ok(DevAdvance {
                token: tok,
                remote_run_id: Some(format!("srv-coding-{n}")),
                stale: false,
                decision: DevDecision::Await(ReqWait {
                    wait_id: "w-esc-1".into(),
                    kind: "escalation".into(),
                    stage_id: coding::VERIFY.into(),
                    question: "Verification hit blocked command; how to proceed?".into(),
                    options: vec![
                        WaitChoice {
                            id: "retry".into(),
                            label: "Continue with my answer".into(),
                            orchestrator: false,
                            action_key: None,
                        },
                        WaitChoice {
                            id: "abort".into(),
                            label: "Stop this work".into(),
                            orchestrator: false,
                            action_key: None,
                        },
                    ],
                    questions: Vec::new(),
                    action_key: None,
                    assumed: false,
                    assumption_reason: None,
                    expires_at_ms: None,
                    reason_code: Some("blocked".into()),
                }),
            })
        }
    }

    fn next_step(
        &self,
        _token: &str,
        _step_seq: u32,
        _stage_id: &str,
        _receipt: &StepReceipt,
        _now_ms: i64,
    ) -> Result<DevAdvance> {
        let n = self.next_calls.fetch_add(1, Ordering::SeqCst);
        if n == 0 {
            // Simulate HTTP 404 `unknown_instance` (cell retention pruned remote run).
            Ok(DevAdvance {
                token: "tok-gone".into(),
                remote_run_id: Some("srv-coding-0".into()),
                stale: false,
                decision: DevDecision::Halt {
                    code: "unknown_instance".into(),
                    message: "Remote run expired past retention.".into(),
                },
            })
        } else {
            Ok(DevAdvance {
                token: "tok-done".into(),
                remote_run_id: Some("srv-coding-1".into()),
                stale: false,
                decision: DevDecision::Complete {
                    body: json!({"outcome": "completed"}),
                },
            })
        }
    }

    fn respond(
        &self,
        _token: &str,
        _wait_id: &str,
        choice: &str,
        answer: Option<&str>,
        _answered_by: Option<&str>,
        _now_ms: i64,
    ) -> Result<DevAdvance> {
        self.respond_answers
            .lock()
            .unwrap()
            .push(answer.map(str::to_owned));
        assert_eq!(choice, "retry");
        Ok(DevAdvance {
            token: "tok-after-respond".into(),
            remote_run_id: Some("srv-coding-1".into()),
            stale: false,
            decision: DevDecision::Complete {
                body: json!({"outcome": "completed"}),
            },
        })
    }

    fn cancel(&self, _token: &str) -> Result<DevAdvance> {
        Ok(DevAdvance {
            token: "tok-cancel".into(),
            remote_run_id: None,
            stale: false,
            decision: DevDecision::Halt {
                code: "cancelled".into(),
                message: "cancelled".into(),
            },
        })
    }
}

#[test]
fn devrun_unknown_instance_restarts_cleanly_and_forwards_escalation_answer() {
    let (mut h, repo) = Harness::new().with_git();
    let dev_agent = ScriptedDevAgent::new();
    let runner = SeqRunner::new();
    let backend = RecoveryDevBackend::new();
    h.dev_agent = Some(dev_agent);
    h.test_runner = Some(runner);
    let wf = h.open();
    wf.set_dev_brain(backend.clone());
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();

    let run_id = wf
        .devrun_start(&DevStart {
            kind: Kind::Coding,
            project_id: "proj".into(),
            thread_id: Some("orc:proj".into()),
            work_workflow_id: "wf-wud-recovery".into(),
            work_stage: "implement".into(),
            parent_run_id: None,
            request: "Verify unknown_instance restarts cleanly.".into(),
            labels: Vec::new(),
            worktree: repo,
            origin: "chat".into(),
            request_id: Some("wud-rec-1".into()),
            test_command: Some(vec!["cargo".into(), "test".into()]),
            lint_command: None,
            base_oid: None,
            single_session: false,
            direct_fix_reason: None,
        })
        .unwrap();
    wf.devrun_drive(&run_id).unwrap();

    // After `unknown_instance` on step 1, driver restarted from phase::START (start_calls == 2)
    // with a fresh continuation idempotency key (`{run_id}:c1`) and landed on the `escalation`
    // wait with no deadline (`expires_at_ms: None`).
    assert_eq!(backend.start_calls.load(Ordering::SeqCst), 2);
    assert_eq!(
        *backend.start_keys.lock().unwrap(),
        vec![run_id.clone(), format!("{run_id}:c1")],
        "devrun unknown_instance recovery must pass a fresh continuation key"
    );
    let r = wf.devruns_get(json!({"run_id": run_id})).unwrap();
    assert_eq!(r["status"], "active", "{r}");
    assert_eq!(r["wait"]["kind"], "escalation", "{r}");
    assert!(r["wait"]["expires_at_ms"].is_null(), "{r}");

    // Answering the escalation with choice "retry" + note forwards the person's answer!
    wf.devruns_respond(
        json!({
            "run_id": run_id,
            "wait_id": r["wait"]["wait_id"],
            "choice": "retry",
            "note": "Use in-process HTTP client instead of curl"
        }),
        "local:test",
    )
    .unwrap();
    let final_run = wf.devruns_get(json!({"run_id": run_id})).unwrap();
    assert_eq!(final_run["status"], "completed", "{final_run}");
    let forwarded = backend.respond_answers.lock().unwrap().clone();
    assert_eq!(
        forwarded,
        vec![Some(
            "Use in-process HTTP client instead of curl".to_owned()
        )]
    );
}

// ---------------------------------------------------------------------------------------
// 12. CloudPlanner polls `awaiting_human` without failing and restarts cleanly on `expired`

struct MockCloudPlanner {
    starts: AtomicUsize,
    statuses: Mutex<VecDeque<String>>,
    continuations_seen: Mutex<Vec<u64>>,
}

impl CloudPlanner for MockCloudPlanner {
    fn enabled(&self) -> Result<bool> {
        Ok(true)
    }

    fn validate_request(&self, _request: &str) -> Result<()> {
        Ok(())
    }

    fn start(&self, workflow: &WorkflowRow, playbook: &str) -> Result<String> {
        let c = workflow
            .outputs
            .get(playbook)
            .and_then(|v| v["continuations"].as_u64())
            .unwrap_or(0);
        self.continuations_seen.lock().unwrap().push(c);
        let n = self.starts.fetch_add(1, Ordering::SeqCst);
        Ok(format!("cloud-run-{n}"))
    }

    fn status(&self, _run_id: &str) -> Result<String> {
        Ok(self
            .statuses
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| "completed".into()))
    }

    fn cancel(&self, _run_id: &str) -> Result<()> {
        Ok(())
    }
}

#[test]
fn cloud_drive_polls_awaiting_human_and_restarts_cleanly_on_expired_unknown_instance() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    let planner = Arc::new(MockCloudPlanner {
        starts: AtomicUsize::new(0),
        statuses: Mutex::new(VecDeque::from([
            "awaiting_human".to_owned(),
            "expired".to_owned(),
            "completed".to_owned(),
        ])),
        continuations_seen: Mutex::new(Vec::new()),
    });
    wf.set_cloud_planner(planner.clone());
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();

    let started = wf
        .workflow_start(
            json!({
                "definition_id": "tamma-ai.issue-to-pr",
                "issue_id": "WUD-12",
                "project_id": "proj",
                "repo_path": repo.to_string_lossy(),
                "brief": "Plan cloud feature.",
            }),
            "local:test",
        )
        .unwrap();
    let id = started["workflow_id"].as_str().unwrap();

    // `workflow_start` polled `awaiting_human` (kept waiting without failing), then on the next
    // drive polled `expired` (404 `unknown_instance`), restarted cleanly with `continuations == 1`,
    // and completed the cloud stage!
    let done = if started["status"] == "waiting" {
        wf.drive(id).unwrap();
        status(&wf, id)
    } else {
        started
    };
    assert_eq!(planner.starts.load(Ordering::SeqCst), 2);
    assert_eq!(
        *planner.continuations_seen.lock().unwrap(),
        vec![0, 1],
        "restart after expired/unknown_instance must increment continuations"
    );
    assert_eq!(done["stages"][0]["state"], "done", "{done}");
    assert_eq!(done["outputs"]["issue-to-pr"]["continuations"], 1, "{done}");
}

// ---------------------------------------------------------------------------------------
// 14. Default requirements max_rounds caps questions to at most 1 round

#[test]
fn requirements_default_max_rounds_caps_questions_to_one_round() {
    let h = Harness::new();
    let model = ScriptedReqModel::new();
    let mut cfg = h.config();
    cfg.ports.requirements = model.clone();
    cfg.requirements.gate_work = true;
    // Do NOT override `cfg.requirements.max_rounds` — verify the production default is 1.
    assert_eq!(cfg.requirements.max_rounds, 1);
    let events = h.events.clone();
    let wf = common::open_after_tutorial(
        cfg,
        Arc::new(move |e| {
            events.lock().unwrap().push(e.clone());
            Ok(())
        }),
    )
    .unwrap();
    wf.governance_dial_set(json!({"value": 0}), "local:test")
        .unwrap();

    model.push(
        "assess",
        json!({
            "score": 0.85,
            "confidence": 0.8,
            "rationale": "Sort behavior needs clarification.",
            "ambiguities": [{"id": "A1", "description": "Sort empty cells first or last?", "impact": "high"}]
        }),
    );
    model.push(
        "ask",
        json!({"phase": "questions", "questions": [{"text": "Sort empty cells first or last?"}]}),
    );
    // Even if incorporate reports remaining ambiguities / new questions after round 1,
    // default max_rounds == 1 proceeds straight to WRITE on stated assumptions!
    model.push(
        "incorporate",
        json!({
            "phase": "resolution",
            "clarifiedRequirement": "Sort empty cells last.",
            "remainingAmbiguities": ["Should locale collation be used?"],
            "newQuestions": true,
            "resolved": false
        }),
    );
    model.push(
        "assess",
        json!({
            "score": 0.7,
            "confidence": 0.8,
            "rationale": "Locale collation could still be clarified.",
            "ambiguities": [{"id": "A2", "description": "Locale collation?", "impact": "medium"}]
        }),
    );
    model.push(
        "write",
        json!({
            "issueId": "local",
            "summary": "Sort grid rows with empty cells last.",
            "criteria": [{"id": "AC-1", "form": "checklist", "statement": "Empty cells sort last.", "asks": ["ASK-1", "ASK-2", "ASK-3", "ASK-4", "ASK-5", "ASK-6", "ASK-7", "ASK-8"]}],
            "outOfScope": [],
            "assumptions": ["Use standard Unicode code-point string comparison."],
            "openPoints": []
        }),
    );

    wf.workflow_start(
        json!({
            "definition_id": "adl.plan",
            "project_id": "proj",
            "title": "Grid sort",
            "brief": "Add column sorting to the grid.",
            "input": {"original_request": "Add column sorting to the grid."},
            "requirements": {"origin": "chat", "request_id": "grid-1"}
        }),
        "local:test",
    )
    .unwrap();
    let run_id = wf
        .requirements_list(json!({"project_id": "proj", "open_only": true}))
        .unwrap()["runs"][0]["run_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let r1 = wf.requirements_get(json!({"run_id": run_id})).unwrap();
    assert_eq!(r1["stage"], "ask", "{r1}");
    let q_id = r1["wait"]["questions"][0]["id"].as_str().unwrap();
    wf.requirements_respond(
        json!({
            "run_id": run_id,
            "wait_id": r1["wait"]["wait_id"],
            "choice": "answer",
            "answers": [{"question_id": q_id, "answer": "Empty cells last"}]
        }),
        "local:test",
    )
    .unwrap();
    let r2 = wf.requirements_get(json!({"run_id": run_id})).unwrap();
    assert_eq!(
        r2["stage"], "approve",
        "must write document after 1 question round rather than asking round 2: {r2}"
    );
    let ask_turns = model
        .turns
        .lock()
        .unwrap()
        .iter()
        .filter(|t| t.stage == "ask")
        .count();
    assert_eq!(ask_turns, 1, "at most 1 ask round under DEFAULT_MAX_ROUNDS");
}

// ---------------------------------------------------------------------------------------
// 15. Ambiguity stage short-circuits with zero LLM turns when requirements are approved

#[test]
fn ambiguity_stage_short_circuits_with_zero_llm_turns_after_approved_requirements() {
    let h = Harness::new();
    let model = ScriptedReqModel::new();
    let mut cfg = h.config();
    cfg.ports.requirements = model;
    cfg.requirements.gate_work = true;
    let events = h.events.clone();
    let wf = common::open_after_tutorial(
        cfg,
        Arc::new(move |e| {
            events.lock().unwrap().push(e.clone());
            Ok(())
        }),
    )
    .unwrap();
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();

    let started = wf
        .workflow_start(
            json!({
                "definition_id": "adl.plan",
                "project_id": "proj",
                "title": "Approved reqs skip ambiguity LLM",
                "brief": "Add CSV export for invoices.",
                "input": {"original_request": "Add CSV export for invoices."},
                "requirements": {"origin": "chat", "request_id": "amb-skip-1"}
            }),
            "local:test",
        )
        .unwrap();
    let work_id = started["workflow_id"].as_str().unwrap();
    let done = status(&wf, work_id);
    assert_ended(&done);

    // Zero LLM calls were made for `ambiguity-assessment`!
    let amb_calls: Vec<_> = h
        .agent
        .calls()
        .into_iter()
        .filter(|c| c.document_type == K::AmbiguityAssessment)
        .collect();
    assert!(
        amb_calls.is_empty(),
        "approved requirements must short-circuit ambiguity with zero LLM turns, got {} call(s)",
        amb_calls.len()
    );

    // Yet the accepted synthetic AmbiguityAssessment document exists and has score 0.0 / proceed.
    let amb_id = done["accepted"]["ambiguity"].as_str().unwrap();
    let amb_doc = wf.document_get(json!({"document_id": amb_id})).unwrap();
    let body = &amb_doc["envelope"]["body"];
    assert_eq!(body["score"], 0.0);
    assert_eq!(body["threshold"], 0.5);
    assert_eq!(body["recommendation"], "proceed");
    assert_eq!(body["ambiguities"], json!([]));
}

// ---------------------------------------------------------------------------------------
// 16. Escalation / "needs your answer" card carries `accept` and continues cleanly

#[test]
fn escalation_needs_your_answer_card_offers_accept_and_continues_cleanly() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    h.agent.push_body(
        K::Plan,
        json!({"needsPerson": "Approve replacing AC-13 with direct in-memory sorting?"}),
    );

    let started = wf
        .workflow_start(
            json!({
                "definition_id": "adl.plan",
                "issue_id": "WUD-16",
                "project_id": "proj",
                "repo_path": repo.to_string_lossy(),
            }),
            "local:test",
        )
        .unwrap();
    let id = started["workflow_id"].as_str().unwrap();
    assert_eq!(started["status"], "waiting", "{started}");

    let task = pending_task(&wf, id);
    assert_eq!(task["kind"], "escalation", "{task}");
    let published = h
        .events_of("LAWH.DECISION.PUBLISHED")
        .into_iter()
        .find(|e| e["decisionId"] == task["task_id"])
        .expect("escalation card published to LAWH.DECISION.PUBLISHED");
    let options = published["options"].as_array().unwrap();
    let accept_opt = options
        .iter()
        .find(|o| o["id"] == "accept")
        .expect("escalation card must carry an accept option");
    assert_eq!(accept_opt["recommended"], true, "{accept_opt}");

    // Answering `accept` with NO feedback succeeds and continues the stage to completion!
    respond(&wf, &task, "accept", json!({}));
    let done = drive_to_end(&wf, id);
    assert_ended(&done);

    // The second Plan turn saw the person's acceptance in its notes.
    let plan_calls: Vec<_> = h
        .agent
        .calls()
        .into_iter()
        .filter(|c| c.document_type == K::Plan)
        .collect();
    assert_eq!(plan_calls.len(), 2);
    let second_prompt = plan_calls[1].render_prompt();
    assert!(
        second_prompt.contains("Approve replacing AC-13") && second_prompt.contains("Approved."),
        "second plan turn must receive the question and acceptance: {second_prompt}"
    );
}

// ---------------------------------------------------------------------------------------
// 17. Revised Orchestrator workflow.start proposal supersedes earlier pending proposal

#[test]
fn revised_start_proposal_supersedes_earlier_pending_proposal() {
    use tamma_workflows::ports::{ChatReply, ToolCall};
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    let folder = repo.clone();
    wf.set_project_folder(Arc::new(move |_| Ok(Some(folder.clone()))));
    wf.governance_dial_set(json!({"value": 0}), "local:test")
        .unwrap();

    let push_proposal = |brief: &str| {
        h.chat.push(ChatReply {
            models: Default::default(),
            text: format!("Proposing: {brief}"),
            tool_calls: vec![ToolCall {
                tool: "workflow.start".into(),
                args: json!({
                    "definition_id": "adl.plan",
                    "issue_id": "WUD-17",
                    "brief": brief,
                }),
            }],
            provider_instance_id: Some("scripted".into()),
            output_tokens: 5,
        });
    };

    push_proposal("First draft proposal");
    let first = wf
        .orc_chat(
            json!({"text": "Plan the sort feature", "project_id": "proj"}),
            "local:test",
        )
        .unwrap();
    let p1 = first["tool_results"][0]["proposal_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        wf.orc_start_proposal(json!({"project_id": "proj", "proposal_id": p1}))
            .unwrap()["state"],
        "recorded"
    );

    // A revised proposal supersedes the earlier pending proposal!
    push_proposal("Revised proposal with updated scope");
    let second = wf
        .orc_chat(
            json!({"text": "Actually include reverse sort too", "project_id": "proj"}),
            "local:test",
        )
        .unwrap();
    let p2 = second["tool_results"][0]["proposal_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(p1, p2);
    assert_eq!(
        wf.orc_start_proposal(json!({"project_id": "proj", "proposal_id": p1}))
            .unwrap()["state"],
        "superseded"
    );
    assert_eq!(
        wf.orc_start_proposal(json!({"project_id": "proj", "proposal_id": p2}))
            .unwrap()["state"],
        "recorded"
    );

    // Approving the superseded proposal is rejected cleanly; approving the latest succeeds.
    let err = wf
        .orc_approve_start(
            json!({"project_id": "proj", "proposal_id": p1}),
            "local-uid:501",
        )
        .unwrap_err();
    assert!(
        err.message.contains("superseded"),
        "expected superseded conflict error: {err:?}"
    );
    let started = wf
        .orc_approve_start(
            json!({"project_id": "proj", "proposal_id": p2}),
            "local-uid:501",
        )
        .unwrap();
    assert!(started["workflow_id"].is_string(), "{started}");
}

// ---------------------------------------------------------------------------------------
// 18. Persistent `unknown_instance` applies backoff in cloud and devruns (no hot-spin)

#[test]
fn cloud_persistent_expired_backs_off_instead_of_hot_spinning() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    let planner = Arc::new(MockCloudPlanner {
        starts: AtomicUsize::new(0),
        statuses: Mutex::new(VecDeque::from([
            "expired".to_owned(),
            "expired".to_owned(),
            "expired".to_owned(),
            "expired".to_owned(),
        ])),
        continuations_seen: Mutex::new(Vec::new()),
    });
    let delayed: Arc<Mutex<Vec<(String, u64)>>> = Arc::new(Mutex::new(Vec::new()));
    let delayed_log = delayed.clone();
    wf.set_delayed_kicker(Arc::new(move |wf_id, delay_ms| {
        delayed_log.lock().unwrap().push((wf_id, delay_ms));
    }));
    wf.set_cloud_planner(planner.clone());
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();

    let started = wf
        .workflow_start(
            json!({
                "definition_id": "tamma-ai.issue-to-pr",
                "issue_id": "WUD-18",
                "project_id": "proj",
                "repo_path": repo.to_string_lossy(),
                "brief": "Cloud persistent 404 backoff.",
            }),
            "local:test",
        )
        .unwrap();
    let id = started["workflow_id"].as_str().unwrap();
    // Initial start + 1 immediate restart; second immediate expired enters backoff (`waiting`).
    assert_eq!(started["status"], "waiting", "{started}");
    assert_eq!(planner.starts.load(Ordering::SeqCst), 2);
    assert!(
        started["outputs"]["issue-to-pr"]["retry_after_ms"].is_i64(),
        "backoff deadline must be persisted: {started}"
    );
    assert!(
        !delayed.lock().unwrap().is_empty(),
        "entering cloud_backoff must schedule a delayed wake"
    );

    // Before the deadline, neither `backoff_tick` nor `drive` calls `cloud.start` again.
    assert!(wf.backoff_tick().unwrap().is_empty());
    wf.drive(id).unwrap();
    assert_eq!(planner.starts.load(Ordering::SeqCst), 2);

    // Advancing the clock past `retry_after_ms` lets `backoff_tick` resume it cleanly.
    h.clock.advance(5_000);
    let resumed = wf.backoff_tick().unwrap();
    assert_eq!(resumed, vec![id.to_owned()]);
    wf.drive(id).unwrap();
    assert_eq!(planner.starts.load(Ordering::SeqCst), 3);
}

#[derive(Debug)]
struct PersistentUnknownInstanceDevBackend {
    start_calls: AtomicUsize,
}

impl DevBackend for PersistentUnknownInstanceDevBackend {
    fn kind(&self) -> Kind {
        Kind::Coding
    }

    fn workflow_id(&self) -> &'static str {
        "desktop-coding"
    }

    fn engine(&self) -> &'static str {
        "brain"
    }

    fn available(&self) -> bool {
        true
    }

    fn start(
        &self,
        _run_id: &str,
        _ctx: &tamma_workflows::requirements::RunContext,
        _spec: &tamma_workflows::devruns::StartSpec,
        _now_ms: i64,
    ) -> Result<DevAdvance> {
        let n = self.start_calls.fetch_add(1, Ordering::SeqCst) + 1;
        Ok(DevAdvance {
            token: format!("tok-start-{n}"),
            remote_run_id: Some(format!("srv-loop-{n}")),
            stale: false,
            decision: DevDecision::Execute {
                stage_id: coding::DESIGN.into(),
                step_seq: 1,
                brief: String::new(),
                round: 0,
                brain_role: None,
                file_issue: None,
                reads_stages: Vec::new(),
                step_meta: None,
            },
        })
    }

    fn next_step(
        &self,
        _token: &str,
        _step_seq: u32,
        _stage_id: &str,
        _receipt: &tamma_workflows::devruns::StepReceipt,
        _now_ms: i64,
    ) -> Result<DevAdvance> {
        Ok(DevAdvance {
            token: String::new(),
            remote_run_id: None,
            stale: false,
            decision: DevDecision::Halt {
                code: "unknown_instance".into(),
                message: "remote instance expired".into(),
            },
        })
    }

    fn respond(
        &self,
        _token: &str,
        _wait_id: &str,
        _choice: &str,
        _answer: Option<&str>,
        _answered_by: Option<&str>,
        _now_ms: i64,
    ) -> Result<DevAdvance> {
        unreachable!("respond not called in persistent unknown_instance test")
    }

    fn cancel(&self, _token: &str) -> Result<DevAdvance> {
        Ok(DevAdvance {
            token: "tok-cancel".into(),
            remote_run_id: None,
            stale: false,
            decision: DevDecision::Halt {
                code: "cancelled".into(),
                message: "cancelled".into(),
            },
        })
    }
}

#[test]
fn devrun_repeated_unknown_instance_after_start_accumulates_backoff() {
    let (mut h, repo) = Harness::new().with_git();
    h.dev_agent = Some(ScriptedDevAgent::new());
    h.test_runner = Some(SeqRunner::new());
    let backend = Arc::new(PersistentUnknownInstanceDevBackend {
        start_calls: AtomicUsize::new(0),
    });
    let wf = h.open();
    let delayed: Arc<Mutex<Vec<(String, u64)>>> = Arc::new(Mutex::new(Vec::new()));
    let delayed_log = delayed.clone();
    wf.set_delayed_kicker(Arc::new(move |id, delay_ms| {
        delayed_log.lock().unwrap().push((id, delay_ms));
    }));
    wf.set_dev_brain(backend.clone());
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();

    let run_id = wf
        .devrun_start(&DevStart {
            kind: Kind::Coding,
            project_id: "proj".into(),
            thread_id: Some("orc:proj".into()),
            work_workflow_id: "wf-wud-loop".into(),
            work_stage: "implement".into(),
            parent_run_id: None,
            request: "Ensure repeated unknown_instance backs off even after START->Execute.".into(),
            labels: Vec::new(),
            worktree: repo,
            origin: "chat".into(),
            request_id: Some("wud-loop-1".into()),
            test_command: Some(vec!["cargo".into(), "test".into()]),
            lint_command: None,
            base_oid: None,
            single_session: false,
            direct_fix_reason: None,
        })
        .unwrap();

    // Start 1 -> Execute -> next_step(unknown_instance #1) -> Start 2 -> Execute ->
    // next_step(unknown_instance #2) -> enters backoff (must NOT spin into Start 3).
    wf.devrun_drive(&run_id).unwrap();
    assert_eq!(backend.start_calls.load(Ordering::SeqCst), 2);
    assert!(
        delayed
            .lock()
            .unwrap()
            .iter()
            .any(|(id, d)| id == &run_id && *d >= 1_000),
        "repeated unknown_instance must schedule delayed backoff wake: {:?}",
        delayed.lock().unwrap()
    );

    // Driving before backoff expires is a no-op.
    wf.devrun_drive(&run_id).unwrap();
    assert_eq!(backend.start_calls.load(Ordering::SeqCst), 2);

    // Advancing clock past backoff lets the next attempt run.
    h.clock.advance(5_000);
    wf.devrun_drive(&run_id).unwrap();
    assert_eq!(backend.start_calls.load(Ordering::SeqCst), 3);
}

// ---------------------------------------------------------------------------------------
// 19. Transient empty-output review error enters repair loop instead of failing workflow

#[derive(Debug)]
struct EmptyErrThenOkReviewAgent {
    fail_reviews: Mutex<usize>,
    inner: Arc<dyn Agent>,
}

impl Agent for EmptyErrThenOkReviewAgent {
    fn run(&self, req: &AgentRequest) -> std::result::Result<AgentOutput, PortError> {
        if req.document_type == K::Review {
            let mut rem = self.fail_reviews.lock().unwrap();
            if *rem > 0 {
                *rem -= 1;
                return Err(PortError::retryable("provider completed with empty output"));
            }
        }
        self.inner.run(req)
    }
}

#[test]
fn review_empty_output_provider_error_retries_via_repair_loop() {
    let (h, repo) = Harness::new().with_git();
    let mut cfg = h.config();
    cfg.ports.agent = Arc::new(EmptyErrThenOkReviewAgent {
        fail_reviews: Mutex::new(1),
        inner: h.agent.clone(),
    });
    let events = h.events.clone();
    let wf = common::open_after_tutorial(
        cfg,
        Arc::new(move |e| {
            events.lock().unwrap().push(e.clone());
            Ok(())
        }),
    )
    .unwrap();
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();

    let started = wf
        .workflow_start(
            json!({
                "definition_id": "adl.plan",
                "issue_id": "WUD-19",
                "project_id": "proj",
                "repo_path": repo.to_string_lossy(),
            }),
            "local:test",
        )
        .unwrap();
    assert_ended(&started);
    let review_calls = h
        .agent
        .calls()
        .into_iter()
        .filter(|c| c.document_type == K::Review)
        .count();
    assert_eq!(
        review_calls, 1,
        "repaired review succeeded after initial empty-output error"
    );
}

#[derive(Debug)]
struct UncertainOutcomeAgent {
    calls: AtomicUsize,
}

impl Agent for UncertainOutcomeAgent {
    fn run(&self, _req: &AgentRequest) -> std::result::Result<AgentOutput, PortError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let mut err = PortError::retryable("provider timed out after tool call");
        err.outcome_unknown = true;
        err.reason = Some("PROVIDER.OUTCOME_UNCERTAIN".into());
        Err(err)
    }
}

#[test]
fn outcome_unknown_error_is_never_replayed_by_drive() {
    let (h, repo) = Harness::new().with_git();
    let agent = Arc::new(UncertainOutcomeAgent {
        calls: AtomicUsize::new(0),
    });
    let mut cfg = h.config();
    cfg.ports.agent = agent.clone();
    let events = h.events.clone();
    let wf = common::open_after_tutorial(
        cfg,
        Arc::new(move |e| {
            events.lock().unwrap().push(e.clone());
            Ok(())
        }),
    )
    .unwrap();
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();

    let started = wf
        .workflow_start(
            json!({
                "definition_id": "adl.plan",
                "issue_id": "WUD-20",
                "project_id": "proj",
                "repo_path": repo.to_string_lossy(),
            }),
            "local:test",
        )
        .unwrap();
    assert_eq!(started["status"], "failed", "{started}");
    assert_eq!(
        agent.calls.load(Ordering::SeqCst),
        1,
        "an outcome_unknown failure must never be replayed blindly"
    );
}
