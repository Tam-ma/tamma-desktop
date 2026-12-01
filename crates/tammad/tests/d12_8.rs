//! Story D12-8 end-to-end daemon tests over JSON-RPC:
//!
//! 1. Default daemon-wide `decisions` catalog settings (`consent: false`, P1–P7 all `off`).
//! 2. Neighbor-isolated per-point updates via `config.set_local` (omitting `repo_path`),
//!    including P3 `role_models`, generation fencing, validation rejections, and round-trip
//!    persistence across a real daemon restart.
//! 3. Keychain RPC lifecycle (`decision.key.set` / `check` / `clear`) with zero secret
//!    echoing in responses, resolved config, or the event store, and zero outbound HTTP
//!    requests when gates are closed or no evaluation is dispatched.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::Arc;

use common::*;
use serde_json::{json, Value};
use tamma_connectors::{http::HttpResponse, testing::Scripted};
use tamma_core::ErrorCode;

fn has_keychain_unavailable(err: &tammad::ClientError) -> bool {
    err.rpc().is_some_and(|rpc| {
        rpc.kind() == Some(ErrorCode::Internal)
            && rpc.message.contains("OS credential store unavailable")
    })
}

#[tokio::test]
async fn decisions_defaults_validation_fencing_and_restart_round_trip() {
    let home = Home::new();
    let wire = Arc::new(Scripted::new());
    let mut cfg = home.config();
    cfg.connectors.transport = wire.clone();

    let daemon = tammad::start(cfg.clone()).await.unwrap();
    let mut c = client(&daemon).await;

    // 1. Builtin defaults: consent=false, P3..P7 all off with deadline 1500ms & retry_budget 1 (P1/P2 disabled).
    let resolved = c.call("config.resolve", json!({})).await.unwrap();
    let decisions = &resolved["value"]["decisions"];
    assert_eq!(decisions["consent"], json!(false));
    assert!(decisions.get("P1").is_none());
    assert!(decisions.get("P2").is_none());
    for id in ["P3", "P4", "P5", "P6", "P7"] {
        assert_eq!(decisions[id]["mode"], json!("off"), "{id} default mode");
        assert_eq!(decisions[id]["thresholds"], json!({}), "{id} thresholds");
        assert_eq!(decisions[id]["deadline_ms"], json!(1500), "{id} deadline");
        assert_eq!(decisions[id]["retry_budget"], json!(1), "{id} retry budget");
    }

    // 2. Accept consent and enable P4 (observe) + P3 (recommend + thresholds + role_models).
    let consent_res = c
        .call(
            "config.set_local",
            json!({"path": "decisions.consent", "value": true}),
        )
        .await
        .unwrap();
    let gen_after_consent = consent_res["generation"].as_i64().unwrap();

    let p4_res = c
        .call(
            "config.set_local",
            json!({
                "path": "decisions.P4",
                "value": {
                    "mode": "observe",
                    "thresholds": {},
                    "deadline_ms": 1500,
                    "retry_budget": 1
                },
                "expected_generation": gen_after_consent
            }),
        )
        .await
        .unwrap();
    let gen_after_p4 = p4_res["generation"].as_i64().unwrap();
    assert!(gen_after_p4 > gen_after_consent);

    // Stale expected_generation must fail (concurrent editor fencing).
    let stale_err = c
        .call(
            "config.set_local",
            json!({
                "path": "decisions.P5",
                "value": {
                    "mode": "observe",
                    "thresholds": {},
                    "deadline_ms": 1500,
                    "retry_budget": 1
                },
                "expected_generation": gen_after_consent
            }),
        )
        .await
        .expect_err("stale generation must be rejected");
    assert_eq!(
        stale_err.rpc().and_then(|r| r.kind()),
        Some(ErrorCode::Conflict)
    );

    c.call(
        "config.set_local",
        json!({
            "path": "decisions.P3",
            "value": {
                "mode": "recommend",
                "thresholds": { "small": 0.85, "large": 0.85 },
                "deadline_ms": 1200,
                "retry_budget": 1,
                "role_models": {
                    "implementer": {
                        "small": "claude-haiku-4-5",
                        "large": "claude-sonnet-4-5"
                    }
                }
            },
            "expected_generation": gen_after_p4
        }),
    )
    .await
    .unwrap();

    // 3. Invalid updates (including permanently disabled P1 and P2) are rejected and do not corrupt stored config.
    for invalid in [
        json!({"path": "decisions.P1", "value": {"mode": "observe", "thresholds": {}, "deadline_ms": 1500, "retry_budget": 1}}),
        json!({"path": "decisions.P2", "value": {"mode": "observe", "thresholds": {}, "deadline_ms": 1500, "retry_budget": 1}}),
        json!({"path": "decisions.P4", "value": {"mode": "bogus", "thresholds": {}, "deadline_ms": 1500, "retry_budget": 1}}),
        json!({"path": "decisions.P9", "value": {"mode": "observe", "thresholds": {}, "deadline_ms": 1500, "retry_budget": 1}}),
        json!({"path": "decisions.P5", "value": {"mode": "act", "thresholds": {"review_again": 1.5}, "deadline_ms": 1500, "retry_budget": 1}}),
        json!({"path": "decisions.P5", "value": {"mode": "observe", "thresholds": {}, "deadline_ms": 0, "retry_budget": 1}}),
        json!({"path": "decisions.P5", "value": {"mode": "observe", "thresholds": {}, "deadline_ms": 1500, "retry_budget": 1, "unknown": true}}),
        json!({"path": "decisions.P4", "value": {"mode": "observe", "thresholds": {}, "deadline_ms": 1500, "retry_budget": 1, "role_models": {"coder": {"small": "a", "large": "b"}}}}),
    ] {
        assert!(
            c.call("config.set_local", invalid.clone()).await.is_err(),
            "expected validation error for {invalid}"
        );
    }

    // 4. Neighbors stayed off; P4 & P3 hold their exact saved policies.
    let before_restart = c.call("config.resolve", json!({})).await.unwrap();
    let before_d = &before_restart["value"]["decisions"];
    assert_eq!(before_d["consent"], json!(true));
    assert_eq!(before_d["P4"]["mode"], json!("observe"));
    assert_eq!(before_d["P3"]["mode"], json!("recommend"));
    assert_eq!(before_d["P3"]["deadline_ms"], json!(1200));
    assert_eq!(
        before_d["P3"]["role_models"]["implementer"]["small"],
        json!("claude-haiku-4-5")
    );
    for untouched in ["P5", "P6", "P7"] {
        assert_eq!(
            before_d[untouched]["mode"],
            json!("off"),
            "neighbor {untouched} must stay off"
        );
    }

    // 5. Restart the daemon on the same StateRoot and verify everything round-trips.
    drop(c);
    daemon.shutdown().await;

    let daemon2 = tammad::start(cfg).await.unwrap();
    let mut c2 = client(&daemon2).await;
    let after_restart = c2.call("config.resolve", json!({})).await.unwrap();
    assert_eq!(
        after_restart["value"]["decisions"], before_restart["value"]["decisions"],
        "decisions settings must survive daemon restart identically"
    );

    // Revoking consent persists cleanly without altering saved point preferences.
    c2.call(
        "config.set_local",
        json!({"path": "decisions.consent", "value": false}),
    )
    .await
    .unwrap();
    let revoked = c2.call("config.resolve", json!({})).await.unwrap();
    assert_eq!(revoked["value"]["decisions"]["consent"], json!(false));
    assert_eq!(
        revoked["value"]["decisions"]["P4"]["mode"],
        json!("observe")
    );

    assert!(
        wire.requests().is_empty(),
        "settings writes must never contact TypeSafe"
    );

    drop(c2);
    daemon2.shutdown().await;
}

