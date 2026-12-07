//! Provider discovery returns the resource IDs and labels consumed by the sync picker.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
use serde_json::{json, Value};
use std::sync::Arc;
use tamma_connectors::{
    http::HttpResponse, ids::ConnectorKind, null_sink, testing::Scripted, vault::MemoryVault,
    Connectors, ConnectorsConfig,
};

struct Account {
    _dir: tempfile::TempDir,
    transport: Arc<Scripted>,
    svc: Connectors,
}

impl Account {
    fn new(kind: ConnectorKind) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let transport = Arc::new(Scripted::new());
        let mut cfg = ConnectorsConfig::new(dir.path().join("db"));
        cfg.vault = Some(Arc::new(MemoryVault::new()));
        cfg.transport = transport.clone();
        let svc = Connectors::open(cfg, null_sink()).unwrap();
        let (method, route, identity) = match kind {
            ConnectorKind::Linear => (
                "POST",
                "/graphql",
                json!({"data":{"viewer":{"id":"42","name":"Ada"}}}),
            ),
            ConnectorKind::Jira => (
                "GET",
                "/myself",
                json!({"accountId":"42","displayName":"Ada"}),
            ),
            _ => (
                "GET",
                "/user",
                json!({"id":42,"username":"ada","login":"ada"}),
            ),
        };
        transport.on(method, route, HttpResponse::json(200, &identity));
        let result = svc.call(
            "connector.account.bind",
            "local:test",
            json!({
                "account_id":"acct","kind":kind.as_str(),"host":"forge.example.invalid",
                "credential":{"secret":"discovery-fixture-value","username":"operator"}
            }),
        );
        assert!(result.is_ok(), "binding {}", kind.as_str());
        Self {
            _dir: dir,
            transport,
            svc,
        }
    }
    fn resources(&self) -> Value {
        let result = self.svc.call(
            "connector.account.resources",
            "local:test",
            json!({"account_id":"acct"}),
        );
        assert!(result.is_ok());
        result.ok().unwrap()["resources"].clone()
    }
}

#[test]
fn picker_lists_only_syncable_objects_using_provider_specific_ids() {
    for kind in ConnectorKind::ALL {
        let a = Account::new(kind);
        let (method, route, body, expected) = match kind {
            ConnectorKind::Github | ConnectorKind::Gitea | ConnectorKind::Gitlab => {
                let (key, route) = if kind == ConnectorKind::Gitlab {
                    ("path_with_namespace", "/projects?")
                } else {
                    ("full_name", "/user/repos?")
                };
                let mut expected = vec![
                    json!({"kind":"repo","id":"repo:team/app","label":"team/app","description":"App"}),
                ];
                if kind == ConnectorKind::Github {
                    let projects =
                        json!({"nodes":[{"id":"P1","title":"Roadmap"},{"title":"missing"}]});
                    a.transport.on(
                        "POST",
                        "/graphql",
                        HttpResponse::json(
                            200,
                            &json!({
                                "data":{"viewer":{"projectsV2": projects}}
                            }),
                        ),
                    );
                    expected.push(json!({"kind":"github_project","id":"github_project:P1","label":"Roadmap","description":"GitHub Project"}));
                }
                (
                    "GET",
                    route,
                    json!([{(key):"team/app","description":"App"},{(key):"bad name"},{}]),
                    json!(expected),
                )
            }
            ConnectorKind::Linear => (
                "POST",
                "/graphql",
                json!({"data":{"teams":{"nodes":[{"key":"ENG"},{"name":"Design"}]},"projects":{"nodes":[{"id":"p1"}]}}}),
                json!([{"kind":"linear","id":"linear","label":"All Linear teams & projects","description":"Teams: ENG, Design · 1 projects"}]),
            ),
            ConnectorKind::Jira => (
                "GET",
                "/project/search",
                json!({"values":[{"key":"OPS","name":"Operations"},{"key":""},{"key":"bad key"},{"key":"ENG"}]}),
                json!([
                    {"id":"jira_project:OPS","kind":"jira_project","label":"OPS · Operations","description":"Operations"},
                    {"id":"jira_project:ENG","kind":"jira_project","label":"ENG · ENG","description":"ENG"}
                ]),
            ),
        };
        a.transport
            .on(method, route, HttpResponse::json(200, &body));
        assert!(
            a.resources() == expected,
            "resource selection for {}",
            kind.as_str()
        );
    }
}

