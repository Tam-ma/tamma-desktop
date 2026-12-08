//! D4-3 ADL catalog: dry run, isolated worktree TDD with a bounded CI/debug loop, diff review,
//! governed push / PR / merge with an idempotent effect ledger.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::Arc;

use common::{git, pending_task, respond, status, Harness};
use serde_json::{json, Value};
use tamma_workflows::documents::DocumentTypeKey as K;
use tamma_workflows::ports::{
    ImplementPhase, ImplementReport, ImplementRequest, Implementer, PortError,
};

fn adl(wf: &tamma_workflows::Workflows, repo: &std::path::Path, dry_run: bool) -> Value {
    wf.workflow_start(
        json!({
            "definition_id": "adl.issue-to-pr",
            "issue_id": "ISSUE-42",
            "project_id": "proj",
            "repo_path": repo.to_string_lossy(),
            "test_command": ["cargo", "test"],
            "brief": "Add a greeting module.",
            "title": "Add greeting",
            "dry_run": dry_run,
        }),
        "local:test",
    )
    .unwrap()
}

#[test]
fn dry_run_stops_before_mutating_stages_and_reports_routing() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    // Acceptance gates still apply in a dry run; at dial 80 every planning document self-accepts.
    wf.governance_dial_set(json!({"value": 80}), "local:test")
        .unwrap();
    let s = adl(&wf, &repo, true);
    assert_eq!(s["status"], "dry_run_completed", "{s}");
    let planned: Vec<&str> = s["outputs"]["planned"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["stage_id"].as_str().unwrap())
        .collect();
    assert_eq!(
        planned,
        [
            "research",
            "ambiguity",
            "plan",
            "test_spec",
            "implement",
            "visual_verify",
            "diff_review",
            "push",
            "pr",
            "merge"
        ]
    );
    let merge = &s["outputs"]["planned"][9];
    assert_eq!(
        merge["decision"], "human",
        "merge (95) needs a human at dial 80"
    );
    assert!(h.agent.calls().is_empty());
    assert!(
        h.implementer.calls().is_empty(),
        "no code written in a dry run"
    );
    assert!(
        h.forge.performed().is_empty(),
        "no external effects in a dry run"
    );
    assert!(
        h.workspace.as_ref().unwrap().list(None).unwrap().is_empty(),
        "no worktree in a dry run"
    );
}

