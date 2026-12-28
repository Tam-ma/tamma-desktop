//! End-to-end host + daemon connector onboarding tests:
//! - GitHub, GitHub Enterprise, GitLab, Gitea, Linear and Jira connect flows store credentials
//!   in the keychain (never SQLite or disk) and list the bound account.
//! - Bad token returns a plain error that never contains the token (even if the remote echoes it).
//! - Disconnect (`connector_account_remove`) removes the account and deletes its keychain credential.
//! - Resource discovery (`connector_account_resources`) lists repos/projects to sync and
//!   `connector_sync_run` syncs them immediately.
#![allow(clippy::disallowed_types)]
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "../../../../crates/tammad/tests/common/mod.rs"]
mod common;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use common::Home;
use serde_json::{json, Value};
use tamma_connectors::http::{HttpRequest, HttpResponse, HttpTransport, TransportError};
use tamma_desktop_lib::daemon_client::{discover_endpoint, DaemonClient};
use tamma_desktop_lib::daemon_ops::{execute_with_client, DaemonOp};

// Obviously fake token strings (gitleaks-safe).
const FAKE_GH_TOKEN: &str = "fake-connector-github-token-0001";
const FAKE_GHE_TOKEN: &str = "fake-connector-ghe-token-0002";
const FAKE_GITLAB_TOKEN: &str = "fake-connector-gitlab-token-0003";
const FAKE_GITEA_TOKEN: &str = "fake-connector-gitea-token-0004";
const FAKE_LINEAR_TOKEN: &str = "fake-connector-linear-token-0005";
const FAKE_JIRA_TOKEN: &str = "fake-connector-jira-token-0006";
const FAKE_BAD_TOKEN: &str = "fake-connector-bad-token-9999";

#[derive(Debug, Default)]
struct MultiProviderFake {
    tokens: Mutex<HashMap<String, (String, String)>>,
    requests: Mutex<Vec<HttpRequest>>,
}

impl MultiProviderFake {
    fn new() -> Arc<Self> {
        let f = Arc::new(Self::default());
        {
            let mut m = f.tokens.lock().unwrap();
            m.insert(FAKE_GH_TOKEN.into(), ("101".into(), "octo-alice".into()));
            m.insert(FAKE_GHE_TOKEN.into(), ("102".into(), "corp-bob".into()));
            m.insert(FAKE_GITLAB_TOKEN.into(), ("103".into(), "gl-carol".into()));
            m.insert(FAKE_GITEA_TOKEN.into(), ("104".into(), "gt-dave".into()));
            m.insert(
                FAKE_LINEAR_TOKEN.into(),
                ("lin-105".into(), "Ada Linear".into()),
            );
            m.insert(
                FAKE_JIRA_TOKEN.into(),
                ("jira-106".into(), "Grace Jira".into()),
            );
        }
        f
    }

    fn extract_token(req: &HttpRequest) -> Option<String> {
        let auth = req.header("authorization")?;
        if let Some(t) = auth
            .strip_prefix("Bearer ")
            .or_else(|| auth.strip_prefix("token "))
        {
            return Some(t.to_owned());
        }
        if let Some(b64) = auth.strip_prefix("Basic ") {
            let decoded = base64_decode(b64)?;
            return decoded.split_once(':').map(|(_, pass)| pass.to_owned());
        }
        Some(auth.to_owned())
    }
}

fn base64_decode(input: &str) -> Option<String> {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = Vec::new();
    let mut buf = 0u32;
    let mut bits = 0u32;
    for b in input.bytes() {
        if b == b'=' {
            break;
        }
        let val = TABLE.iter().position(|&c| c == b)? as u32;
        buf = (buf << 6) | val;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xff) as u8);
        }
    }
    String::from_utf8(out).ok()
}

