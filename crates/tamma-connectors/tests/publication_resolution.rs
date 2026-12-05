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
