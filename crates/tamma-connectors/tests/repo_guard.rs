//! Pre-network repository guard tests: fake GitHub server recording every HTTP request
//! (asserting zero requests for foreign or unconfirmed repos across every write and read path)
//! plus a source-level contract test ensuring no new path can bypass the guard.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use serde_json::json;
use tamma_connectors::error::codes;
use tamma_connectors::http::HttpResponse;
use tamma_connectors::testing::Scripted;
use tamma_connectors::{null_sink, Connectors, ConnectorsConfig};

const OWN_REPO: &str = "acme/own-app";
const FOREIGN_REPO: &str = "other/foreign-app";
const HEAD_SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

fn setup_with_confirmed_repo() -> common::Fx {
    let fx = common::Fx::new();
    fx.call(
        "connector.account.bind",
        json!({
            "account_id": "gh",
            "kind": "github",
            "credential": {"secret": common::GH_TOKEN_A},
            "scopes": ["repo", "project", "read:project"],
            "bindings": [
                {"project_id": "proj-1", "purpose": "forge"},
                {"project_id": "proj-1", "purpose": "github_projects"}
            ]
        }),
    );
    fx.call(
        "connector.project_repo.confirm",
        json!({
            "project_id": "proj-1",
            "host": "github.com",
            "repo": OWN_REPO,
            "repo_id": 424242,
        }),
    );
    // Clear requests made during account bind identity probe.
    fx.fake.requests();
    fx
}

