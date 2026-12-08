//! Hosted Lawh mirror: offline queue (same-transaction enqueue, deterministic keys, ordered
//! drain, restart), scanner-first send, CAS conflict policy and exactly-once inbound feed
//! application that resumes a workflow gate. A small in-process fake plays the hosted API.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::BTreeMap;
use std::sync::Mutex;

use common::*;
use serde_json::{json, Value};
use tamma_lawh::hosted::{LOCAL_PREFIX, REMOTE_PREFIX};
use tamma_lawh::publishers::TypedDocument;
use tamma_lawh::{GateResume, GateResumer, HostedOp, SendOutcome};
use tamma_workflows::documents::examples::valid_example;
use tamma_workflows::documents::DocumentTypeKey;

const REMOTE: &str = "w-0123456789abcdef0123456789abcdef01234567";
const ME: &str = "u-me";

/// A minimal hosted workspace: versions, per-decision answer sequences with CAS, idempotency
/// receipts and the change feed.
#[derive(Default)]
struct Fake {
    versions: BTreeMap<String, i64>,
    answer_seq: BTreeMap<String, i64>,
    receipts: BTreeMap<String, Value>,
    events: Vec<Value>,
    requests: Vec<HostedOp>,
}

impl Fake {
    fn page_of(path: &str) -> (String, String) {
        let parts: Vec<&str> = path.split('/').collect();
        (parts[5].to_owned(), parts[7].to_owned())
    }

    fn emit(&mut self, kind: &str, project: &str, page: &str, mut data: Value) -> i64 {
        let seq = i64::try_from(self.events.len()).unwrap() + 1;
        data["seq"] = json!(seq);
        data["kind"] = json!(kind);
        data["project"] = json!(project);
        data["page"] = json!(page);
        self.events.push(data);
        seq
    }

    fn send(&mut self, op: &HostedOp) -> SendOutcome {
        self.requests.push(op.clone());
        assert!(op.path.starts_with(&format!("/api/t/{REMOTE}/p/")));
        let (project, page) = Fake::page_of(&op.path);
        let idem = op.body["idempotencyKey"]
            .as_str()
            .or(op.body["clientId"].as_str())
            .unwrap()
            .to_owned();
        if let Some(prev) = self.receipts.get(&idem) {
            let mut v = prev.clone();
            v["replayed"] = json!(true);
            return SendOutcome::Done(v);
        }
        let out = match op.kind.as_str() {
            "publish" => {
                let v = self
                    .versions
                    .entry(format!("{project}/{page}"))
                    .or_insert(0);
                *v += 1;
                let version = *v;
                let seq = self.emit("version", &project, &page, json!({"version": version}));
                json!({"version": version, "seq": seq})
            }
            "answer" => {
                let key = format!(
                    "{project}/{page}/{}",
                    op.body["decisionKey"].as_str().unwrap()
                );
                let cur = self.answer_seq.get(&key).copied().unwrap_or(0);
                if op.body["expectedSeq"].as_i64() != Some(cur) {
                    return SendOutcome::Rejected(
                        409,
                        json!({"error": "CONFLICT", "answerSeq": cur}),
                    );
                }
                self.answer_seq.insert(key, cur + 1);
                let mut data = json!({"decisionKey": op.body["decisionKey"], "optionId": op.body["optionId"], "answerSeq": cur + 1, "account": ME, "notes": op.body["notes"].as_str().unwrap_or(""), "surface": "api", "idempotencyKey": idem});
                data["x"] = Value::Null;
                let seq = self.emit("answer", &project, &page, data);
                json!({"settledOption": op.body["optionId"], "answerSeq": cur + 1, "seq": seq})
            }
            _ => {
                let seq = self.emit("comment", &project, &page, json!({"commentId": format!("cm{}", self.events.len()), "account": ME, "body": op.body["body"], "clientId": idem}));
                json!({"commentId": format!("cm{seq}"), "seq": seq})
            }
        };
        self.receipts.insert(idem, out.clone());
        SendOutcome::Done(out)
    }