#[test]
fn linear_discovery_distinguishes_empty_partial_and_unavailable_catalogs() {
    let a = Account::new(ConnectorKind::Linear);
    for (teams, projects, summary) in [
        (json!([]), json!([]), Value::Null),
        (json!([{"key":"OPS"}]), json!([]), json!("Teams: OPS")),
        (json!([]), json!([{}, {}]), json!("2 projects")),
    ] {
        a.transport.on(
            "POST",
            "/graphql",
            HttpResponse::json(
                200,
                &json!({"data":{"teams":{"nodes":teams},"projects":{"nodes":projects}}}),
            ),
        );
        assert!(a.resources()[0]["description"] == summary);
    }
    a.transport
        .on("POST", "/graphql", HttpResponse::json(500, &json!({})));
    assert!(a.resources()[0]["description"].is_null());
    a.transport
        .on("POST", "/graphql", HttpResponse::json(401, &json!({})));
    let failure = a
        .svc
        .call(
            "connector.account.resources",
            "local:test",
            json!({"account_id":"acct"}),
        )
        .err();
    assert!(
        failure.as_ref().and_then(|e| e.stable_code())
            == Some(tamma_connectors::error::codes::AUTH_EXPIRED)
    );
}

#[test]
fn probing_identity_updates_the_auth_state_seen_by_the_next_status_reader() {
    let a = Account::new(ConnectorKind::Github);
    for (status, identity, ok, auth) in [
        (200, json!({"id":7,"login":"other"}), false, "ok"),
        (401, json!({}), false, "expired"),
        (200, json!({"id":42,"login":"ada"}), true, "ok"),
    ] {
        a.transport
            .on("GET", "/user", HttpResponse::json(status, &identity));
        for probe in [true, false] {
            let res = a.svc.call(
                "connector.account.status",
                "local:test",
                json!({"account_id":"acct","probe":probe}),
            );
            assert!(res.is_ok());
            let output = res.ok().unwrap();
            assert!(output["account"]["auth_status"] == auth);
            if probe {
                assert!(output["probe"]["ok"] == ok);
            } else {
                assert!(output["probe"].is_null());
            }
        }
    }
}

#[test]
fn implicit_account_rotation_keeps_the_id_and_disambiguates_other_principals() {
    let a = Account::new(ConnectorKind::Github);
    for (id, login, want_id, generation) in [
        (42, "ada", "acct", 2),
        (43, "peer", "github.peer", 1),
        (44, "peer", "github.peer-2", 1),
    ] {
        a.transport.on(
            "GET",
            "/user",
            HttpResponse::json(200, &json!({"id":id,"login":login})),
        );
        let r = a.svc.call(
            "connector.account.bind",
            "local:test",
            json!({
                "kind": "github", "host": "forge.example.invalid",
                "credential": {"secret": "rotation-test-fixture"}
            }),
        );
        assert!(r.is_ok());
        let r = a
            .svc
            .call(
                "connector.account.status",
                "local:test",
                json!({"account_id":want_id}),
            )
            .ok()
            .unwrap();
        assert!(r["account"]["generation"] == generation);
    }
    for (kind, count) in [("github", 3), ("linear", 0)] {
        let r = a
            .svc
            .call("connector.account.list", "local:test", json!({"kind":kind}))
            .ok()
            .unwrap();
        assert_eq!(r["accounts"].as_array().unwrap().len(), count);
    }
}

#[test]
fn default_configuration_refuses_unconfirmed_writes_and_reports_offline_transport() {
    use tamma_connectors::{
        http::{HttpRequest, HttpTransport, TransportError, UnconfiguredTransport},
        ConfirmAll, Decision, Governance,
    };
    let request = HttpRequest {
        method: "GET".into(),
        url: "https://forge.invalid/user".into(),
        headers: vec![],
        body: None,
    };
    assert!(matches!(
        UnconfiguredTransport.send(&request),
        Err(TransportError::Offline(_))
    ));
    assert_eq!(
        ConfirmAll.decide_for("forge.pr.merge", "account"),
        Decision::Human
    );
}

