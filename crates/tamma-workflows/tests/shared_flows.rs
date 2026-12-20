//! Shared local flows: `project.repos.discover` runs from its shipped definition, its steps
//! take the flow's parameters, and its events carry the flow id and version, counts and names
//! only.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use common::{git, Harness};
use serde_json::json;
use tamma_git::repos::FoundRepo;
use tamma_workflows::shared_flows::{
    FlowStamp, OnGone, RecordSummary, RepoRegistry, REPOS_DISCOVER, REPOS_EVENT,
};

/// One `record_found` call: project, relative folders, gone rule, stamp.
type Call = (String, Vec<String>, OnGone, FlowStamp);

#[derive(Debug, Default)]
struct Recorded {
    calls: Mutex<Vec<Call>>,
}

impl RepoRegistry for Recorded {
    fn record_found(
        &self,
        project_id: &str,
        found: &[FoundRepo],
        on_gone: OnGone,
        stamp: &FlowStamp,
    ) -> tamma_workflows::Result<RecordSummary> {
        let rels: Vec<String> = found.iter().map(|f| f.rel.clone()).collect();
        self.calls.lock().unwrap().push((
            project_id.to_owned(),
            rels.clone(),
            on_gone,
            stamp.clone(),
        ));
        Ok(RecordSummary {
            active: u32::try_from(rels.len()).unwrap(),
            added: u32::try_from(rels.len()).unwrap(),
            names: rels,
            ..RecordSummary::default()
        })
    }
}

fn repo(dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    git(dir, &["init", "-q", "-b", "main"]);
}

/// A plain project folder (no Git) holding two repositories and one too deep to look at.
fn project(h: &Harness) -> PathBuf {
    let root = h.base.join("shop");
    repo(&root.join("web"));
    repo(&root.join("services/api"));
    repo(&root.join("a/b/c/too-deep"));
    repo(&root.join("node_modules/dep"));
    root
}

fn open(
    h: &Harness,
    root: &Path,
    before_tutorial: bool,
) -> (tamma_workflows::Workflows, Arc<Recorded>) {
    let wf = if before_tutorial {
        h.open_before_tutorial()
    } else {
        h.open()
    };
    let root = root.to_owned();
    wf.set_registered_project_folder(Arc::new(move |_| Ok(Some(root.clone()))));
    let registry = Arc::new(Recorded::default());
    wf.set_repo_registry(registry.clone());
    (wf, registry)
}

fn run(wf: &tamma_workflows::Workflows, trigger: &str) -> serde_json::Value {
    wf.shared_flow_run(
        json!({"flow_id": REPOS_DISCOVER, "project_id": "proj", "trigger": trigger, "wait": true}),
        "local:test",
    )
    .unwrap()
}

#[test]
fn discovery_finds_what_the_flow_asks_for_and_records_it() {
    let h = Harness::new();
    let root = project(&h);
    let (wf, registry) = open(&h, &root, false);
    let out = run(&wf, "project-added");
    assert_eq!(out["skipped"], false, "{out}");
    let id = out["workflow_id"].as_str().unwrap();
    let status = common::status(&wf, id);
    assert_eq!(status["status"], "completed", "{status}");

    let calls = registry.calls.lock().unwrap();
    let (project, rels, on_gone, stamp) = &calls[0];
    assert_eq!(project, "proj");
    // The flow's depth (3) and skip list (`node_modules`) decided what was found.
    assert_eq!(rels, &["services/api", "web"]);
    assert_eq!(*on_gone, OnGone::MarkMissing);
    assert_eq!(stamp.flow, REPOS_DISCOVER);
    assert_eq!(stamp.flow_version, 1);
    assert_eq!(stamp.trigger, "project-added");

    let reported = h.events_of(REPOS_EVENT);
    assert_eq!(reported.len(), 1);
    let e = &reported[0];
    assert_eq!(e["flow"], REPOS_DISCOVER);
    assert_eq!(e["flowVersion"], 1);
    assert_eq!(e["outcome"], "changed");
    assert_eq!(e["found"], 2);
    assert_eq!(e["names"], json!(["services/api", "web"]));
}

#[test]
fn nothing_a_run_records_or_reports_holds_a_folder_path() {
    let h = Harness::new();
    let root = project(&h);
    let (wf, _) = open(&h, &root, false);
    let id = run(&wf, "project-added")["workflow_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let base = h.base.to_string_lossy().into_owned();
    let mut texts: Vec<String> = h
        .events
        .lock()
        .unwrap()
        .iter()
        .map(|e| serde_json::to_string(&e.payload).unwrap())
        .collect();
    texts.push(common::status(&wf, &id).to_string());
    for text in texts {
        assert!(!text.contains(&base), "a path leaked: {text}");
    }
}

#[test]
fn before_the_tutorial_recording_asks_the_person_and_finding_does_not() {
    let h = Harness::new();
    let root = project(&h);
    let (wf, registry) = open(&h, &root, true);
    let out = run(&wf, "project-added");
    let status = common::status(&wf, out["workflow_id"].as_str().unwrap());
    assert_eq!(status["status"], "waiting", "{status}");
    assert!(registry.calls.lock().unwrap().is_empty());
    let find = &status["outputs"]["find"];
    assert_eq!(find["found"], 2, "{status}");
}

#[test]
fn only_triggers_the_flow_declares_start_it_with_their_rules() {
    let h = Harness::new();
    let root = project(&h);
    let (wf, _) = open(&h, &root, false);
    let refused = wf
        .shared_flow_run(
            json!({"flow_id": REPOS_DISCOVER, "project_id": "proj", "trigger": "schedule"}),
            "local:test",
        )
        .unwrap_err();
    assert!(refused.message.contains("trigger"), "{}", refused.message);
    assert!(wf
        .shared_flow_run(
            json!({"flow_id": "no.such.flow", "project_id": "proj", "trigger": "project-added"}),
            "local:test",
        )
        .is_err());

    let first = run(&wf, "project-added");
    // `project-opened` skips a run that completed in the last 600 s (the flow's rule)...
    let again = run(&wf, "project-opened");
    assert_eq!(again["skipped"], true);
    assert_eq!(again["workflow_id"], first["workflow_id"]);
    // ...and a person's request has no such rule.
    assert_eq!(run(&wf, "person-request")["skipped"], false);
    h.clock.advance(601_000);
    assert_eq!(run(&wf, "project-opened")["skipped"], false);
}

#[test]
fn a_removed_project_starts_nothing() {
    let h = Harness::new();
    let wf = h.open();
    wf.set_registered_project_folder(Arc::new(|_| Ok(None)));
    let out = run(&wf, "project-added");
    assert_eq!(out["skipped"], true);
    assert!(out["workflow_id"].is_null());
}

#[test]
fn without_a_registry_the_run_says_it_recorded_nothing() {
    let h = Harness::new();
    let root = project(&h);
    let wf = h.open();
    wf.set_registered_project_folder(Arc::new(move |_| Ok(Some(root.clone()))));
    run(&wf, "project-added");
    assert_eq!(h.events_of(REPOS_EVENT)[0]["outcome"], "failed");
}