    /// A person answering on the web.
    fn web_answer(
        &mut self,
        account: &str,
        project: &str,
        page: &str,
        key: &str,
        option: &str,
    ) -> i64 {
        let k = format!("{project}/{page}/{key}");
        let cur = self.answer_seq.get(&k).copied().unwrap_or(0);
        self.answer_seq.insert(k, cur + 1);
        self.emit("answer", project, page, json!({"decisionKey": key, "optionId": option, "answerSeq": cur + 1, "account": account, "notes": "From the web", "surface": "web"}))
    }

    fn after(&self, cursor: i64) -> Vec<Value> {
        self.events
            .iter()
            .filter(|e| e["seq"].as_i64().unwrap() > cursor)
            .cloned()
            .collect()
    }
}

/// Pushes every ready op (stopping at the first transient failure), then pulls the feed.
fn sync(h: &H, fake: &mut Fake, ws: &str) {
    loop {
        let ops = h.lawh.hosted_next_ops(ws, 8).unwrap();
        if ops.is_empty() {
            break;
        }
        let mut progressed = false;
        for op in &ops {
            let out = fake.send(op);
            if !h.lawh.hosted_sent(ws, op, &out).unwrap() {
                return;
            }
            progressed = true;
        }
        if !progressed {
            break;
        }
    }
    let cursor = h
        .lawh
        .hosted_links()
        .unwrap()
        .into_iter()
        .find(|l| l.tenant_id == ws)
        .unwrap()
        .cursor;
    h.lawh.hosted_apply(ws, &fake.after(cursor)).unwrap();
}

#[derive(Default)]
struct Recorder(Mutex<Vec<GateResume>>);

impl GateResumer for Recorder {
    fn resume(&self, r: &GateResume) -> Result<Value, String> {
        self.0.lock().unwrap().push(r.clone());
        Ok(json!({"resumed": true}))
    }
}

fn status(h: &H) -> Value {
    h.lawh.hosted_status("alice").unwrap()
}

#[test]
fn an_unlinked_workspace_queues_nothing_and_linking_backfills_every_page() {
    let h = H::new();
    let ws = h.personal("alice");
    h.publish(
        "alice",
        &ws,
        "default",
        "plan",
        &page("Plan", &[]),
        json!([decision("go", "Go?", &["yes", "no"])]),
    );
    assert_eq!(status(&h)["linked"], false);
    assert!(
        h.lawh.hosted_next_ops(&ws, 8).is_err()
            || h.lawh.hosted_next_ops(&ws, 8).unwrap().is_empty()
    );

    let link = h.lawh.hosted_link("alice", REMOTE, ME).unwrap();
    assert_eq!(link.tenant_id, ws);
    // Linking again is a no-op (no second backfill).
    h.lawh.hosted_link("alice", REMOTE, ME).unwrap();
    let ops = h.lawh.hosted_next_ops(&ws, 8).unwrap();
    assert_eq!(ops.len(), 1);
    let op = &ops[0];
    assert_eq!(op.kind, "publish");
    assert_eq!(
        op.path,
        format!("/api/t/{REMOTE}/p/default/pages/plan/versions")
    );
    assert!(op.op_key.starts_with(&format!("pub-{REMOTE}-pg_")));
    assert_eq!(
        op.body["idempotencyKey"],
        format!("{LOCAL_PREFIX}{}", op.op_key)
    );
    assert_eq!(op.body["files"][0]["path"], "index.html");
    assert!(op.body["files"][0]["contentBase64"].as_str().is_some());
    assert_eq!(
        op.body["decisions"],
        json!([{"key": "go", "question": "Go?", "context": "", "options": [{"id": "yes", "label": "YES", "detail": "", "recommended": true}, {"id": "no", "label": "NO", "detail": "", "recommended": false}]}])
    );
    assert_eq!(status(&h)["pending"], 1);
}