impl HttpTransport for MultiProviderFake {
    fn send(&self, req: &HttpRequest) -> Result<HttpResponse, TransportError> {
        self.requests.lock().unwrap().push(req.clone());
        let token = Self::extract_token(req).unwrap_or_default();
        let user = self.tokens.lock().unwrap().get(&token).cloned();
        let Some((uid, login)) = user else {
            // Deliberately echo the rejected token in the upstream JSON to verify
            // our error pipeline strips secrets before surfacing errors.
            return Ok(HttpResponse::json(
                401,
                &json!({"message": format!("Bad credentials for {token}")}),
            ));
        };

        let url = req.url.as_str();
        // Linear GraphQL
        if url.contains("api.linear.app/graphql") {
            let body = req.json_body();
            let op = body["operationName"].as_str().unwrap_or("");
            if op == "Viewer" {
                return Ok(HttpResponse::json(
                    200,
                    &json!({"data": {"viewer": {"id": uid, "name": login}, "organization": {"id": "org-1"}}}),
                ));
            }
            if op == "Teams" || op == "DiscoverResources" {
                return Ok(HttpResponse::json(
                    200,
                    &json!({"data": {
                        "teams": {"nodes": [{"id": "team-1", "key": "ENG", "name": "Engineering", "updatedAt": "2026-01-01T00:00:00Z"}], "pageInfo": {"hasNextPage": false, "endCursor": null}},
                        "projects": {"nodes": [{"id": "proj-1", "name": "Core Platform", "updatedAt": "2026-01-01T00:00:00Z"}], "pageInfo": {"hasNextPage": false, "endCursor": null}}
                    }}),
                ));
            }
            let root = match op {
                "WorkflowStates" => "workflowStates",
                "IssueLabels" => "issueLabels",
                "Initiatives" => "initiatives",
                "Projects" => "projects",
                "ProjectMilestones" => "projectMilestones",
                "Cycles" => "cycles",
                "Issues" => "issues",
                "IssueRelations" => "issueRelations",
                "Comments" => "comments",
                "Documents" => "documents",
                _ => "teams",
            };
            return Ok(HttpResponse::json(
                200,
                &json!({"data": { root: {"nodes": [], "pageInfo": {"hasNextPage": false, "endCursor": null}} }}),
            ));
        }

        // Jira REST
        if url.contains("/rest/api/3/myself") {
            return Ok(HttpResponse::json(
                200,
                &json!({"accountId": uid, "displayName": login}),
            ));
        }
        if url.contains("/rest/api/3/project/search") {
            return Ok(HttpResponse::json(
                200,
                &json!({"values": [{"key": "TAM", "name": "Tamma Core"}]}),
            ));
        }
        if url.contains("/rest/api/3/field") {
            return Ok(HttpResponse::json(200, &json!([])));
        }
        if url.contains("/rest/api/3/search/jql") {
            return Ok(HttpResponse::json(
                200,
                &json!({"issues": [], "isLast": true}),
            ));
        }

        // GitLab REST v4
        if url.contains("/api/v4/user") {
            return Ok(HttpResponse::json(
                200,
                &json!({"id": uid.parse::<u64>().unwrap_or(1), "username": login}),
            ));
        }
        if url.contains("/api/v4/projects") && url.contains("merge_requests") {
            return Ok(HttpResponse::json(200, &json!([])));
        }
        if url.contains("/api/v4/projects") {
            return Ok(HttpResponse::json(
                200,
                &json!([{"path_with_namespace": "acme/gitlab-app", "description": "GitLab service"}]),
            ));
        }

        // Gitea REST v1
        if url.contains("/api/v1/user/repos") {
            return Ok(HttpResponse::json(
                200,
                &json!([{"full_name": "acme/gitea-app", "description": "Gitea service"}]),
            ));
        }
        if url.contains("/api/v1/user") {
            return Ok(HttpResponse::json(
                200,
                &json!({"id": uid.parse::<u64>().unwrap_or(1), "login": login}),
            ));
        }
        if url.contains("/api/v1/repos/") && url.contains("/pulls") {
            return Ok(HttpResponse::json(200, &json!([])));
        }

        // GitHub & GitHub Enterprise REST v3 / GraphQL
        if url.ends_with("/graphql") {
            return Ok(HttpResponse::json(
                200,
                &json!({"data": {"viewer": {"projectsV2": {"nodes": []}}}}),
            ));
        }
        if url.ends_with("/user") {
            return Ok(HttpResponse::json(
                200,
                &json!({"id": uid.parse::<u64>().unwrap_or(1), "login": login}),
            ));
        }
        if url.contains("/user/repos") {
            let repo = if url.contains("ghe.corp.example") {
                "corp/enterprise-app"
            } else {
                "acme/web-app"
            };
            return Ok(HttpResponse::json(
                200,
                &json!([{"full_name": repo, "description": "Primary repo"}]),
            ));
        }
        if url.contains("/repos/") && url.contains("/pulls") {
            return Ok(HttpResponse::json(200, &json!([])));
        }

        Ok(HttpResponse::json(404, &json!({"message": "not found"})))
    }
}

