//! Each stage's turn carries its SaaS role+action prompt ahead of Tamma's contract, bug issues
//! implement with `implement-fix`, and a prompt that cannot resolve fails the step loudly.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::{Arc, Mutex};

use common::Harness;
use serde_json::{json, Value};
use tamma_workflows::documents::DocumentTypeKey as K;
use tamma_workflows::ports::ImplementPhase;
use tamma_workflows::WorkflowError;

type Seen = Arc<Mutex<Vec<(Option<std::path::PathBuf>, String, String)>>>;

fn install(wf: &tamma_workflows::Workflows) -> Seen {
    let seen: Seen = Arc::default();
    let log = seen.clone();
    wf.set_role_prompts(Arc::new(move |repo, role, action| {
        log.lock().unwrap().push((
            repo.map(std::path::Path::to_path_buf),
            role.into(),
            action.into(),
        ));
        Ok(format!("ROLE PROMPT {role}/{action}"))
    }));
    seen
}

fn start(wf: &tamma_workflows::Workflows, repo: &std::path::Path, title: &str) -> Value {
    wf.workflow_start(
        json!({
            "definition_id": "adl.issue-to-pr",
            "issue_id": "ISSUE-7",
            "project_id": "proj",
            "repo_path": repo.to_string_lossy(),
            "test_command": ["cargo", "test"],
            "title": title,
        }),
        "local:test",
    )
    .unwrap()
}

fn run(title: &str) -> (Harness, Seen) {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 90}), "local:test")
        .unwrap();
    let seen = install(&wf);
    h.implementer.on(
        ImplementPhase::Red,
        &[("tests/a.rs", "#[test] fn a() {}\n")],
    );
    h.implementer
        .on(ImplementPhase::Green, &[("src/a.rs", "pub fn a() {}\n")]);
    h.runner.outcomes(&[false, true]);
    start(&wf, &repo, title);
    (h, seen)
}

#[test]
fn stages_carry_their_role_action_prompt() {
    let (h, seen) = run("Add greeting");
    let calls = h.agent.calls();
    // The produce turn of a document type (the diff review is the `review-diff` action).
    let prompt_of = |doc: K| {
        calls
            .iter()
            .find(|c| c.document_type == doc && (doc != K::Review || c.action == "review-diff"))
            .unwrap_or_else(|| panic!("{doc:?} turn"))
            .clone()
    };
    let plan = prompt_of(K::Plan);
    assert_eq!(
        plan.role_prompt.as_deref(),
        Some("ROLE PROMPT architect/plan-system-design")
    );
    let rendered = plan.render_prompt();
    assert!(rendered.starts_with("ROLE PROMPT architect/plan-system-design"));
    assert!(rendered.contains("## Tamma step contract"));
    assert!(rendered.contains("Reply with only the JSON object."));
    // A first attempt has no repair section; the stop rule closes the contract.
    assert!(!rendered.contains(tamma_workflows::ports::REPAIR_HEADING));
    assert!(rendered
        .trim_end()
        .ends_with("Tamma asks the person and runs this step again with their answer."));
    assert_eq!(
        prompt_of(K::TestSpec).role_prompt.as_deref(),
        Some("ROLE PROMPT tester/write-tests")
    );
    assert_eq!(
        prompt_of(K::Review).role_prompt.as_deref(),
        Some("ROLE PROMPT senior_developer/code-review")
    );
    // Stages outside the stage map keep Tamma's contract alone.
    assert_eq!(prompt_of(K::Findings).role_prompt, None);
    // Implementation (a feature) uses implement-feature to make the tests pass; red writes
    // the failing tests with the tester's cell, which does not say to make them pass.
    let implement = h.implementer.calls();
    assert!(implement.iter().any(|c| c.phase != ImplementPhase::Red));
    for call in &implement {
        let want = if call.phase == ImplementPhase::Red {
            "ROLE PROMPT tester/write-tests"
        } else {
            "ROLE PROMPT developer/implement-feature"
        };
        assert_eq!(call.role_prompt.as_deref(), Some(want));
        assert!(call.render_prompt().starts_with(want));
    }
    // Prompts resolve against the project folder's layers.
    let seen = seen.lock().unwrap();
    assert!(seen
        .iter()
        .all(|(repo, _, _)| repo.as_ref().is_some_and(|r| r.ends_with("repo"))));
}

#[test]
fn bugs_implement_with_implement_fix() {
    let (h, _) = run("Fix crash on save");
    let implement = h.implementer.calls();
    assert!(!implement.is_empty());
    assert!(implement.iter().any(|c| c.phase == ImplementPhase::Red));
    for call in implement {
        let want = if call.phase == ImplementPhase::Red {
            "ROLE PROMPT tester/write-tests"
        } else {
            "ROLE PROMPT developer/implement-fix"
        };
        assert_eq!(call.role_prompt.as_deref(), Some(want));
    }
}

#[test]
fn an_unresolvable_prompt_fails_the_step_loudly() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 90}), "local:test")
        .unwrap();
    wf.set_role_prompts(Arc::new(|_, role, action| {
        Err(WorkflowError::coded(
            tamma_core::ErrorCode::Internal,
            "PROMPT.NOT_FOUND",
            format!("no prompt for role `{role}` action `{action}`"),
        ))
    }));
    let started = wf.workflow_start(
        json!({
            "definition_id": "adl.plan",
            "issue_id": "ISSUE-8",
            "project_id": "proj",
            "repo_path": repo.to_string_lossy(),
            "title": "Plan a thing",
        }),
        "local:test",
    );
    let text = match started {
        Err(e) => format!("{} {:?}", e.message, e.stable_code()),
        Ok(v) => v.to_string(),
    };
    assert!(
        text.contains("PROMPT.NOT_FOUND") || text.contains("no prompt for role `architect`"),
        "{text}"
    );
    // No plan turn ran without its prompt.
    assert!(!h.agent.calls().iter().any(|c| c.document_type == K::Plan));
}
