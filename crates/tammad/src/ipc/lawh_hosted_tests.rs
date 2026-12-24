//! Hosted Lawh transport against a loopback mock of the hosted API: seat headers on every
//! request, the offline queue across a restart, scanner blocking, a web answer that queues a
//! gate resume exactly once, the in-app view / browser hand-off, and the signed-out path.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::*;

const REMOTE: &str = "w-0123456789abcdef0123456789abcdef01234567";
const ACCOUNT: &str = "u-me";
const WHO: &str = "local-uid:test";
const CONTENT: &str = "http://localhost:9";
const HUGE: &str = "__huge__";

#[derive(Default)]
struct Mock {
    offline: bool,
    versions: BTreeMap<String, i64>,
    answer_seq: BTreeMap<String, i64>,
    receipts: BTreeMap<String, Value>,
    events: Vec<Value>,
    /// (method, path, body) of every authenticated request.
    log: Vec<(String, String, Value)>,
    unauthenticated: usize,
    /// 503 for every POST only (the feed still answers).
    fail_posts: bool,
    /// `/api/me` answers with a body larger than the transport reads.
    huge: bool,
    /// `content-url` reports the app origin as the content origin.
    content_on_app_origin: bool,
    /// Hosted erasures served.
    erased: usize,
    /// The account has no hosted workspace: `/api/me?provision=0` answers 404.
    unprovisioned: bool,
    /// Holds every `/api/me` answer this long (a pass caught in flight).
    me_delay_ms: u64,
}

impl Mock {
    fn emit(&mut self, kind: &str, project: &str, page: &str, mut data: Value) -> i64 {
        let seq = i64::try_from(self.events.len()).unwrap() + 1;
        data["seq"] = json!(seq);
        data["kind"] = json!(kind);
        data["project"] = json!(project);
        data["page"] = json!(page);
        self.events.push(data);
        seq
    }

    fn web_answer(&mut self, project: &str, page: &str, key: &str, option: &str) {
        let k = format!("{project}/{page}/{key}");
        let cur = self.answer_seq.get(&k).copied().unwrap_or(0);
        self.answer_seq.insert(k, cur + 1);
        self.emit("answer", project, page, json!({"decisionKey": key, "optionId": option, "answerSeq": cur + 1, "account": ACCOUNT, "notes": "", "surface": "web"}));
    }

    fn handle(
        &mut self,
        origin: &str,
        method: &str,
        target: &str,
        headers: &BTreeMap<String, String>,
        body: &Value,
    ) -> (u16, Value) {
        if self.offline || (self.fail_posts && method == "POST") {
            return (503, json!({"error": "UNAVAILABLE"}));
        }
        let authed = headers
            .get("authorization")
            .is_some_and(|a| a.starts_with("Bearer "))
            && headers.contains_key("dpop")
            && headers.contains_key("x-tamma-device-key");
        if !authed {
            self.unauthenticated += 1;
            return (401, json!({"error": "UNAUTHENTICATED"}));
        }
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        self.log
            .push((method.to_owned(), path.to_owned(), body.clone()));
        if path == "/api/me" && self.huge {
            // `serve` answers this with an over-cap content length and no body.
            return (200, json!(HUGE));
        }
        if path == "/api/me" && self.unprovisioned && query == "provision=0" {
            return (404, json!({"error": "NOT_FOUND"}));
        }
        if path == "/api/me" {
            return (
                200,
                json!({"tenantId": REMOTE, "account": ACCOUNT, "role": "owner", "appOrigin": origin, "contentOrigin": CONTENT}),
            );
        }
        if method == "DELETE"
            && (path == format!("/api/t/{REMOTE}") || path == format!("/api/t/{REMOTE}/account"))
        {
            self.erased += 1;
            self.events.clear();
            self.versions.clear();
            return (
                200,
                json!({"erased": true, "counts": {"pages": 1, "answers": 0, "comments": 0}, "blobsDeleted": 1, "blobsPending": 0}),
            );
        }
        if path == format!("/api/t/{REMOTE}/export") {
            return (
                200,
                json!({"format": "tamma-lawh-export/v1", "tenantId": REMOTE, "retentionDays": 365, "members": [{"account": ACCOUNT, "role": "owner"}],
                       "pages": self.versions.keys().map(|k| json!({"page": k, "versions": []})).collect::<Vec<_>>(), "events": self.events, "audit": []}),
            );
        }
        let base = format!("/api/t/{REMOTE}/");
        let Some(rest) = path.strip_prefix(&base) else {
            return (404, json!({"error": "NOT_FOUND"}));
        };
        if rest == "events" {
            let after: i64 = query
                .split('&')
                .find_map(|kv| kv.strip_prefix("after="))
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
            let events: Vec<Value> = self
                .events
                .iter()
                .filter(|e| e["seq"].as_i64().unwrap() > after)
                .cloned()
                .collect();
            let head = i64::try_from(self.events.len()).unwrap();
            let next = events.last().map_or(after, |e| e["seq"].as_i64().unwrap());
            return (
                200,
                json!({"events": events, "next": next, "more": false, "head": head}),
            );
        }
        if rest == "handoff" {
            return (
                200,
                json!({"url": format!("{origin}/auth/handoff?code={REMOTE}.abc"), "expiresAt": 1, "next": body["next"]}),
            );
        }
        let parts: Vec<&str> = rest.split('/').collect();
        let (project, page, action) = (
            parts[1].to_owned(),
            parts[3].to_owned(),
            parts.get(4).copied().unwrap_or(""),
        );
        let idem = body["idempotencyKey"]
            .as_str()
            .or(body["clientId"].as_str())
            .unwrap_or_default()
            .to_owned();
        if let Some(prev) = self.receipts.get(&idem) {
            let mut v = prev.clone();
            v["replayed"] = json!(true);
            return (200, v);
        }
        let out = match action {
            "versions" => {
                let v = self
                    .versions
                    .entry(format!("{project}/{page}"))
                    .or_insert(0);
                *v += 1;
                let version = *v;
                let seq = self.emit("version", &project, &page, json!({"version": version}));
                json!({"version": version, "seq": seq})
            }
            "answers" => {
                let k = format!("{project}/{page}/{}", body["decisionKey"].as_str().unwrap());
                let cur = self.answer_seq.get(&k).copied().unwrap_or(0);
                if body["expectedSeq"].as_i64() != Some(cur) {
                    return (409, json!({"error": "CONFLICT", "answerSeq": cur}));
                }
                self.answer_seq.insert(k, cur + 1);
                let seq = self.emit("answer", &project, &page, json!({"decisionKey": body["decisionKey"], "optionId": body["optionId"], "answerSeq": cur + 1, "account": ACCOUNT, "idempotencyKey": idem}));
                json!({"answerSeq": cur + 1, "seq": seq})
            }
            "comments" => {
                let seq = self.emit(
                    "comment",
                    &project,
                    &page,
                    json!({"account": ACCOUNT, "body": body["body"], "clientId": idem}),
                );
                json!({"commentId": format!("cm{seq}"), "seq": seq})
            }
            "content-url" if self.content_on_app_origin => {
                return (
                    200,
                    json!({"url": format!("{origin}/s/abc"), "expiresAt": 2, "contentOrigin": origin, "webUrl": format!("{origin}/t/{REMOTE}/p/{project}/pages/{page}"), "version": 1}),
                );
            }
            "content-url" => {
                return (
                    200,
                    json!({"url": format!("{CONTENT}/s/abc"), "expiresAt": 2, "contentOrigin": CONTENT, "webUrl": format!("{origin}/t/{REMOTE}/p/{project}/pages/{page}"), "version": 1}),
                );
            }
            _ => return (404, json!({"error": "NOT_FOUND"})),
        };
        if !idem.is_empty() {
            self.receipts.insert(idem, out.clone());
        }
        (200, out)
    }
}

