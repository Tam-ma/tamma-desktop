//! Which workflow checkouts start from the fetched remote default and which keep the local base.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{git, pending_task, respond, Harness};
use serde_json::json;
use tamma_workflows::ports::ImplementPhase;

/// Starts one run and returns the commit its checkout started from, plus (local, origin).
fn run_base(lands_remotely: bool, base_ref: Option<&str>) -> (String, String, String) {
    let (h, repo) = Harness::new().with_git();
    let origin = h.base.join("origin.git");
    git(
        &h.base,
        &["init", "-q", "--bare", "-b", "main", "origin.git"],
    );
    git(
        &repo,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );
    std::fs::write(repo.join("ahead.txt"), "ahead\n").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "--no-verify", "-m", "ahead"]);
    let ahead = git(&repo, &["rev-parse", "HEAD"]);
    git(&repo, &["push", "-q", "origin", "main"]);
    git(&repo, &["reset", "-q", "--hard", "HEAD~1"]);
    git(&repo, &["update-ref", "-d", "refs/remotes/origin/main"]);
    let local = git(&repo, &["rev-parse", "HEAD"]);
    h.forge.set_lands_remotely(lands_remotely);

    let wf = h.open();
    wf.governance_dial_set(json!({"value": 44}), "local:test")
        .unwrap();
    h.implementer.on(
        ImplementPhase::Red,
        &[("tests/greeting.rs", "#[test] fn t() {}\n")],
    );
    h.implementer.on(
        ImplementPhase::Green,
        &[("src/greeting.rs", "pub fn g() {}\n")],
    );
    h.runner.outcomes(&[false, true]);
    let mut params = json!({
        "definition_id": "adl.issue-to-pr",
        "issue_id": "ISSUE-7",
        "project_id": "proj",
        "repo_path": repo,
        "test_command": ["cargo", "test"],
        "title": "Add greeting",
    });
    if let Some(b) = base_ref {
        params["base_ref"] = json!(b);
    }
    let id = wf.workflow_start(params, "local:test").unwrap()["workflow_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let task = pending_task(&wf, &id);
    assert_eq!(task["action_key"], "document-type:plan", "{task}");
    respond(&wf, &task, "accept", json!({}));
    let rec = h
        .workspace
        .as_ref()
        .unwrap()
        .list(None)
        .unwrap()
        .into_iter()
        .find(|r| r.workflow_id == id)
        .expect("run has a checkout");
    (rec.resolved_base_oid, local, ahead)
}

#[test]
fn work_landing_on_the_remote_with_no_base_starts_from_origin() {
    let (base, _, ahead) = run_base(true, None);
    assert_eq!(base, ahead);
}

#[test]
fn work_merged_locally_keeps_the_local_base() {
    let (base, local, _) = run_base(false, None);
    assert_eq!(base, local);
}

#[test]
fn a_requested_base_is_honoured_even_when_landing_remotely() {
    for requested in ["HEAD", "main"] {
        let (base, local, _) = run_base(true, Some(requested));
        assert_eq!(base, local, "base_ref {requested}");
    }
}
