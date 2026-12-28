//! All published connector methods validate the incoming envelope at the RPC boundary.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]
mod common;
use serde_json::json;
use tamma_connectors::METHODS;
use tamma_core::ErrorCode;

#[test]
fn malformed_parameters_cannot_commit_connector_effects() {
    let fx = common::Fx::new();
    for method in METHODS {
        let code = fx
            .svc
            .call(method, "test", json!("invalid parameters"))
            .err()
            .map(|err| err.code);
        assert_eq!(code, Some(ErrorCode::InvalidParams), "{method}");
    }
    assert!(fx.events.lock().unwrap().is_empty());
}

#[test]
fn workflow_reconciliation_reads_the_pr_receipt_and_cached_branch_after_restart() {
    let mut fx = common::Fx::new();
    fx.bind_github("gh", common::GH_TOKEN_A);
    fx.confirm_repo("proj", "github.com", "acme/app");
    fx.confirm_repo("proj-team", "github.com", "team/app");
    let head = "1".repeat(40);
    fx.fake.gh_set_branch("acme/app", "main", &"0".repeat(40));
    fx.fake.gh_set_branch("acme/app", "fix", &head);
    let pr = fx.call("forge.pr.create",json!({"project_id":"proj","repo":"acme/app","head":"fix","base":"main","title":"Fix","command_id":"create-one"}));
    let number = pr["pr"]["number"].as_u64().unwrap();
    fx.fake.gh_merge_externally("acme/app", number);
    let merge_sha = "2".repeat(40);
    fx.fake.gh_set_pr_merge_sha("acme/app", number, &merge_sha);
    let read = fx.call(
        "forge.pr.read",
        json!({"project_id":"proj","repo":"acme/app","number":number}),
    );
    assert_eq!(read["pr"]["merged"], true);
    assert_eq!(read["pr"]["merge_sha"], merge_sha);
    fx.restart();
    fx.fake.set_offline(true);
    let known = fx.svc.reconcile_workflow_effect("create-one").unwrap();
    assert_eq!(known["reconciled"], true);
    assert_eq!(known["pr"]["number"], pr["pr"]["number"]);
    assert_eq!(known["mode"], "github");
    assert!(fx.svc.reconcile_workflow_effect("unknown").is_none());
    for branch in ["fix", "refs/heads/fix"] {
        let link = fx.svc.cached_pr_for_branch(branch).unwrap().unwrap();
        assert_eq!(json!(link.number), pr["pr"]["number"]);
        assert_eq!(json!(link.url), pr["pr"]["url"]);
    }
    for branch in ["", "missing"] {
        assert!(fx.svc.cached_pr_for_branch(branch).unwrap().is_none());
    }
}