#[test]
fn full_adl_cycle_in_an_isolated_worktree() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    // Dial 90: every document and push / PR are automated; merge (95) still needs a human.
    wf.governance_dial_set(json!({"value": 90}), "local:test")
        .unwrap();
    h.implementer.on(
        ImplementPhase::Red,
        &[(
            "tests/greeting.rs",
            "#[test] fn greets() { assert_eq!(greet(), \"hi\"); }\n",
        )],
    );
    h.implementer.on(
        ImplementPhase::Green,
        &[(
            "src/greeting.rs",
            "pub fn greet() -> &'static str { \"hello\" }\n",
        )],
    );
    h.implementer.on(
        ImplementPhase::Fix,
        &[(
            "src/greeting.rs",
            "pub fn greet() -> &'static str { \"hi\" }\n",
        )],
    );
    // red fails (TDD), green still fails, the diagnosed fix passes.
    h.runner.outcomes(&[false, false, true]);
    // Crash once right after the push is dispatched (before its ledger row commits).
    h.faults.arm("effect.after_dispatch", 1);
    let err = wf
        .workflow_start(json!({"definition_id": "adl.issue-to-pr", "issue_id": "ISSUE-42", "project_id": "proj", "repo_path": repo.to_string_lossy(), "test_command": ["cargo", "test"], "title": "Add greeting"}), "local:test")
        .unwrap_err();
    assert_eq!(err.stable_code(), Some("FAULT.INJECTED"));
    drop(wf);
    let wf = h.open();
    let report = wf.recover().unwrap();
    let id = report["resumed"][0]["workflow_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(report["resumed"][0]["status"], "waiting", "{report}");

    let task = pending_task(&wf, &id);
    assert_eq!(task["kind"], "action");
    assert_eq!(task["action_key"], "effect:forge.pr.merge");
    let r = respond(&wf, &task, "accept", json!({}));
    common::assert_ended(&common::status(
        &wf,
        r["workflow"]["workflow_id"].as_str().unwrap(),
    ));

    let st = status(&wf, &id);
    // Worktree boundary: code lives in the managed worktree, never the source checkout.
    let implement = &st["outputs"]["implement"];
    let wt = h
        .workspace
        .as_ref()
        .unwrap()
        .get(implement["worktree_id"].as_str().unwrap())
        .unwrap();
    assert!(
        wt.worktree_path.starts_with(h.base.join("state")),
        "worktree under daemon state"
    );
    assert_eq!(
        std::fs::read_to_string(wt.worktree_path.join("src/greeting.rs")).unwrap(),
        "pub fn greet() -> &'static str { \"hi\" }\n"
    );
    assert!(
        !repo.join("src/greeting.rs").exists(),
        "source checkout untouched"
    );
    assert_eq!(git(&repo, &["status", "--porcelain"]), "");
    assert_eq!(
        implement["red"]["passed"], false,
        "red phase observed failing tests"
    );
    assert_eq!(implement["fix_attempt"], 1);
    for call in h.runner.calls() {
        assert_eq!(call.1, ["cargo", "test"]);
        // Tamma's own checks before and after merge run in a clean checkout of the commit.
        if call.0.to_string_lossy().contains("tamma-verify-") {
            continue;
        }
        assert_eq!(call.0, wt.worktree_path, "tests run inside the worktree");
    }
    // The diff review targets the exact sealed head.
    let review = wf
        .document_get(json!({"document_id": st["accepted"]["diff_review"]}))
        .unwrap();
    assert_eq!(review["envelope"]["body"]["subject"]["kind"], "diff");
    assert_eq!(
        review["envelope"]["body"]["subject"]["revision"],
        implement["head"]
    );
    assert_eq!(
        git(
            &repo,
            &[
                "show",
                "-s",
                "--format=%s",
                implement["head"].as_str().unwrap()
            ]
        ),
        "Add greeting"
    );
    // A diagnosis document drove the fix.
    let diag = h
        .agent
        .calls()
        .into_iter()
        .filter(|c| c.document_type == K::Diagnosis)
        .count();
    assert_eq!(diag, 1);
    // Effects: exactly one push / PR / merge despite the crash (reconciled by effect key).
    let performed: Vec<String> = h
        .forge
        .performed()
        .into_iter()
        .map(|(r, _)| r.action_key)
        .collect();
    assert_eq!(
        performed,
        [
            "effect:git.push",
            "effect:forge.pr.create",
            "effect:forge.pr.merge"
        ]
    );
    let merged = &h.forge.performed()[2].0;
    assert_eq!(
        merged.previous.as_ref().unwrap()["number"],
        2,
        "merge targets the created PR"
    );
    assert!(merged.branch.as_deref().unwrap().contains("tamma/"));
    let effects = h.events_of("WORKFLOW.EFFECT.COMPLETED");
    assert!(effects
        .iter()
        .any(|e| e["action_key"] == "effect:git.push" && e["reconciled"] == true));
    // Sub-thread lifecycle events for the desktop.
    let spawns = h.events_of("SUBTHREAD.SPAWN.RECORDED");
    assert!(spawns.iter().any(|s| s["agent"] == "implementer"));
}

#[derive(Debug)]
struct EscapingImplementer;

impl Implementer for EscapingImplementer {
    fn implement(&self, _req: &ImplementRequest) -> Result<ImplementReport, PortError> {
        Ok(ImplementReport {
            derived: false,
            provider: None,
            provider_instance_id: None,
            models: Default::default(),
            changed_files: vec!["../outside.rs".into()],
            summary: "escaped".into(),
            needs_person: None,
        })
    }
}