#[test]
fn changes_queue_offline_drain_in_order_and_survive_a_restart() {
    let mut h = H::new();
    let ws = h.personal("alice");
    h.lawh.hosted_link("alice", REMOTE, ME).unwrap();
    h.publish(
        "alice",
        &ws,
        "default",
        "plan",
        &page("Plan", &[]),
        json!([decision("go", "Go?", &["yes", "no"])]),
    );
    let d = &h.call(
        "alice",
        "lawh.decisions",
        json!({"workspace": ws, "page": "plan"}),
    )["decisions"][0];
    h.call("alice", "lawh.decision_answer", json!({"workspace": ws, "decision_id": d["decisionId"], "revision": 1, "option_id": "yes", "notes": "Ship it", "expected_seq": 0}));
    h.call(
        "alice",
        "lawh.comment_post",
        json!({"workspace": ws, "page": "plan", "body": "Looks good", "client_id": "c1"}),
    );
    let page_state = h.lawh.hosted_page("alice", None, None, "plan").unwrap();
    assert_eq!(page_state["state"], "queued");
    assert_eq!(page_state["pending"], 3);

    // Offline: the first op fails transiently and nothing after it is sent.
    let ops = h.lawh.hosted_next_ops(&ws, 8).unwrap();
    assert_eq!(
        ops.iter().map(|o| o.kind.as_str()).collect::<Vec<_>>(),
        ["publish", "answer", "comment"]
    );
    assert!(!h
        .lawh
        .hosted_sent(&ws, &ops[0], &SendOutcome::Transient("offline".into()))
        .unwrap());
    assert_eq!(status(&h)["pending"], 3);

    // A restart keeps the whole queue, with the same deterministic keys.
    h.restart();
    let again = h.lawh.hosted_next_ops(&ws, 8).unwrap();
    assert_eq!(
        again.iter().map(|o| o.op_key.clone()).collect::<Vec<_>>(),
        ops.iter().map(|o| o.op_key.clone()).collect::<Vec<_>>()
    );

    let mut fake = Fake::default();
    // The publish went through but its reply was lost: the retry is a replay, not a second version.
    let first = fake.send(&again[0]);
    assert!(matches!(first, SendOutcome::Done(_)));
    sync(&h, &mut fake, &ws);
    assert_eq!(fake.versions["default/plan"], 1);
    assert_eq!(fake.answer_seq["default/plan/go"], 1);
    assert_eq!(
        fake.requests.iter().filter(|r| r.kind == "publish").count(),
        2
    );
    let answer = fake.requests.iter().find(|r| r.kind == "answer").unwrap();
    assert_eq!(answer.body["expectedSeq"], 0);
    assert_eq!(answer.body["notes"], "Ship it");
    let comment = fake.requests.iter().find(|r| r.kind == "comment").unwrap();
    assert_eq!(
        comment.body["clientId"],
        format!("{LOCAL_PREFIX}{}", comment.op_key)
    );
    let s = status(&h);
    assert_eq!(
        (
            s["pending"].as_i64(),
            s["blocked"].as_i64(),
            s["failed"].as_i64()
        ),
        (Some(0), Some(0), Some(0))
    );
    assert_eq!(
        h.lawh.hosted_page("alice", None, None, "plan").unwrap()["state"],
        "hosted"
    );
    // The echoes of our own changes are not applied back.
    let answers = h.call(
        "alice",
        "lawh.decisions",
        json!({"workspace": ws, "page": "plan"}),
    )["decisions"][0]["answerSeq"]
        .clone();
    assert_eq!(answers, 1);
    let comments = h.call(
        "alice",
        "lawh.comments",
        json!({"workspace": ws, "page": "plan"}),
    );
    assert_eq!(comments.to_string().matches("Looks good").count(), 1);
}

