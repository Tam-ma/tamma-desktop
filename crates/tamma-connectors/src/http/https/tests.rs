//! Replay sanitized provider responses over TLS, using the original DNS names/SNI.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::*;
use crate::http::Budgets;
use crate::{null_sink, Connectors, ConnectorsConfig};
use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair};
use rustls::{ServerConfig, ServerConnection, StreamOwned};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::thread::{self, JoinHandle};

struct Exchange {
    request: String,
    host: String,
    auth: String,
    body: Value,
    expected: Option<(&'static str, Value)>,
    status: u16,
    missing_bytes: usize,
    headers: String,
}

impl Exchange {
    fn new(request: &str, host: &str, auth: &str, body: Value) -> Self {
        Self {
            request: request.into(),
            host: host.into(),
            auth: auth.into(),
            body,
            expected: None,
            status: 200,
            missing_bytes: 0,
            headers: String::new(),
        }
    }
}

fn replay(exchanges: Vec<Exchange>) -> (HttpsTransport, JoinHandle<()>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let mut ca = CertificateParams::default();
    ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let ca_key = KeyPair::generate().unwrap();
    let root = ca.self_signed(&ca_key).unwrap();
    let hosts: Vec<_> = exchanges.iter().map(|r| r.host.clone()).collect();
    let leaf = CertificateParams::new(hosts.clone()).unwrap();
    let key = KeyPair::generate().unwrap();
    let cert = leaf.signed_by(&key, &Issuer::new(ca, ca_key)).unwrap();
    let config = Arc::new(
        ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(
                vec![cert.der().clone()],
                rustls::pki_types::PrivatePkcs8KeyDer::from(key.serialize_der()).into(),
            )
            .unwrap(),
    );
    let single_host = hosts
        .first()
        .filter(|first| hosts.iter().all(|host| host == *first));
    let transport = if let Some(host) = single_host {
        HttpsTransport::loopback_fixture(host, listener.local_addr().unwrap(), root.der()).unwrap()
    } else {
        let mut client = builder()
            .no_proxy()
            .add_root_certificate(reqwest::Certificate::from_der(root.der()).unwrap());
        for host in hosts {
            client = client.resolve(&host, listener.local_addr().unwrap());
        }
        HttpsTransport {
            client: OnceLock::from(Ok(client.build().unwrap())),
        }
    };
    let server = thread::spawn(move || {
        for ex in exchanges {
            let (socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut tls = StreamOwned::new(ServerConnection::new(config.clone()).unwrap(), socket);
            let mut reader = BufReader::new(&mut tls);
            let mut lines = (&mut reader).lines().map(|line| line.unwrap());
            assert_eq!(lines.next().unwrap(), format!("{} HTTP/1.1", ex.request));
            let headers: std::collections::HashMap<_, _> = lines
                .take_while(|l| !l.is_empty())
                .map(|line| {
                    let (k, v) = line.split_once(": ").unwrap();
                    (k.to_ascii_lowercase(), v.to_owned())
                })
                .collect();
            assert_eq!(headers["host"], ex.host);
            assert_eq!(headers["authorization"], ex.auth);
            assert_eq!(
                headers["user-agent"],
                concat!("Tamma Desktop/", env!("CARGO_PKG_VERSION"))
            );
            if let Some(len) = headers.get("content-length") {
                let mut body = vec![0; len.parse().unwrap()];
                reader.read_exact(&mut body).unwrap();
                let body = serde_json::from_slice::<Value>(&body).unwrap();
                let (pointer, expected) =
                    ex.expected.unwrap_or(("/operationName", json!("Viewer")));
                assert_eq!(body.pointer(pointer), Some(&expected));
            }
            let body = ex.body.to_string();
            write!(
                tls,
                "HTTP/1.1 {} Replay\r\nConnection: close\r\nContent-Length: {}\r\n{}\r\n{}",
                ex.status,
                body.len() + ex.missing_bytes,
                ex.headers,
                body
            )
            .unwrap();
            tls.flush().unwrap();
        }
    });
    (transport, server)
}

#[test]
fn bind_and_sync_all_adapters_over_tls() {
    let user = json!({"id":1,"login":"reader","username":"reader"});
    let mut script = vec![];
    let accounts = [
        (
            "github",
            "github.com",
            "api.github.com",
            "GET /user",
            "Bearer fake-tls-token-0001",
            user.clone(),
        ),
        (
            "github",
            "enterprise.test",
            "enterprise.test",
            "GET /api/v3/user",
            "Bearer fake-tls-token-0001",
            user.clone(),
        ),
        (
            "gitlab",
            "gitlab.test",
            "gitlab.test",
            "GET /api/v4/user",
            "Bearer fake-tls-token-0001",
            user.clone(),
        ),
        (
            "gitea",
            "gitea.test",
            "gitea.test",
            "GET /api/v1/user",
            "token fake-tls-token-0001",
            user,
        ),
        (
            "linear",
            "linear.app",
            "api.linear.app",
            "POST /graphql",
            "fake-tls-token-0001",
            json!({"data":{"viewer":{"id":"v","name":"Reader"},"organization":{"id":"o"}}}),
        ),
        (
            "jira",
            "jira.test",
            "jira.test",
            "GET /rest/api/3/myself",
            "Basic dTpmYWtlLXRscy10b2tlbi0wMDAx",
            json!({"accountId":"u","displayName":"Reader"}),
        ),
    ];
    for (_, _, host, path, auth, body) in &accounts {
        script.push(Exchange::new(path, host, auth, body.clone()));
    }
    let first = "GET /repos/org/repo/pulls?state=all&per_page=100&page=1";
    let mut busy = Exchange::new(
        first,
        "api.github.com",
        "Bearer fake-tls-token-0001",
        Value::Null,
    );
    busy.status = 503;
    script.push(busy);
    let page: Vec<_> = (1..=100)
        .map(|i| json!({"number":i,"title":"Issue","state":"open"}))
        .collect();
    script.push(Exchange::new(
        first,
        "api.github.com",
        "Bearer fake-tls-token-0001",
        json!(page),
    ));
    let mut last = Exchange::new(
        &first.replace("&page=1", "&page=2"),
        "api.github.com",
        "Bearer fake-tls-token-0001",
        json!([]),
    );
    last.headers = "X-RateLimit-Remaining: 19\r\nX-RateLimit-Limit: 20\r\n".into();
    script.push(last);
    let mut expired = Exchange::new(
        first,
        "api.github.com",
        "Bearer fake-tls-token-0001",
        Value::Null,
    );
    expired.status = 401;
    script.push(expired);
    for (path, host, auth) in [
        (
            "GET /api/v3/repos/org/repo/pulls?state=all&per_page=100&page=1",
            "enterprise.test",
            "Bearer fake-tls-token-0001",
        ),
        (
            "GET /api/v4/projects/org%2Frepo/merge_requests?state=all&per_page=100",
            "gitlab.test",
            "Bearer fake-tls-token-0001",
        ),
        (
            "GET /api/v1/repos/org/repo/pulls?state=all&limit=50",
            "gitea.test",
            "token fake-tls-token-0001",
        ),
    ] {
        script.push(Exchange::new(path, host, auth, json!([])));
    }
    for (after, next) in [(Value::Null, Some("cursor")), (json!("cursor"), None)] {
        let mut teams = Exchange::new(
            "POST /graphql",
            "api.linear.app",
            "fake-tls-token-0001",
            json!({"data":{"teams":{"nodes":[],"pageInfo":{"hasNextPage":next.is_some(),"endCursor":next}}}}),
        );
        teams.expected = Some(("/variables/after", after));
        script.push(teams);
    }
    script.push(Exchange::new(
        "GET /rest/api/3/field",
        "jira.test",
        "Basic dTpmYWtlLXRscy10b2tlbi0wMDAx",
        json!([]),
    ));
    for (after, next) in [(Value::Null, Some("page2")), (json!("page2"), None)] {
        let mut issues = Exchange::new(
            "POST /rest/api/3/search/jql",
            "jira.test",
            "Basic dTpmYWtlLXRscy10b2tlbi0wMDAx",
            json!({"issues":[],"nextPageToken":next}),
        );
        issues.expected = Some(("/nextPageToken", after));
        script.push(issues);
    }
    let (transport, server) = replay(script);
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = ConnectorsConfig::new(dir.path().into());
    cfg.transport = Arc::new(transport);
    let svc = Connectors::open(cfg, null_sink()).unwrap();
    for (kind, host, _, _, _, _) in accounts {
        svc.call("connector.account.bind","test",json!({"account_id":host,"kind":kind,"host":host,"credential":{"secret":"fake-tls-token-0001","username":"u"}})).unwrap();
        if matches!(kind, "github" | "gitlab" | "gitea") {
            svc.call(
                "connector.project_repo.confirm",
                "test",
                json!({"project_id": host, "host": host, "repo": "org/repo"}),
            )
            .unwrap();
        }
    }
    let params =
        json!({"account_id":"github.com","project_id":"github.com","resource":"repo:org/repo"});
    assert_eq!(
        svc.call("connector.sync.run", "test", params.clone())
            .unwrap()["pull_requests"],
        100
    );
    let status = svc
        .call(
            "connector.account.status",
            "test",
            json!({"account_id":"github.com"}),
        )
        .unwrap();
    assert_eq!(status["budget"]["remaining"], 19);
    assert_eq!(
        svc.call("connector.sync.run", "test", params)
            .unwrap_err()
            .stable_code(),
        Some(crate::error::codes::AUTH_EXPIRED)
    );
    for account in ["enterprise.test", "gitlab.test", "gitea.test"] {
        let report = svc
            .call(
                "connector.sync.run",
                "test",
                json!({"account_id":account,"project_id":account,"resource":"repo:org/repo"}),
            )
            .unwrap();
        assert_eq!(report["pull_requests"], 0);
    }
    let linear = svc
        .call(
            "connector.sync.run",
            "test",
            json!({"account_id":"linear.app","resource":"linear","streams":["teams"]}),
        )
        .unwrap();
    assert_eq!(linear["streams"]["teams"]["pages"], 2);
    assert_eq!(linear["partial"], false);
    let jira = svc
        .call(
            "connector.sync.run",
            "test",
            json!({"account_id":"jira.test","resource":"jira_project:APP"}),
        )
        .unwrap();
    assert_eq!(jira["pages"], 2);
    server.join().unwrap();
}

#[test]
fn redirect_and_cooldown_stop_at_the_origin() {
    let mut redirect = Exchange::new(
        "GET /user",
        "api.test",
        "Bearer fake-tls-token-0001",
        Value::Null,
    );
    redirect.status = 307;
    redirect.headers = "Location: https://elsewhere.invalid/user\r\n".into();
    let mut limited = Exchange::new(
        "GET /user",
        "api.test",
        "Bearer fake-tls-token-0001",
        Value::Null,
    );
    limited.status = 429;
    limited.headers = "Retry-After: 60\r\n".into();
    let (transport, server) = replay(vec![redirect, limited]);
    let req = HttpRequest {
        method: "GET".into(),
        url: "https://api.test/user".into(),
        headers: vec![("authorization".into(), "Bearer fake-tls-token-0001".into())],
        body: None,
    };
    assert_eq!(transport.send(&req).unwrap().status, 307);
    let resp = transport
        .send_with_timeout(&req, Duration::from_secs(5))
        .unwrap();
    let budgets = Budgets::new();
    budgets.observe("account", &resp);
    assert!(budgets.admit("account").is_err());
    server.join().unwrap();
}

/// Probe an existing binding with its configured vault credential. No token in the environment.
#[test]
#[ignore = "requires an existing local connector account and explicit opt-in"]
fn live_account_identity() {
    if std::env::var_os("CI").is_some() {
        return;
    }
    let root =
        std::env::var_os("TAMMA_SMOKE_CONNECTORS_DIR").expect("set TAMMA_SMOKE_CONNECTORS_DIR");
    let account = std::env::var("TAMMA_SMOKE_ACCOUNT_ID").expect("set TAMMA_SMOKE_ACCOUNT_ID");
    let mut cfg = ConnectorsConfig::new(root.into());
    assert!(
        cfg.root.join("connectors.sqlite").is_file(),
        "existing connector state required"
    );
    cfg.transport = Arc::new(HttpsTransport::default());
    let svc = Connectors::open(cfg, null_sink()).unwrap();
    let result = svc
        .call(
            "connector.account.status",
            "smoke",
            json!({"account_id":account,"probe":true}),
        )
        .unwrap();
    assert_eq!(result["probe"]["ok"], true);
}

#[test]
fn mutations_are_sent_once_and_oversize_reads_fail() {
    let mut unavailable = Exchange::new("POST /issues", "api.test", "test", Value::Null);
    unavailable.status = 503;
    let large = Exchange::new(
        "GET /large",
        "api.test",
        "test",
        Value::String("a".repeat(MAX_RESPONSE_BYTES)),
    );
    let (transport, server) = replay(vec![unavailable, large]);
    let mut req = HttpRequest {
        method: "POST".into(),
        url: "https://api.test/issues".into(),
        headers: vec![("authorization".into(), "test".into())],
        body: None,
    };
    assert_eq!(transport.send(&req).unwrap().status, 503);
    req.method = "GET".into();
    req.url = "https://api.test/large".into();
    assert_eq!(
        transport.send(&req).unwrap_err(),
        TransportError::ResponseTooLarge
    );
    req.url = "http://api.test/large".into();
    assert!(matches!(
        transport.send(&req),
        Err(TransportError::Offline(_))
    ));
    server.join().unwrap();
}

#[test]
fn malformed_url_method_and_header_return_an_offline_error_before_sending() {
    let transport = HttpsTransport::default();
    for (method, url, headers) in [
        ("GET", "relative", vec![]),
        ("two words", "https://127.0.0.1:0", vec![]),
        (
            "GET",
            "https://127.0.0.1:0",
            vec![("not a header".into(), "fixture".into())],
        ),
    ] {
        let req = HttpRequest {
            method: method.into(),
            url: url.into(),
            headers,
            body: None,
        };
        assert!(matches!(
            transport.send(&req),
            Err(TransportError::Offline(_))
        ));
    }
}

#[path = "../../../tests/unit/https_responses.rs"]
mod response_tests;