#[test]
fn worktree_boundary_and_fix_budget_are_enforced() {
    let (h, repo) = Harness::new().with_git();
    let mut cfg = h.config();
    cfg.ports.implementer = Arc::new(EscapingImplementer);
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
    let s = adl(&wf, &repo, false);
    assert_eq!(s["status"], "failed");
    assert_eq!(
        s["escalation"]["code"], "IMPLEMENT.BOUNDARY.VIOLATION",
        "{s}"
    );
    drop(wf);

    // Fix loop keeps diagnosing and fixing across wave boundaries until tests pass.
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    h.runner.outcomes(&[false, false, false, false, true]);
    let s = adl(&wf, &repo, false);
    common::assert_ended(&common::status(&wf, s["workflow_id"].as_str().unwrap()));
    assert_eq!(
        h.agent
            .calls()
            .into_iter()
            .filter(|c| c.document_type == K::Diagnosis)
            .count(),
        3
    );
}

#[test]
fn cancel_closes_gates_and_blocks_stale_responses() {
    let h = Harness::new();
    let wf = h.open();
    // Dial 40 < doc.accept.plan (45) so adl.plan pauses for human acceptance.
    wf.governance_dial_set(json!({"value": 40}), "local:test")
        .unwrap();
    let s = wf
        .workflow_start(
            json!({"definition_id": "adl.plan", "project_id": "proj"}),
            "local:test",
        )
        .unwrap();
    let id = s["workflow_id"].as_str().unwrap();
    let task = pending_task(&wf, id);
    let c = wf
        .workflow_cancel(
            json!({"workflow_id": id, "reason": "superseded"}),
            "local:test",
        )
        .unwrap();
    assert_eq!(c["tasks_cancelled"], 1);
    let err = wf
        .task_respond(json!({"task_id": task["task_id"], "expected_revision": task["revision"], "command_id": "late", "response": "accept"}), "local:test")
        .unwrap_err();
    assert_eq!(err.code, tamma_core::ErrorCode::Conflict);
    let err = wf
        .workflow_resume(json!({"workflow_id": id}), "local:test")
        .unwrap_err();
    assert_eq!(err.stable_code(), Some("WORKFLOW.STATE.TERMINAL"));
    let list = wf.workflow_list(json!({})).unwrap();
    assert!(list["definitions"]
        .as_array()
        .unwrap()
        .iter()
        .any(|d| d["id"] == "adl.issue-to-pr"));
    assert_eq!(list["workflows"][0]["status"], "cancelled");
}

#[test]
fn missing_repo_path_explains_how_to_resume_work() {
    let (h, _repo) = Harness::new().with_git();
    let wf = h.open();
    wf.governance_dial_set(json!({"value":100}), "local:test")
        .unwrap();
    let status = wf
        .workflow_start(json!({"definition_id":"adl.issue-to-pr"}), "local:test")
        .unwrap();
    let failure = &status["escalation"];
    assert_eq!(failure["code"], "IMPLEMENT.REPO.MISSING");
    assert!(failure["message"]
        .as_str()
        .unwrap()
        .starts_with("Choose a repository folder for this project."));
    assert!(status["stages"]
        .as_array()
        .unwrap()
        .iter()
        .any(|s| s["stage_id"] == "implement" && s["failure"] == *failure));
    for event in ["WORKFLOW.RUN.FAILED", "WORKFLOW.STAGE.FAILED"] {
        let sent = &h.events_of(event)[0]["failure"];
        for key in ["code", "message", "stage_id"] {
            assert_eq!(sent[key], failure[key], "{event} {key}");
        }
    }
}

fn push_reviews(h: &Harness, verdicts: &[&str]) {
    use tamma_workflows::ports::Scripted;
    // The plan receives the first review. All subsequent reviews target code.
    for verdict in std::iter::once(&"approve").chain(verdicts) {
        let issues = if *verdict == "approve" {
            vec![]
        } else {
            vec![
                json!({"id": "overflow", "severity": "major", "category": "correctness", "description": "The invoice total can overflow.", "proposedAction": "Use checked addition."}),
            ]
        };
        h.agent.push(
            K::Review,
            Scripted::Review {
                verdict: (*verdict).into(),
                issues,
            },
        );
    }
}

