//! Every connector event appends cleanly to a real `tamma-store` under the projection
//! contract, redelivers idempotently, folds `TASK.ISSUE.SYNCED` into the task inbox, and
//! carries the payload fields the desktop projection reads — with no nulls, local paths or
//! secrets.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::BTreeSet;

use common::{rev, stacked_repo, Fx, GH_TOKEN_A, GH_TOKEN_B, JIRA_TOKEN, LINEAR_TOKEN};
use serde_json::{json, Value};
use tamma_connectors::events::store_request;

fn has_null(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::Array(a) => a.iter().any(has_null),
        Value::Object(o) => o.values().any(has_null),
        _ => false,
    }
}

/// Drives every producer at least once.
fn exercise(fx: &mut Fx) {
    fx.bind_github("gh-a", GH_TOKEN_A);
    fx.bind_github("gh-b", GH_TOKEN_B);
    fx.bind_linear();
    fx.bind_jira();
    let repo = stacked_repo(fx.dir.path());
    let repo_s = repo.to_string_lossy().to_string();

    // Stack + PRs + CI + interrupted stack merge.
    let st = fx.call(
        "stack.create",
        json!({"repo_path": repo_s, "trunk": "main", "account_id": "gh-a", "repo": "acme/app",
               "legs": [{"branch": "feat-a"}, {"branch": "feat-b", "parent": "feat-a"}]}),
    );
    let stack_id = st["stack"]["stack_id"].as_str().unwrap().to_owned();
    for b in ["main", "feat-a", "feat-b"] {
        fx.fake.gh_set_branch("acme/app", b, &rev(&repo, b));
    }
    fx.call(
        "forge.pr.create",
        json!({"stack_id": stack_id, "account_id": "gh-a"}),
    );
    let head = rev(&repo, "feat-a");
    let job = fx
        .fake
        .gh_add_check("acme/app", &head, "test", Some("failure"), true, "boom\n");
    fx.call(
        "forge.ci.checks",
        json!({"account_id": "gh-a", "repo": "acme/app", "sha": head, "number": 1}),
    );
    fx.call(
        "forge.ci.rerun",
        json!({"account_id": "gh-a", "repo": "acme/app", "job_id": job.to_string()}),
    );
    fx.call("forge.pr.review", json!({"account_id": "gh-a", "repo": "acme/app", "number": 1, "event": "approve", "body": "ok", "commit_sha": head}));
    fx.call("forge.pr.respond", json!({"account_id": "gh-a", "repo": "acme/app", "number": 1, "thread_id": "77", "body": "done"}));
    for c in fx.fake.gh_checks("acme/app", &head) {
        if c.conclusion.is_none() {
            fx.fake.gh_complete_check(c.id, "success");
        }
    }
    fx.faults.arm("stack.merge.after_dispatch", 1);
    let _ = fx
        .svc
        .call("stack.merge", "local:test", json!({"stack_id": stack_id}));
    fx.restart();
    let merged = fx.call("stack.merge", json!({"stack_id": stack_id}));
    assert_eq!(merged["status"], "merged", "stack merge did not finish");
    fx.call(
        "forge.pr.list",
        json!({"account_id": "gh-b", "repo": "acme/app"}),
    );

    // Linear sync, update and publication with a conflict.
    let demo = fx.fake.linear_seed_demo();
    fx.call("connector.sync.run", json!({"resource": "linear"}));
    fx.call(
        "tracker.linear.issue.update",
        json!({"issue": "ENG-3", "state_id": demo.state_progress}),
    );
    let src = json!({"repo_path": repo_s, "path": "docs/design.md", "accepted_ref": "main"});
    let out = fx.call(
        "tracker.linear.doc.publish",
        json!({"linear_project_id": demo.project, "repo": src}),
    );
    let remote = fx.fake.linear_documents()[0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    fx.fake.linear_edit_document(&remote, "remote edit");
    let pid = out["publication"]["publication_id"]
        .as_str()
        .unwrap()
        .to_owned();
    fx.call(
        "tracker.linear.doc.reconcile",
        json!({"publication_id": pid}),
    );

    // Projects v2 and Jira.
    fx.fake.gh_add_project("PVT_x", "Roadmap");
    fx.fake
        .gh_add_project_item("PVT_x", "PVTI_x", "acme/app", 1, "Item");
    fx.call(
        "connector.sync.run",
        json!({"account_id": "gh-a", "resource": "github_project:PVT_x"}),
    );
    fx.call("tracker.github_projects.update", json!({"account_id": "gh-a", "gh_project_id": "PVT_x", "item_id": "PVTI_x", "field_id": "PVT_x_F_STATUS", "value": {"single_select_option_id": "opt_progress"}}));
    fx.fake.jira_seed_demo("TAM");
    fx.call("tracker.jira.sprints", json!({"project_key": "TAM"}));
    fx.call(
        "connector.sync.run",
        json!({"resource": "jira_project:TAM"}),
    );
    fx.call(
        "tracker.jira.transition",
        json!({"issue_key": "TAM-1", "to_status": "In Progress"}),
    );

    // Account lifecycle.
    fx.fake.revoke_token(GH_TOKEN_B);
    let _ = fx.svc.call(
        "forge.pr.list",
        "local:test",
        json!({"account_id": "gh-b", "repo": "acme/app"}),
    );
    fx.call("connector.account.remove", json!({"account_id": "gh-b"}));
}

#[test]
fn every_connector_event_appends_to_a_real_store() {
    let mut fx = Fx::new();
    exercise(&mut fx);
    let events = fx.events.lock().unwrap().clone();
    let store_dir = fx.dir.path().join("store");
    std::fs::create_dir_all(&store_dir).unwrap();
    let store = tamma_store::Store::open_at(
        &store_dir.join("tamma.db"),
        &store_dir.join("blobs"),
        tamma_store::StoreConfig::default(),
    )
    .unwrap();
    let base = fx.dir.path().to_string_lossy().to_string();
    let mut seen = BTreeSet::new();
    for e in &events {
        seen.insert(e.event_type.clone());
        assert!(
            !has_null(&e.payload),
            "{} carries a null: {}",
            e.event_type,
            e.payload
        );
        let raw = serde_json::to_string(&e.payload).unwrap();
        assert!(
            !raw.contains(&base),
            "{} leaks a local path: {raw}",
            e.event_type
        );
        for secret in [GH_TOKEN_A, GH_TOKEN_B, LINEAR_TOKEN, JIRA_TOKEN] {
            assert!(!raw.contains(secret), "{} leaks a secret", e.event_type);
            assert!(!e.tags.iter().any(|(_, v)| v.contains(secret)));
        }
        if let Some(s) = e.payload.get("status") {
            assert!(
                s.as_str().is_some_and(|s| !s.is_empty() && s.len() <= 64),
                "{} status {s}",
                e.event_type
            );
        }
        if e.event_type.starts_with("TASK.") {
            assert!(
                e.payload["task_id"].as_str().is_some_and(|v| !v.is_empty()),
                "{} lacks task_id",
                e.event_type
            );
        }
        let out = store
            .append(store_request(e).unwrap())
            .unwrap_or_else(|err| panic!("{} rejected: {err}", e.event_type));
        assert!(!out.replayed && !out.is_conflict(), "{}", e.event_type);
        let again = store.append(store_request(e).unwrap()).unwrap();
        assert!(again.replayed, "{} redelivery must replay", e.event_type);
    }
    assert_eq!(
        store.head().unwrap().as_sql(),
        i64::try_from(events.len()).unwrap()
    );
    for ty in [
        "CONNECTOR.ACCOUNT.CHANGED",
        "CONNECTOR.MUTATION.ADMITTED",
        "CONNECTOR.MUTATION.SETTLED",
        "CONNECTOR.SYNC.COMMITTED",
        "BRANCH_STACK.STATE.CHANGED",
        "BRANCH_STACK.MERGE.PROGRESSED",
        "PR.LINK.CHANGED",
        "PR.READINESS.CHANGED",
        "PR.REVIEW.POSTED",
        "PR.REPLY.POSTED",
        "PR.MERGE.SETTLED",
        "CI.ATTEMPT.CHANGED",
        "CI.RERUN.REQUESTED",
        "TASK.ISSUE.SYNCED",
        "TRACKER.LINEAR.PAGE_COMMITTED",
        "TRACKER.LINEAR.DOCUMENT_CHANGED",
        "TRACKER.METADATA.CHANGED",
        "TRACKER.MUTATION.SETTLED",
    ] {
        assert!(seen.contains(ty), "no {ty} emitted; saw {seen:?}");
    }

    // The task inbox folds every synced issue (namespaced ids never collide with gate tasks).
    let snap = store.snapshot().unwrap();
    let inbox = snap
        .tables
        .iter()
        .find(|t| t.name == "tasks_inbox")
        .map_or(0, |t| t.rows.len());
    assert!(inbox >= 3 + 1 + 2, "tasks_inbox has {inbox} rows");

    // Desktop TASK.ISSUE.SYNCED shape (apps/desktop projection).
    for p in events
        .iter()
        .filter(|e| e.event_type == "TASK.ISSUE.SYNCED")
        .map(|e| &e.payload)
    {
        assert!(p["taskId"].as_str().is_some_and(|s| !s.is_empty()));
        assert!(p["title"].as_str().is_some_and(|s| !s.is_empty()));
        assert!(["backlog", "todo", "in_progress", "in_review", "done"]
            .contains(&p["status"].as_str().unwrap()));
        assert!(
            ["urgent", "high", "medium", "low", "none"].contains(&p["priority"].as_str().unwrap())
        );
        assert!(["linear", "github", "jira"].contains(&p["source"].as_str().unwrap()));
        assert!(p["url"].is_string());
        if let Some(labels) = p.get("labels") {
            assert!(labels.as_array().unwrap().iter().all(Value::is_string));
        }
        for k in ["milestoneId", "projectId", "assignee"] {
            if let Some(v) = p.get(k) {
                assert!(v.is_string(), "{k} must be a string when present: {p}");
            }
        }
    }
}