async fn host_call(client: &DaemonClient, op_json: Value) -> Result<Value, String> {
    let op: DaemonOp = serde_json::from_value(op_json).map_err(|e| format!("deserialize: {e}"))?;
    execute_with_client(client, &op)
        .await
        .map_err(|e| format!("{}: {}", e.code, e.message))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn all_six_connectors_bind_discover_sync_and_disconnect_via_host_ipc() {
    let home = Home::new();
    let fake = MultiProviderFake::new();
    let secret = tammad::UserSessionSecret::generate();
    let secret_raw = secret.as_str().to_owned();
    let mut cfg = home.config();
    cfg.connectors.transport = fake.clone();
    cfg.schedule_tick = None;
    cfg.user_session_secret = Some(secret);
    let daemon = tammad::start(cfg).await.unwrap();

    let ep = discover_endpoint(home.dir.path()).unwrap();
    let (client, _events) = DaemonClient::connect_with_user_session(
        &ep,
        env!("CARGO_PKG_VERSION"),
        std::time::Duration::from_secs(10),
        Some(&secret_raw),
    )
    .await
    .unwrap();

    // 1. Connect all 6 supported connector types through the desktop host IPC.
    let cases = vec![
        (
            "github",
            json!({
                "op": "connector_account_bind",
                "kind": "github",
                "secret": FAKE_GH_TOKEN,
                "scopes": ["repo", "project"]
            }),
            "octo-alice",
            "github.com",
            "repo:acme/web-app",
        ),
        (
            "github_enterprise",
            json!({
                "op": "connector_account_bind",
                "kind": "github",
                "host": "ghe.corp.example",
                "secret": FAKE_GHE_TOKEN,
                "scopes": ["repo"]
            }),
            "corp-bob",
            "ghe.corp.example",
            "repo:corp/enterprise-app",
        ),
        (
            "gitlab",
            json!({
                "op": "connector_account_bind",
                "kind": "gitlab",
                "host": "gitlab.example.com",
                "secret": FAKE_GITLAB_TOKEN,
                "scopes": ["api"]
            }),
            "gl-carol",
            "gitlab.example.com",
            "repo:acme/gitlab-app",
        ),
        (
            "gitea",
            json!({
                "op": "connector_account_bind",
                "kind": "gitea",
                "host": "git.example.org",
                "secret": FAKE_GITEA_TOKEN,
                "scopes": ["write:repository"]
            }),
            "gt-dave",
            "git.example.org",
            "repo:acme/gitea-app",
        ),
        (
            "linear",
            json!({
                "op": "connector_account_bind",
                "kind": "linear",
                "secret": FAKE_LINEAR_TOKEN,
                "scopes": ["read", "write"]
            }),
            "Ada Linear",
            "linear.app",
            "linear",
        ),
        (
            "jira",
            json!({
                "op": "connector_account_bind",
                "kind": "jira",
                "host": "acme.atlassian.net",
                "username": "grace@example.invalid",
                "secret": FAKE_JIRA_TOKEN
            }),
            "Grace Jira",
            "acme.atlassian.net",
            "jira_project:TAM",
        ),
    ];

    let mut bound_ids = Vec::new();
    for (name, op, expected_login, expected_host, expected_resource) in &cases {
        let bound = host_call(&client, op.clone())
            .await
            .unwrap_or_else(|e| panic!("{name} bind failed: {e}"));
        let acct = &bound["account"];
        let account_id = acct["account_id"].as_str().unwrap().to_owned();
        assert_eq!(acct["principal"]["login"], *expected_login, "{name}");
        assert_eq!(acct["host"], *expected_host, "{name}");

        // Credential must be stored in this computer's keychain, never in SQLite or on disk.
        assert_eq!(acct["vault"]["backend"], "keychain", "{name}");
        let key = format!("connector.{account_id}.1");
        let stored = home.secrets.stored_reference(&key).unwrap();
        assert!(
            home.secrets.resolve(&stored).is_ok(),
            "{name}: not in the keychain"
        );
        assert!(
            !home
                .dir
                .path()
                .join("connectors/vault")
                .join(&account_id)
                .join("cred-1.secret")
                .exists(),
            "{name}: credential must not be written to disk"
        );

        // Discover resources and sync immediately.
        let resources = host_call(
            &client,
            json!({"op": "connector_account_resources", "account_id": account_id}),
        )
        .await
        .unwrap_or_else(|e| panic!("{name} resources failed: {e}"));
        let ids: Vec<&str> = resources["resources"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|r| r["id"].as_str())
            .collect();
        assert!(
            ids.contains(expected_resource),
            "{name}: expected {expected_resource} in {ids:?}"
        );

        let project_id = format!("proj-{name}");
        if let Some(repo) = expected_resource.strip_prefix("repo:") {
            host_call(
                &client,
                json!({
                    "op": "connector_project_repo_confirm",
                    "project_id": project_id,
                    "host": expected_host,
                    "repo": repo,
                }),
            )
            .await
            .unwrap_or_else(|e| panic!("{name} confirm repo failed: {e}"));
        }

        let sync = host_call(
            &client,
            json!({
                "op": "connector_sync_run",
                "account_id": account_id,
                "project_id": project_id,
                "resource": expected_resource,
            }),
        )
        .await
        .unwrap_or_else(|e| panic!("{name} sync failed: {e}"));
        assert_eq!(sync["resource"], *expected_resource, "{name}");

        bound_ids.push(account_id);
    }

    // All 6 accounts appear in connector_account_list.
    let listed = host_call(&client, json!({"op": "connector_account_list"}))
        .await
        .unwrap();
    let list_ids: Vec<&str> = listed["accounts"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|a| a["account_id"].as_str())
        .collect();
    for id in &bound_ids {
        assert!(
            list_ids.contains(&id.as_str()),
            "missing {id} in {list_ids:?}"
        );
    }

    // No credential bytes ever landed in connectors.sqlite.
    let sqlite_bytes = std::fs::read(home.dir.path().join("connectors/connectors.sqlite")).unwrap();
    for secret in [
        FAKE_GH_TOKEN,
        FAKE_GHE_TOKEN,
        FAKE_GITLAB_TOKEN,
        FAKE_GITEA_TOKEN,
        FAKE_LINEAR_TOKEN,
        FAKE_JIRA_TOKEN,
    ] {
        assert!(
            !sqlite_bytes
                .windows(secret.len())
                .any(|w| w == secret.as_bytes()),
            "secret leaked into connectors.sqlite"
        );
    }

    // 2. Bad token produces a plain error that never contains the token.
    let err = host_call(
        &client,
        json!({
            "op": "connector_account_bind",
            "kind": "github",
            "secret": FAKE_BAD_TOKEN
        }),
    )
    .await
    .expect_err("bad token must fail");
    assert!(
        !err.contains(FAKE_BAD_TOKEN),
        "error message leaked the token: {err}"
    );
    assert!(
        err.contains("CONNECTOR.AUTH.EXPIRED") || err.to_lowercase().contains("rejected"),
        "expected plain auth error, got: {err}"
    );

    // 3. Disconnect removes the account from the list AND removes its credential from the vault.
    let first_id = &bound_ids[0];
    let removed = host_call(
        &client,
        json!({"op": "connector_account_remove", "account_id": first_id}),
    )
    .await
    .unwrap();
    assert_eq!(removed["removed"], true);
    let stored = home
        .secrets
        .stored_reference(&format!("connector.{first_id}.1"))
        .unwrap();
    assert!(
        home.secrets.resolve(&stored).is_err(),
        "keychain credential still exists after Disconnect"
    );
    let after = host_call(&client, json!({"op": "connector_account_list"}))
        .await
        .unwrap();
    let after_ids: Vec<&str> = after["accounts"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|a| a["account_id"].as_str())
        .collect();
    assert!(!after_ids.contains(&first_id.as_str()));

    daemon.shutdown().await;
}