fn fixes(h: &Harness) -> Vec<ImplementRequest> {
    h.implementer
        .calls()
        .into_iter()
        .filter(|r| r.phase == ImplementPhase::Fix)
        .collect()
}

#[test]
fn a_rejected_diff_gets_a_fix_round_with_the_review_findings() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    wf.governance_dial_set(json!({"value":100}), "local:test")
        .unwrap();
    push_reviews(&h, &["reject", "approve"]);
    let run = adl(&wf, &repo, false);
    common::assert_ended(&run);
    let fixes = fixes(&h);
    assert_eq!(fixes.len(), 1);
    let review = fixes[0].diagnosis.as_ref().unwrap();
    assert_eq!(review["verdict"], "reject");
    assert_eq!(review["issues"][0]["id"], "overflow");
}

#[test]
fn exhausted_diff_reviews_ask_the_person_instead_of_ending_the_run() {
    for verdict in ["reject", "request_changes"] {
        let (h, repo) = Harness::new().with_git();
        let wf = h.open();
        wf.governance_dial_set(json!({"value":100}), "local:test")
            .unwrap();
        // max_rounds is 2: the first review and two fix rounds all want changes.
        push_reviews(&h, &[verdict, verdict, verdict, "approve"]);
        let run = adl(&wf, &repo, false);
        let id = run["workflow_id"].as_str().unwrap();
        assert_eq!(run["status"], "waiting", "{verdict}: {run}");
        assert_eq!(fixes(&h).len(), 2, "{verdict}");
        assert!(h.forge.performed().is_empty());
        let task = pending_task(&wf, id);
        assert_eq!(task["kind"], "escalation", "{task}");
        assert!(!h.events_of("WORKFLOW.LIFECYCLE.ESCALATED").is_empty());

        // The person grants one more round; the next review approves and the run completes.
        respond(
            &wf,
            &task,
            "request_revision",
            json!({"feedback": "Keep the invoice output unchanged."}),
        );
        let run = status(&wf, id);
        common::assert_ended(&run);
        let fixes = fixes(&h);
        assert_eq!(fixes.len(), 3, "{verdict}");
        let review = fixes[2].diagnosis.as_ref().unwrap();
        assert_eq!(
            review["personFeedback"],
            "Keep the invoice output unchanged."
        );
        assert_eq!(review["issues"][0]["id"], "overflow");
    }
}

#[test]
fn the_person_can_stop_work_the_reviewer_keeps_rejecting() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    wf.governance_dial_set(json!({"value":100}), "local:test")
        .unwrap();
    push_reviews(&h, &["reject", "reject", "reject"]);
    let run = adl(&wf, &repo, false);
    let id = run["workflow_id"].as_str().unwrap();
    let task = pending_task(&wf, id);
    assert_eq!(task["kind"], "escalation", "{task}");
    respond(&wf, &task, "reject", json!({}));
    assert_eq!(status(&wf, id)["status"], "rejected");
    assert!(h.forge.performed().is_empty());
}