#[test]
fn reconciled_uncertain_pr_create_and_merge_remain_replayable_offline_after_restart() {
    let mut fx = common::Fx::new();
    fx.bind_github("gh", common::GH_TOKEN_A);
    fx.confirm_repo("proj", "github.com", "acme/app");
    fx.confirm_repo("proj-team", "github.com", "team/app");
    let head = "1".repeat(40);
    fx.fake.gh_set_branch("team/app", "main", &"0".repeat(40));
    fx.fake.gh_set_branch("team/app", "fix", &head);

    let create_params = json!({
        "project_id": "proj-team", "repo": "team/app",
        "head": "fix",
        "base": "main",
        "title": "Fix",
        "command_id": "open-lost-1",
    });
    fx.fake.lose_after_apply("POST /repos/team/app/pulls");
    assert!(fx
        .err("forge.pr.create", create_params.clone())
        .is_uncertain());

    fx.restart();
    let recovered_create = fx.svc.reconcile_workflow_effect("open-lost-1").unwrap();
    let number = recovered_create["pr"]["number"].as_u64().unwrap();
    assert_eq!(recovered_create["reconciled"], true);
    assert_eq!(recovered_create["repo"], "team/app");
    assert_eq!(recovered_create["account_id"], "gh");

    // Second restart while offline: receipt is still durably replayable by command_id.
    fx.restart();
    fx.fake.set_offline(true);
    let replayed_create = fx.svc.reconcile_workflow_effect("open-lost-1").unwrap();
    assert_eq!(
        replayed_create["pr"]["number"],
        recovered_create["pr"]["number"]
    );
    assert_eq!(replayed_create["pr"]["url"], recovered_create["pr"]["url"]);
    assert_eq!(replayed_create["repo"], "team/app");
    assert_eq!(replayed_create["account_id"], "gh");
    assert_eq!(replayed_create["reconciled"], true);

    // Calling forge.pr.create again with the same command_id replays the settled receipt offline,
    // while reusing the command_id with different parameters is refused.
    let call_replay = fx.call("forge.pr.create", create_params);
    assert_eq!(call_replay["replayed"], true);
    assert_eq!(call_replay["pr"]["number"], number);
    let reuse_err = fx.err(
        "forge.pr.create",
        json!({
            "project_id": "proj-team", "repo": "team/app",
            "head": "fix",
            "base": "main",
            "title": "Different title",
            "command_id": "open-lost-1",
        }),
    );
    assert_eq!(reuse_err.stable_code(), Some("CONNECTOR.COMMAND_ID_REUSE"));

    // Uncertain merge reconciliation also persists a receipt replayable offline after restart.
    fx.fake.set_offline(false);
    let merge_params = json!({
        "project_id": "proj-team", "repo": "team/app",
        "number": number,
        "expected_head_sha": head,
        "command_id": "merge-lost-1",
    });
    fx.fake.lose_after_apply("/merge");
    assert!(fx.err("forge.pr.merge", merge_params).is_uncertain());

    fx.restart();
    let recovered_merge = fx.svc.reconcile_workflow_effect("merge-lost-1").unwrap();
    assert_eq!(recovered_merge["merged"], true);
    assert_eq!(recovered_merge["pr_number"], number);

    fx.restart();
    fx.fake.set_offline(true);
    let replayed_merge = fx.svc.reconcile_workflow_effect("merge-lost-1").unwrap();
    assert_eq!(replayed_merge["merged"], true);
    assert_eq!(replayed_merge["pr_number"], number);
    assert_eq!(replayed_merge["head"], head);
    assert_eq!(replayed_merge["base"], "main");
    assert_eq!(replayed_merge["repo"], "team/app");
    assert_eq!(replayed_merge["account_id"], "gh");
    assert_eq!(replayed_merge["expected_head_sha"], head);
    assert_eq!(fx.fake.gh_pr("team/app", number).unwrap().merge_attempts, 1);

    // Direct forge.pr.merge RPC retry replays the settled receipt offline with expected_head_sha,
    // and changed-parameter reuse is rejected both offline and online (never returning already_merged).
    let reqs_before = fx.fake.requests().len();
    let merge_replay = fx.call(
        "forge.pr.merge",
        json!({
            "project_id": "proj-team", "repo": "team/app",
            "number": number,
            "expected_head_sha": head,
            "command_id": "merge-lost-1",
        }),
    );
    assert_eq!(merge_replay["replayed"], true);
    assert_eq!(merge_replay["merged"], true);
    assert_eq!(merge_replay["expected_head_sha"], head);
    assert_eq!(
        fx.fake.requests().len(),
        reqs_before,
        "offline forge.pr.merge replay must not contact the provider"
    );

    let different_head = "9".repeat(40);
    for offline in [true, false] {
        fx.fake.set_offline(offline);
        let reuse_err = fx.err(
            "forge.pr.merge",
            json!({
                "project_id": "proj-team", "repo": "team/app",
                "number": number,
                "expected_head_sha": different_head,
                "command_id": "merge-lost-1",
            }),
        );
        assert_eq!(
            reuse_err.stable_code(),
            Some("CONNECTOR.COMMAND_ID_REUSE"),
            "changed-parameter merge retry must fail with COMMAND_ID_REUSE (offline={offline})"
        );
    }
}

