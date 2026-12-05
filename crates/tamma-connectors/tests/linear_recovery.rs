//! A resolution must survive a restart while preserving the remote edit.
#![allow(clippy::unwrap_used)]
mod common;
use common::{stacked_repo, Fx};
use serde_json::json;

#[test]
fn accepting_and_forking_remote_edits_preserve_the_proposed_content_on_restart() {
    for (resolution, status, proposal_status) in [
        ("accept_remote", "awaiting_revision", "accepted"),
        ("retain_fork", "forked", "retained"),
    ] {
        let mut fx = Fx::new();
        fx.bind_linear();
        let demo = fx.fake.linear_seed_demo();
        let repo = stacked_repo(fx.dir.path());
        let publish = fx.call(
            "tracker.linear.doc.publish",
            json!({"linear_project_id":demo.project,"repo":{"repo_path":repo,"path":"docs/design.md"}}),
        );
        let id = publish["publication"]["publication_id"].as_str().unwrap();
        let remote = fx.fake.linear_documents();
        let rid = remote[0]["id"].as_str().unwrap();
        fx.fake.linear_edit_document(rid, "Edited outside Tamma");
        let review = fx.call("tracker.linear.doc.reconcile", json!({"publication_id":id}));
        let pid = review["proposals"][0]["proposal_id"].as_str().unwrap();
        let settle = fx.call(
            "tracker.linear.doc.reconcile",
            json!({"publication_id":id,"proposal_id":pid,"resolution":resolution}),
        );
        assert!(settle["publication"]["status"] == status);
        assert!(settle["proposals"][0]["status"] == proposal_status);
        fx.restart();
        let retry = fx.err(
            "tracker.linear.doc.reconcile",
            json!({"publication_id":id,"proposal_id":pid,"resolution":resolution}),
        );
        assert_eq!(retry.code, tamma_core::ErrorCode::NotFound);
        assert!(fx.fake.linear_documents()[0]["content"] == "Edited outside Tamma");
    }
}

#[test]
fn restarted_issue_lists_page_the_same_project_and_initiative_without_losing_an_issue() {
    let mut fx = Fx::new();
    fx.bind_linear();
    let demo = fx.fake.linear_seed_demo();
    let mut expected = vec![demo.epic, demo.child_a, demo.child_b];
    expected.sort();
    fx.call("connector.sync.run", json!({"resource":"linear"}));
    fx.restart();
    fx.fake.set_offline(true);
    for (scope, id) in [
        ("linear_project_id", &demo.project),
        ("initiative_id", &demo.initiative),
    ] {
        let mut filter = json!({(scope):id,"limit":1});
        for (i, expected_id) in expected.iter().enumerate() {
            let page = fx.call("tracker.linear.issue.list", filter.clone());
            let issues = page["issues"].as_array().unwrap();
            assert_eq!(issues.len(), 1);
            assert!(issues[0]["id"] == expected_id.as_str());
            assert!(issues[0]["task"]["task_id"] == format!("linear:{expected_id}"));
            if i + 1 == expected.len() {
                assert!(page["next"].is_null());
            } else {
                assert!(page["next"] == expected_id.as_str());
                filter["after"] = page["next"].clone();
            }
        }
    }
}

#[test]
fn failed_incremental_sync_keeps_the_cached_issue_and_identifies_the_failed_stream() {
    let fx = Fx::new();
    fx.bind_linear();
    let demo = fx.fake.linear_seed_demo();
    fx.call("connector.sync.run", json!({"resource":"linear"}));
    fx.fake.revoke_token(common::LINEAR_TOKEN);
    let report = fx.call(
        "connector.sync.run",
        json!({"resource":"linear","streams":["issues"]}),
    );
    assert!(report["partial"] == true);
    assert!(report["streams"]["issues"]["error"] == tamma_connectors::error::codes::AUTH_EXPIRED);
    let graph = fx.call("tracker.linear.graph", json!({"root":demo.epic}));
    assert!(graph["node"]["entity"]["id"] == demo.epic.as_str());
    assert!(graph["freshness"]["errors"]
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["stream"] == "issues"));
}