#[test]
fn zero_http_requests_reach_fake_github_for_foreign_repo_on_every_write_and_read_path() {
    let fx = setup_with_confirmed_repo();
    let base_count = fx.fake.requests().len();

    // Seed fake GitHub with data on FOREIGN_REPO so any unguarded request would succeed.
    fx.fake.gh_set_branch(FOREIGN_REPO, "feat", HEAD_SHA);
    fx.fake
        .gh_add_issue(FOREIGN_REPO, 9, "Foreign issue", "body", &["bug"]);

    let mut cases: Vec<(&str, serde_json::Value)> = vec![
        // Forge writes
        (
            "forge.pr.create",
            json!({
                "account_id": "gh",
                "project_id": "proj-1",
                "repo": FOREIGN_REPO,
                "head": "feat",
                "base": "main",
                "title": "PR",
                "confirmed": true
            }),
        ),
        (
            "forge.pr.review",
            json!({
                "account_id": "gh",
                "project_id": "proj-1",
                "repo": FOREIGN_REPO,
                "number": 7,
                "commit_sha": HEAD_SHA,
                "event": "comment",
                "body": "hi",
                "confirmed": true
            }),
        ),
        (
            "forge.pr.respond",
            json!({
                "account_id": "gh",
                "project_id": "proj-1",
                "repo": FOREIGN_REPO,
                "number": 7,
                "thread_id": "thread-1",
                "body": "reply",
                "confirmed": true
            }),
        ),
        (
            "forge.pr.merge",
            json!({
                "account_id": "gh",
                "project_id": "proj-1",
                "repo": FOREIGN_REPO,
                "number": 7,
                "expected_head_sha": HEAD_SHA,
                "confirmed": true
            }),
        ),
        // Forge reads
        (
            "forge.pr.read",
            json!({
                "account_id": "gh",
                "project_id": "proj-1",
                "repo": FOREIGN_REPO,
                "number": 7
            }),
        ),
        (
            "forge.pr.list",
            json!({
                "account_id": "gh",
                "project_id": "proj-1",
                "repo": FOREIGN_REPO
            }),
        ),
        (
            "forge.ci.checks",
            json!({
                "account_id": "gh",
                "project_id": "proj-1",
                "repo": FOREIGN_REPO,
                "sha": HEAD_SHA
            }),
        ),
        (
            "forge.ci.logs",
            json!({
                "account_id": "gh",
                "project_id": "proj-1",
                "repo": FOREIGN_REPO,
                "job_id": "100"
            }),
        ),
        // Sync
        (
            "connector.sync.run",
            json!({
                "account_id": "gh",
                "project_id": "proj-1",
                "resource": format!("repo:{FOREIGN_REPO}")
            }),
        ),
        // Tracker issue writes
        (
            "tracker.issue.create",
            json!({
                "account_id": "gh",
                "project_id": "proj-1",
                "repo": FOREIGN_REPO,
                "title": "New issue",
                "body": "text",
                "confirmed": true
            }),
        ),
        (
            "tracker.issue.update",
            json!({
                "account_id": "gh",
                "project_id": "proj-1",
                "repo": FOREIGN_REPO,
                "number": 9,
                "comment": "hi",
                "confirmed": true
            }),
        ),
        // Tracker issue reads
        (
            "tracker.issue.read",
            json!({
                "account_id": "gh",
                "project_id": "proj-1",
                "repo": FOREIGN_REPO,
                "number": 9
            }),
        ),
        (
            "tracker.issue.search",
            json!({
                "account_id": "gh",
                "project_id": "proj-1",
                "repo": FOREIGN_REPO,
                "source": "issues"
            }),
        ),
        (
            "tracker.issue.search",
            json!({
                "account_id": "gh",
                "project_id": "proj-1",
                "repo": FOREIGN_REPO,
                "source": "security_alerts"
            }),
        ),
        (
            "tracker.issue.find_marked",
            json!({
                "account_id": "gh",
                "project_id": "proj-1",
                "repo": FOREIGN_REPO,
                "label": "bug",
                "marker": "<!-- tamma:test -->"
            }),
        ),
        (
            "tracker.github.repo_id",
            json!({
                "account_id": "gh",
                "project_id": "proj-1",
                "repo": FOREIGN_REPO
            }),
        ),
        // Projects v2 write on a foreign-repo item
        (
            "tracker.github_projects.update",
            json!({
                "account_id": "gh",
                "project_id": "proj-1",
                "gh_project_id": "PVT_1",
                "item_id": "PVTI_foreign",
                "field_id": "PVTF_1",
                "repo": FOREIGN_REPO,
                "value": {"text": "blocked"},
                "confirmed": true
            }),
        ),
    ];

    // Also test missing/empty project_id on OWN_REPO (empty/unclear never counts as confirmed).
    cases.push((
        "forge.pr.read",
        json!({
            "account_id": "gh",
            "repo": OWN_REPO,
            "number": 1
        }),
    ));

    for (method, params) in cases {
        let err = fx.err(method, params);
        assert_eq!(
            err.stable_code(),
            Some(codes::REPO_CONSENT_REQUIRED),
            "{method} must refuse with REPO_CONSENT_REQUIRED (code={:?})",
            err.stable_code()
        );
    }

    // Also test push_workflow_branch targeting FOREIGN_REPO.
    let git = tamma_git::Git::system().unwrap();
    let repo_dir = common::stacked_repo(fx.dir.path());
    let head = common::rev(&repo_dir, "HEAD");
    let push_err = fx
        .svc
        .push_workflow_branch(
            "gh",
            "proj-1",
            None,
            FOREIGN_REPO,
            &git,
            &repo_dir,
            "refs/heads/tamma/test",
            &head,
            "main",
        )
        .unwrap_err();
    assert_eq!(push_err.stable_code(), Some(codes::REPO_CONSENT_REQUIRED));

    // Also test workflow_pr_labels on FOREIGN_REPO.
    let label_err = fx
        .svc
        .workflow_pr_labels(json!({
            "account_id": "gh",
            "project_id": "proj-1",
            "repo": FOREIGN_REPO,
            "number": 7,
            "add": ["bug"],
            "confirmed": true
        }))
        .unwrap_err();
    assert_eq!(label_err.stable_code(), Some(codes::REPO_CONSENT_REQUIRED));

    // ZERO HTTP requests must have reached the fake GitHub server!
    let after_reqs = fx.fake.requests();
    assert_eq!(
        after_reqs.len(),
        base_count,
        "expected 0 HTTP requests for foreign/unconfirmed repos, saw: {:?}",
        &after_reqs[base_count..]
    );
}

