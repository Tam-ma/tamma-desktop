//! The Juice connector end to end: the `connector.juice.*` methods over the in-memory fake, and
//! the MCP client over a real TLS socket on loopback. No real Juice, no account, no credits.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair};
use rustls::{ServerConfig, ServerConnection, StreamOwned};
use serde_json::{json, Value};
use tamma_connectors::error::codes;
use tamma_connectors::http::{HttpRequest, HttpsTransport};
use tamma_connectors::juice::{Juice, JuiceFailure, JuiceOp, SignInError, VAULT_ACCOUNT};
use tamma_connectors::testing::juice::{page, FakeJuice};
use tamma_connectors::testing::FakeProviders;
use tamma_connectors::vault::MemoryVault;
use tamma_connectors::{null_sink, ConnectorError, Connectors, ConnectorsConfig};
use tamma_core::ErrorCode;

/// A well-formed key that exists only in the fake.
const KEY: &str = "ms_live_fake_key_for_tests_0001";

struct Fx {
    dir: tempfile::TempDir,
    fake: Arc<FakeProviders>,
    vault: Arc<MemoryVault>,
    svc: Connectors,
}

fn open(
    dir: &tempfile::TempDir,
    fake: &Arc<FakeProviders>,
    vault: Option<Arc<MemoryVault>>,
) -> Connectors {
    let mut cfg = ConnectorsConfig::new(dir.path().join("connectors"));
    cfg.transport = fake.clone();
    cfg.vault = Some(Arc::new(MemoryVault::new()));
    cfg.juice_vault = vault.map(|v| v as _);
    Connectors::open(cfg, null_sink()).unwrap()
}

fn fx() -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(FakeProviders::new());
    fake.juice().add_api_key(KEY);
    let vault = Arc::new(MemoryVault::new());
    let svc = open(&dir, &fake, Some(vault.clone()));
    Fx {
        dir,
        fake,
        vault,
        svc,
    }
}

impl Fx {
    fn call(&self, method: &str, params: Value) -> Result<Value, ConnectorError> {
        self.svc.call(method, "local:test", params)
    }

    fn ok(&self, method: &str) -> Value {
        self.call(method, json!({})).unwrap()
    }