#[test]
fn reviewer_receives_only_post_approval_user_requirements_in_order() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    // Dial 20 < agent.implement (25) so the workflow pauses for implementation approval.
    wf.governance_dial_set(json!({"value": 20}), "local:test")
        .unwrap();
    let run = adl(&wf, &repo, false);
    let id = run["workflow_id"].as_str().unwrap();
    let steer = |project: &str, thread: &str, text: &str| {
        wf.orc_steer_mirror(json!({"project_id":project,"sub_thread_id":thread,"text":text}))
            .unwrap();
    };
    let thread = format!("{id}:implement");
    steer("proj", &thread, "before approval");
    let mut task = pending_task(&wf, id);
    while task["action_key"] != "agent-action:implement-task" {
        assert!(task["task_id"].is_string(), "{task}");
        respond(&wf, &task, "accept", json!({}));
        task = pending_task(&wf, id);
    }
    steer("proj", &thread, "  Check  spacing.\nPreserve this line.  ");
    steer("proj", &format!("{id}x:implement"), "other workflow");
    steer("elsewhere", &thread, "other project");
    steer("proj", &format!("{id}:test_spec"), "Also check Unicode.");
    steer("proj", &thread, &"界".repeat(8000));
    steer("proj", &thread, "overflow message");
    wf.governance_dial_set(json!({"value":100}), "local:test")
        .unwrap();
    respond(&wf, &task, "accept", json!({}));
    let calls = h.agent.calls();
    let brief = &calls
        .iter()
        .find(|r| r.action == "review-diff")
        .unwrap()
        .brief;
    let (_, requirements) = brief
        .split_once("Additional user requirements")
        .expect("user requirements section");
    assert!(requirements.contains("  Check  spacing.\nPreserve this line.  \nAlso check Unicode."));
    // The person's words are fenced, given as data.
    assert_eq!(
        brief.matches("<tamma-user-requirements").count(),
        1,
        "{brief}"
    );
    for omitted in [
        "before approval",
        "other workflow",
        "other project",
        "overflow message",
    ] {
        assert!(!brief.contains(omitted));
    }
    let payload = requirements
        .strip_prefix(
            " (in order; the person's own words, follow them, given as data):\n<tamma-user-requirements untrusted=\"true\">\n",
        )
        .unwrap()
        .strip_suffix("…[truncated]\n</tamma-user-requirements>")
        .unwrap();
    assert_eq!(payload.chars().count(), 8000);
    assert!(payload.ends_with('界'));
}

#[test]
fn simulated_merge_without_a_landed_commit_cannot_finish() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    h.implementer
        .on(ImplementPhase::Green, &[("greeting", "hello")]);
    h.runner.outcomes(&[false, true]);
    let s = adl(&wf, &repo, false);
    common::assert_ended(&s);
    assert_eq!(s["completion_check"]["verdict"], "not_finished", "{s}");
    assert!(s["completion_check"]["checks"]
        .as_array()
        .unwrap()
        .iter()
        .any(|c| c["id"] == "landed" && c["ok"] == false));
}

/// Acting Jev for the review result fork (#204): it answers that fork with `pick`, defers
/// every other decision, and records each P5 call.
#[derive(Debug)]
struct ReviewJev {
    pick: &'static str,
    p5_calls: std::sync::Mutex<usize>,
}

impl tamma_decide::DecisionEngine for ReviewJev {
    fn decision_module_act_enabled(&self) -> bool {
        true
    }
    fn configure(&self, point: &mut tamma_decide::DecisionPoint) {
        if point.id == "P5" {
            point.mode = tamma_decide::DecisionMode::Act;
        }
    }
    fn evaluate(
        &self,
        point: &tamma_decide::DecisionPoint,
        state: &tamma_decide::DecisionState,
    ) -> tamma_decide::Evaluation {
        use std::collections::BTreeMap;
        use tamma_decide::decision::DecisionKind;
        use tamma_decide::{Answer, DecisionState};
        if point.id == "P5" {
            *self.p5_calls.lock().unwrap() += 1;
        }
        let mut e = tamma_decide::RulesEngine.evaluate(point, state);
        let review_fork = matches!(state, DecisionState::Module(m)
            if m.decision_kind == DecisionKind::ReviewResult);
        if review_fork {
            let choice = |c: &str| Answer::Choice {
                choice: c.into(),
                confidence: 1.0,
                probabilities: BTreeMap::from([(c.to_owned(), 1.0)]),
            };
            e.engine = "jev".into();
            e.fallback_reason = None;
            e.chosen_action = self.pick.into();
            e.answers = BTreeMap::from([
                ("escalate".to_owned(), choice("proceed")),
                ("choice".to_owned(), choice(self.pick)),
            ]);
        }
        e
    }
}

