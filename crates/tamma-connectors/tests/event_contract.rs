//! Every connector event appends cleanly to a real `tamma-store` under the projection
//! contract, redelivers idempotently, folds `TASK.ISSUE.SYNCED` into the task inbox, and
//! carries the payload fields the desktop projection reads — with no nulls, local paths or
//! secrets.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::BTreeSet;

use common::{contains, rev, stacked_repo, Fx, GH_TOKEN_A, GH_TOKEN_B, JIRA_TOKEN, LINEAR_TOKEN};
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
    fx.confirm_repo("proj", "github.com", "acme/app");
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
        json!({"stack_id": stack_id, "account_id": "gh-a", "project_id": "proj"}),
    );
    let head = rev(&repo, "feat-a");
    let job = fx
        .fake
        .gh_add_check("acme/app", &head, "test", Some("failure"), true, "boom\n");
    fx.call(
        "forge.ci.checks",
        json!({"account_id": "gh-a", "project_id": "proj", "repo": "acme/app", "sha": head, "number": 1}),
    );
    fx.call(
        "forge.ci.rerun",
        json!({"account_id": "gh-a", "project_id": "proj", "repo": "acme/app", "job_id": job.to_string()}),
    );
    fx.call("forge.pr.review", json!({"account_id": "gh-a", "project_id": "proj", "repo": "acme/app", "number": 1, "event": "approve", "body": "ok", "commit_sha": head}));
    fx.call("forge.pr.respond", json!({"account_id": "gh-a", "project_id": "proj", "repo": "acme/app", "number": 1, "thread_id": "77", "body": "done"}));
    for c in fx.fake.gh_checks("acme/app", &head) {
        if c.conclusion.is_none() {
            fx.fake.gh_complete_check(c.id, "success");
        }
    }
    fx.faults.arm("stack.merge.after_dispatch", 1);
    let _ = fx.svc.call(
        "stack.merge",
        "local:test",
        json!({"stack_id": stack_id, "project_id": "proj"}),
    );
    fx.restart();
    let merged = fx.call(
        "stack.merge",
        json!({"stack_id": stack_id, "project_id": "proj"}),
    );
    assert_eq!(merged["status"], "merged", "stack merge did not finish");
    fx.call(
        "forge.pr.list",
        json!({"account_id": "gh-b", "project_id": "proj", "repo": "acme/app"}),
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
        json!({"account_id": "gh-a", "project_id": "proj", "resource": "github_project:PVT_x"}),
    );
    fx.call("tracker.github_projects.update", json!({"account_id": "gh-a", "project_id": "proj", "gh_project_id": "PVT_x", "item_id": "PVTI_x", "field_id": "PVT_x_F_STATUS", "value": {"single_select_option_id": "opt_progress"}}));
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
        json!({"account_id": "gh-b", "project_id": "proj", "repo": "acme/app"}),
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
        assert!(!has_null(&e.payload), "{} carries a null", e.event_type);
        let raw = serde_json::to_string(&e.payload).unwrap();
        assert!(!raw.contains(&base), "{} leaks a local path", e.event_type);
        for secret in [GH_TOKEN_A, GH_TOKEN_B, LINEAR_TOKEN, JIRA_TOKEN] {
            assert!(!raw.contains(secret), "{} leaks a secret", e.event_type);
            assert!(!e.tags.iter().any(|(_, v)| v.contains(secret)));
        }
        if let Some(s) = e.payload.get("status") {
            assert!(
                s.as_str().is_some_and(|s| !s.is_empty() && s.len() <= 64),
                "{} has an invalid status",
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
            .unwrap_or_else(|_| panic!("{} rejected", e.event_type));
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
                assert!(v.is_string(), "{k} must be a string when present");
            }
        }
    }
}

