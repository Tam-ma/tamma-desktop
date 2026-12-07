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
        if self.offline {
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
        if path == "/api/me" {
            return (
                200,
                json!({"tenantId": REMOTE, "account": ACCOUNT, "role": "owner", "appOrigin": origin, "contentOrigin": CONTENT}),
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
                let (status, out) = mock
                    .lock()
                    .unwrap()
                    .handle(&origin, &method, &target, &headers, &body);
                let text = out.to_string();
                let resp = format!("HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{text}", text.len());
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.shutdown().await;
            });
        }
    });
    origin
}

struct TestAuth(AtomicBool);

impl HostedAuth for TestAuth {
    fn signed_in(&self) -> bool {
        self.0.load(Ordering::SeqCst)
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
}

impl Fx {
    async fn new() -> Fx {
        let mock = Arc::new(Mutex::new(Mock::default()));
        let origin = serve(mock.clone()).await;
        Fx {
            dir: tempfile::tempdir().unwrap(),
            mock,
            origin,
            auth: Arc::new(TestAuth(AtomicBool::new(true))),
        }
    }

    /// Opens Lawh and a transport over the same directory (a fresh process after a restart).
    fn open(&self) -> (Arc<Lawh>, Arc<HostedSync>) {
        let lawh = Arc::new(
            Lawh::open(
                tamma_lawh::LawhConfig::new(self.dir.path().join("lawh")),
                tamma_lawh::null_sink(),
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
    let secret = format!(
        "{}{}",
        concat!("gh", "p_"),
        "A1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6Q7r8"
    );
    call(
        &lawh,
        "lawh.comment_post",
        json!({"page": "plan", "body": format!("token {secret}"), "client_id": "c2"}),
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
