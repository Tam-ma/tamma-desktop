//! The spec flow (`adl.spec`): research → reviewed epic → reviewed stories → the epic file and
//! one file per story, committed in the run's worktree → governed push / PR / merge.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::Arc;

use common::{git, status, Harness, LocalMergeForge};
use serde_json::{json, Value};
use tamma_workflows::documents::examples::invalid_example;
use tamma_workflows::documents::{validate_body, DocumentTypeKey as K, ReferenceSets};
use tamma_workflows::ports::ChatReply;
use tamma_workflows::{WorkflowEvent, Workflows};

const BRIEF: &str = "Admins export the invoices of a date range as CSV.";

/// The completion check's reply: the brief is met by the committed spec files.
fn done(h: &Harness) {
    h.chat.push(ChatReply {
        text: json!({"landing_goal": "local_merge", "sources": [[{"text": BRIEF, "done": true}]], "tasks": []})
            .to_string(),
        models: Default::default(),
        tool_calls: Vec::new(),
        provider_instance_id: None,
        output_tokens: 8,
    });
}

fn open(h: &Harness) -> Workflows {
    let mut cfg = h.config();
    cfg.ports.forge = Arc::new(LocalMergeForge);
    let events = h.events.clone();
    let wf = common::open_after_tutorial(
        cfg,
        Arc::new(move |e: &WorkflowEvent| {
            events.lock().unwrap().push(e.clone());
            Ok(())
        }),
    )
    .unwrap();
    // Dial 100: every document, push, PR and merge is automated.
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    wf
}

fn start(wf: &Workflows, repo: &std::path::Path, dry_run: bool) -> Value {
    wf.workflow_start(
        json!({
            "definition_id": "adl.spec",
            "issue_id": "ISSUE-7",
            "project_id": "proj",
            "repo_path": repo.to_string_lossy(),
            "title": "Invoice export",
            "brief": BRIEF,
            "dry_run": dry_run,
        }),
        "local:test",
    )
    .unwrap()
}

const FILES: [&str; 3] = [
    "docs/epics/invoice-export.md",
    "docs/stories/invoice-export-1-export-csv.md",
    "docs/stories/invoice-export-2-admins-only.md",
];

#[test]
fn a_dry_run_lists_the_spec_stages_and_writes_nothing() {
    let (h, repo) = Harness::new().with_git();
    let wf = open(&h);
    let s = start(&wf, &repo, true);
    assert_eq!(s["status"], "dry_run_completed", "{s}");
    let planned: Vec<&str> = s["outputs"]["planned"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["stage_id"].as_str().unwrap())
        .collect();
    assert_eq!(
        planned,
        ["research", "epic", "stories", "docs", "push", "pr", "merge"]
    );
    assert!(h.agent.calls().is_empty());
    assert!(!repo.join("docs").exists(), "no file in a dry run");
}

#[test]
fn the_spec_flow_reviews_repairs_and_lands_the_epic_and_story_files() {
    let (h, repo) = Harness::new().with_git();
    let wf = open(&h);
    // The first stories draft names a story that is not listed: it is sent back for repair.
    let (bad, code) = invalid_example(K::Stories);
    h.agent.push_body(K::Stories, bad);
    done(&h);
    let s = start(&wf, &repo, false);
    let id = s["workflow_id"].as_str().unwrap().to_owned();
    let run = status(&wf, &id);
    // A docs-only run is done once its documents are reviewed and its commit has landed.
    assert_eq!(run["status"], "completed", "{run}");

    // Stage order: research, then the epic (and its review), then the stories (and theirs).
    let calls = h.agent.calls();
    let order: Vec<K> = calls
        .iter()
        .map(|c| c.document_type)
        .filter(|k| *k != K::Review)
        .fold(Vec::new(), |mut acc, k| {
            if acc.last() != Some(&k) {
                acc.push(k);
            }
            acc
        });
    assert_eq!(order, [K::Findings, K::Epic, K::Stories], "{run}");
    for (kind, role) in [(K::Epic, "analyst"), (K::Stories, "analyst")] {
        let call = calls.iter().find(|c| c.document_type == kind).unwrap();
        assert_eq!(call.role, role);
    }
    let reviewed: Vec<K> = calls
        .iter()
        .filter(|c| c.document_type == K::Review)
        .filter_map(|c| c.inputs.first().map(|i| i.document_type))
        .collect();
    assert!(reviewed.contains(&K::Epic), "{reviewed:?}");
    assert!(reviewed.contains(&K::Stories), "{reviewed:?}");
    // The stories read the research and the accepted epic.
    let stories_call = calls
        .iter()
        .find(|c| c.document_type == K::Stories)
        .unwrap();
    let inputs: Vec<K> = stories_call
        .inputs
        .iter()
        .map(|i| i.document_type)
        .collect();
    assert!(
        inputs.contains(&K::Epic) && inputs.contains(&K::Findings),
        "{inputs:?}"
    );
    // The invalid draft came back with its violation, and only the repair was accepted.
    let repair = calls
        .iter()
        .filter(|c| c.document_type == K::Stories)
        .nth(1)
        .expect("a repair turn");
    assert!(
        repair.violations.iter().any(|v| v.code == code),
        "{:?}",
        repair.violations
    );
    let docs = wf
        .document_list(json!({"workflow_id": id, "limit": 100}))
        .unwrap();
    let accepted = run["accepted"]["stories"]
        .as_str()
        .expect("stories accepted");
    let body = docs["documents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["envelope"]["documentId"] == accepted)
        .map(|d| d["envelope"]["body"].clone())
        .unwrap();
    assert!(validate_body(K::Stories, &body, &ReferenceSets::default())
        .violations
        .is_empty());

    // The files were written in the run's worktree, committed, and merged into main.
    let docs_out = &run["outputs"]["docs"];
    let written: Vec<&str> = docs_out["files"]
        .as_array()
        .unwrap_or_else(|| panic!("{run}"))
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert_eq!(written, FILES);
    let merged = git(&repo, &["show", "--name-only", "--format=%s", "HEAD"]);
    assert!(
        merged.starts_with("docs: spec for Invoice export"),
        "{merged}"
    );
    for file in FILES {
        assert!(merged.contains(file), "{file} in {merged}");
        assert!(repo.join(file).is_file(), "{file} on main");
    }
    let story = std::fs::read_to_string(repo.join(FILES[1])).unwrap();
    assert!(story.contains("## Acceptance criteria"), "{story}");
    assert!(story.contains("- **AC-1**"), "{story}");
    assert!(h
        .event_types()
        .contains(&"WORKFLOW.SPEC_DOCS.WRITTEN".to_owned()));
}