    fn settle(&self) -> Value {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let status = self.ok("connector.juice.status");
            if status["sign_in"] != "waiting" {
                return status;
            }
            assert!(Instant::now() < deadline, "the sign-in never settled");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

/// Plays the browser following the redirect back to the app.
fn visit(redirect: &str) {
    let url = reqwest::Url::parse(redirect).unwrap();
    let mut stream = TcpStream::connect(("127.0.0.1", url.port().unwrap())).unwrap();
    let target = format!("{}?{}", url.path(), url.query().unwrap_or_default());
    write!(stream, "GET {target} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").unwrap();
    let mut reply = String::new();
    let _ = stream.read_to_string(&mut reply);
}

fn reason(error: &ConnectorError) -> &str {
    assert_eq!(error.stable_code(), Some(codes::JUICE_SIGN_IN));
    error.data.as_ref().unwrap()["reason"].as_str().unwrap()
}

#[test]
fn an_api_key_sign_in_is_stored_reported_and_reused_after_a_restart() {
    let f = fx();
    let before = f.ok("connector.juice.status");
    assert_eq!(
        before,
        json!({
            "connected": false, "method": null, "sign_in": "idle", "sign_in_error": null,
            "sign_in_message": null, "store_available": true,
        })
    );

    let status = f
        .call("connector.juice.key.set", json!({"key": KEY}))
        .unwrap();
    assert_eq!(status["connected"], true);
    assert_eq!(status["method"], "api_key");
    assert!(
        !status.to_string().contains(KEY),
        "a status never carries the key"
    );
    // The key went to the Juice slot of the OS store, not to the connector account vault.
    assert_eq!(f.vault.generations(VAULT_ACCOUNT), [1]);

    let account = f.svc.juice().call(JuiceOp::GetAccount, &json!({})).unwrap();
    assert_eq!(account["credits"], 100);

    // A restarted daemon reads the same sign-in back.
    let again = open(&f.dir, &f.fake, Some(f.vault.clone()));
    let status = again
        .call("connector.juice.status", "local:test", json!({}))
        .unwrap();
    assert_eq!(
        (&status["connected"], &status["method"]),
        (&json!(true), &json!("api_key"))
    );
    again.juice().call(JuiceOp::ListModels, &json!({})).unwrap();

    let out = f.ok("connector.juice.sign_out");
    assert_eq!(out["connected"], false);
    assert!(f.vault.generations(VAULT_ACCOUNT).is_empty());
    let error = f
        .svc
        .juice()
        .call(JuiceOp::GetAccount, &json!({}))
        .unwrap_err();
    assert_eq!(error.failure, JuiceFailure::NotSignedIn);
}

#[test]
fn a_browser_sign_in_is_stored_reported_and_reused_after_a_restart() {
    let f = fx();
    let started = f.ok("connector.juice.sign_in.start");
    let url = started["authorize_url"].as_str().unwrap();
    assert!(url.starts_with("https://auth.tryjuice.ai/authorize?"));
    assert_eq!(started["status"]["sign_in"], "waiting");
    visit(&f.fake.juice().approve(url));
    let status = f.settle();
    assert_eq!(
        (&status["connected"], &status["method"], &status["sign_in"]),
        (&json!(true), &json!("oauth"), &json!("idle"))
    );

    let again = open(&f.dir, &f.fake, Some(f.vault.clone()));
    assert_eq!(
        again.juice().call(JuiceOp::GetAccount, &json!({})).unwrap()["credits"],
        100
    );
    // The access token dies; the restarted daemon renews it from the stored refresh token.
    f.fake.juice().expire_access_tokens();
    assert_eq!(
        again.juice().call(JuiceOp::GetAccount, &json!({})).unwrap()["credits"],
        100
    );

    // A sign-in the person cancels says so.
    f.ok("connector.juice.sign_in.start");
    let cancelled = f.ok("connector.juice.sign_in.cancel");
    assert_eq!(cancelled["sign_in"], "failed");
    assert_eq!(cancelled["sign_in_error"], "cancelled");
    assert_eq!(
        cancelled["sign_in_message"],
        SignInError::Cancelled.message()
    );
    // The earlier sign-in is still there.
    assert_eq!(cancelled["connected"], true);
}

#[test]
fn sign_in_failures_are_coded_and_never_repeat_what_was_sent() {
    let f = fx();
    let secretish = "ms_live_never_echo_this_value_42";
    // Malformed parameters: nothing sent is repeated back.
    for params in [
        json!(secretish),
        json!({"key": 7}),
        json!({"key": secretish, "extra": true}),
        json!({"token": secretish}),
        json!([secretish]),
        Value::Null,
    ] {
        let error = f.call("connector.juice.key.set", params).unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidParams);
        assert!(!format!("{error:?}").contains(secretish));
    }
    for method in [
        "connector.juice.status",
        "connector.juice.sign_in.start",
        "connector.juice.sign_in.cancel",
        "connector.juice.sign_out",
    ] {
        for params in [json!("text"), json!({"unexpected": 1})] {
            let error = f.call(method, params).unwrap_err();
            assert_eq!(error.code, ErrorCode::InvalidParams, "{method}");
        }
        // No parameters at all is fine.
        f.call(method, Value::Null).unwrap();
        f.ok("connector.juice.sign_in.cancel");
    }

    let bad = f
        .call("connector.juice.key.set", json!({"key": "nope"}))
        .unwrap_err();
    assert_eq!(
        (bad.code, reason(&bad)),
        (ErrorCode::InvalidParams, "invalid_key")
    );
    let refused = f
        .call("connector.juice.key.set", json!({"key": secretish}))
        .unwrap_err();
    assert_eq!(
        (refused.code, reason(&refused)),
        (ErrorCode::Internal, "key_refused")
    );
    assert!(!format!("{refused:?}").contains(secretish));

    f.fake.juice().set_offline(true);
    let offline = f
        .call("connector.juice.key.set", json!({"key": KEY}))
        .unwrap_err();
    assert_eq!(reason(&offline), "unreachable");
    let offline = f
        .call("connector.juice.sign_in.start", json!({}))
        .unwrap_err();
    assert_eq!(reason(&offline), "unreachable");
    f.fake.juice().set_offline(false);

    // Without the OS store there is nowhere to keep a sign-in, and no file is used instead.
    let dir = tempfile::tempdir().unwrap();
    let bare = open(&dir, &f.fake, None);
    for (method, params) in [
        ("connector.juice.key.set", json!({"key": KEY})),
        ("connector.juice.sign_in.start", json!({})),
        ("connector.juice.sign_out", json!({})),
    ] {
        let error = bare.call(method, "local:test", params).unwrap_err();
        assert_eq!(reason(&error), "store", "{method}");
    }
    let status = bare
        .call("connector.juice.status", "local:test", json!({}))
        .unwrap();
    assert_eq!(status["store_available"], false);
    let files: Vec<_> = walk(dir.path());
    for file in files {
        let text = std::fs::read(&file).unwrap();
        assert!(
            !String::from_utf8_lossy(&text).contains(KEY),
            "{} holds the key",
            file.display()
        );
    }
}

fn walk(root: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(root).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            out.extend(walk(&path));
        } else {
            out.push(path);
        }
    }
    out
}

