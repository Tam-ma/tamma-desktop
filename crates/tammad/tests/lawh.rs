//! Epic D10 release demo over JSON-RPC: an offline Design publication is bound to a workflow
//! acceptance gate, a human answers in Lawh, the daemon restarts before delivery, and the
//! workflow resumes exactly once. Also covers the external Lawh link lifecycle.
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
    inbox["tasks"][0].clone()
}

#[tokio::test]
async fn design_gate_resumes_once_across_restart() {
    let fx = Fx::new();
    let daemon = fx.start().await;
    let mut c = client(&daemon).await;
    let hello = c.ack.clone().unwrap().capabilities.features;
    assert!(hello.iter().any(|f| f == "lawh"), "lawh feature advertised");

    // A workflow waiting on a human acceptance gate.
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
    assert!(task(&mut c, &wf, "pending").await.is_null());
    let gates = call(&mut c, "lawh.gates", json!({})).await;
    assert_eq!(gates["gates"][0]["state"], "consumed", "{gates}");
    let status = call(&mut c, "workflow.status", json!({"workflow_id": wf})).await;
    assert_eq!(status["status"], "completed", "{status}");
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