#[tokio::test]
async fn decision_key_rpc_never_echoes_secret_and_respects_gates() {
    let sentinel = "ts_test_sentinel_d12_8_never_leak";
    let home = Home::new();
    let wire = Arc::new(Scripted::new());
    let mut cfg = home.config();
    cfg.connectors.transport = wire.clone();

    let daemon = tammad::start(cfg).await.unwrap();
    let mut c = client(&daemon).await;

    // Empty key is always rejected without touching the keychain.
    let bad = c
        .call("decision.key.set", json!({"key": ""}))
        .await
        .expect_err("empty key must fail");
    assert_eq!(
        bad.rpc().and_then(|r| r.kind()),
        Some(ErrorCode::InvalidParams)
    );

    // Exercise set → check → verify → clear; handle headless CI environments without an OS secret service.
    match c.call("decision.key.set", json!({"key": sentinel})).await {
        Ok(set_resp) => {
            assert_eq!(set_resp, json!({"present": true, "last4": "leak"}));
            assert!(
                !set_resp.to_string().contains(sentinel),
                "set response must never echo the key"
            );

            let check_resp = c.call("decision.key.check", json!({})).await.unwrap();
            assert_eq!(check_resp, json!({"present": true, "last4": "leak"}));
            assert!(
                !check_resp.to_string().contains(sentinel),
                "check response must never echo the key"
            );
            assert!(
                wire.requests().is_empty(),
                "set and check must make zero outbound TypeSafe requests"
            );

            // Explicit verify sends a free GET /v1/models request (never /v1/systemone).
            wire.on(
                "GET",
                "/v1/models",
                HttpResponse::json(200, &json!({"data": []})),
            );
            let valid_resp = c.call("decision.key.verify", json!({})).await.unwrap();
            assert_eq!(valid_resp, json!({"valid": true, "status": "valid"}));
            assert!(!valid_resp.to_string().contains(sentinel));

            wire.on("GET", "/v1/models", HttpResponse::new(401, "{}"));
            let rejected_resp = c.call("decision.key.verify", json!({})).await.unwrap();
            assert_eq!(rejected_resp, json!({"valid": false, "status": "rejected"}));
            assert!(!rejected_resp.to_string().contains(sentinel));

            let reqs = wire.requests();
            assert_eq!(reqs.len(), 2);
            assert!(reqs
                .iter()
                .all(|r| r.method == "GET" && r.url == "https://api.typesafe.ai/v1/models"));

            let resolved = c.call("config.resolve", json!({})).await.unwrap();
            assert!(
                !resolved.to_string().contains(sentinel),
                "resolved config must never contain the key"
            );

            let replay: Value = c
                .call("events.replay", json!({"after_seq": 0, "limit": 500}))
                .await
                .unwrap();
            assert!(
                !replay.to_string().contains(sentinel),
                "event store must never contain the key"
            );

            let clear_resp = c.call("decision.key.clear", json!({})).await.unwrap();
            assert_eq!(clear_resp, json!({"present": false, "last4": null}));

            let after_clear = c.call("decision.key.check", json!({})).await.unwrap();
            assert_eq!(after_clear, json!({"present": false, "last4": null}));

            let missing_verify = c.call("decision.key.verify", json!({})).await.unwrap();
            assert_eq!(missing_verify, json!({"valid": false, "status": "missing"}));
            assert_eq!(
                wire.requests().len(),
                2,
                "verify with no key must not make HTTP calls"
            );
        }
        Err(err) if has_keychain_unavailable(&err) => {
            // Headless environment with no OS keychain service: error must never echo the secret.
            assert!(
                !err.to_string().contains(sentinel),
                "keychain error must never echo the key"
            );
            assert!(
                wire.requests().is_empty(),
                "no outbound TypeSafe requests when keychain unavailable"
            );
        }
        Err(other) => panic!("unexpected decision.key.set error: {other}"),
    }

    drop(c);
    daemon.shutdown().await;
}
