//! Epic D10 release demo over JSON-RPC: an offline Design publication is bound to a workflow
//! acceptance gate, a human answers in Lawh, the daemon restarts before delivery, and the
//! workflow resumes exactly once. Also covers the external Lawh link lifecycle.
#![allow(clippy::disallowed_types)]
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use common::*;
use serde_json::{json, Value};
use tamma_workflows::documents::examples::valid_example;
use tamma_workflows::documents::DocumentTypeKey;
use tamma_workflows::ports::{
    RecordingForge, ScriptedAgent, ScriptedChat, ScriptedImplementer, ScriptedRunner,
};
use tamma_workflows::Ports;
use tammad::{Client, RunningDaemon};

struct Fx {
    home: Home,
    agent: Arc<ScriptedAgent>,
    lawh_faults: Arc<tamma_lawh::Faults>,
}

impl Fx {
    fn new() -> Fx {
        Fx {
            home: Home::new(),
            agent: ScriptedAgent::new(),
            lawh_faults: tamma_lawh::Faults::new(),
        }
    }

    async fn start(&self) -> RunningDaemon {
        let mut config = self.home.config();
        config.workflows.ports = Ports {
            agent: self.agent.clone(),
            implementer: ScriptedImplementer::new(),
            runner: ScriptedRunner::new(),
            forge: RecordingForge::new(),
            chat: ScriptedChat::new(),
            workspace: None,
            hub: None,
            ..Ports::with_agent_pids(tamma_core::agent_pids::AgentPidRegistry::new())
        };
        config.workflow_ports_injected = true;
        config.schedule_tick = None;
        config.lawh.faults = self.lawh_faults.clone();
        tammad::start(config).await.unwrap()
    }
}

async fn call(c: &mut Client, method: &str, params: Value) -> Value {
    match c.call(method, params).await {
        Ok(v) => v,
        Err(e) => {
            let stable = e
                .rpc()
                .and_then(|r| r.data.clone())
                .map(|d| d["code"].clone());
            panic!("{method} failed: {stable:?}");
        }
    }
}

async fn store_types(c: &mut Client) -> Vec<String> {
    let mut out = Vec::new();
    let mut after = json!("0");
    loop {
        let page = call(
            c,
            "events.replay",
            json!({"after_seq": after, "limit": 128}),
        )
        .await;
        for e in page["events"].as_array().unwrap() {
            out.push(e["type"].as_str().unwrap().to_owned());
        }
        if page["has_more"] != true {
            return out;
        }
        after = page["next_after_seq"].clone();
    }
}