#[test]
fn disconnect_surfaces_cleanup_failure_and_keeps_account_for_retry() {
    let fx = Fx::new();
    fx.bind_github("gh-lock", GH_TOKEN_A);
    assert_eq!(fx.vault.generations("gh-lock"), vec![1]);

    // Lock the vault so credential removal fails during Disconnect.
    fx.vault.set_locked(true);
    let err = fx.err("connector.account.remove", json!({"account_id": "gh-lock"}));
    assert_eq!(err.stable_code(), Some("CONNECTOR.CLEANUP_FAILED"));

    // A pending removal stays visible so the user can retry cleanup.
    let listed = fx.call("connector.account.list", json!({}));
    assert!(
        listed["accounts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["account_id"] == "gh-lock" && a["status"] == "removing"),
        "pending removal must remain visible when credential cleanup fails"
    );
    assert_eq!(fx.vault.generations("gh-lock"), vec![1]);

    // Unlock and retry Disconnect: now both credential and account are removed cleanly.
    fx.vault.set_locked(false);
    let out = fx.call("connector.account.remove", json!({"account_id": "gh-lock"}));
    assert_eq!(out["removed"], true);
    assert!(fx.vault.generations("gh-lock").is_empty());
}

#[cfg(unix)]
#[test]
fn reconnect_surfaces_stale_credential_cleanup_failure() {
    use std::os::unix::fs::PermissionsExt;
    use std::sync::{Arc, Mutex};
    use tamma_connectors::testing::FakeProviders;
    use tamma_connectors::{Connectors, ConnectorsConfig, Decision};

    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(FakeProviders::new());
    fake.add_token(GH_TOKEN_A, "101", "alice");
    let token_next = "fake-gh-token-rotate-0009";
    fake.add_token(token_next, "101", "alice");

    let mut cfg = ConnectorsConfig::new(dir.path().join("connectors"));
    cfg.transport = fake.clone();
    cfg.governance = Arc::new(common::Fixed(Decision::Automated));
    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = events.clone();
    let svc = Connectors::open(
        cfg,
        Arc::new(move |e| {
            sink.lock().unwrap().push(e.clone());
            Ok(())
        }),
    )
    .unwrap();

    svc.call(
        "connector.account.bind",
        "local:test",
        json!({"account_id": "gh-rot", "kind": "github", "credential": {"secret": GH_TOKEN_A}, "scopes": ["repo"]}),
    )
    .unwrap();

    // Put an immutable-like non-empty directory at cred-1.secret? No: simpler — wrap FileVault or
    // use a FailingPruneVault! Wait: let's test with a custom SecretVault where stage works and prune fails.
    #[derive(Debug)]
    struct FailPruneVault(tamma_connectors::vault::FileVault);
    impl tamma_connectors::vault::SecretVault for FailPruneVault {
        fn backend(&self) -> &'static str {
            self.0.backend()
        }
        fn stage(
            &self,
            account_id: &str,
            generation: u64,
            secret: &tamma_connectors::vault::Secret,
        ) -> tamma_connectors::Result<tamma_connectors::vault::SecretRef> {
            self.0.stage(account_id, generation, secret)
        }
        fn resolve(
            &self,
            requester: &str,
            reference: &tamma_connectors::vault::SecretRef,
        ) -> tamma_connectors::Result<tamma_connectors::vault::Secret> {
            self.0.resolve(requester, reference)
        }
        fn prune(&self, _account_id: &str, _keep: Option<u64>) -> tamma_connectors::Result<()> {
            Err(tamma_connectors::ConnectorError::internal(
                "simulated prune failure",
            ))
        }
    }

    let fv = tamma_connectors::vault::FileVault::open(dir.path().join("connectors/vault")).unwrap();
    let mut cfg2 = ConnectorsConfig::new(dir.path().join("connectors"));
    cfg2.transport = fake;
    cfg2.vault = Some(Arc::new(FailPruneVault(fv)));
    cfg2.governance = Arc::new(common::Fixed(Decision::Automated));
    let svc2 = Connectors::open(cfg2, Arc::new(|_| Ok(()))).unwrap();

    let err = svc2
        .call(
            "connector.account.bind",
            "local:test",
            json!({"account_id": "gh-rot", "kind": "github", "credential": {"secret": token_next}, "scopes": ["repo"]}),
        )
        .expect_err("reconnect must fail when stale credential cleanup fails");
    assert_eq!(err.stable_code(), Some("CONNECTOR.CLEANUP_FAILED"));
    let _ = std::fs::set_permissions(
        dir.path().join("connectors/vault/gh-rot"),
        std::fs::Permissions::from_mode(0o700),
    );
}

#[test]
fn bind_rejects_identity_echoing_submitted_secret() {
    let fx = Fx::new();
    let echoed = "fake-echo-identity-secret-4242";
    // Simulate a hostile/misconfigured provider echoing the submitted secret inside `login`.
    fx.fake.add_token(echoed, "909", &format!("user-{echoed}"));
    let err = fx.err(
        "connector.account.bind",
        json!({"kind": "github", "credential": {"secret": echoed}, "scopes": ["repo"]}),
    );
    assert!(
        !err.message.contains(echoed),
        "error message leaked a credential"
    );
    // Secret must never be persisted to SQLite or emitted in events.
    assert!(
        !contains(&fx.sqlite_bytes(), echoed),
        "echoed secret landed in SQLite"
    );
    let dumped_events = serde_json::to_string(&fx.of_type("CONNECTOR.ACCOUNT.CHANGED")).unwrap();
    assert!(
        !dumped_events.contains(echoed),
        "echoed secret landed in events"
    );
}

#[test]
fn failed_disconnect_commit_leaves_retryable_removing_account() {
    let fx = Fx::new();
    fx.bind_github("gh-db", GH_TOKEN_A);
    let db =
        rusqlite::Connection::open(fx.dir.path().join("connectors/connectors.sqlite")).unwrap();
    db.execute_batch("CREATE TRIGGER fail_remove BEFORE UPDATE ON connector_accounts WHEN NEW.status = 'removed' BEGIN SELECT RAISE(ABORT, 'injected failure'); END;").unwrap();
    let p = json!({"account_id":"gh-db"});
    fx.err("connector.account.remove", p.clone());
    let listed = fx.call("connector.account.list", json!({}));
    assert_eq!(listed["accounts"][0]["status"], "removing");
    assert!(fx.vault.generations("gh-db").is_empty());
    db.execute_batch("DROP TRIGGER fail_remove").unwrap();
    assert_eq!(fx.call("connector.account.remove", p)["removed"], true);
}
