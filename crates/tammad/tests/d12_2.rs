//! Exercise the replay boundary independently of the point owners' workflow hooks.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
mod common;

use common::{client, submit_params, Home};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use tamma_core::CommandId;
use tamma_decide::{
    DecisionEngine, DecisionMode, DecisionPoint, DecisionState, NotificationClass,
    NotificationState, RulesEngine,
};

#[tokio::test]
async fn shadow_batches_survive_paged_replay_with_their_operation_ids() {
    let home = Home::new();
    let daemon = home.start().await;
    let mut client = client(&daemon).await;
    let state = DecisionState::Notification(NotificationState {
        event_class: NotificationClass::Finished,
    });
    let mut expected = BTreeMap::new();
    let mut events = Vec::new();
    for id in tamma_decide::POINT_IDS {
        let operation = uuid::Uuid::now_v7();
        let mut point = DecisionPoint::new(id);
        point.mode = DecisionMode::Observe;
        point.correlation_id = Some(operation);
        let mut payload = json!(RulesEngine.evaluate(&point, &state));
        payload["mode"] = json!(point.mode);
        payload["kind"] = json!(tamma_decide::DECISION_EVALUATED);
        events.push(json!({"type": tamma_decide::DECISION_EVENT_TYPE,
            "correlation_id": operation, "payload": payload}));
        expected.insert(operation.to_string(), id);
    }
    client
        .call(
            "command.submit",
            submit_params(CommandId::generate(), json!(events)),
        )
        .await
        .unwrap();
    let mut cursor = json!("0");
    loop {
        let page = client
            .call("events.replay", json!({"after_seq":cursor,"limit":2}))
            .await
            .unwrap();
        for event in page["events"].as_array().unwrap() {
            if event["type"] == tamma_decide::DECISION_EVENT_TYPE {
                let point = expected
                    .remove(event["correlation_id"].as_str().unwrap())
                    .unwrap();
                assert_eq!(event["payload"]["point_id"], Value::from(point));
                assert_eq!(event["payload"]["chosen_action"], "baseline");
            }
        }
        if page["has_more"] == false {
            break;
        }
        assert_ne!(cursor, page["next_after_seq"]);
        cursor = page["next_after_seq"].clone();
    }
    daemon.shutdown().await;
    assert!(expected.is_empty());
}