#[test]
fn an_invalid_binding_rolls_back_the_account_and_every_preceding_scope() {
    let a = Account::new(ConnectorKind::Github);
    for invalid in [
        json!({"purpose":"forge"}),
        json!({"purpose":"forge","project_id":"p","org":"org"}),
        json!({"purpose":"jira","project_id":"p"}),
    ] {
        a.transport.on(
            "GET",
            "/user",
            HttpResponse::json(200, &json!({"id":60,"login":"second"})),
        );
        let result = a.svc.call(
            "connector.account.bind",
            "local:test",
            json!({
                "kind": "github", "account_id": "second", "host": "forge.example.invalid",
                "credential": {"secret": "binding-fixture"},
                "bindings": [{"org":"org","purpose":"forge"}, invalid]
            }),
        );
        assert!(result
            .err()
            .is_some_and(|e| e.code == tamma_core::ErrorCode::InvalidParams));
        let list = a
            .svc
            .call("connector.account.list", "local:test", json!({}))
            .ok()
            .unwrap();
        assert_eq!(list["accounts"].as_array().unwrap().len(), 1);
        assert!(list["bindings"].as_array().unwrap().is_empty());
    }
}

#[test]
fn jira_accepts_unwrapped_project_lists_and_reports_a_missing_account() {
    let a = Account::new(ConnectorKind::Jira);
    a.transport.on(
        "GET",
        "/project/search",
        HttpResponse::json(200, &json!([{"key":"OPS"}])),
    );
    let resources = a.resources();
    assert_eq!(resources.as_array().unwrap().len(), 1);
    assert!(resources[0]["id"] == "jira_project:OPS");
    let missing = a.svc.call(
        "connector.account.resources",
        "local:test",
        json!({"account_id":"missing"}),
    );
    assert!(missing.err().is_some_and(|error| {
        error.stable_code() == Some(tamma_connectors::error::codes::ACCOUNT_NOT_FOUND)
    }));
}

#[test]
fn alternate_quota_headers_set_the_reset_used_by_admission() {
    use tamma_connectors::http::{now_epoch_secs, retry_after_seconds, Budgets};
    let reset = now_epoch_secs() + 3600;
    let budgets = Budgets::new();
    budgets.observe(
        "account",
        &HttpResponse::new(200, vec![])
            .with_header("x-ratelimit-requests-remaining", "0")
            .with_header("x-ratelimit-requests-reset", &(reset * 1000).to_string()),
    );
    assert_eq!(budgets.snapshot("account").reset_epoch, Some(reset));
    assert!(budgets.admit("account").is_err());
    assert!(budgets.admit("separate-account").is_ok());
    assert_eq!(
        retry_after_seconds("Sun, 06 Nov 1994 08:49:37 GMT"),
        Some(0)
    );
    assert_eq!(retry_after_seconds("invalid date"), None);
}

#[test]
fn malformed_events_and_retries_cannot_advance_the_store_head_twice() {
    use tamma_connectors::{store_sink, ConnectorEvent};
    let dir = tempfile::tempdir().unwrap();
    let store = tamma_store::Store::open_at(
        &dir.path().join("events.db"),
        &dir.path().join("blobs"),
        Default::default(),
    )
    .unwrap();
    let sink = store_sink(store.clone());
    let valid = ConnectorEvent {
        key: uuid::Uuid::now_v7(),
        event_type: "CONNECTOR.ACCOUNT.CHANGED".into(),
        tags: vec![],
        payload: json!({"account_id":"acct","generation":1}),
    };
    for invalid in [
        ConnectorEvent {
            event_type: "wrong".into(),
            ..valid.clone()
        },
        ConnectorEvent {
            key: uuid::Uuid::nil(),
            ..valid.clone()
        },
        ConnectorEvent {
            tags: vec![(String::new(), "value".into())],
            ..valid.clone()
        },
    ] {
        assert!(sink(&invalid).is_ok());
        assert_eq!(store.head().unwrap().as_sql(), 0);
    }
    assert!(sink(&valid).is_ok());
    assert!(sink(&valid).is_ok());
    assert_eq!(store.head().unwrap().as_sql(), 1);
}