#[test]
fn per_run_consent_rules_read_never_covers_write_and_deny_wins() {
    let fx = setup_with_confirmed_repo();
    fx.fake
        .gh_add_issue(FOREIGN_REPO, 7, "Foreign issue", "body", &["bug"]);

    // 1. Grant read consent for run-1 on FOREIGN_REPO for tracker.issue.read.
    fx.call(
        "connector.repo_consent.record",
        json!({
            "run_id": "run-1",
            "host": "github.com",
            "repo": FOREIGN_REPO,
            "action": "tracker.issue.read",
            "access": "read",
            "decision": "allow"
        }),
    );

    // tracker.issue.read in run-1 succeeds.
    let issue = fx.call(
        "tracker.issue.read",
        json!({
            "account_id": "gh",
            "project_id": "proj-1",
            "run_id": "run-1",
            "repo": FOREIGN_REPO,
            "number": 7
        }),
    );
    assert_eq!(issue["issue"]["title"], "Foreign issue");

    // Same action in run-2 is STILL refused (one run only).
    let err_run2 = fx.err(
        "tracker.issue.read",
        json!({
            "account_id": "gh",
            "project_id": "proj-1",
            "run_id": "run-2",
            "repo": FOREIGN_REPO,
            "number": 7
        }),
    );
    assert_eq!(err_run2.stable_code(), Some(codes::REPO_CONSENT_REQUIRED));

    // A yes to read NEVER covers a write in the same run.
    let err_write = fx.err(
        "tracker.issue.update",
        json!({
            "account_id": "gh",
            "project_id": "proj-1",
            "run_id": "run-1",
            "repo": FOREIGN_REPO,
            "number": 7,
            "comment": "hi",
            "confirmed": true
        }),
    );
    assert_eq!(err_write.stable_code(), Some(codes::REPO_CONSENT_REQUIRED));

    // 2. Record a deny for run-3 on FOREIGN_REPO; a subsequent allow is refused and deny wins.
    fx.call(
        "connector.repo_consent.record",
        json!({
            "run_id": "run-3",
            "host": "github.com",
            "repo": FOREIGN_REPO,
            "action": "tracker.issue.read",
            "access": "read",
            "decision": "deny"
        }),
    );
    let override_err = fx.err(
        "connector.repo_consent.record",
        json!({
            "run_id": "run-3",
            "host": "github.com",
            "repo": FOREIGN_REPO,
            "action": "tracker.issue.read",
            "access": "read",
            "decision": "allow"
        }),
    );
    assert_eq!(override_err.stable_code(), Some(codes::REPO_DENIED));

    let denied_read = fx.err(
        "tracker.issue.read",
        json!({
            "account_id": "gh",
            "project_id": "proj-1",
            "run_id": "run-3",
            "repo": FOREIGN_REPO,
            "number": 7
        }),
    );
    assert_eq!(denied_read.stable_code(), Some(codes::REPO_DENIED));
}

#[test]
fn redirect_and_repo_id_mismatch_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let transport = std::sync::Arc::new(Scripted::new());
    let vault = std::sync::Arc::new(tamma_connectors::vault::MemoryVault::new());
    // Seed user probe for bind.
    transport.on(
        "GET",
        "/user",
        HttpResponse::json(200, &json!({"id": 101, "login": "alice"})),
    );
    let mut cfg = ConnectorsConfig::new(dir.path().join("connectors"));
    cfg.transport = transport.clone();
    cfg.vault = Some(vault);
    let svc = Connectors::open(cfg, null_sink()).unwrap();
    svc.call(
        "connector.account.bind",
        "local:test",
        json!({
            "account_id": "gh",
            "kind": "github",
            "credential": {"secret": common::GH_TOKEN_A},
            "scopes": ["repo"],
        }),
    )
    .unwrap();
    svc.call(
        "connector.project_repo.confirm",
        "local:test",
        json!({
            "project_id": "proj-1",
            "host": "github.com",
            "repo": OWN_REPO,
            "repo_id": 424242,
        }),
    )
    .unwrap();

    // 1. Same-origin 301 redirect (renamed/moved repo) is refused, never followed.
    transport.on(
        "GET",
        &format!("/repos/{OWN_REPO}"),
        HttpResponse::new(301, b"")
            .with_header("Location", "https://api.github.com/repositories/999"),
    );
    let redir_err = svc
        .call(
            "tracker.github.repo_id",
            "local:test",
            json!({"account_id": "gh", "project_id": "proj-1", "repo": OWN_REPO}),
        )
        .unwrap_err();
    assert_eq!(redir_err.stable_code(), Some(codes::REPO_REDIRECT));

    // 2. Mismatched stable repo_id is refused.
    transport.on(
        "GET",
        &format!("/repos/{OWN_REPO}"),
        HttpResponse::json(200, &json!({"id": 999999, "full_name": OWN_REPO})),
    );
    let id_err = svc
        .call(
            "tracker.github.repo_id",
            "local:test",
            json!({"account_id": "gh", "project_id": "proj-1", "repo": OWN_REPO}),
        )
        .unwrap_err();
    assert_eq!(id_err.stable_code(), Some(codes::REPO_ID_MISMATCH));
}