/// A one-request-per-connection HTTP/1.1 server on loopback.
async fn serve(mock: Arc<Mutex<Mock>>) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    let o = origin.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            let mock = mock.clone();
            let origin = o.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 8192];
                let head_end = loop {
                    let n = sock.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break i + 4;
                    }
                };
                let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
                let mut lines = head.split("\r\n");
                let request_line = lines.next().unwrap_or_default().to_owned();
                let mut headers = BTreeMap::new();
                for l in lines {
                    if let Some((k, v)) = l.split_once(':') {
                        headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
                    }
                }
                let len: usize = headers
                    .get("content-length")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0);
                while buf.len() < head_end + len {
                    let n = sock.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                }
                let body: Value = serde_json::from_slice(&buf[head_end..]).unwrap_or(Value::Null);
                let mut parts = request_line.split(' ');
                let (method, target) = (
                    parts.next().unwrap_or_default().to_owned(),
                    parts.next().unwrap_or_default().to_owned(),
                );
                let (status, out, delay) = {
                    let mut m = mock.lock().unwrap();
                    let (status, out) = m.handle(&origin, &method, &target, &headers, &body);
                    let delay = if target.starts_with("/api/me") {
                        m.me_delay_ms
                    } else {
                        0
                    };
                    (status, out, delay)
                };
                if delay > 0 {
                    tokio::time::sleep(Duration::from_millis(delay)).await;
                }
                if out == json!(HUGE) {
                    let head = format!("HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n", MAX_RESPONSE_BYTES + 1);
                    let _ = sock.write_all(head.as_bytes()).await;
                    let _ = sock.shutdown().await;
                    return;
                }
                let text = out.to_string();
                let resp = format!("HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{text}", text.len());
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.shutdown().await;
            });
        }
    });
    origin
}

/// Signed in or not, and which account (`None`: the test account).
struct TestAuth(AtomicBool, Mutex<Option<String>>);

/// The consent key of the test account.
fn test_key() -> String {
    account_key_for("test-subject")
}

impl HostedAuth for TestAuth {
    fn signed_in(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }

    fn account_key(&self) -> Option<String> {
        self.signed_in()
            .then(|| self.1.lock().unwrap().clone().unwrap_or_else(test_key))
    }

    fn headers<'a>(
        &'a self,
        _method: &'a str,
        _path: &'a str,
    ) -> futures_util::future::BoxFuture<'a, Option<Vec<(&'static str, String)>>> {
        Box::pin(async move {
            self.signed_in().then(|| {
                vec![
                    ("authorization", "Bearer test-seat".to_owned()),
                    ("dpop", "test-proof".to_owned()),
                    ("x-tamma-device-key", "test-device".to_owned()),
                ]
            })
        })
    }
}

struct Fx {
    dir: tempfile::TempDir,
    mock: Arc<Mutex<Mock>>,
    origin: String,
    auth: Arc<TestAuth>,
    /// Lawh events (`WORKSPACE.HOSTED.*` audit records among them).
    events: Arc<Mutex<Vec<tamma_lawh::LawhEvent>>>,
}