#[test]
fn pr_create_reconciliation_matches_head_and_base_unambiguously() {
    let mut fx = common::Fx::new();
    fx.bind_github("gh", common::GH_TOKEN_A);
    fx.confirm_repo("proj", "github.com", "acme/app");
    fx.confirm_repo("proj-team", "github.com", "team/app");
    let head = "1".repeat(40);
    fx.fake
        .gh_set_branch("team/app", "release", &"0".repeat(40));
    fx.fake.gh_set_branch("team/app", "main", &"0".repeat(40));
    fx.fake.gh_set_branch("team/app", "fix", &head);

    // Older PR: fix -> release, already merged.
    let old_pr = fx.call(
        "forge.pr.create",
        json!({
            "project_id": "proj-team", "repo": "team/app",
            "head": "fix",
            "base": "release",
            "title": "Backport to release",
            "command_id": "create-release-1",
        }),
    );
    let old_number = old_pr["pr"]["number"].as_u64().unwrap();
    fx.fake.gh_merge_externally("team/app", old_number);

    // Lost-reply create: fix -> main.
    let main_params = json!({
        "project_id": "proj-team", "repo": "team/app",
        "head": "fix",
        "base": "main",
        "title": "Land on main",
        "command_id": "create-main-lost",
    });
    fx.fake.lose_after_apply("POST /repos/team/app/pulls");
    assert!(fx
        .err("forge.pr.create", main_params.clone())
        .is_uncertain());

    fx.restart();
    let recovered = fx
        .svc
        .reconcile_workflow_effect("create-main-lost")
        .unwrap();
    let main_number = recovered["pr"]["number"].as_u64().unwrap();
    assert_ne!(
        main_number, old_number,
        "must never bind the older merged fix -> release PR"
    );
    assert_eq!(recovered["pr"]["base_ref"], "main");
    assert_eq!(recovered["pr"]["head_ref"], "fix");
    assert_eq!(recovered["pr"]["title"], "Land on main");

    // Also verify a lost create targeting a base with no matching PR never binds fix -> release.
    let db =
        rusqlite::Connection::open(fx.dir.path().join("connectors/connectors.sqlite")).unwrap();
    db.execute(
        "INSERT INTO outbox_mutations (scope, command_id, actor, action_key, account_id,
            account_generation, target, payload_digest, governance, state, lease_until,
            attempts, metadata, created_at, updated_at)
         VALUES ('forge.pr.create', 'create-staging-missing', 'local:test', 'effect:forge.pr.create',
            'gh', 1, 'pr:gh:team/app:fix:staging', 'digest-staging', '{}', 'uncertain', 0, 1,
            '{\"repo\":\"team/app\",\"head\":\"fix\",\"base\":\"staging\",\"stack\":null}',
            '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
        [],
    )
    .unwrap();
    assert!(
        fx.svc
            .reconcile_workflow_effect("create-staging-missing")
            .is_none(),
        "must not bind a PR with a different base branch"
    );
}

#[test]
fn failed_pr_create_retried_with_corrected_title_reconciles_with_refreshed_digest() {
    let mut fx = common::Fx::new();
    fx.bind_github("gh", common::GH_TOKEN_A);
    fx.confirm_repo("proj", "github.com", "acme/app");
    fx.confirm_repo("proj-team", "github.com", "team/app");
    let head = "2".repeat(40);
    fx.fake.gh_set_branch("team/app", "main", &"0".repeat(40));
    // Head branch does not exist on remote yet -> deterministic 422 -> outbox state = 'failed'.
    let failed_params = json!({
        "project_id": "proj-team", "repo": "team/app",
        "head": "fix",
        "base": "main",
        "title": "Initial broken title",
        "command_id": "create-retry-1",
    });
    let err = fx.err("forge.pr.create", failed_params.clone());
    assert!(!err.is_uncertain());

    // Push head branch, retry the same command_id with a corrected title, and lose the reply.
    fx.fake.gh_set_branch("team/app", "fix", &head);
    let corrected_params = json!({
        "project_id": "proj-team", "repo": "team/app",
        "head": "fix",
        "base": "main",
        "title": "Corrected title",
        "command_id": "create-retry-1",
    });
    fx.fake.lose_after_apply("POST /repos/team/app/pulls");
    assert!(fx
        .err("forge.pr.create", corrected_params.clone())
        .is_uncertain());

    fx.restart();
    let recovered = fx.svc.reconcile_workflow_effect("create-retry-1").unwrap();
    assert_eq!(recovered["pr"]["title"], "Corrected title");
    let pr_number = recovered["pr"]["number"].as_u64().unwrap();

    // Offline replay with the corrected title succeeds; reusing the failed attempt's title fails.
    fx.restart();
    fx.fake.set_offline(true);
    let replayed = fx.call("forge.pr.create", corrected_params);
    assert_eq!(replayed["replayed"], true);
    assert_eq!(replayed["pr"]["number"], pr_number);
    assert_eq!(replayed["pr"]["title"], "Corrected title");

    let stale_reuse = fx.err("forge.pr.create", failed_params);
    assert_eq!(
        stale_reuse.stable_code(),
        Some("CONNECTOR.COMMAND_ID_REUSE")
    );
}