#[test]
fn github_projects_sync_withholds_foreign_repo_items() {
    let fx = setup_with_confirmed_repo();
    fx.fake.gh_add_project("PVT_1", "Board");
    fx.fake
        .gh_add_project_item("PVT_1", "PVTI_own", OWN_REPO, 1, "Own task");
    fx.fake
        .gh_add_project_item("PVT_1", "PVTI_foreign", FOREIGN_REPO, 2, "Foreign task");

    let synced = fx.call(
        "connector.sync.run",
        json!({
            "account_id": "gh",
            "project_id": "proj-1",
            "resource": "github_project:PVT_1"
        }),
    );
    assert_eq!(synced["items"], 1);
    assert_eq!(synced["filtered_foreign_items"], 1);

    // Spoofing `repo: OWN_REPO` when updating a foreign-repo item must still be refused
    // and never dispatch UpdateProjectV2ItemFieldValue.
    let spoof_err = fx.err(
        "tracker.github_projects.update",
        json!({
            "account_id": "gh",
            "project_id": "proj-1",
            "gh_project_id": "PVT_1",
            "item_id": "PVTI_foreign",
            "field_id": "PVT_1_F_STATUS",
            "repo": OWN_REPO,
            "value": {"single_select_option_id": "opt_done"},
            "confirmed": true
        }),
    );
    assert_eq!(spoof_err.stable_code(), Some(codes::REPO_CONSENT_REQUIRED));
    let mutations = fx
        .fake
        .requests()
        .into_iter()
        .filter(|r| {
            r.body.as_ref().is_some_and(|b| {
                String::from_utf8_lossy(b).contains("UpdateProjectV2ItemFieldValue")
            })
        })
        .count();
    assert_eq!(mutations, 0, "spoofed project update must never mutate");
}

/// Source-level contract test: fails if anyone adds a new write or read path in
/// `tamma-connectors` that calls `with_api` or `transport.send` without going through
/// the central repository guard.
#[test]
fn every_connector_network_call_passes_through_repo_guard() {
    let src_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let non_repo_allowlist = [
        "accounts.rs",
        "linear.rs",
        "publish.rs",
        "trackers.rs",
        "repo_guard.rs",
    ];
    let mut stack = vec![src_root.clone()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            if path.extension().and_then(|e| e.to_str()) != Some("rs") {
                continue;
            }
            let rel = path
                .strip_prefix(&src_root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            if rel.starts_with("testing/") || rel.ends_with("/tests.rs") {
                continue;
            }
            let content = std::fs::read_to_string(&path).unwrap();
            // 1. Direct transport.send is only allowed in http.rs, http/https.rs, juice/, mcp_remote/.
            if content.contains("transport.send")
                && !matches!(rel.as_str(), "http.rs" | "http/https.rs")
                && !rel.starts_with("juice/")
                && !rel.starts_with("mcp_remote/")
            {
                panic!("direct transport.send outside http.rs in {rel}");
            }
            // 2. NonRepoService:: may only appear in the closed non-repo allowlist.
            if content.contains("NonRepoService::") {
                let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
                assert!(
                    non_repo_allowlist.contains(&file_name),
                    "{rel} must not use NonRepoService; forge/repo paths must call guard_repo_access"
                );
            }
        }
    }
    // 3. `with_api` in service/mod.rs must require `RepoGuardProof`.
    let mod_rs = std::fs::read_to_string(src_root.join("service/mod.rs")).unwrap();
    assert!(
        mod_rs.contains("_proof: RepoGuardProof"),
        "service/mod.rs with_api must require RepoGuardProof"
    );
}