#[test]
fn nothing_on_disk_holds_the_credential() {
    let f = fx();
    f.call("connector.juice.key.set", json!({"key": KEY}))
        .unwrap();
    f.svc.juice().call(JuiceOp::GetAccount, &json!({})).unwrap();
    for file in walk(f.dir.path()) {
        let bytes = std::fs::read(&file).unwrap();
        assert!(
            !String::from_utf8_lossy(&bytes).contains(KEY),
            "{} holds the key",
            file.display()
        );
    }
}

/// Serves the fake Juice over TLS on a loopback socket, one request per connection.
struct TlsJuice {
    fake: Arc<FakeJuice>,
    transport: Arc<HttpsTransport>,
    stop: Arc<AtomicBool>,
    addr: std::net::SocketAddr,
    server: Option<std::thread::JoinHandle<()>>,
}

const HOST: &str = "api.tryjuice.ai";

fn serve_one(fake: &FakeJuice, tls: &mut StreamOwned<ServerConnection, TcpStream>) -> Option<()> {
    let mut reader = BufReader::new(&mut *tls);
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let mut parts = line.split_whitespace();
    let (method, target) = (parts.next()?.to_owned(), parts.next()?.to_owned());
    let mut headers = Vec::new();
    loop {
        let mut header = String::new();
        reader.read_line(&mut header).ok()?;
        let header = header.trim_end();
        if header.is_empty() {
            break;
        }
        let (name, value) = header.split_once(": ")?;
        headers.push((name.to_owned(), value.to_owned()));
    }
    let length = headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, value)| value.parse::<usize>().ok());
    let body = match length {
        Some(length) => {
            let mut body = vec![0; length];
            reader.read_exact(&mut body).ok()?;
            Some(body)
        }
        None => None,
    };
    let host = headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("host"))
        .map(|(_, value)| value.clone())?;
    let reply = fake.handle(&HttpRequest {
        method,
        url: format!("https://{host}{target}"),
        headers,
        body,
    });
    let mut head = format!(
        "HTTP/1.1 {} Fake\r\nConnection: close\r\nContent-Length: {}\r\n",
        reply.status,
        reply.body.len()
    );
    for (name, value) in &reply.headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");
    tls.write_all(head.as_bytes()).ok()?;
    tls.write_all(&reply.body).ok()?;
    tls.flush().ok()
}