#[test]
fn the_secret_scanner_blocks_an_outgoing_change_before_it_leaves() {
    let h = H::new();
    let ws = h.personal("alice");
    h.lawh.hosted_link("alice", REMOTE, ME).unwrap();
    h.publish(
        "alice",
        &ws,
        "default",
        "plan",
        &page("Plan", &[]),
        json!([]),
    );
    let body = format!("Use this: {}", synthetic_secret());
    h.call(
        "alice",
        "lawh.comment_post",
        json!({"workspace": ws, "page": "plan", "body": body, "client_id": "c1"}),
    );
    let ops = h.lawh.hosted_next_ops(&ws, 8).unwrap();
    assert_eq!(ops.len(), 1, "only the page is sent");
    assert_eq!(ops[0].kind, "publish");
    assert!(!ops
        .iter()
        .any(|o| o.body.to_string().contains(concat!("sk", "-ant-"))));
    let s = status(&h);
    assert_eq!(s["blocked"], 1);
    assert!(s["lastError"].as_str().unwrap().contains("anthropic"));
    assert_eq!(
        h.lawh.hosted_page("alice", None, None, "plan").unwrap()["state"],
        "blocked"
    );
}

fn design(h: &H, ws: &str) {
    let body = valid_example(DocumentTypeKey::Design);
    let doc = TypedDocument {
        document_id: "doc-design".into(),
        document_type: DocumentTypeKey::Design.wire().to_owned(),
        schema_version: 1,
        revision: 1,
        digest: format!("sha256:{}", "d".repeat(64)),
        checkpoint: "chk-1".into(),
        title: None,
        body,
    };
    h.call(
        "alice",
        "lawh.publish_document",
        json!({"workspace": ws, "page": "design", "document": doc}),
    );
    h.call("alice", "lawh.gate_bind", json!({
        "workspace": ws, "page": "design", "decision_key": "acceptance", "workflow_id": "wf-1", "workflow_generation": 1,
        "bookmark_id": "bm-1", "task_id": "task-1", "task_revision": 0,
        "response_map": {"accept": "accept", "request_revision": "request_revision", "reject": "reject"},
    }));
}