#[test]
fn existing_binding_without_confirmation_names_repo_and_settings_until_confirmed() {
    let fx = common::Fx::new();
    // Simulate a project bound before repo confirmation existed: account is bound, no
    // project_confirmed_repos row yet.
    fx.call(
        "connector.account.bind",
        json!({
            "account_id": "gh",
            "kind": "github",
            "credential": {"secret": common::GH_TOKEN_A},
            "scopes": ["repo"],
            "bindings": [{"project_id": "proj-old", "purpose": "forge"}]
        }),
    );
    fx.fake.gh_set_branch(OWN_REPO, "main", HEAD_SHA);
    fx.fake.gh_set_branch(OWN_REPO, "feat", HEAD_SHA);
    fx.fake.requests();
    let req_before = fx.fake.requests().len();

    let err = fx.err(
        "forge.pr.create",
        json!({
            "account_id": "gh",
            "project_id": "proj-old",
            "repo": OWN_REPO,
            "head": "feat",
            "base": "main",
            "title": "PR",
            "confirmed": true
        }),
    );
    assert_eq!(err.stable_code(), Some(codes::REPO_CONSENT_REQUIRED));
    assert!(
        err.message.contains(OWN_REPO) && err.message.contains("Settings → Connectors"),
        "refusal must tell the person which repo to confirm and where"
    );
    assert_eq!(fx.fake.requests().len(), req_before);

    // After the person explicitly confirms the repository, the same call succeeds.
    fx.call(
        "connector.project_repo.confirm",
        json!({"project_id": "proj-old", "host": "github.com", "repo": OWN_REPO}),
    );
    let listed = fx.call("connector.project_repo.list", json!({}));
    assert_eq!(listed["repos"].as_array().unwrap().len(), 1);
    assert_eq!(listed["repos"][0]["project_id"], json!("proj-old"));
    assert_eq!(listed["repos"][0]["repo"], json!(OWN_REPO));

    let created = fx.call(
        "forge.pr.create",
        json!({
            "account_id": "gh",
            "project_id": "proj-old",
            "repo": OWN_REPO,
            "head": "feat",
            "base": "main",
            "title": "PR",
            "confirmed": true
        }),
    );
    assert!(created["pr"]["number"].as_u64().is_some());

    // A mismatched repo also directs the person to Settings → Connectors.
    let mismatch = fx.err(
        "forge.pr.create",
        json!({
            "account_id": "gh",
            "project_id": "proj-old",
            "repo": FOREIGN_REPO,
            "head": "feat",
            "base": "main",
            "title": "PR",
            "confirmed": true
        }),
    );
    assert_eq!(mismatch.stable_code(), Some(codes::REPO_CONSENT_REQUIRED));
    assert!(
        mismatch.message.contains(FOREIGN_REPO)
            && mismatch.message.contains(OWN_REPO)
            && mismatch.message.contains("Settings → Connectors"),
        "mismatch refusal must name both repos and Settings → Connectors"
    );

    // Removing the confirmation is purely local (zero HTTP requests) and blocks writes again.
    let req_before_remove = fx.fake.requests().len();
    let removed = fx.call(
        "connector.project_repo.remove",
        json!({"project_id": "proj-old"}),
    );
    assert_eq!(removed["removed"], json!(true));
    assert_eq!(fx.fake.requests().len(), req_before_remove);
    let after_list = fx.call("connector.project_repo.list", json!({}));
    assert!(after_list["repos"].as_array().unwrap().is_empty());
}
