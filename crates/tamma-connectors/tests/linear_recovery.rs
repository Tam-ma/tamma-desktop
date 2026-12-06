//! A resolution must survive a restart while preserving the remote edit.
#![allow(clippy::disallowed_types)]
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
    let mut expected = [demo.epic, demo.child_a, demo.child_b];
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

#[test]
fn reconciliation_keeps_open_proposals_when_the_remote_document_disappears() {
    let fx = Fx::new();
    fx.bind_linear();
    let demo = fx.fake.linear_seed_demo();
    let repo = stacked_repo(fx.dir.path());
    let unknown = fx.err(
        "tracker.linear.doc.reconcile",
        json!({"publication_id":"missing"}),
    );
    assert_eq!(unknown.code, tamma_core::ErrorCode::NotFound);
    let doc = fx.call(
        "tracker.linear.doc.publish",
        json!({"linear_project_id":demo.project,"repo":{"repo_path":repo,"path":"docs/design.md"}}),
    );
    let id = &doc["publication"]["publication_id"];
    let rid = fx.fake.linear_documents()[0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let method = "tracker.linear.doc.reconcile";
    let missing = fx.err(
        method,
        json!({"publication_id":id,"resolution":"keep_local"}),
    );
    assert!(missing.message.contains("proposal_id"));
    fx.fake.linear_edit_document(&rid, "remote revision");
    let pending = fx.call(method, json!({"publication_id":id}));
    let proposal = &pending["proposals"][0]["proposal_id"];
    fx.fake.linear_delete_document(&rid);
    let failed = fx.err(
        method,
        json!({"publication_id":id,"resolution":"keep_local","proposal_id":proposal}),
    );
    assert!(failed.stable_code() == Some("PUBLISH.TOMBSTONED"));
    for _ in 0..2 {
        let state = fx.call(method, json!({"publication_id":id}));
        assert!(
            state["publication"]["status"] == "tombstoned"
                && state["proposals"][0]["status"] == "open"
        );
    }
}

#[test]
fn a_typed_publication_checks_the_source_and_uses_the_revision_when_no_digest_exists() {
    let fx = Fx::new();
    fx.bind_linear();
    let demo = fx.fake.linear_seed_demo();
    let method = "tracker.linear.doc.publish";
    let params = json!({"linear_project_id":demo.project,"document_id":"plan"});
    let unavailable = fx.err(method, params.clone());
    assert!(unavailable.stable_code() == Some("CONNECTOR.UNSUPPORTED"));
    fx.svc.set_document_source(std::sync::Arc::new(|_|Ok(json!({"state":"accepted","envelope":{"revision":7,"body":{"markdown":"Fixture plan","title":"Plan"}}}))));
    let result = fx.call(method, params);
    assert!(
        result["publication"]["last_revision"] == "7"
            && fx.fake.linear_documents()[0]["title"] == "Plan"
    );
}

#[test]
fn restoring_remote_content_keeps_the_edit_available_for_review_and_missing_links_fail_closed() {
    let fx = Fx::new();
    fx.bind_linear();
    let demo = fx.fake.linear_seed_demo();
    let repo = stacked_repo(fx.dir.path());
    let publish = "tracker.linear.doc.publish";
    let reconcile = "tracker.linear.doc.reconcile";
    let source =
        json!({"linear_project_id":demo.project,"repo":{"repo_path":repo,"path":"docs/design.md"}});
    let published = fx.call(publish, source.clone());
    let pub_id = &published["publication"]["publication_id"];
    let remote = &fx.fake.linear_documents()[0];
    let rid = remote["id"].as_str().unwrap();
    fx.fake.linear_edit_document(rid, "external edit");
    let state = fx.call(reconcile, json!({"publication_id":pub_id}));
    let proposal = &state["proposals"][0]["proposal_id"];
    fx.fake
        .linear_edit_document(rid, remote["content"].as_str().unwrap());
    let conflict = fx.err(publish, source.clone());
    assert!(
        conflict.stable_code() == Some("PUBLISH.REMOTE_CONFLICT")
            && conflict
                .data
                .as_ref()
                .is_some_and(|d| d["proposal_id"] == *proposal)
    );
    let db =
        rusqlite::Connection::open(fx.dir.path().join("connectors/connectors.sqlite")).unwrap();
    db.execute(
        "UPDATE publications SET remote_document_id=NULL WHERE publication_id=?1",
        [pub_id.as_str().unwrap()],
    )
    .unwrap();
    for err in [
        fx.err(publish, source),
        fx.err(
            reconcile,
            json!({"publication_id":pub_id,"proposal_id":proposal,"resolution":"keep_local"}),
        ),
    ] {
        assert!(
            err.code == tamma_core::ErrorCode::Internal
                && err.message.contains("no remote document")
        );
    }
    assert!(
        fx.call(reconcile, json!({"publication_id":pub_id}))["proposals"][0]["status"] == "open"
    );
}