async fn task(c: &mut Client, workflow: &str, state: &str) -> Value {
    let inbox = call(
        c,
        "task.inbox",
        json!({"workflow_id": workflow, "state": state}),
    )
    .await;
    // The not-done question a finished run may open is not a gate task.
    inbox["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["subject"]["kind"] != "not_done")
        .cloned()
        .unwrap_or(Value::Null)
}

#[tokio::test]
async fn design_gate_resumes_once_across_restart() {
    let fx = Fx::new();
    let daemon = fx.start().await;
    let mut c = client(&daemon).await;
    let hello = c.ack.clone().unwrap().capabilities.features;
    assert!(hello.iter().any(|f| f == "lawh"), "lawh feature advertised");

    // A workflow waiting on a human acceptance gate (dial 40 < doc.accept.plan 45).
    call(&mut c, "governance.dial.set", json!({"value": 40})).await;
    let s = call(
        &mut c,
        "workflow.start",
        json!({"definition_id": "adl.plan", "project_id": "proj"}),
    )
    .await;
    let wf = s["workflow_id"].as_str().unwrap().to_owned();
    let deadline = Instant::now() + Duration::from_secs(10);
    let t = loop {
        let t = task(&mut c, &wf, "pending").await;
        if !t.is_null() || Instant::now() > deadline {
            break t;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert_eq!(t["kind"], "acceptance");

    // Offline Design publication in the caller's personal workspace.
    let doc = json!({
        "document_id": "doc-design-1", "document_type": "design", "schema_version": 1,
        "revision": 1, "digest": "sha256:demo", "checkpoint": "cp-1",
        "body": valid_example(DocumentTypeKey::Design),
    });
    let p = call(
        &mut c,
        "lawh.publish_document",
        json!({"page": "design", "document": doc}),
    )
    .await;
    assert_eq!(p["version"], 1);
    let read = call(&mut c, "reading_room.read", json!({"page": "design"})).await;
    assert!(read["content"].as_str().unwrap().contains("data-lawh-mode"));
    call(&mut c, "lawh.gate_bind", json!({
        "page": "design", "decision_key": "acceptance",
        "workflow_id": wf, "workflow_generation": 1, "bookmark_id": t["bookmark_id"],
        "task_id": t["task_id"], "task_revision": t["revision"],
        "response_map": {"accept": "accept", "request_revision": "request_revision", "reject": "reject"},
    })).await;

    // The human answers; the daemon crashes before delivering the resume.
    let ds = call(&mut c, "lawh.decisions", json!({"page": "design"})).await;
    let acc = ds["decisions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["key"] == "acceptance")
        .unwrap()
        .clone();
    fx.lawh_faults.arm("gate.before_resume", 1);
    let ans = call(&mut c, "lawh.decision_answer", json!({
        "decision_id": acc["decisionId"], "revision": acc["revision"], "option_id": "accept", "expected_seq": 0,
    })).await;
    assert_eq!(ans["settled"], true, "{ans}");
    assert!(
        !task(&mut c, &wf, "pending").await.is_null(),
        "not yet delivered"
    );
    daemon.shutdown().await;

    // Restart: startup recovery drains the gate outbox and resumes the task.
    let daemon = fx.start().await;
    let mut c = client(&daemon).await;
    let resolved = task(&mut c, &wf, "resolved").await;
    assert_eq!(resolved["task_id"], t["task_id"], "resumed at startup");
    assert_eq!(resolved["response"]["decision"], "accept");
    assert!(task(&mut c, &wf, "pending").await.is_null());
    let gates = call(&mut c, "lawh.gates", json!({})).await;
    assert_eq!(gates["gates"][0]["state"], "consumed", "{gates}");
    let status = call(&mut c, "workflow.status", json!({"workflow_id": wf})).await;
    common::assert_ended(&status);
    daemon.shutdown().await;

    // A second restart never resumes again.
    let daemon = fx.start().await;
    let mut c = client(&daemon).await;
    let types = store_types(&mut c).await;
    assert_eq!(
        types.iter().filter(|t| *t == "TASK.GATE.RESOLVED").count(),
        1
    );
    assert_eq!(
        types
            .iter()
            .filter(|t| *t == "READING_ROOM.GATE.RESUMED")
            .count(),
        1
    );
    for ty in [
        "READING_ROOM.VERSION.COMMITTED",
        "READING_ROOM.LOCAL.PUBLISHED",
        "READING_ROOM.DECISION.SETTLED",
        "READING_ROOM.GATE.BOUND",
    ] {
        assert!(types.iter().any(|t| t == ty), "{ty} not in store");
    }
    daemon.shutdown().await;
}

#[tokio::test]
async fn external_link_lifecycle_and_errors() {
    let fx = Fx::new();
    let daemon = fx.start().await;
    let mut c = client(&daemon).await;
    let l = call(&mut c, "lawh.external_link", json!({
        "origin": "https://lawh.example", "credential_ref": "vault:lawh", "project_map": {"remote": "default"},
    })).await;
    let id = l["linkId"].as_str().unwrap().to_owned();
    let links = call(&mut c, "lawh.external_links", json!({})).await;
    assert_eq!(links["links"].as_array().unwrap().len(), 1);
    // SSRF: private and non-HTTPS origins are refused with a stable code.
    for origin in [
        "http://lawh.example",
        "https://127.0.0.1",
        "https://10.0.0.8",
        "https://[::1]",
    ] {
        let e = c
            .call(
                "lawh.external_link",
                json!({"origin": origin, "credential_ref": "vault:x", "project_map": {}}),
            )
            .await
            .unwrap_err();
        let code = e.rpc().and_then(|r| r.data.clone()).unwrap()["code"].clone();
        assert!(
            code.as_str().unwrap().starts_with("LAWH.EXTERNAL."),
            "{origin}: {code}"
        );
    }
    call(&mut c, "lawh.external_unlink", json!({"link_id": id})).await;
    let links = call(&mut c, "lawh.external_links", json!({})).await;
    assert!(links["links"]
        .as_array()
        .unwrap()
        .iter()
        .all(|l| l["state"] != "active"));
    // Unknown resources share one 404 shape over IPC.
    let e = c
        .call(
            "lawh.read",
            json!({"page": "pg_00000000000000000000000000"}),
        )
        .await
        .unwrap_err();
    let r = e.rpc().unwrap();
    assert_eq!(r.code, tamma_core::ErrorCode::NotFound.code());
    assert_eq!(r.data.as_ref().unwrap()["code"], "LAWH.NOT_FOUND");
    daemon.shutdown().await;
}

/// Real-daemon integration test (temp `TAMMA_HOME`):
/// 1. Starts a workflow waiting on a human acceptance gate.
/// 2. Publishes a typed document gating the workflow (`lawh.publish_document` + `lawh.gate_bind`).
/// 3. Queries decisions (`lawh.decisions`) and records a non-settling answer followed by the
///    deciding answer (`lawh.decision_answer`) using the exact host-op payload contract.
/// 4. Asserts a stale CAS call fails with `LAWH.DECISION.SEQ_CONFLICT`.
/// 5. Opens `TAMMA_HOME/lawh/lawh.sqlite` directly to verify persisted decision/answer/gate rows
///    and asserts the gated workflow resumed to `completed`.
#[tokio::test]
async fn decision_vote_and_lock_through_host_op_path_resumes_gated_workflow() {
    let fx = Fx::new();
    let daemon = fx.start().await;
    let mut c = client(&daemon).await;

    // 1. Start a workflow that blocks on a human acceptance gate (dial 40 < doc.accept.plan 45).
    call(&mut c, "governance.dial.set", json!({"value": 40})).await;
    let started = call(
        &mut c,
        "workflow.start",
        json!({"definition_id": "adl.plan", "project_id": "proj"}),
    )
    .await;
    let wf = started["workflow_id"].as_str().unwrap().to_owned();
    let deadline = Instant::now() + Duration::from_secs(10);
    let pending_task = loop {
        let t = task(&mut c, &wf, "pending").await;
        if !t.is_null() || Instant::now() > deadline {
            break t;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert_eq!(pending_task["kind"], "acceptance");

    // 2. Publish a typed Design document using the host-op (`LawhPublishDocument`) shape
    //    and bind its `acceptance` decision to the waiting workflow gate.
    let doc = json!({
        "document_id": "doc-design-host-1",
        "document_type": "design",
        "schema_version": 1,
        "revision": 1,
        "digest": "sha256:0123456789abcdef",
        "title": "Architecture Design",
        "body": valid_example(DocumentTypeKey::Design),
    });
    let pub_out = call(
        &mut c,
        "lawh.publish_document",
        json!({
            "document": doc,
            "destination": "local",
            "idempotency_key": "desktop:doc-design-host-1:1",
        }),
    )
    .await;
    let page_id = pub_out["pageId"].as_str().unwrap().to_owned();
    call(
        &mut c,
        "lawh.gate_bind",
        json!({
            "page": page_id,
            "decision_key": "acceptance",
            "workflow_id": wf,
            "workflow_generation": 1,
            "bookmark_id": pending_task["bookmark_id"],
            "task_id": pending_task["task_id"],
            "task_revision": pending_task["revision"],
            "response_map": {
                "accept": "accept",
                "request_revision": "request_revision",
                "reject": "reject",
            },
        }),
    )
    .await;

    // 3. Query decisions through the host-op (`LawhDecisions` -> `lawh.decisions`) shape.
    let listed = call(&mut c, "lawh.decisions", json!({"page": page_id})).await;
    let acc = listed["decisions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["key"] == "acceptance")
        .unwrap()
        .clone();
    let decision_id = acc["decisionId"].as_str().unwrap().to_owned();
    let revision = acc["revision"].as_i64().unwrap();
    let initial_seq = acc["answerSeq"].as_i64().unwrap();
    assert_eq!(acc["status"], "open");
    assert_eq!(initial_seq, 0);

    // 4. First answer (notes only, non-settling) through `lawh.decision_answer`: persists
    //    without settling or resuming the workflow.
    let note_ans = call(
        &mut c,
        "lawh.decision_answer",
        json!({
            "decision_id": decision_id,
            "revision": revision,
            "notes": "Reviewing options before locking",
            "expected_seq": initial_seq,
            "idempotency_key": "desktop-test-note-1",
        }),
    )
    .await;
    assert_eq!(note_ans["settled"], false, "{note_ans}");
    assert_eq!(note_ans["answerSeq"], 1);
    assert_eq!(note_ans["status"], "open");
    assert!(
        !task(&mut c, &wf, "pending").await.is_null(),
        "workflow remains gated before deciding answer"
    );

    // 5. Stale CAS attempt (`expected_seq: 0`) must fail with Conflict (`LAWH.DECISION.SEQ_CONFLICT`).
    let conflict = c
        .call(
            "lawh.decision_answer",
            json!({
                "decision_id": decision_id,
                "revision": revision,
                "option_id": "accept",
                "expected_seq": 0,
                "idempotency_key": "desktop-test-stale-1",
            }),
        )
        .await
        .unwrap_err();
    let rpc = conflict.rpc().expect("rpc conflict error");
    assert_eq!(rpc.code, tamma_core::ErrorCode::Conflict.code());
    assert_eq!(
        rpc.data.as_ref().unwrap()["code"],
        "LAWH.DECISION.SEQ_CONFLICT"
    );

    // 6. Deciding answer through `lawh.decision_answer` with confirmed `expected_seq: 1`:
    //    settles the decision, drains `WorkflowGateResumer`, and resumes the workflow.
    let final_ans = call(
        &mut c,
        "lawh.decision_answer",
        json!({
            "decision_id": decision_id,
            "revision": revision,
            "option_id": "accept",
            "expected_seq": 1,
            "idempotency_key": "desktop-test-lock-1",
        }),
    )
    .await;
    assert_eq!(final_ans["settled"], true, "{final_ans}");
    assert_eq!(final_ans["status"], "answered");
    assert_eq!(final_ans["effectiveOption"], "accept");
    assert_eq!(final_ans["answerSeq"], 2);
    assert_eq!(final_ans["votes"]["accept"], 1);

    // 7. Verify the gated workflow resumed and completed.
    assert!(
        task(&mut c, &wf, "pending").await.is_null(),
        "acceptance gate task is no longer pending"
    );
    let resolved = task(&mut c, &wf, "resolved").await;
    assert_eq!(resolved["task_id"], pending_task["task_id"]);
    let wf_status = call(&mut c, "workflow.status", json!({"workflow_id": wf})).await;
    common::assert_ended(&wf_status);

    // 8. Verify committed DCB store events came from real Lawh + Workflows (never journal-only).
    let types = store_types(&mut c).await;
    for expected in [
        "READING_ROOM.ANSWER.RECORDED",
        "READING_ROOM.DECISION.SETTLED",
        "READING_ROOM.GATE.RESUMED",
        "TASK.GATE.RESOLVED",
    ] {
        assert!(types.iter().any(|t| t == expected), "{expected} missing");
    }
    assert!(
        !types.iter().any(|t| t == "LAWH.DECISION.VOTED"),
        "journal-only LAWH.DECISION.VOTED must never be emitted"
    );

    // 9. Inspect `TAMMA_HOME/lawh/lawh.sqlite` directly to verify real DB persistence.
    let db_path = fx.home.dir.path().join("lawh").join("lawh.sqlite");
    let conn = rusqlite::Connection::open(&db_path).expect("open lawh.sqlite");
    let (db_status, db_eff, db_seq): (String, Option<String>, i64) = conn
        .query_row(
            "SELECT status, effective_option, answer_seq FROM decisions WHERE decision_id = ?1",
            [&decision_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .expect("decision row in lawh.sqlite");
    assert_eq!(db_status, "answered");
    assert_eq!(db_eff.as_deref(), Some("accept"));
    assert_eq!(db_seq, 2);

    let answer_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM decision_answers WHERE decision_id = ?1",
            [&decision_id],
            |r| r.get(0),
        )
        .expect("decision_answers count");
    assert_eq!(answer_count, 2);

    let gate_state: String = conn
        .query_row(
            "SELECT state FROM gate_bindings WHERE decision_id = ?1",
            [&decision_id],
            |r| r.get(0),
        )
        .expect("gate_bindings row");
    assert_eq!(gate_state, "consumed");

    let (outbox_state, outbox_opt, outbox_resp): (String, String, String) = conn
        .query_row(
            "SELECT o.state, o.option_id, o.response
             FROM gate_outbox o JOIN gate_bindings b ON b.tenant_id = o.tenant_id AND b.binding_id = o.binding_id
             WHERE b.decision_id = ?1",
            [&decision_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .expect("gate_outbox row");
    assert_eq!(outbox_state, "consumed");
    assert_eq!(outbox_opt, "accept");
    assert_eq!(outbox_resp, "accept");

    daemon.shutdown().await;
}

#[tokio::test]
async fn both_spellings_of_every_lawh_route_preserve_workspace_errors() {
    let home = Home::new();
    let daemon = home.start().await;
    let mut c = client(&daemon).await;
    for canonical in tamma_lawh::METHODS {
        let alias = canonical.replacen("lawh.", "reading_room.", 1);
        for method in [*canonical, alias.as_str()] {
            let err = c.call(method, json!({"workspace": []})).await.unwrap_err();
            let rpc = err.rpc().unwrap();
            assert_eq!(
                rpc.kind(),
                Some(tamma_core::ErrorCode::InvalidParams),
                "{method}"
            );
            assert_eq!(
                rpc.data.as_ref().unwrap()["code"],
                "LAWH.REQUEST.INVALID",
                "{method}"
            );
        }
    }
    daemon.shutdown().await;
}
