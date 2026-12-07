#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
mod common;

use common::{client, stdout_json, tamma_async, Home};
use serde_json::json;
use tamma_core::CommandId;

#[tokio::test]
async fn exports_selected_observe_batches_without_identifiers_or_text() {
    let home = Home::new();
    let daemon = home.start().await;
    let mut c = client(&daemon).await;
    let op = CommandId::generate().to_string();
    let payload = json!({"point_id":"P4","mode":"observe","chosen_action":"baseline",
        "model":"jev-1.14.0","input_tokens":400,"latency_ms":195,"fallback_reason":null,
        "answers":{"private-question":{"type":"choice","choice":"private-option","confidence":1.0,
        "probabilities":{"private-option":1.0}}},"option_order":{"private-question":["private-option"]},
        "inputs_hash":"private-hash"});
    c.call(
        "command.submit",
        json!({"command_id":CommandId::generate().to_string(),"events":[
            {"type":"DECISION.EVALUATE.COMPLETED","correlation_id":op,"payload":payload},
            {"type":"DECISION.EVALUATE.COMPLETED","payload":payload}
        ]}),
    )
    .await
    .unwrap();
    let index = home.path().join("index.json");
    std::fs::write(
        &index,
        json!([{"operation_id":op,"run":1,"project":1,"generation":0,"phase":1,
        "point":"P4","baseline":"run","heldout":true}])
        .to_string(),
    )
    .unwrap();
    let path = index.to_str().unwrap();
    let denied = tamma_async(home.path(), &["export-decisions", "--index", path]).await;
    assert!(!denied.status.success());
    let out = tamma_async(
        home.path(),
        &["--json", "export-decisions", "--index", path, "--consent"],
    )
    .await;
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let bundle = &stdout_json(&out)["dataset"];
    assert!(!bundle.to_string().contains("private-"));
    assert!(!bundle.to_string().contains(&op));
    let events = bundle["pages"][0]["events"].as_array().unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["payload"]["answers"]["q1"]["choice"], "o1");
    assert_eq!(
        events[0]["correlation_id"],
        bundle["cases"][0]["operation_id"]
    );
    daemon.shutdown().await;
}