impl TlsJuice {
    fn start() -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let mut ca = CertificateParams::default();
        ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let ca_key = KeyPair::generate().unwrap();
        let root = ca.self_signed(&ca_key).unwrap();
        let leaf = CertificateParams::new(vec![HOST.to_owned()]).unwrap();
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
        let transport = Arc::new(HttpsTransport::loopback_fixture(HOST, addr, root.der()).unwrap());
        let fake = Arc::new(FakeJuice::new());
        fake.add_api_key(KEY);
        let stop = Arc::new(AtomicBool::new(false));
        let (served, stopping) = (fake.clone(), stop.clone());
        let server = std::thread::spawn(move || {
            for socket in listener.incoming() {
                if stopping.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(socket) = socket else { continue };
                socket
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let Ok(connection) = ServerConnection::new(config.clone()) else {
                    continue;
                };
                let mut tls = StreamOwned::new(connection, socket);
                let _ = serve_one(&served, &mut tls);
            }
        });
        TlsJuice {
            fake,
            transport,
            stop,
            addr,
            server: Some(server),
        }
    }
}

impl Drop for TlsJuice {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(self.addr);
        if let Some(server) = self.server.take() {
            let _ = server.join();
        }
    }
}

#[test]
fn the_mcp_client_speaks_to_a_real_tls_server_on_loopback() {
    let server = TlsJuice::start();
    let vault = Arc::new(MemoryVault::new());
    let juice = Juice::new(server.transport.clone(), Some(vault.clone()));
    assert!(juice.set_api_key(KEY).unwrap().connected);

    for event_stream in [false, true] {
        server
            .fake
            .set_event_stream(event_stream)
            .set_sessions(event_stream);
        // A fresh client per reply style, reading the stored sign-in.
        let juice = Juice::new(server.transport.clone(), Some(vault.clone()));
        let prompt = format!("A landing page ({event_stream})");
        let made = juice
            .call(JuiceOp::CreateGeneration, &json!({"prompt": prompt}))
            .unwrap();
        let id = made["id"].as_str().unwrap().to_owned();
        let done = juice
            .call(JuiceOp::WaitForGeneration, &json!({"id": id}))
            .unwrap();
        assert_eq!(done["status"], "completed");
        let html = juice
            .call(JuiceOp::GetGenerationHtml, &json!({"id": id}))
            .unwrap();
        assert_eq!(html["text"], page(&prompt));
    }

    // Typed failures survive the wire.
    server.fake.set_event_stream(false).set_sessions(false);
    let juice = Juice::new(server.transport.clone(), Some(vault.clone()));
    server.fake.set_credits(0);
    let broke = juice
        .call(JuiceOp::CreateGeneration, &json!({"prompt": "One more"}))
        .unwrap_err();
    assert_eq!(broke.failure, JuiceFailure::OutOfCredits);
    assert_eq!(
        broke.detail["billing_url"],
        "https://tryjuice.ai/platform/dashboard/billing"
    );
    server.fake.set_access_disabled(true);
    let off = juice.call(JuiceOp::GetAccount, &json!({})).unwrap_err();
    assert_eq!(off.failure, JuiceFailure::AccessDisabled);
    server.fake.set_access_disabled(false);
    let unknown = Juice::new(server.transport.clone(), Some(Arc::new(MemoryVault::new())));
    assert_eq!(
        unknown.set_api_key("ms_live_some_other_key_0002"),
        Err(SignInError::KeyRefused)
    );

    // The key crossed the socket only as a bearer header.
    for request in server.fake.requests() {
        let body =
            String::from_utf8_lossy(request.body.as_deref().unwrap_or_default()).into_owned();
        assert!(!body.contains(KEY));
        assert!(!request.url.contains(KEY));
    }
}