#[test]
fn a_web_answer_settles_the_local_decision_and_resumes_the_gate_exactly_once() {
    let mut h = H::new();
    let ws = h.personal("alice");
    h.lawh.hosted_link("alice", REMOTE, ME).unwrap();
    design(&h, &ws);
    let mut fake = Fake::default();
    sync(&h, &mut fake, &ws);
    assert_eq!(fake.versions["default/design"], 1);

    fake.web_answer(ME, "default", "design", "acceptance", "accept");
    sync(&h, &mut fake, &ws);
    let rec = Recorder::default();
    assert_eq!(h.lawh.drain_gates(&rec).unwrap(), 1);
    let resumed = rec.0.lock().unwrap().clone();
    assert_eq!(resumed.len(), 1);
    assert_eq!(resumed[0].response, "accept");
    assert!(resumed[0].command_id().starts_with("lawh-gate-"));
    let d = h.call(
        "alice",
        "lawh.decisions",
        json!({"workspace": ws, "page": "design"}),
    );
    let acc = d["decisions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["key"] == "acceptance")
        .unwrap()
        .clone();
    assert_eq!(acc["status"], "answered");
    assert_eq!(acc["effectiveOption"], "accept");

    // Replaying the whole feed (a lost cursor write, a reconnect, a restart) changes nothing.
    h.lawh.hosted_apply(&ws, &fake.after(0)).unwrap();
    h.restart();
    h.lawh.hosted_apply(&ws, &fake.after(0)).unwrap();
    sync(&h, &mut fake, &ws);
    assert_eq!(h.lawh.drain_gates(&rec).unwrap(), 0);
    assert_eq!(rec.0.lock().unwrap().len(), 1);
    let again = h.call(
        "alice",
        "lawh.decisions",
        json!({"workspace": ws, "page": "design"}),
    );
    let acc2 = again["decisions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["key"] == "acceptance")
        .unwrap()
        .clone();
    assert_eq!(acc2["answerSeq"], acc["answerSeq"]);
    // The web answer is not echoed back to the hosted copy.
    assert!(!fake.requests.iter().any(|r| r.kind == "answer"));
}

#[test]
fn a_local_answer_wins_a_hosted_conflict_and_older_web_answers_become_history() {
    let h = H::new();
    let ws = h.personal("alice");
    h.lawh.hosted_link("alice", REMOTE, ME).unwrap();
    design(&h, &ws);
    let mut fake = Fake::default();
    sync(&h, &mut fake, &ws);

    // Offline on Desktop: the person accepts locally (the gate resumes right away) while the
    // same person rejects on the web.
    let d = h.call(
        "alice",
        "lawh.decisions",
        json!({"workspace": ws, "page": "design"}),
    );
    let acc = d["decisions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["key"] == "acceptance")
        .unwrap()
        .clone();
    h.call("alice", "lawh.decision_answer", json!({"workspace": ws, "decision_id": acc["decisionId"], "revision": acc["revision"], "option_id": "accept", "expected_seq": acc["answerSeq"]}));
    let rec = Recorder::default();
    assert_eq!(h.lawh.drain_gates(&rec).unwrap(), 1);
    fake.web_answer(ME, "default", "design", "acceptance", "reject");

    // Back online: push first (409 → resubmitted on the hosted sequence), then pull.
    sync(&h, &mut fake, &ws);
    let answers: Vec<&HostedOp> = fake
        .requests
        .iter()
        .filter(|r| r.kind == "answer")
        .collect();
    assert_eq!(answers.len(), 2);
    assert_eq!(answers[0].body["expectedSeq"], 0);
    assert_eq!(answers[1].body["expectedSeq"], 1);
    assert_eq!(
        answers[0].body["idempotencyKey"],
        answers[1].body["idempotencyKey"]
    );
    assert_eq!(fake.answer_seq["default/design/acceptance"], 2);
    let after = h.call(
        "alice",
        "lawh.decisions",
        json!({"workspace": ws, "page": "design"}),
    );
    let acc2 = after["decisions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["key"] == "acceptance")
        .unwrap()
        .clone();
    assert_eq!(
        acc2["effectiveOption"], "accept",
        "the web answer older than the local one is history"
    );
    assert_eq!(h.lawh.drain_gates(&rec).unwrap(), 0);
    assert_eq!(status(&h)["pending"], 0);
}

#[test]
fn answers_from_unknown_hosted_accounts_are_recorded_but_never_applied() {
    let h = H::new();
    let ws = h.personal("alice");
    h.lawh.hosted_link("alice", REMOTE, ME).unwrap();
    h.publish(
        "alice",
        &ws,
        "default",
        "plan",
        &page("Plan", &[]),
        json!([decision("go", "Go?", &["yes", "no"])]),
    );
    let mut fake = Fake::default();
    sync(&h, &mut fake, &ws);
    fake.web_answer("u-stranger", "default", "plan", "go", "no");
    fake.emit(
        "comment",
        "default",
        "plan",
        json!({"commentId": "cmx", "account": "u-stranger", "body": "hi"}),
    );
    let report = h.lawh.hosted_apply(&ws, &fake.after(1)).unwrap();
    assert_eq!(report.applied, 0);
    assert_eq!(report.history, 2);
    let d = h.call(
        "alice",
        "lawh.decisions",
        json!({"workspace": ws, "page": "plan"}),
    );
    assert_eq!(d["decisions"][0]["answerSeq"], 0);
    // A comment from the linked account itself is applied once, never echoed back.
    fake.emit(
        "comment",
        "default",
        "plan",
        json!({"commentId": "cmy", "account": ME, "body": "From my phone"}),
    );
    let cursor = h.lawh.hosted_links().unwrap()[0].cursor;
    h.lawh.hosted_apply(&ws, &fake.after(cursor)).unwrap();
    h.lawh.hosted_apply(&ws, &fake.after(0)).unwrap();
    let comments = h.call(
        "alice",
        "lawh.comments",
        json!({"workspace": ws, "page": "plan"}),
    );
    assert_eq!(comments.to_string().matches("From my phone").count(), 1);
    assert!(h.lawh.hosted_next_ops(&ws, 8).unwrap().is_empty());
    assert!(REMOTE_PREFIX.starts_with("hosted"));
}

/// Review of #628: time offline must not use up the CAS-conflict budget. An answer that waited
/// through many offline ticks still gets resubmitted against the newer hosted sequence when it
/// meets a conflict on reconnect.
#[test]
fn an_answer_queued_offline_for_long_still_wins_its_conflict_on_reconnect() {
    let h = H::new();
    let ws = h.personal("alice");
    h.lawh.hosted_link("alice", REMOTE, ME).unwrap();
    h.publish(
        "alice",
        &ws,
        "default",
        "plan",
        &page("Plan", &[]),
        json!([decision("go", "Go?", &["yes", "no"])]),
    );
    let mut fake = Fake::default();
    sync(&h, &mut fake, &ws);
    let d = &h.call(
        "alice",
        "lawh.decisions",
        json!({"workspace": ws, "page": "plan"}),
    )["decisions"][0];
    h.call("alice", "lawh.decision_answer", json!({"workspace": ws, "decision_id": d["decisionId"], "revision": 1, "option_id": "yes", "expected_seq": 0}));
    // Twenty offline ticks.
    for _ in 0..20 {
        let ops = h.lawh.hosted_next_ops(&ws, 8).unwrap();
        assert_eq!(ops.len(), 1);
        assert!(!h
            .lawh
            .hosted_sent(&ws, &ops[0], &SendOutcome::Transient("offline".into()))
            .unwrap());
    }
    // Meanwhile someone answered on the web; on reconnect the 409 is resubmitted, not failed.
    fake.web_answer(ME, "default", "plan", "go", "no");
    sync(&h, &mut fake, &ws);
    let s = status(&h);
    assert_eq!(
        (s["pending"].as_i64(), s["failed"].as_i64()),
        (Some(0), Some(0))
    );
    let answers: Vec<&HostedOp> = fake
        .requests
        .iter()
        .filter(|r| r.kind == "answer")
        .collect();
    assert_eq!(answers.len(), 2);
    assert_eq!(answers[1].body["expectedSeq"], 1);
    assert_eq!(fake.answer_seq["default/plan/go"], 2);

    // The conflict budget itself still ends a runaway: five conflicts in a row fail the row.
    h.call("alice", "lawh.decision_answer", json!({"workspace": ws, "decision_id": d["decisionId"], "revision": 1, "option_id": "no", "expected_seq": 1}));
    for i in 0..5 {
        let ops = h.lawh.hosted_next_ops(&ws, 8).unwrap();
        assert_eq!(ops.len(), 1, "round {i}");
        let more = h
            .lawh
            .hosted_sent(
                &ws,
                &ops[0],
                &SendOutcome::Rejected(409, json!({"error": "CONFLICT", "answerSeq": 10 + i})),
            )
            .unwrap();
        assert!(more);
    }
    let s = status(&h);
    assert_eq!(
        (s["pending"].as_i64(), s["failed"].as_i64()),
        (Some(0), Some(1))
    );
    assert_eq!(s["lastError"], "LAWH.HOSTED.HTTP_409");
}

/// Review of #628: answers and comments made before the first link (offline, or before
/// signing in) are sent after their pages; answers and comments from the hosted feed, older
/// answers, and other people's answers are not.
#[test]
fn linking_backfills_answers_and_comments_made_before_the_link() {
    let h = H::new();
    let ws = h.personal("alice");
    h.publish(
        "alice",
        &ws,
        "default",
        "plan",
        &page("Plan", &[]),
        json!([
            decision("go", "Go?", &["yes", "no"]),
            decision("ship", "Ship?", &["now", "later"])
        ]),
    );
    let ds = h.call(
        "alice",
        "lawh.decisions",
        json!({"workspace": ws, "page": "plan"}),
    );
    let by_key = |k: &str| {
        ds["decisions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["key"] == k)
            .unwrap()
            .clone()
    };
    let (go, ship) = (by_key("go"), by_key("ship"));
    // Two answers to `go`: only the current one goes up. A notes-only answer to `ship`: nothing.
    h.call("alice", "lawh.decision_answer", json!({"workspace": ws, "decision_id": go["decisionId"], "revision": 1, "option_id": "yes", "expected_seq": 0}));
    h.call("alice", "lawh.decision_answer", json!({"workspace": ws, "decision_id": go["decisionId"], "revision": 1, "option_id": "no", "expected_seq": 1}));
    h.call("alice", "lawh.decision_answer", json!({"workspace": ws, "decision_id": ship["decisionId"], "revision": 1, "notes": "Thinking", "expected_seq": 0}));
    h.call(
        "alice",
        "lawh.comment_post",
        json!({"workspace": ws, "page": "plan", "body": "Before signing in", "client_id": "c-early"}),
    );
    assert!(h
        .lawh
        .hosted_next_ops(&ws, 8)
        .unwrap_or_default()
        .is_empty());

    h.lawh.hosted_link("alice", REMOTE, ME).unwrap();
    let ops = h.lawh.hosted_next_ops(&ws, 16).unwrap();
    assert_eq!(
        ops.iter().map(|o| o.kind.as_str()).collect::<Vec<_>>(),
        ["publish", "answer", "comment"]
    );
    assert_eq!(ops[1].body["optionId"], "no");
    assert_eq!(ops[2].body["body"], "Before signing in");
    assert!(ops[1].op_key.starts_with(&format!("ans-{REMOTE}-")));
    assert!(ops[2].op_key.starts_with(&format!("cmt-{REMOTE}-")));

    let mut fake = Fake::default();
    sync(&h, &mut fake, &ws);
    assert_eq!(fake.answer_seq["default/plan/go"], 1);
    assert_eq!(status(&h)["pending"], 0);
    // Linking again backfills nothing more.
    h.lawh.hosted_link("alice", REMOTE, ME).unwrap();
    assert!(h.lawh.hosted_next_ops(&ws, 8).unwrap().is_empty());
}

/// Synthetic computer for the minimiser: a home folder, an environment value and a context
/// folder that exist only in this test.
fn minimizing_h() -> (H, String, String, String) {
    let home = format!("/{}/{}", concat!("Us", "ers"), "pat-example");
    let env_value = "build-runner-7f3a9c2e41";
    let context = format!("{home}/.tamma/state/context");
    let h = H::new().with_minimizer(tamma_lawh::Minimizer::new(
        vec![home.clone()],
        vec![env_value.to_owned(), "short".to_owned()],
        Some(context.clone().into()),
    ));
    (h, home, env_value.to_owned(), context)
}

#[test]
fn home_paths_env_values_and_context_store_content_never_go_up() {
    let (h, home, env_value, context) = minimizing_h();
    let ws = h.personal("alice");
    h.lawh.hosted_link("alice", REMOTE, ME).unwrap();
    let html = format!(
        "<!doctype html><html><body><h1 id=\"top\">Plan</h1>\
         <p>Built in {home}/code/app with runner {env_value}.</p>\
         <!-- tamma:context --><p>turn output zebra-context-line</p><!-- /tamma:context -->\
         <p>Segment at {context}/segments/0001.seg</p><p>short stays</p></body></html>"
    );
    h.call(
        "alice",
        "lawh.publish",
        json!({
            "workspace": ws, "project": "default", "page": "plan", "title": "Plan",
            "files": [
                {"path": "index.html", "content": html},
                {"path": "context/turn.md", "content": "turn output copied from the context store"},
            ],
            "decisions": [{"key": "go", "question": format!("Ship {home}/code/app?"), "context": format!("runner {env_value}"), "options": [{"id": "yes", "label": "Yes", "detail": format!("see {home}/notes.md")}]}],
        }),
    );
    h.call(
        "alice",
        "lawh.comment_post",
        json!({"workspace": ws, "page": "plan", "body": format!("Log at {home}/tmp/out.log, token {env_value}"), "client_id": "c1"}),
    );
    let ops = h.lawh.hosted_next_ops(&ws, 8).unwrap();
    assert_eq!(ops.len(), 2);
    let sent = ops.iter().map(|o| o.body.to_string()).collect::<String>();
    let publish = &ops[0].body;
    let paths: Vec<&str> = publish["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["path"].as_str().unwrap())
        .collect();
    assert_eq!(
        paths,
        ["index.html"],
        "files under the context folder are dropped"
    );
    use base64::Engine;
    let page = String::from_utf8(
        base64::engine::general_purpose::STANDARD
            .decode(publish["files"][0]["contentBase64"].as_str().unwrap())
            .unwrap(),
    )
    .unwrap();
    let decoded = format!("{page}{sent}");
    assert!(!decoded.contains(&home), "home folder left the computer");
    assert!(
        !decoded.contains(&env_value),
        "environment value left the computer"
    );
    assert!(
        !decoded.contains("zebra-context-line"),
        "context block left the computer"
    );
    assert!(
        !decoded.contains(&context),
        "context folder left the computer"
    );
    assert!(page.contains("~/code/app") && page.contains("[env]"));
    assert!(page.contains("[context-store content removed]"));
    assert!(
        page.contains("short stays"),
        "short values are not replaced"
    );
    assert!(sent.contains("~/notes.md") && sent.contains("Ship ~/code/app?"));
    assert!(ops[1].body["body"]
        .as_str()
        .unwrap()
        .contains("~/tmp/out.log, token [env]"));
}

#[test]
fn long_logs_and_test_output_are_cut_to_a_bounded_excerpt() {
    let (h, _, _, _) = minimizing_h();
    let ws = h.personal("alice");
    h.lawh.hosted_link("alice", REMOTE, ME).unwrap();
    let log: String = (0..5000)
        .map(|i| format!("test case {i} ... ok\n"))
        .collect();
    let html = format!("<!doctype html><html><body><h1 id=\"top\">Run</h1><pre class=\"log\">{log}</pre><p>after</p></body></html>");
    h.call(
        "alice",
        "lawh.publish",
        json!({
            "workspace": ws, "project": "default", "page": "run", "title": "Run",
            "files": [{"path": "index.html", "content": html}, {"path": "test-output.txt", "content": log}],
        }),
    );
    let ops = h.lawh.hosted_next_ops(&ws, 8).unwrap();
    use base64::Engine;
    let files: BTreeMap<String, String> = ops[0].body["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| {
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(f["contentBase64"].as_str().unwrap())
                .unwrap();
            (
                f["path"].as_str().unwrap().to_owned(),
                String::from_utf8(bytes).unwrap(),
            )
        })
        .collect();
    let max = 2 * tamma_lawh::minimize::LOG_KEEP_BYTES + 200;
    let logged = &files["test-output.txt"];
    assert!(logged.len() <= max, "log excerpt is bounded");
    assert!(
        logged.starts_with("test case 0 ... ok")
            && logged.trim_end().ends_with("test case 4999 ... ok")
    );
    assert!(logged.contains("lines (") && logged.contains("trimmed"));
    let page = &files["index.html"];
    assert!(page.len() <= max + 200, "pre block is bounded");
    assert!(page.contains("test case 4999 ... ok\n</pre><p>after</p>"));
    assert!(!page.contains("test case 2500 ..."));
}