#[test]
fn concurrent_reconciliation_racing_ahead_of_live_create_does_not_roll_back_live_call() {
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc, OnceLock,
    };
    use tamma_connectors::http::{HttpRequest, HttpResponse, HttpTransport, TransportError};
    use tamma_connectors::testing::FakeProviders;
    use tamma_connectors::vault::MemoryVault;
    use tamma_connectors::{Connectors, ConnectorsConfig, Decision, Faults};

    #[derive(Debug)]
    struct RacingTransport {
        fake: Arc<FakeProviders>,
        svc: Arc<OnceLock<Arc<Connectors>>>,
        command_id: String,
        raced: AtomicBool,
    }

    impl HttpTransport for RacingTransport {
        fn send(&self, req: &HttpRequest) -> Result<HttpResponse, TransportError> {
            let resp = self.fake.send(req)?;
            if req.method == "POST"
                && req.url.ends_with("/repos/team/app/pulls")
                && !self.raced.swap(true, Ordering::SeqCst)
            {
                let svc = self.svc.get().expect("service wired");
                let reconciled = svc
                    .reconcile_workflow_effect(&self.command_id)
                    .expect("concurrent reconciliation should see the newly created PR");
                assert_eq!(reconciled["reconciled"], true);
            }
            Ok(resp)
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(FakeProviders::new());
    fake.add_token(common::GH_TOKEN_A, "101", "alice");
    fake.gh_set_branch("team/app", "main", &"0".repeat(40));
    fake.gh_set_branch("team/app", "fix", &"3".repeat(40));

    let svc_slot: Arc<OnceLock<Arc<Connectors>>> = Arc::new(OnceLock::new());
    let transport = Arc::new(RacingTransport {
        fake: fake.clone(),
        svc: svc_slot.clone(),
        command_id: "race-create-1".into(),
        raced: AtomicBool::new(false),
    });
    let mut cfg = ConnectorsConfig::new(dir.path().join("connectors"));
    cfg.transport = transport.clone();
    cfg.vault = Some(Arc::new(MemoryVault::new()));
    cfg.faults = Faults::new();
    cfg.governance = Arc::new(common::Fixed(Decision::Automated));
    let svc = Arc::new(Connectors::open(cfg, tamma_connectors::events::null_sink()).unwrap());
    svc_slot.set(svc.clone()).unwrap();

    svc.call(
        "connector.account.bind",
        "local:test",
        json!({"account_id": "gh", "kind": "github", "credential": {"secret": common::GH_TOKEN_A}, "scopes": ["repo"]}),
    )
    .unwrap();
    svc.call(
        "connector.project_repo.confirm",
        "local:test",
        json!({"project_id": "proj-team", "host": "github.com", "repo": "team/app"}),
    )
    .unwrap();

    let params = json!({
        "project_id": "proj-team", "repo": "team/app",
        "head": "fix",
        "base": "main",
        "title": "Raced create",
        "command_id": "race-create-1",
    });
    let live = svc
        .call("forge.pr.create", "local:test", params.clone())
        .expect("live create must succeed cleanly even after concurrent reconciliation inserted the receipt");
    assert!(transport.raced.load(Ordering::SeqCst));
    assert_eq!(live["command_id"], "race-create-1");
    assert_eq!(live["pr"]["title"], "Raced create");
    assert!(live["pr"]["number"].as_u64().is_some());

    // Subsequent offline replay and workflow reconciliation both return the stored PR cleanly.
    fake.set_offline(true);
    let replayed = svc.call("forge.pr.create", "local:test", params).unwrap();
    assert_eq!(replayed["replayed"], true);
    assert_eq!(replayed["pr"]["number"], live["pr"]["number"]);
    let workflow = svc.reconcile_workflow_effect("race-create-1").unwrap();
    assert_eq!(workflow["pr"]["number"], live["pr"]["number"]);
}

#[test]
fn reconciled_stack_pr_create_preserves_stack_shape_in_receipt() {
    let mut fx = common::Fx::new();
    fx.bind_github("gh", common::GH_TOKEN_A);
    fx.confirm_repo("proj", "github.com", "acme/app");
    fx.confirm_repo("proj-team", "github.com", "team/app");
    let repo = common::stacked_repo(fx.dir.path());
    let repo_s = repo.to_string_lossy().to_string();
    let created = fx.call(
        "stack.create",
        json!({"repo_path": repo_s, "trunk": "main", "account_id": "gh", "repo": "acme/app",
               "legs": [{"branch": "feat-a", "parent": "main"}]}),
    );
    let stack_id = created["stack"]["stack_id"].as_str().unwrap().to_owned();
    fx.fake
        .gh_set_branch("acme/app", "main", &common::rev(&repo, "main"));
    fx.fake
        .gh_set_branch("acme/app", "feat-a", &common::rev(&repo, "feat-a"));

    fx.fake.lose_after_apply("POST /repos/acme/app/pulls");
    assert!(fx
        .err(
            "forge.pr.create",
            json!({"stack_id": stack_id, "project_id": "proj", "command_id": "stack-lost"}),
        )
        .is_uncertain());

    fx.restart();
    let recovered = fx
        .svc
        .reconcile_workflow_effect("stack-lost:feat-a")
        .unwrap();
    assert_eq!(
        recovered["stack"],
        json!({"stack_id": stack_id, "branch": "feat-a"})
    );
    let pr_number = recovered["pr"]["number"].as_u64().unwrap();

    fx.restart();
    fx.fake.set_offline(true);
    let replayed = fx.call(
        "forge.pr.create",
        json!({"stack_id": stack_id, "project_id": "proj", "head": "feat-a", "command_id": "stack-lost"}),
    );
    let item = &replayed["created"][0];
    assert_eq!(item["replayed"], true);
    assert_eq!(item["pr"]["number"], pr_number);
    assert_eq!(
        item["stack"],
        json!({"stack_id": stack_id, "branch": "feat-a"})
    );
}

#[test]
fn upgrade_repairs_receiptless_settled_outbox_rows_from_cached_prs() {
    let mut fx = common::Fx::new();
    fx.bind_github("gh", common::GH_TOKEN_A);
    fx.confirm_repo("proj", "github.com", "acme/app");
    fx.confirm_repo("proj-team", "github.com", "team/app");
    let head = "4".repeat(40);
    fx.fake.gh_set_branch("team/app", "main", &"0".repeat(40));
    fx.fake.gh_set_branch("team/app", "fix", &head);

    let create_params = json!({
        "project_id": "proj-team", "repo": "team/app",
        "head": "fix",
        "base": "main",
        "title": "Legacy PR",
        "command_id": "legacy-create-1",
    });
    let created = fx.call("forge.pr.create", create_params.clone());
    let number = created["pr"]["number"].as_u64().unwrap();

    let merge_params = json!({
        "project_id": "proj-team", "repo": "team/app",
        "number": number,
        "expected_head_sha": head,
        "command_id": "legacy-merge-1",
    });
    let merged = fx.call("forge.pr.merge", merge_params.clone());
    assert_eq!(merged["merged"], true);

    // Simulate an older schema-1 database where settled outbox rows have no receipts,
    // no metadata column, and legacy target format `pr:<account>:<repo>:<head>`.
    let db_path = fx.dir.path().join("connectors/connectors.sqlite");
    {
        let db = rusqlite::Connection::open(&db_path).unwrap();
        db.execute("DELETE FROM receipts", []).unwrap();
        db.execute(
            "UPDATE outbox_mutations SET target = 'pr:gh:team/app:fix'
             WHERE scope = 'forge.pr.create' AND command_id = 'legacy-create-1'",
            [],
        )
        .unwrap();
        db.execute_batch(
            "CREATE TABLE outbox_mutations_v1 (
                scope TEXT NOT NULL,
                command_id TEXT NOT NULL,
                actor TEXT NOT NULL,
                action_key TEXT NOT NULL,
                account_id TEXT NOT NULL,
                account_generation INTEGER NOT NULL,
                target TEXT NOT NULL,
                payload_digest TEXT NOT NULL,
                governance TEXT NOT NULL,
                state TEXT NOT NULL,
                lease_until INTEGER NOT NULL,
                attempts INTEGER NOT NULL,
                detail TEXT,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                PRIMARY KEY (scope, command_id)
            );
            INSERT INTO outbox_mutations_v1
                (scope, command_id, actor, action_key, account_id, account_generation, target,
                 payload_digest, governance, state, lease_until, attempts, detail, created_at, updated_at)
            SELECT scope, command_id, actor, action_key, account_id, account_generation, target,
                 payload_digest, governance, state, lease_until, attempts, detail, created_at, updated_at
            FROM outbox_mutations;
            DROP TABLE outbox_mutations;
            ALTER TABLE outbox_mutations_v1 RENAME TO outbox_mutations;
            CREATE INDEX IF NOT EXISTS mutations_target ON outbox_mutations(target, state);
            UPDATE meta SET value = '1' WHERE key = 'schema_version';",
        )
        .unwrap();
    }

    // Restart migrates schema 1 -> 2, and offline reconciliation repairs both receipts from cached_prs.
    fx.restart();
    fx.fake.set_offline(true);

    let repaired_create = fx.svc.reconcile_workflow_effect("legacy-create-1").unwrap();
    assert_eq!(repaired_create["pr"]["number"], number);
    assert_eq!(repaired_create["repo"], "team/app");
    assert_eq!(repaired_create["account_id"], "gh");
    assert_eq!(repaired_create["reconciled"], true);

    let repaired_merge = fx.svc.reconcile_workflow_effect("legacy-merge-1").unwrap();
    assert_eq!(repaired_merge["merged"], true);
    assert_eq!(repaired_merge["pr_number"], number);
    assert_eq!(repaired_merge["head"], head);
    assert_eq!(repaired_merge["base"], "main");
    assert_eq!(repaired_merge["expected_head_sha"], head);

    // Receipts are now durably persisted: restart offline and verify direct RPC replay & reuse guard.
    fx.restart();
    let create_replay = fx.call("forge.pr.create", create_params);
    assert_eq!(create_replay["replayed"], true);
    assert_eq!(create_replay["pr"]["number"], number);
    let merge_replay = fx.call("forge.pr.merge", merge_params);
    assert_eq!(merge_replay["replayed"], true);
    assert_eq!(merge_replay["merged"], true);
    assert_eq!(merge_replay["expected_head_sha"], head);

    let bad_merge = fx.err(
        "forge.pr.merge",
        json!({
            "project_id": "proj-team", "repo": "team/app",
            "number": number,
            "expected_head_sha": "8".repeat(40),
            "command_id": "legacy-merge-1",
        }),
    );
    assert_eq!(bad_merge.stable_code(), Some("CONNECTOR.COMMAND_ID_REUSE"));

    // Ambiguous legacy receiptless settled create (two cached PRs for same head, no base recorded)
    // must return None rather than guessing.
    {
        let db = rusqlite::Connection::open(&db_path).unwrap();
        db.execute(
            "INSERT INTO cached_prs (account_id, repo, number, title, state, draft, head_ref, head_sha,
                base_ref, merged, merge_sha, mergeable, url, source_version, observed_at, tombstone)
             VALUES ('gh', 'team/app', 99, 'Second PR', 'open', 0, 'fix', ?1, 'release', 0, NULL,
                'mergeable', 'https://github.com/team/app/pull/99', '2026-01-01T00:00:00Z',
                '2026-01-01T00:00:00Z', 0)",
            [&head],
        )
        .unwrap();
        db.execute(
            "INSERT INTO outbox_mutations (scope, command_id, actor, action_key, account_id,
                account_generation, target, payload_digest, governance, state, lease_until,
                attempts, created_at, updated_at)
             VALUES ('forge.pr.create', 'legacy-ambig-1', 'local:test', 'effect:forge.pr.create',
                'gh', 1, 'pr:gh:team/app:fix', 'digest-ambig', '{}', 'settled', 0, 1,
                '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
            [],
        )
        .unwrap();
    }
    assert!(
        fx.svc.reconcile_workflow_effect("legacy-ambig-1").is_none(),
        "ambiguous receiptless legacy create must not guess between multiple cached PRs"
    );
}

