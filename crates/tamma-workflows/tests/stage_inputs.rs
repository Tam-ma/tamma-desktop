//! Every stage gets the inputs it needs (see `tamma_workflows::inputs::needs`), and says so in
//! `WORKFLOW.INPUTS.RECORDED` with ids, kinds and counts only. One test per stage: each fails
//! when that stage ran without a needed input the run had.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::BTreeSet;
use std::sync::OnceLock;

use common::Harness;
use serde_json::{json, Value};
use tamma_workflows::documents::DocumentTypeKey as K;
use tamma_workflows::ports::{ImplementPhase, ImplementRequest, Scripted};

/// One full issue-to-PR run: red, a failing green, a diagnosed fix, a diff review that asks
/// for a change, the fix of it and the re-review that approves.
struct Adl {
    events: Vec<Value>,
    implements: Vec<ImplementRequest>,
    agent: Vec<tamma_workflows::ports::AgentRequest>,
    status: Value,
}

fn adl() -> &'static Adl {
    static RUN: OnceLock<Adl> = OnceLock::new();
    RUN.get_or_init(|| {
        let (h, repo) = Harness::new().with_git();
        let wf = h.open();
        wf.governance_dial_set(json!({"value": 100}), "local:test")
            .unwrap();
        h.implementer.on(
            ImplementPhase::Red,
            &[("tests/greeting.rs", "#[test] fn greets() {}\n")],
        );
        h.implementer.on(
            ImplementPhase::Green,
            &[("src/greeting.rs", "pub fn greet() {}\n")],
        );
        h.implementer.on(
            ImplementPhase::Fix,
            &[("src/greeting.rs", "pub fn greet() -> u8 { 1 }\n")],
        );
        // red fails, green fails, the diagnosed fix passes; the review fix passes.
        h.runner.outcomes(&[false, false, true, true, true, true]);
        // The plan's review approves; the first diff review asks for a change.
        h.agent.push(
            K::Review,
            Scripted::Review {
                verdict: "approve".into(),
                issues: vec![],
            },
        );
        h.agent.push(
            K::Review,
            Scripted::Review {
                verdict: "request_changes".into(),
                issues: vec![json!({"id": "naming", "severity": "major", "category": "correctness", "description": "Rename greet.", "proposedAction": "Call it hello."})],
            },
        );
        h.agent.push(
            K::Review,
            Scripted::Review {
                verdict: "approve".into(),
                issues: vec![],
            },
        );
        let run = wf
            .workflow_start(
                json!({
                    "definition_id": "adl.issue-to-pr",
                    "issue_id": "ISSUE-7",
                    "project_id": "proj",
                    "repo_path": repo.to_string_lossy(),
                    "test_command": ["cargo", "test"],
                    "brief": "Add a greeting.",
                    "title": "Add greeting",
                    "context": {"summary": "Keep the greeting interface."},
                }),
                "local:test",
            )
            .unwrap();
        let id = run["workflow_id"].as_str().unwrap().to_owned();
        Adl {
            events: h.events_of("WORKFLOW.INPUTS.RECORDED"),
            implements: h.implementer.calls(),
            agent: h.agent.calls(),
            status: common::status(&wf, &id),
        }
    })
}

