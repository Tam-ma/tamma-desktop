//! The worktree browser needs the owning project and the PR recorded in each workflow format.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
mod common;
use common::Harness;
use serde_json::json;
use std::sync::Arc;

#[test]
fn the_worktree_browser_reads_current_and_legacy_pull_request_records() {
    let h = Harness::new();
    let wf = h.open();
    wf.set_kicker(Arc::new(|_| {}));
    let run = wf
        .workflow_start(
            json!({"definition_id":"adl.plan", "project_id":"shop","wait":false}),
            "local:test",
        )
        .unwrap();
    let id = run["workflow_id"].as_str().unwrap();
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    let reopened = h.open();
    assert!(reopened.worktree_link("untracked").unwrap().is_none());
    let url = "https://forge.example/pulls/17";
    for (output, number, link) in [
        (
            json!({"merge":{"pr":{"number":17, "url":url}},"pr":{"number":14}}),
            Some(17),
            Some(url),
        ),
        (
            json!({"merge":{"pr":{"number":0,"url":""}},"pr":{"pr":{"number":15}}}),
            Some(15),
            None,
        ),
        (
            json!({"merge":{"pr":"pending"},"pr":{"url":url}}),
            None,
            Some(url),
        ),
        (json!({"merge":{},"pr":{"number":0,"url":""}}), None, None),
    ] {
        db.execute(
            "UPDATE workflows SET outputs=?1 WHERE workflow_id=?2",
            rusqlite::params![output.to_string(), id],
        )
        .unwrap();
        let displayed = reopened.worktree_link(id).unwrap().unwrap();
        assert_eq!(displayed.run_id, id);
        assert_eq!(displayed.project_id.as_deref(), Some("shop"));
        assert_eq!(
            (displayed.pr_number, displayed.pr_url.as_deref()),
            (number, link)
        );
    }
}
