//! Tests for paginated `connector.account.resources` discovery and purely local
//! `connector.sync.remove` (which removes one synced resource's cursors and cached rows
//! without touching the connected account or making any network call).
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use serde_json::json;
use tamma_connectors::http::HttpResponse;
use tamma_connectors::testing::Scripted;
use tamma_connectors::{null_sink, Connectors, ConnectorsConfig};

#[test]
fn github_account_resources_paginates_across_pages_and_deduplicates() {
    let dir = tempfile::tempdir().unwrap();
    let page1: Vec<serde_json::Value> = (1..=100)
        .map(|i| {
            json!({
                "id": 1000 + i,
                "full_name": format!("acme/repo-{i:03}"),
                "description": format!("Repo {i}"),
            })
        })
        .collect();
    // Page 2 repeats repo-001 (should be deduplicated) and adds two more (< 100 → stops).
    let page2 = json!([
        {"id": 1001, "full_name": "ACME/REPO-001", "description": "Duplicate"},
        {"id": 2001, "full_name": "acme/tamma-test", "description": "Target"},
        {"id": 2002, "full_name": "acme/repo-102", "description": null},
    ]);

    let scripted = std::sync::Arc::new(Scripted::new());
    scripted
        .on(
            "GET",
            "/user",
            HttpResponse::new(200, br#"{"id": 42, "login": "alice"}"#.to_vec()),
        )
        .on(
            "GET",
            "page=1",
            HttpResponse::new(200, serde_json::to_vec(&page1).unwrap()),
        )
        .on(
            "GET",
            "page=2",
            HttpResponse::new(200, serde_json::to_vec(&page2).unwrap()),
        )
        .on(
            "POST",
            "/graphql",
            HttpResponse::new(
                200,
                br#"{"data":{"viewer":{"projectsV2":{"nodes":[]}}}}"#.to_vec(),
            ),
        );
    let mut cfg = ConnectorsConfig::new(dir.path().join("connectors"));
    cfg.transport = scripted.clone();
    cfg.vault = Some(std::sync::Arc::new(
        tamma_connectors::vault::MemoryVault::new(),
    ));
    let svc = Connectors::open(cfg, null_sink()).unwrap();

    svc.call(
        "connector.account.bind",
        "test",
        json!({
            "account_id": "gh",
            "kind": "github",
            "credential": {"secret": common::GH_TOKEN_A},
            "scopes": ["repo"],
        }),
    )
    .unwrap();

    let out = svc
        .call(
            "connector.account.resources",
            "test",
            json!({"account_id": "gh"}),
        )
        .unwrap();
    let list = out["resources"].as_array().unwrap();
    assert_eq!(list.len(), 102, "100 from page 1 + 2 unique from page 2");
    let target = list
        .iter()
        .find(|r| r["id"] == "repo:acme/tamma-test")
        .expect("page 2 repo must be returned");
    assert_eq!(target["repo_id"], json!(2001));

    let urls: Vec<String> = scripted.requests().into_iter().map(|r| r.url).collect();
    assert!(urls
        .iter()
        .any(|u| u.contains("per_page=100") && u.contains("page=1")));
    assert!(urls
        .iter()
        .any(|u| u.contains("per_page=100") && u.contains("page=2")));
    assert!(!urls.iter().any(|u| u.contains("page=3")));
}

#[test]
fn sync_remove_clears_only_one_repo_locally_with_zero_network_calls() {
    let fx = common::Fx::new();
    fx.call(
        "connector.account.bind",
        json!({
            "account_id": "gh",
            "kind": "github",
            "credential": {"secret": common::GH_TOKEN_A},
            "scopes": ["repo"],
            "bindings": [
                {"project_id": "proj-keep", "purpose": "forge"},
                {"project_id": "proj-drop", "purpose": "forge"},
            ]
        }),
    );
    fx.call(
        "connector.project_repo.confirm",
        json!({"project_id": "proj-keep", "host": "github.com", "repo": "acme/keep"}),
    );
    fx.call(
        "connector.project_repo.confirm",
        json!({"project_id": "proj-drop", "host": "github.com", "repo": "acme/drop"}),
    );
    fx.fake.gh_set_branch(
        "acme/keep",
        "feat",
        "1111111111111111111111111111111111111111",
    );
    fx.fake.gh_set_branch(
        "acme/drop",
        "feat",
        "2222222222222222222222222222222222222222",
    );

    // Sync both repos so both have sync_cursors rows.
    fx.call(
        "connector.sync.run",
        json!({"account_id": "gh", "project_id": "proj-keep", "resource": "repo:acme/keep"}),
    );
    fx.call(
        "connector.sync.run",
        json!({"account_id": "gh", "project_id": "proj-drop", "resource": "repo:acme/drop"}),
    );

    let before_status = fx.call(
        "connector.account.status",
        json!({"account_id": "gh", "probe": false}),
    );
    let before_resources: Vec<&str> = before_status["sync"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|c| c["resource"].as_str())
        .collect();
    assert!(before_resources.contains(&"repo:acme/keep"));
    assert!(before_resources.contains(&"repo:acme/drop"));

    // Clear recorded HTTP requests before removing repo:acme/drop.
    fx.fake.requests();
    let req_before = fx.fake.requests().len();

    let removed = fx.call(
        "connector.sync.remove",
        json!({"account_id": "gh", "resource": "repo:acme/drop"}),
    );
    assert_eq!(removed["removed"], json!(true));
    assert!(removed["removed_cursors"].as_u64().unwrap() >= 1);

    // Zero HTTP requests may be sent to GitHub.
    assert_eq!(
        fx.fake.requests().len(),
        req_before,
        "connector.sync.remove must be purely local with zero network calls"
    );

    // Account stays connected and repo:acme/keep stays synced; repo:acme/drop is gone.
    let after_status = fx.call(
        "connector.account.status",
        json!({"account_id": "gh", "probe": false}),
    );
    assert_eq!(after_status["account"]["status"], json!("active"));
    let after_resources: Vec<&str> = after_status["sync"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|c| c["resource"].as_str())
        .collect();
    assert!(after_resources.contains(&"repo:acme/keep"));
    assert!(!after_resources.contains(&"repo:acme/drop"));
}