impl Fx {
    async fn new() -> Fx {
        let mock = Arc::new(Mutex::new(Mock::default()));
        let origin = serve(mock.clone()).await;
        Fx {
            dir: tempfile::tempdir().unwrap(),
            mock,
            origin,
            auth: Arc::new(TestAuth(AtomicBool::new(true), Mutex::new(None))),
            events: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// Opens with hosted Lawh turned on for the test account (what every sync test assumes).
    fn open(&self) -> (Arc<Lawh>, Arc<HostedSync>) {
        let (lawh, sync) = self.open_off();
        lawh.set_hosted_consent(WHO, &test_key(), true).unwrap();
        (lawh, sync)
    }

    fn event_types(&self) -> Vec<String> {
        self.events
            .lock()
            .unwrap()
            .iter()
            .map(|e| e.event_type.clone())
            .collect()
    }

    /// Opens Lawh and a transport over the same directory (a fresh process after a restart),
    /// without touching the account's hosted Lawh choice.
    fn open_off(&self) -> (Arc<Lawh>, Arc<HostedSync>) {
        let events = self.events.clone();
        let sink: tamma_lawh::EventSink = Arc::new(move |e: &tamma_lawh::LawhEvent| {
            events.lock().unwrap().push(e.clone());
            Ok(())
        });
        let lawh = Arc::new(
            Lawh::open(
                tamma_lawh::LawhConfig::new(self.dir.path().join("lawh")),
                sink,
            )
            .unwrap(),
        );
        let sync =
            HostedSync::new(self.origin.clone(), lawh.clone(), self.auth.clone(), None).unwrap();
        sync.note_principal(WHO);
        (lawh, sync)
    }

    fn posts(&self, suffix: &str) -> Vec<Value> {
        self.mock
            .lock()
            .unwrap()
            .log
            .iter()
            .filter(|(m, p, _)| m == "POST" && p.ends_with(suffix))
            .map(|(_, _, b)| b.clone())
            .collect()
    }
}

fn call(lawh: &Lawh, method: &str, params: Value) -> Value {
    match lawh.call(method, WHO, params) {
        Ok(v) => v,
        Err(e) => panic!("{method} failed with {}", e.code),
    }
}

fn publish(lawh: &Lawh) {
    call(
        lawh,
        "lawh.publish",
        json!({"page": "plan", "title": "Plan", "files": [{"path": "index.html", "content": "<h1 id='top'>Plan</h1>"}], "decisions": [{"key": "go", "question": "Go?", "options": [{"id": "yes", "label": "Yes"}, {"id": "no", "label": "No"}]}]}),
    );
}

#[test]
fn plain_http_to_loopback_needs_the_development_allowance() {
    assert_eq!(validate_origin_with("http://127.0.0.1:8787", false), None);
    assert_eq!(validate_origin_with("http://localhost:8787", false), None);
    assert_eq!(
        validate_origin_with("https://lawh.example.com", false).as_deref(),
        Some("https://lawh.example.com")
    );
    assert_eq!(
        validate_origin_with("http://127.0.0.1:8787", true).as_deref(),
        Some("http://127.0.0.1:8787")
    );
    // Release builds without the explicit flag never allow it.
    if !cfg!(debug_assertions) && std::env::var("TAMMA_LAWH_DEV_LOOPBACK").is_err() {
        assert!(!loopback_http_allowed());
    }
}

#[test]
fn origins_are_https_or_loopback_only() {
    assert_eq!(
        validate_origin("https://lawh.example.com").as_deref(),
        Some("https://lawh.example.com")
    );
    assert_eq!(
        validate_origin("http://127.0.0.1:8787").as_deref(),
        Some("http://127.0.0.1:8787")
    );
    for bad in [
        "http://lawh.example.com",
        "https://lawh.example.com/x",
        "https://u:p@lawh.example.com",
        "ftp://x",
        "nonsense",
    ] {
        assert_eq!(validate_origin(bad), None, "{bad}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn publishes_answers_and_comments_with_the_seat_and_survives_offline_and_restart() {
    let fx = Fx::new().await;
    let (lawh, sync) = fx.open();
    publish(&lawh);
    fx.mock.lock().unwrap().offline = true;
    assert_eq!(sync.run_once().await, Err("LAWH.HOSTED.OFFLINE".into()));

    // Linked on a first good pass; afterwards changes made offline queue up.
    fx.mock.lock().unwrap().offline = false;
    sync.run_once().await.unwrap();
    assert_eq!(fx.posts("/versions").len(), 1);
    fx.mock.lock().unwrap().offline = true;
    let d = call(&lawh, "lawh.decisions", json!({"page": "plan"}))["decisions"][0].clone();
    call(
        &lawh,
        "lawh.decision_answer",
        json!({"decision_id": d["decisionId"], "revision": 1, "option_id": "yes", "expected_seq": 0}),
    );
    call(
        &lawh,
        "lawh.comment_post",
        json!({"page": "plan", "body": "Agreed", "client_id": "c1"}),
    );
    assert!(sync.run_once().await.is_err());
    let status = sync.status(WHO).await;
    assert_eq!(status["pending"], 2);
    assert_eq!(status["online"], false);
    assert_eq!(status["syncError"], "LAWH.HOSTED.OFFLINE");

    // Restart while offline: the queue is on disk and drains once the hosted side is back.
    drop(sync);
    drop(lawh);
    let (lawh, sync) = fx.open();
    fx.mock.lock().unwrap().offline = false;
    sync.run_once().await.unwrap();
    let answers = fx.posts("/answers");
    assert_eq!(answers.len(), 1);
    assert_eq!(answers[0]["optionId"], "yes");
    assert_eq!(answers[0]["expectedSeq"], 0);
    assert_eq!(fx.posts("/comments").len(), 1);
    let status = sync.status(WHO).await;
    assert_eq!(
        (
            status["pending"].as_i64(),
            status["online"].as_bool(),
            status["linked"].as_bool()
        ),
        (Some(0), Some(true), Some(true))
    );
    // Another pass sends nothing again.
    sync.run_once().await.unwrap();
    assert_eq!(
        fx.posts("/answers").len() + fx.posts("/comments").len() + fx.posts("/versions").len(),
        3
    );
    assert_eq!(fx.mock.lock().unwrap().unauthenticated, 0);
    drop(lawh);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_scanner_keeps_a_secret_on_this_computer() {
    let fx = Fx::new().await;
    let (lawh, sync) = fx.open();
    publish(&lawh);
    sync.run_once().await.unwrap();
    let synthetic_key = format!(
        "{}{}",
        concat!("gh", "p_"),
        "A1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6Q7r8"
    );
    call(
        &lawh,
        "lawh.comment_post",
        json!({"page": "plan", "body": format!("token {synthetic_key}"), "client_id": "c2"}),
    );
    sync.run_once().await.unwrap();
    assert!(fx.posts("/comments").is_empty());
    let log = fx.mock.lock().unwrap().log.clone();
    assert!(!log
        .iter()
        .any(|(_, _, b)| b.to_string().contains(concat!("gh", "p_"))));
    let status = sync.status(WHO).await;
    assert_eq!(status["blocked"], 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_web_answer_queues_the_gate_resume_once() {
    use tamma_lawh::publishers::TypedDocument;
    use tamma_workflows::documents::examples::valid_example;
    use tamma_workflows::documents::DocumentTypeKey;

    let fx = Fx::new().await;
    let (lawh, sync) = fx.open();
    let doc = TypedDocument {
        document_id: "doc-design".into(),
        document_type: DocumentTypeKey::Design.wire().to_owned(),
        schema_version: 1,
        revision: 1,
        digest: format!("sha256:{}", "d".repeat(64)),
        checkpoint: "chk-1".into(),
        title: None,
        body: valid_example(DocumentTypeKey::Design),
    };
    call(
        &lawh,
        "lawh.publish_document",
        json!({"page": "design", "document": doc}),
    );
    call(
        &lawh,
        "lawh.gate_bind",
        json!({
            "page": "design", "decision_key": "acceptance", "workflow_id": "wf-1", "workflow_generation": 1,
            "bookmark_id": "bm-1", "task_id": "task-1", "task_revision": 0,
            "response_map": {"accept": "accept", "request_revision": "request_revision", "reject": "reject"},
        }),
    );
    sync.run_once().await.unwrap();
    fx.mock
        .lock()
        .unwrap()
        .web_answer("default", "design", "acceptance", "request_revision");
    sync.run_once().await.unwrap();
    sync.run_once().await.unwrap();
    let pending = lawh.pending_gate_resumes().unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].response, "request_revision");
    assert_eq!(
        pending[0].command_id(),
        format!("lawh-gate-{}", pending[0].resume_id)
    );
    // Not echoed back to the hosted copy.
    assert!(fx.posts("/answers").is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_in_app_view_and_browser_link_come_from_the_hosted_workspace() {
    let fx = Fx::new().await;
    let (lawh, sync) = fx.open();
    publish(&lawh);
    let before = sync.view(WHO, &json!({"page": "plan"})).await.unwrap();
    assert_eq!(before["state"], "local");
    sync.run_once().await.unwrap();
    let view = sync.view(WHO, &json!({"page": "plan"})).await.unwrap();
    assert_eq!(view["state"], "hosted");
    assert_eq!(view["contentOrigin"], CONTENT);
    assert_eq!(view["contentUrl"], format!("{CONTENT}/s/abc"));
    assert_eq!(
        view["webUrl"],
        format!("{}/t/{REMOTE}/p/default/pages/plan", fx.origin)
    );
    let open = sync.open(WHO, &json!({"page": "plan"})).await.unwrap();
    assert!(open["url"]
        .as_str()
        .unwrap()
        .starts_with(&format!("{}/auth/handoff?code=", fx.origin)));
    let handoff = fx
        .mock
        .lock()
        .unwrap()
        .log
        .iter()
        .find(|(_, p, _)| p.ends_with("/handoff"))
        .unwrap()
        .2
        .clone();
    assert_eq!(handoff["next"], format!("/t/{REMOTE}/p/default/pages/plan"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn signed_out_nothing_leaves_this_computer() {
    let fx = Fx::new().await;
    let (lawh, sync) = fx.open();
    fx.auth.0.store(false, Ordering::SeqCst);
    publish(&lawh);
    assert_eq!(sync.run_once().await, Err("LAWH.SIGNED_OUT".into()));
    assert!(fx.mock.lock().unwrap().log.is_empty());
    let status = sync.status(WHO).await;
    assert_eq!(status["signedIn"], false);
    assert_eq!(status["linked"], false);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_oversized_response_is_refused_before_it_is_parsed() {
    let fx = Fx::new().await;
    let (lawh, sync) = fx.open();
    publish(&lawh);
    fx.mock.lock().unwrap().huge = true;
    assert_eq!(
        sync.run_once().await,
        Err("LAWH.HOSTED.RESPONSE_TOO_LARGE".into())
    );
    assert!(fx.posts("/versions").is_empty());
}

/// A body with no content length (chunked) is capped while it streams in.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_streamed_body_is_capped_while_it_is_read() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let _ = sock.read(&mut buf).await;
                let _ = sock
                    .write_all(b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ntransfer-encoding: chunked\r\nconnection: close\r\n\r\n")
                    .await;
                let chunk = vec![b' '; 4 * 1024];
                for _ in 0..40 {
                    let head = format!("{:x}\r\n", chunk.len());
                    if sock.write_all(head.as_bytes()).await.is_err()
                        || sock.write_all(&chunk).await.is_err()
                        || sock.write_all(b"\r\n").await.is_err()
                    {
                        return;
                    }
                }
                let _ = sock.write_all(b"0\r\n\r\n").await;
            });
        }
    });
    let res = reqwest::get(format!("http://{addr}/")).await.unwrap();
    assert!(res.content_length().is_none());
    assert_eq!(read_capped(res, 64 * 1024).await, Err(Fail::TooLarge));
    let res = reqwest::get(format!("http://{addr}/")).await.unwrap();
    assert_eq!(
        read_capped(res, 256 * 1024).await.map(|b| b.len()),
        Ok(40 * 4 * 1024)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stalled_push_fails_the_pass_even_when_the_pull_works() {
    let fx = Fx::new().await;
    let (lawh, sync) = fx.open();
    publish(&lawh);
    fx.mock.lock().unwrap().fail_posts = true;
    // The feed answers, but the queued publish could not go: the pass fails (the loop backs
    // off) and the change stays queued.
    assert_eq!(sync.run_once().await, Err("LAWH.HOSTED.HTTP_503".into()));
    assert!(fx
        .mock
        .lock()
        .unwrap()
        .log
        .iter()
        .any(|(m, p, _)| m == "GET" && p.ends_with("/events")));
    let status = sync.status(WHO).await;
    assert_eq!(status["pending"], 1);
    assert_eq!(status["online"], true);
    assert_eq!(status["syncError"], "LAWH.HOSTED.HTTP_503");
    fx.mock.lock().unwrap().fail_posts = false;
    sync.run_once().await.unwrap();
    assert_eq!(sync.status(WHO).await["pending"], 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sign_out_and_account_switch_forget_the_hosted_workspace() {
    let fx = Fx::new().await;
    let (lawh, sync) = fx.open();
    publish(&lawh);
    sync.run_once().await.unwrap();
    assert_eq!(sync.snapshot().remote_tenant.as_deref(), Some(REMOTE));
    assert_eq!(sync.status(WHO).await["contentOrigin"], CONTENT);

    // Signed out: the next pass (or the sign-out hook) forgets the workspace and content origin.
    fx.auth.0.store(false, Ordering::SeqCst);
    assert_eq!(sync.run_once().await, Err("LAWH.SIGNED_OUT".into()));
    let s = sync.snapshot();
    assert_eq!(
        (s.remote_tenant, s.content_origin, s.live),
        (None, None, false)
    );
    assert!(sync.status(WHO).await.get("contentOrigin").is_none());

    // Signed in again, then another account: forgotten at once, relinked on the next pass.
    fx.auth.0.store(true, Ordering::SeqCst);
    sync.run_once().await.unwrap();
    assert!(sync.snapshot().remote_tenant.is_some());
    sync.account_changed();
    assert_eq!(sync.snapshot().remote_tenant, None);
    assert!(sync.status(WHO).await.get("contentOrigin").is_none());
    sync.run_once().await.unwrap();
    assert_eq!(sync.snapshot().remote_tenant.as_deref(), Some(REMOTE));

    // A sign-in poll only resets when the signed-in state flipped.
    sync.check_account();
    assert_eq!(sync.snapshot().remote_tenant.as_deref(), Some(REMOTE));
    fx.auth.0.store(false, Ordering::SeqCst);
    sync.check_account();
    assert_eq!(sync.snapshot().remote_tenant, None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_live_socket_closes_on_sign_out() {
    let fx = Fx::new().await;
    let (lawh, sync) = fx.open();
    publish(&lawh);
    sync.run_once().await.unwrap();
    // A websocket server that never sends anything: only a stop can end the session.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ws_origin = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    tokio::spawn(async move {
        while let Ok((sock, _)) = listener.accept().await {
            tokio::spawn(async move {
                if let Ok(mut ws) = tokio_tungstenite::accept_async(sock).await {
                    while let Some(Ok(_)) = ws.next().await {}
                }
            });
        }
    });
    let live = HostedSync::new(ws_origin, lawh.clone(), fx.auth.clone(), None).unwrap();
    live.set_state(|s| s.remote_tenant = Some(REMOTE.to_owned()));
    let stop = CancellationToken::new();
    let task = {
        let live = live.clone();
        let stop = stop.clone();
        let account = test_key();
        tokio::spawn(async move { live.live_once(REMOTE, &account, &stop).await })
    };
    for _ in 0..100 {
        if live.snapshot().live {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(live.snapshot().live, "the live socket connected");
    fx.auth.0.store(false, Ordering::SeqCst);
    live.account_changed();
    let connected = tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .expect("the socket closed on sign-out")
        .unwrap();
    assert!(connected);
    assert!(!live.snapshot().live);
    drop(sync);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_frame_url_never_sits_on_the_app_origin() {
    let fx = Fx::new().await;
    let (lawh, sync) = fx.open();
    publish(&lawh);
    sync.run_once().await.unwrap();
    fx.mock.lock().unwrap().content_on_app_origin = true;
    let view = sync.view(WHO, &json!({"page": "plan"})).await.unwrap();
    assert_eq!(view["state"], "hosted");
    assert!(view.get("contentUrl").is_none());
    assert!(view.get("contentOrigin").is_none());
    // A URL on another origin than the reported one is dropped too.
    let c =
        json!({"url": "https://evil.example/s/abc", "contentOrigin": "https://content.example"});
    assert_eq!(sync.content_url(&c), None);
    let c =
        json!({"url": "https://content.example/s/abc", "contentOrigin": "https://content.example"});
    assert_eq!(
        sync.content_url(&c),
        Some((
            "https://content.example".to_owned(),
            "https://content.example/s/abc".to_owned()
        ))
    );
}

#[tokio::test]
async fn nothing_is_linked_or_sent_until_the_account_opts_in_and_opting_out_stops_it() {
    let fx = Fx::new().await;
    let (lawh, sync) = fx.open_off();
    let ws = lawh.personal_tenant(WHO).unwrap().tenant_id;
    call(
        &lawh,
        "lawh.publish",
        json!({"workspace": ws, "page": "plan", "title": "Plan", "files": [{"path": "index.html", "content": "<h1 id='top'>Plan</h1>"}]}),
    );
    assert_eq!(sync.run_once().await.unwrap_err(), "LAWH.NOT_ENABLED");
    assert!(
        fx.mock.lock().unwrap().log.is_empty(),
        "no request before opt-in"
    );
    let s = sync.status(WHO).await;
    assert_eq!(s["optedIn"], false);
    assert_eq!(s["linked"], false);

    let on = sync
        .set_consent(WHO, &json!({"enabled": true}))
        .await
        .unwrap();
    assert_eq!(on["optedIn"], true);
    sync.run_once().await.unwrap();
    assert_eq!(fx.posts("/versions").len(), 1);

    let off = sync
        .set_consent(WHO, &json!({"enabled": false}))
        .await
        .unwrap();
    assert_eq!(off["optedIn"], false);
    call(
        &lawh,
        "lawh.publish",
        json!({"workspace": ws, "page": "plan", "title": "Plan 2", "files": [{"path": "index.html", "content": "<h1 id='top'>Plan 2</h1>"}]}),
    );
    let before = fx.mock.lock().unwrap().log.len();
    assert_eq!(sync.run_once().await.unwrap_err(), "LAWH.NOT_ENABLED");
    assert_eq!(
        fx.mock.lock().unwrap().log.len(),
        before,
        "nothing more is sent after opting out"
    );
    let types = fx.event_types();
    assert_eq!(
        types
            .iter()
            .filter(|t| *t == "WORKSPACE.HOSTED.CONSENT_CHANGED")
            .count(),
        2
    );
}

#[tokio::test]
async fn export_saves_the_whole_hosted_workspace_privately_and_is_recorded() {
    let fx = Fx::new().await;
    let (lawh, sync) = fx.open();
    let ws = lawh.personal_tenant(WHO).unwrap().tenant_id;
    call(
        &lawh,
        "lawh.publish",
        json!({"workspace": ws, "page": "plan", "title": "Plan", "files": [{"path": "index.html", "content": "<h1 id='top'>Plan</h1>"}]}),
    );
    sync.run_once().await.unwrap();
    let out_dir = tempfile::tempdir().unwrap();
    let dir = out_dir.path().to_str().unwrap().to_owned();
    let out = sync
        .export(WHO, &json!({"dir": dir}), fx.dir.path())
        .await
        .unwrap();
    assert_eq!(out["pages"], 1);
    let path = std::path::PathBuf::from(out["path"].as_str().unwrap());
    assert!(path.starts_with(out_dir.path()));
    let saved: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(saved["format"], "tamma-lawh-export/v1");
    assert_eq!(saved["events"].as_array().unwrap().len(), 1);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    assert!(sync
        .export(WHO, &json!({"dir": "relative/dir"}), fx.dir.path())
        .await
        .is_err());
    let audit: Vec<_> = fx
        .events
        .lock()
        .unwrap()
        .iter()
        .filter(|e| e.event_type == "WORKSPACE.HOSTED.EXPORTED")
        .cloned()
        .collect();
    assert_eq!(audit.len(), 1);
    let payload = audit[0].payload.to_string();
    assert!(
        !payload.contains(&dir) && !payload.contains("Plan"),
        "the audit record carries counts only"
    );
}

#[tokio::test]
async fn erasing_deletes_on_the_server_clears_the_local_mirror_and_turns_hosted_off() {
    for (scope, method_path) in [
        ("workspace", format!("/api/t/{REMOTE}")),
        ("account", format!("/api/t/{REMOTE}/account")),
    ] {
        let fx = Fx::new().await;
        let (lawh, sync) = fx.open();
        let ws = lawh.personal_tenant(WHO).unwrap().tenant_id;
        call(
            &lawh,
            "lawh.publish",
            json!({"workspace": ws, "page": "plan", "title": "Plan", "files": [{"path": "index.html", "content": "<h1 id='top'>Plan</h1>"}]}),
        );
        sync.run_once().await.unwrap();
        // Something still queued offline is dropped with the mirror.
        fx.mock.lock().unwrap().fail_posts = true;
        call(
            &lawh,
            "lawh.comment_post",
            json!({"workspace": ws, "page": "plan", "body": "queued", "client_id": "c1"}),
        );
        let _ = sync.run_once().await;
        assert_eq!(lawh.hosted_status(WHO).unwrap()["pending"], 1);
        fx.mock.lock().unwrap().fail_posts = false;

        let out = sync.erase(WHO, scope).await.unwrap();
        assert_eq!(out["erased"], true);
        assert_eq!(out["optedIn"], false);
        assert_eq!(out["localQueued"], 2);
        assert!(fx
            .mock
            .lock()
            .unwrap()
            .log
            .iter()
            .any(|(m, p, _)| m == "DELETE" && *p == method_path));
        let st = lawh.hosted_status(WHO).unwrap();
        assert_eq!(st["linked"], false);
        assert_eq!(st["pending"], 0);
        assert!(!sync.opted_in().await);
        assert_eq!(sync.run_once().await.unwrap_err(), "LAWH.NOT_ENABLED");
        // Local pages stay on this computer.
        assert_eq!(
            lawh.hosted_page(WHO, None, None, "plan").unwrap()["state"],
            "local"
        );
        let erased: Vec<_> = fx
            .events
            .lock()
            .unwrap()
            .iter()
            .filter(|e| e.event_type == "WORKSPACE.HOSTED.ERASED")
            .cloned()
            .collect();
        assert_eq!(erased.len(), 1);
        assert_eq!(erased[0].payload["scope"], scope);
    }
}

#[tokio::test]
async fn the_background_sync_stays_dormant_until_the_account_opts_in() {
    let fx = Fx::new().await;
    let (lawh, sync) = fx.open_off();
    let ws = lawh.personal_tenant(WHO).unwrap().tenant_id;
    call(
        &lawh,
        "lawh.publish",
        json!({"workspace": ws, "page": "plan", "title": "Plan", "files": [{"path": "index.html", "content": "<h1 id='top'>Plan</h1>"}]}),
    );
    let stop = CancellationToken::new();
    sync.start(stop.clone());
    sync.kick();
    tokio::time::sleep(std::time::Duration::from_millis(2600)).await;
    assert!(
        fx.mock.lock().unwrap().log.is_empty(),
        "no pass, link or socket before opt-in"
    );
    assert_eq!(
        lawh.hosted_status(WHO).unwrap()["linked"],
        false,
        "nothing is backfilled"
    );

    sync.set_consent(WHO, &json!({"enabled": true}))
        .await
        .unwrap();
    let mut sent = false;
    for _ in 0..50 {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        if !fx.posts("/versions").is_empty() {
            sent = true;
            break;
        }
    }
    assert!(sent, "the opt-in starts the mirror");
    stop.cancel();
}

/// A queued publish, and a pass held on `/api/me`: the pass is in flight when the test acts.
async fn pass_in_flight(
    fx: &Fx,
    lawh: &Lawh,
    sync: &Arc<HostedSync>,
) -> tokio::task::JoinHandle<Result<(), String>> {
    publish(lawh);
    fx.mock.lock().unwrap().me_delay_ms = 500;
    let running = {
        let sync = sync.clone();
        tokio::spawn(async move { sync.run_once().await })
    };
    for _ in 0..100 {
        if fx
            .mock
            .lock()
            .unwrap()
            .log
            .iter()
            .any(|(_, p, _)| p == "/api/me")
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        fx.mock
            .lock()
            .unwrap()
            .log
            .iter()
            .any(|(_, p, _)| p == "/api/me"),
        "the pass is in flight"
    );
    running
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn opting_out_during_a_pass_stops_it_before_it_links_or_sends() {
    let fx = Fx::new().await;
    let (lawh, sync) = fx.open();
    let running = pass_in_flight(&fx, &lawh, &sync).await;
    sync.set_consent(WHO, &json!({"enabled": false}))
        .await
        .unwrap();
    // `set_consent` returned only after the pass stopped: it released its run lock, so it
    // makes no request from here on. (Its task may still be returning on another worker, so
    // whether it has finished yet is no part of that promise.)
    let log_at_opt_out = fx.mock.lock().unwrap().log.clone();
    assert_eq!(running.await.unwrap(), Err("LAWH.NOT_ENABLED".into()));
    assert_eq!(
        fx.mock.lock().unwrap().log,
        log_at_opt_out,
        "the pass made no request after the opt-out returned"
    );
    assert!(
        fx.posts("").is_empty(),
        "nothing was sent after the opt-out"
    );
    let s = sync.snapshot();
    assert_eq!(
        (s.remote_tenant, s.content_origin, s.live),
        (None, None, false)
    );
    assert_eq!(lawh.hosted_status(WHO).unwrap()["linked"], false);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn erasing_during_a_pass_never_sends_after_the_erasure() {
    let fx = Fx::new().await;
    let (lawh, sync) = fx.open();
    let running = pass_in_flight(&fx, &lawh, &sync).await;
    let out = sync.erase(WHO, "workspace").await.unwrap();
    assert_eq!(out["erased"], true);
    assert_eq!(running.await.unwrap(), Err("LAWH.NOT_ENABLED".into()));
    let log = fx.mock.lock().unwrap().log.clone();
    let deleted = log
        .iter()
        .position(|(m, _, _)| m == "DELETE")
        .expect("erased on the server");
    assert!(
        log[deleted..].iter().all(|(m, _, _)| m != "POST"),
        "nothing re-created the workspace after the erasure: {log:?}"
    );
    assert!(fx.posts("").is_empty());
    assert!(!sync.opted_in().await);
    assert_eq!(sync.snapshot().remote_tenant, None);
    assert_eq!(lawh.hosted_status(WHO).unwrap()["pending"], 0);
}

#[tokio::test]
async fn export_and_erasure_never_create_a_hosted_workspace() {
    let fx = Fx::new().await;
    let (lawh, sync) = fx.open_off();
    publish(&lawh);
    fx.mock.lock().unwrap().unprovisioned = true;
    let dir = fx.dir.path().join("exports");
    std::fs::create_dir_all(&dir).unwrap();
    let e = sync
        .export(
            WHO,
            &json!({"dir": dir.display().to_string()}),
            fx.dir.path(),
        )
        .await
        .unwrap_err();
    assert_eq!(e, NO_HOSTED_DATA);
    // Nothing on the server: erasing clears this computer's copy only.
    let out = sync.erase(WHO, "workspace").await.unwrap();
    assert_eq!(out["erased"], true);
    let log = fx.mock.lock().unwrap().log.clone();
    assert!(log.iter().all(|(m, _, _)| m == "GET"), "{log:?}");
    assert_eq!(log.len(), 2, "only the two read-only lookups: {log:?}");
}

#[test]
fn two_exports_in_the_same_millisecond_get_two_files() {
    let dir = tempfile::tempdir().unwrap();
    let a = write_export(dir.path(), 42, b"{}").unwrap();
    let b = write_export(dir.path(), 42, b"{}").unwrap();
    assert_ne!(a, b);
    assert!(b
        .display()
        .to_string()
        .ends_with("tamma-lawh-export-42-2.json"));
}

/// A websocket server that never sends anything; counts the connections it accepted.
async fn silent_ws() -> (String, Arc<std::sync::atomic::AtomicUsize>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    let accepted = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let n = accepted.clone();
    tokio::spawn(async move {
        while let Ok((sock, _)) = listener.accept().await {
            n.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(async move {
                if let Ok(mut ws) = tokio_tungstenite::accept_async(sock).await {
                    while let Some(Ok(_)) = ws.next().await {}
                }
            });
        }
    });
    (origin, accepted)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_live_socket_needs_the_opt_in() {
    let fx = Fx::new().await;
    let (lawh, _sync) = fx.open_off();
    let (ws_origin, accepted) = silent_ws().await;
    let live = HostedSync::new(ws_origin, lawh.clone(), fx.auth.clone(), None).unwrap();
    live.set_state(|s| s.remote_tenant = Some(REMOTE.to_owned()));
    let stop = CancellationToken::new();
    {
        let live = live.clone();
        let stop = stop.clone();
        tokio::spawn(async move { live.live_loop(stop).await });
    }
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(
        accepted.load(Ordering::SeqCst),
        0,
        "no socket while hosted Lawh is off"
    );
    assert!(!live.snapshot().live);
    // An already-open session closes as soon as the account is no longer opted in.
    let connected = live.live_once(REMOTE, &test_key(), &stop).await;
    assert!(connected);
    assert!(!live.snapshot().live);
    stop.cancel();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn signing_in_as_another_account_directly_closes_the_live_socket() {
    let fx = Fx::new().await;
    let (lawh, sync) = fx.open();
    publish(&lawh);
    sync.run_once().await.unwrap();
    let (ws_origin, _) = silent_ws().await;
    let live = HostedSync::new(ws_origin, lawh.clone(), fx.auth.clone(), None).unwrap();
    live.check_account();
    live.set_state(|s| s.remote_tenant = Some(REMOTE.to_owned()));
    let stop = CancellationToken::new();
    let task = {
        let live = live.clone();
        let stop = stop.clone();
        let account = test_key();
        tokio::spawn(async move { live.live_once(REMOTE, &account, &stop).await })
    };
    for _ in 0..100 {
        if live.snapshot().live {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(live.snapshot().live, "the live socket connected");
    // Account B replaces account A with no sign-out in between: still signed in throughout.
    *fx.auth.1.lock().unwrap() = Some(account_key_for("another-subject"));
    live.check_account();
    tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .expect("the socket closed on the account switch")
        .unwrap();
    assert!(!live.snapshot().live);
    assert_eq!(live.snapshot().remote_tenant, None);
    stop.cancel();
}

/// #1116 review: hosted Lawh back online is a connection back. It says so once per return (the
/// flow store is checked at once on it), never on a pass while already online.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn coming_back_online_is_said_once_per_return() {
    let fx = Fx::new().await;
    let (lawh, sync) = fx.open();
    publish(&lawh);
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = calls.clone();
    sync.on_online(Arc::new(move || {
        count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }));
    let said = || calls.load(std::sync::atomic::Ordering::SeqCst);
    fx.mock.lock().unwrap().offline = true;
    assert!(sync.run_once().await.is_err());
    assert_eq!(said(), 0);
    fx.mock.lock().unwrap().offline = false;
    sync.run_once().await.unwrap();
    assert_eq!(said(), 1);
    sync.run_once().await.unwrap();
    assert_eq!(said(), 1);
    fx.mock.lock().unwrap().offline = true;
    assert!(sync.run_once().await.is_err());
    fx.mock.lock().unwrap().offline = false;
    sync.run_once().await.unwrap();
    assert_eq!(said(), 2);
}