fn kinds(e: &Value) -> BTreeSet<String> {
    e["inputs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["kind"].as_str().unwrap().to_owned())
        .collect()
}

/// Every recorded turn of `stage_key` had at least `want`; there was at least one.
fn assert_stage(events: &[Value], stage_key: &str, want: &[&str]) {
    let turns: Vec<_> = events
        .iter()
        .filter(|e| e["stage_key"] == stage_key)
        .collect();
    let seen: Vec<_> = events.iter().map(|e| e["stage_key"].clone()).collect();
    assert!(!turns.is_empty(), "no {stage_key} turn recorded: {seen:?}");
    for t in turns {
        let got = kinds(t);
        for w in want {
            assert!(got.contains(*w), "{stage_key} ran without {w}: {t}");
        }
        assert_eq!(
            t["total"].as_u64(),
            Some(t["inputs"].as_array().unwrap().len() as u64)
        );
    }
}

#[test]
fn the_run_went_through_every_stage() {
    let run = adl();
    assert!(
        matches!(
            run.status["status"].as_str(),
            Some("completed" | "escalated")
        ),
        "{}",
        run.status
    );
}

#[test]
fn research_gets_the_request() {
    assert_stage(&adl().events, "research", &["request"]);
}

#[test]
fn ambiguity_gets_the_findings() {
    assert_stage(&adl().events, "ambiguity", &["request", "findings"]);
}

#[test]
fn plan_gets_the_findings_and_the_open_points() {
    assert_stage(&adl().events, "plan", &["request", "findings", "ambiguity"]);
}

#[test]
fn the_plan_review_gets_the_plan_and_what_it_was_built_from() {
    assert_stage(
        &adl().events,
        "plan:review",
        &["request", "findings", "ambiguity", "plan"],
    );
}

#[test]
fn test_spec_gets_the_plan() {
    assert_stage(&adl().events, "test_spec", &["request", "plan"]);
}

#[test]
fn red_and_green_get_the_plan_and_the_test_spec() {
    assert_stage(
        &adl().events,
        "implement:red",
        &["request", "plan", "test_spec"],
    );
    assert_stage(
        &adl().events,
        "implement:green",
        &["request", "plan", "test_spec"],
    );
    let red = adl()
        .implements
        .iter()
        .find(|r| r.phase == ImplementPhase::Red)
        .unwrap();
    assert!(red.context.iter().any(|l| l.contains("Add a greeting.")));
}

#[test]
fn the_diagnosis_gets_the_failing_checks() {
    assert_stage(
        &adl().events,
        "diagnose",
        &["request", "plan", "test_spec", "checks"],
    );
}

#[test]
fn a_fix_gets_the_diagnosis_and_the_checks() {
    assert_stage(
        &adl().events,
        "implement:fix",
        &["request", "plan", "test_spec", "checks", "stage_result"],
    );
    let fix = adl()
        .implements
        .iter()
        .find(|r| r.phase == ImplementPhase::Fix)
        .unwrap();
    assert!(
        fix.checks.is_some(),
        "the fix sees Tamma's own check output"
    );
}

#[test]
fn a_review_fix_gets_the_review_and_the_checks() {
    assert_stage(
        &adl().events,
        "implement:fix-review",
        &["request", "plan", "test_spec", "review_history", "checks"],
    );
}

#[test]
fn the_diff_review_gets_the_change_its_checks_and_the_implementer_summary() {
    assert_stage(
        &adl().events,
        "diff_review",
        &[
            "request",
            "plan",
            "test_spec",
            "diff",
            "checks",
            "stage_result",
        ],
    );
}

#[test]
fn the_re_review_gets_its_previous_review_and_what_the_fix_said() {
    let events = &adl().events;
    let rounds: Vec<_> = events
        .iter()
        .filter(|e| e["stage_key"] == "diff_review")
        .collect();
    assert!(rounds.len() >= 2, "{rounds:?}");
    assert!(kinds(rounds.last().unwrap()).contains("review_history"));
}

// The completion check's inputs: see `tests/completion_check.rs`.

#[test]
fn the_event_carries_ids_kinds_and_counts_only() {
    let run = adl();
    let texts: Vec<String> = run
        .agent
        .iter()
        .map(|a| a.brief.clone())
        .chain(["Add a greeting.".to_owned(), "greeting.rs".to_owned()])
        .filter(|t| t.len() > 8)
        .collect();
    for e in &run.events {
        let s = e.to_string();
        for t in &texts {
            assert!(!s.contains(t.as_str()), "{e}");
        }
        assert!(!s.contains('/') || !s.contains(".rs"), "{e}");
        for item in e["inputs"].as_array().unwrap() {
            assert_eq!(item.as_object().unwrap().len(), 2);
        }
    }
}

#[test]
fn a_missing_needed_input_stops_the_turn() {
    use tamma_workflows::inputs::{InputKind, InputSet};
    let available = BTreeSet::from([InputKind::Request, InputKind::Plan, InputKind::TestSpec]);
    let mut set = InputSet::new("adl.issue-to-pr", "implement:green", "implementer");
    set.add(InputKind::Request, "request");
    set.add(InputKind::Plan, "doc-plan");
    let err = set.enforce(&available).unwrap_err();
    assert_eq!(err.stable_code(), Some("WORKFLOW.INPUT.MISSING"));
    set.add(InputKind::TestSpec, "doc-spec");
    set.enforce(&available).unwrap();
}

#[test]
fn legacy_implementations_receive_supplied_context_and_reviews_keep_the_graph_stage() {
    let run = adl();
    assert!(!run.implements.is_empty());
    for request in &run.implements {
        assert_eq!(request.stage_id.as_deref(), Some("implement"));
        assert!(request
            .render_prompt()
            .contains("<tamma-supplied-context untrusted=\"true\">"));
        assert!(request
            .render_prompt()
            .contains("Keep the greeting interface."));
    }
    let mut reviews = run
        .agent
        .iter()
        .filter(|r| r.sub_thread_id.contains(":diff_review-r"));
    assert!(reviews
        .by_ref()
        .next()
        .is_some_and(|r| r.stage_id.as_deref() == Some("diff_review")));
    assert!(reviews.all(|r| r.stage_id.as_deref() == Some("diff_review")));
}

/// The tester binds a test case to every planned task, so it gets the whole plan: every task
/// id and title, however long the plan is. (A benchmark plan of 21 KB reached the tester cut
/// off in its sixth task of ten; the tester then searched its own transcript for the rest.)
#[test]
fn the_tester_gets_the_whole_plan() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    h.implementer.on(
        ImplementPhase::Red,
        &[("tests/greeting.rs", "#[test] fn greets() {}\n")],
    );
    h.implementer.on(
        ImplementPhase::Green,
        &[("src/greeting.rs", "pub fn greet() {}\n")],
    );
    h.runner.outcomes(&[false, true, true]);
    let tasks: Vec<Value> = (1..=12)
        .map(|n| {
            json!({"id": format!("T{n}"), "title": format!("Planned step {n}"),
                   "files": ["src/greeting.rs"], "testIntent": "t".repeat(1500), "dependsOn": []})
        })
        .collect();
    let plan = json!({"summary": "A long plan.", "tasks": tasks});
    assert!(
        plan.to_string().len() > 16 * 1024,
        "longer than the old cap"
    );
    h.agent.push_body(K::Plan, plan);
    h.agent.push(
        K::Review,
        Scripted::Review {
            verdict: "approve".into(),
            issues: vec![],
        },
    );
    wf.workflow_start(
        json!({
            "definition_id": "adl.issue-to-pr",
            "issue_id": "ISSUE-8",
            "project_id": "proj",
            "repo_path": repo.to_string_lossy(),
            "test_command": ["cargo", "test"],
            "brief": "Add a greeting.",
            "title": "Add greeting",
        }),
        "local:test",
    )
    .unwrap();
    let tester = h
        .agent
        .calls()
        .into_iter()
        .find(|c| c.document_type == K::TestSpec)
        .expect("the tester ran");
    let prompt = tester.render_prompt();
    for n in 1..=12 {
        assert!(
            prompt.contains(&format!("\"id\":\"T{n}\""))
                && prompt.contains(&format!("\"title\":\"Planned step {n}\"")),
            "task T{n} is missing from the tester's prompt"
        );
    }
    assert!(!prompt.contains("…[truncated]"), "{prompt}");
}
