//! `TAMMA_SANDBOX_WRITE_ROOTS` at run start: a bad value refuses the run with an error that
//! names the folder; a good one is recorded once on `WORKFLOW.RUN.STARTED` (the folders only);
//! unset, the start event is as it always was. One test, because it sets this process's
//! environment (this file is its own test binary).
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::Harness;
use serde_json::{json, Value};
use tamma_core::sandbox_write_roots::ENV;
use tamma_workflows::Workflows;

fn start(wf: &Workflows, repo: &std::path::Path, issue: &str) -> tamma_workflows::Result<Value> {
    wf.workflow_start(
        json!({
            "definition_id": "adl.issue-to-pr",
            "issue_id": issue,
            "project_id": "proj",
            "repo_path": repo.to_string_lossy(),
            "test_command": ["cargo", "test"],
            "title": "Add greeting",
            "dry_run": true,
        }),
        "local:test",
    )
}

#[test]
fn write_roots_are_checked_and_recorded_at_run_start() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("out");
    std::fs::create_dir_all(&out).unwrap();
    let out = tamma_core::paths::canonicalize(&out).unwrap();

    // Unset: no write roots on the start event.
    std::env::remove_var(ENV);
    start(&wf, &repo, "ISSUE-WR-1").unwrap();
    let started = h.events_of("WORKFLOW.RUN.STARTED");
    assert_eq!(started.len(), 1);
    assert!(
        started[0].get("sandbox_write_roots").is_none(),
        "{}",
        started[0]
    );

    // A relative or missing root refuses the run, naming it; nothing starts.
    let missing = dir.path().join("not-there");
    for (value, named) in [
        (
            std::env::join_paths([out.as_path(), std::path::Path::new("relative/out")]).unwrap(),
            "relative/out".to_owned(),
        ),
        (
            std::env::join_paths([missing.as_path()]).unwrap(),
            missing.to_string_lossy().into_owned(),
        ),
    ] {
        std::env::set_var(ENV, &value);
        let err = start(&wf, &repo, "ISSUE-WR-2").unwrap_err();
        assert_eq!(err.stable_code(), Some("SANDBOX.WRITE_ROOTS.INVALID"));
        assert!(err.message.contains(&named), "{}", err.message);
        assert!(err.message.contains(ENV), "{}", err.message);
    }
    assert_eq!(
        h.events_of("WORKFLOW.RUN.STARTED").len(),
        1,
        "no run started"
    );

    // Good roots: recorded once, resolved, on the start event.
    std::env::set_var(ENV, std::env::join_paths([out.as_path()]).unwrap());
    start(&wf, &repo, "ISSUE-WR-3").unwrap();
    std::env::remove_var(ENV);
    let started = h.events_of("WORKFLOW.RUN.STARTED");
    assert_eq!(started.len(), 2);
    assert_eq!(
        started[1]["sandbox_write_roots"],
        json!([out.to_string_lossy()]),
        "{}",
        started[1]
    );
}