#[test]
fn provider_failure_status_distinguishes_unknown_write_outcomes_from_failed_reads() {
    use tamma_connectors::{
        error::codes,
        http::{status_error, HttpResponse},
    };
    for (status, code) in [
        (400, Some(codes::REMOTE)),
        (401, Some(codes::AUTH_EXPIRED)),
        (403, Some(codes::SCOPE_DENIED)),
        (404, None),
        (405, Some(codes::REMOTE)),
        (409, Some(codes::REMOTE)),
        (422, Some(codes::REMOTE)),
        (429, Some(codes::THROTTLED)),
        (500, Some(codes::REMOTE)),
    ] {
        let response = HttpResponse::json(status, &json!({"message":"fixture"}));
        for mutation in [false, true] {
            let err = status_error(&response, mutation);
            let uncertain = status == 500 && mutation;
            assert_eq!(err.is_uncertain(), uncertain);
            assert_eq!(
                err.stable_code(),
                if uncertain {
                    Some(codes::UNCERTAIN)
                } else {
                    code
                }
            );
            assert_eq!(err.data.unwrap()["status"], status);
        }
    }
    for response in [
        HttpResponse::json(403, &json!({"errorMessages":["Rate limit"]})),
        HttpResponse::new(403, Vec::new()).with_header("x-ratelimit-remaining", "0"),
    ] {
        assert_eq!(
            status_error(&response, false).stable_code(),
            Some(codes::THROTTLED)
        );
    }
}