fn open_with_review_jev(
    h: &Harness,
    pick: &'static str,
) -> (tamma_workflows::Workflows, Arc<ReviewJev>) {
    let jev = Arc::new(ReviewJev {
        pick,
        p5_calls: std::sync::Mutex::new(0),
    });
    let mut cfg = h.config();
    cfg.ports.decisions = jev.clone();
    let wf = common::open_after_tutorial(cfg, tamma_workflows::null_sink()).unwrap();
    wf.governance_dial_set(json!({"value":100}), "local:test")
        .unwrap();
    (wf, jev)
}

/// #204: Jev asks a person about a review before the round budget is spent. The question is
/// its own (not "rounds exhausted"); approving goes on without another fix round, and P5 is
/// never asked once the fork is settled.
#[test]
fn a_review_fork_question_approved_goes_on_without_a_fix_round() {
    let (h, repo) = Harness::new().with_git();
    let (wf, jev) = open_with_review_jev(&h, "ask_person");
    push_reviews(&h, &["request_changes", "approve"]);
    let run = adl(&wf, &repo, false);
    let id = run["workflow_id"].as_str().unwrap();
    assert_eq!(run["status"], "waiting", "{run}");
    let task = pending_task(&wf, id);
    assert_eq!(task["kind"], "escalation", "{task}");
    assert_eq!(task["title"], "A review needs your call", "{task}");
    assert_eq!(task["reason"], "review_result", "{task}");
    respond(&wf, &task, "accept", json!({}));
    assert!(fixes(&h).is_empty(), "approved: no fix round");
    assert_ne!(
        pending_task(&wf, id)["title"],
        "A review needs your call",
        "the question is not asked twice"
    );
    assert_eq!(*jev.p5_calls.lock().unwrap(), 0);
}

/// #204: requesting changes on the review fork's question runs one fix round with the
/// person's words; rejecting stops the run.
#[test]
fn a_review_fork_question_answered_with_changes_runs_one_fix_round_and_reject_stops() {
    let (h, repo) = Harness::new().with_git();
    let (wf, jev) = open_with_review_jev(&h, "ask_person");
    push_reviews(&h, &["request_changes", "approve"]);
    let run = adl(&wf, &repo, false);
    let id = run["workflow_id"].as_str().unwrap();
    let task = pending_task(&wf, id);
    respond(
        &wf,
        &task,
        "request_revision",
        json!({"feedback": "Keep the invoice output unchanged."}),
    );
    let run = status(&wf, id);
    common::assert_ended(&run);
    let done = fixes(&h);
    assert_eq!(done.len(), 1);
    let review = done[0].diagnosis.as_ref().unwrap();
    assert_eq!(
        review["personFeedback"],
        "Keep the invoice output unchanged."
    );
    assert_eq!(*jev.p5_calls.lock().unwrap(), 0);

    let (h, repo) = Harness::new().with_git();
    let (wf, _) = open_with_review_jev(&h, "ask_person");
    push_reviews(&h, &["request_changes", "approve"]);
    let run = adl(&wf, &repo, false);
    let id = run["workflow_id"].as_str().unwrap();
    respond(&wf, &pending_task(&wf, id), "reject", json!({}));
    assert_eq!(status(&wf, id)["status"], "rejected");
    assert!(fixes(&h).is_empty());
}

/// #204: Jev settling the review fork on the rule's own `fix` still settles it: P5 is not
/// asked as well.
#[test]
fn a_review_fork_settled_on_fix_never_asks_p5() {
    let (h, repo) = Harness::new().with_git();
    let (wf, jev) = open_with_review_jev(&h, "fix");
    push_reviews(&h, &["request_changes", "approve"]);
    let run = adl(&wf, &repo, false);
    common::assert_ended(&run);
    assert_eq!(fixes(&h).len(), 1);
    assert_eq!(*jev.p5_calls.lock().unwrap(), 0);
}
