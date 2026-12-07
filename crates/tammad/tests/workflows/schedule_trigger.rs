use super::*;
use tamma_workflows::schedule::Trigger;

#[tokio::test]
async fn external_triggers_claim_a_single_occurrence_per_delivery() {
    let fx = Fx::new();
    let daemon = fx.start().await;
    let mut c = client(&daemon).await;
    for trigger in [
        Trigger::Cron {
            expr: "0 * * * *".into(),
            tz: "UTC".into(),
        },
        Trigger::File {
            path_glob: "src/*".into(),
        },
        Trigger::Git {
            r#ref: "refs/heads/main".into(),
        },
        Trigger::Webhook { ttl_ms: 1000 },
    ] {
        let kind = match &trigger {
            Trigger::Cron { .. } => "cron",
            Trigger::File { .. } => "file",
            Trigger::Git { .. } => "git",
            Trigger::Webhook { .. } => "webhook",
        };
        call(&mut c, "schedule.create", json!({"schedule_id":kind,"project_id":"fixture","definition_id":"adl.triage","trigger":trigger})).await;
        let delivery = json!({"schedule_id":kind,"source_key":"delivery-1","wait":true});
        if matches!(trigger, Trigger::Cron { .. }) {
            let err = call_err(&mut c, "schedule.trigger", delivery).await;
            assert_eq!(err.kind(), Some(tamma_core::ErrorCode::InvalidParams));
            continue;
        }
        let fired = call(&mut c, "schedule.trigger", delivery.clone()).await;
        assert!(fired["workflow_id"].is_string());
        let replay = call(&mut c, "schedule.trigger", delivery).await;
        assert_eq!(replay["state"], "duplicate");
        assert_eq!(replay["occurrence_id"], fired["occurrence_id"]);
        let history = call(&mut c, "schedule.history", json!({"schedule_id":kind})).await;
        let rows = history["occurrences"].as_array().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["workflow_id"], fired["workflow_id"]);
    }
    daemon.shutdown().await;
}