#[test]
fn workflow_push_rejects_invalid_targets_before_requesting_a_remote() {
    let fx = common::Fx::new();
    let git = tamma_git::Git::system().unwrap();
    let oid = "a".repeat(40);
    for (slug, branch, head) in [
        ("team/app", "refs/heads/main", oid.as_str()),
        ("team/group/app", "refs/heads/tamma/fix", oid.as_str()),
        ("team/app", "refs/heads/tamma/fix", "short"),
    ] {
        let err = fx
            .svc
            .push_workflow_branch(
                "absent",
                "proj",
                None,
                slug,
                &git,
                fx.dir.path(),
                branch,
                head,
                "main",
            )
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidParams);
    }
    assert!(fx.fake.requests().is_empty());
}

#[test]
fn uncertain_pr_create_never_binds_merged_pr_or_legacy_baseless_row() {
    let fx = common::Fx::new();
    fx.bind_github("gh", common::GH_TOKEN_A);
    fx.confirm_repo("proj", "github.com", "acme/app");
    fx.confirm_repo("proj-team", "github.com", "team/app");
    let head = "5".repeat(40);
    fx.fake.gh_set_branch("team/app", "main", &"0".repeat(40));
    fx.fake
        .gh_set_branch("team/app", "release", &"0".repeat(40));
    fx.fake.gh_set_branch("team/app", "fix", &head);

    // 1. Create and merge an older PR `fix -> main`.
    let old_main = fx.call(
        "forge.pr.create",
        json!({
            "project_id": "proj-team", "repo": "team/app",
            "head": "fix",
            "base": "main",
            "title": "Old merged main PR",
            "command_id": "old-main-create",
        }),
    );
    let old_main_num = old_main["pr"]["number"].as_u64().unwrap();
    fx.call(
        "forge.pr.merge",
        json!({
            "project_id": "proj-team", "repo": "team/app",
            "number": old_main_num,
            "expected_head_sha": head,
            "command_id": "old-main-merge",
        }),
    );

    // Insert an uncertain `forge.pr.create` row for `fix -> main` whose POST never reached the forge.
    let db_path = fx.dir.path().join("connectors/connectors.sqlite");
    {
        let db = rusqlite::Connection::open(&db_path).unwrap();
        db.execute(
            "INSERT INTO outbox_mutations
                (scope, command_id, actor, action_key, account_id, account_generation, target,
                 payload_digest, governance, state, lease_until, attempts, detail, created_at, updated_at, metadata)
             VALUES
                ('forge.pr.create', 'uncertain-same-base', 'local:test', 'forge.pr.create', 'gh', 1,
                 'pr:gh:team/app:fix:main', 'digest-1', '{}', 'uncertain', 0, 1, 'lost',
                 '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', '{\"base\":\"main\"}')",
            [],
        )
        .unwrap();
    }

    // Must NOT bind the older merged PR #1 as the receipt for the uncertain create.
    assert!(
        fx.svc
            .reconcile_workflow_effect("uncertain-same-base")
            .is_none(),
        "uncertain create must only match an open PR, never a previously merged PR"
    );

    // 2. Legacy pre-upgrade uncertain row (no base in target and NULL metadata) must also refuse
    // to bind a unique PR on its own head branch (`fix2 -> release`) even when it is the sole PR
    // matching `fix2`.
    fx.fake.gh_set_branch("team/app", "fix2", &head);
    fx.call(
        "forge.pr.create",
        json!({
            "project_id": "proj-team", "repo": "team/app",
            "head": "fix2",
            "base": "release",
            "title": "Release PR",
            "command_id": "release-create",
        }),
    );
    {
        let db = rusqlite::Connection::open(&db_path).unwrap();
        db.execute(
            "INSERT INTO outbox_mutations
                (scope, command_id, actor, action_key, account_id, account_generation, target,
                 payload_digest, governance, state, lease_until, attempts, detail, created_at, updated_at, metadata)
             VALUES
                ('forge.pr.create', 'uncertain-legacy-nobase', 'local:test', 'forge.pr.create', 'gh', 1,
                 'pr:gh:team/app:fix2', 'digest-2', '{}', 'uncertain', 0, 1, 'lost',
                 '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', NULL)",
            [],
        )
        .unwrap();
    }

    assert!(
        fx.svc
            .reconcile_workflow_effect("uncertain-legacy-nobase")
            .is_none(),
        "legacy uncertain create without a recorded base must not bind a PR into another base"
    );
}

#[test]
fn connector_kind_selects_the_matching_forge_and_tracker_endpoints() {
    use tamma_connectors::{forge::adapter, ids::ConnectorKind};
    for kind in ConnectorKind::ALL {
        let (wire, host, api, graphql, forge) = match kind {
            ConnectorKind::Github => (
                "github",
                Some("github.com"),
                "https://forge.test/api/v3",
                Some("https://forge.test/api/graphql"),
                true,
            ),
            ConnectorKind::Gitlab => (
                "gitlab",
                Some("gitlab.com"),
                "https://forge.test/api/v4",
                None,
                true,
            ),
            ConnectorKind::Gitea => ("gitea", None, "https://forge.test/api/v1", None, true),
            ConnectorKind::Linear => (
                "linear",
                Some("linear.app"),
                "https://api.linear.app/graphql",
                Some("https://api.linear.app/graphql"),
                false,
            ),
            ConnectorKind::Jira => ("jira", None, "https://forge.test", None, false),
        };
        assert_eq!(ConnectorKind::parse(wire).unwrap(), kind);
        assert_eq!(kind.as_str(), wire);
        assert_eq!(kind.default_host(), host);
        assert_eq!(kind.api_base("forge.test"), api);
        assert_eq!(kind.graphql_url("forge.test").as_deref(), graphql);
        assert_eq!(kind.is_forge(), forge);
        assert_eq!(adapter(kind).map(|a| a.kind()), forge.then_some(kind));
        if let Some(a) = adapter(kind) {
            use tamma_connectors::http::Auth;
            assert_eq!(
                a.auth(None),
                if kind == ConnectorKind::Gitea {
                    Auth::Token
                } else {
                    Auth::Bearer
                }
            );
        }
    }
    assert!(ConnectorKind::parse("unrecognised").is_err());
}
