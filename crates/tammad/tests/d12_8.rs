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

    // 1. Builtin defaults: consent=false, act_enabled=false, P3..P7 all off with deadline 1500ms & retry_budget 1 (P1/P2 disabled).
    let resolved = c.call("config.resolve", json!({})).await.unwrap();
    let decisions = &resolved["value"]["decisions"];
    assert_eq!(decisions["consent"], json!(false));
    assert_eq!(decisions["act_enabled"], json!(false));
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

    // 4. Neighbors stayed off; P4 & P3 hold their exact saved policies; act_enabled toggles cleanly.
    c.call(
        "config.set_local",
        json!({"path": "decisions.act_enabled", "value": true}),
    )
    .await
    .unwrap();
    let bad_act = c
        .call(
            "config.set_local",
            json!({"path": "decisions.act_enabled", "value": "yes"}),
        )
        .await
        .expect_err("non-boolean act_enabled must be rejected");
    assert_eq!(
        bad_act.rpc().and_then(|r| r.kind()),
        Some(ErrorCode::InvalidParams)
    );

    let before_restart = c.call("config.resolve", json!({})).await.unwrap();
    let before_d = &before_restart["value"]["decisions"];
    assert_eq!(before_d["consent"], json!(true));
    assert_eq!(before_d["act_enabled"], json!(true));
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

#[tokio::test]
async fn v0_1_11_upgrade_keeps_p3_p7_and_consent_and_drops_p1_p2_on_save() {
    let home = Home::new();
    let wire = Arc::new(Scripted::new());
    let mut cfg = home.config();
    cfg.connectors.transport = wire.clone();

    // 1. Seed a v0.1.11-shaped global `decisions.toml` with P1–P7 and consent=true,
    //    AND initialize threads.sqlite with persisted v0.1.11 `config_runtime` rows
    //    including `decisions.P1` and `decisions.P2`.
    let daemon_init = tammad::start(cfg.clone()).await.unwrap();
    daemon_init.shutdown().await;

    let threads_db = cfg.threads.root.join("threads.sqlite");
    {
        let conn = rusqlite::Connection::open(&threads_db).unwrap();
        let now = 1_700_000_000_000_i64;
        for (path, val) in [
            ("decisions.consent", json!(true)),
            (
                "decisions.P1",
                json!({"mode": "act", "thresholds": {"propose_work": 0.8}, "deadline_ms": 1500, "retry_budget": 1}),
            ),
            (
                "decisions.P2",
                json!({"mode": "observe", "thresholds": {}, "deadline_ms": 1500, "retry_budget": 1}),
            ),
            (
                "decisions.P3",
                json!({
                    "mode": "recommend",
                    "thresholds": {"small": 0.85, "large": 0.85},
                    "deadline_ms": 1200,
                    "retry_budget": 1,
                    "role_models": {"implementer": {"small": "claude-haiku-4-5", "large": "claude-sonnet-4-5"}}
                }),
            ),
            (
                "decisions.P4",
                json!({"mode": "observe", "thresholds": {}, "deadline_ms": 1400, "retry_budget": 2}),
            ),
            (
                "decisions.P5",
                json!({"mode": "observe", "thresholds": {}, "deadline_ms": 1500, "retry_budget": 1}),
            ),
            (
                "decisions.P6",
                json!({"mode": "off", "thresholds": {}, "deadline_ms": 1500, "retry_budget": 1}),
            ),
            (
                "decisions.P7",
                json!({"mode": "recommend", "thresholds": {}, "deadline_ms": 1300, "retry_budget": 1}),
            ),
        ] {
            conn.execute(
                "INSERT OR REPLACE INTO config_runtime (project_key, path, value, updated_at) VALUES ('global', ?1, ?2, ?3)",
                rusqlite::params![path, val.to_string(), now],
            )
            .unwrap();
        }
    }

    // Also verify a v0.1.11-shaped global decisions.toml file with P1/P2 is accepted cleanly.
    let global_dir = cfg.threads.global_dir.as_ref().unwrap();
    std::fs::create_dir_all(global_dir).unwrap();
    std::fs::write(
        global_dir.join("decisions.toml"),
        r#"consent = true

[P1]
mode = "observe"
thresholds = {}
deadline_ms = 1500
retry_budget = 1

[P2]
mode = "observe"
thresholds = {}
deadline_ms = 1500
retry_budget = 1

[P3]
mode = "off"
thresholds = {}
deadline_ms = 1500
retry_budget = 1

[P4]
mode = "off"
thresholds = {}
deadline_ms = 1500
retry_budget = 1

[P5]
mode = "off"
thresholds = {}
deadline_ms = 1500
retry_budget = 1

[P6]
mode = "off"
thresholds = {}
deadline_ms = 1500
retry_budget = 1

[P7]
mode = "off"
thresholds = {}
deadline_ms = 1500
retry_budget = 1
"#,
    )
    .unwrap();

    // 2. Boot upgraded daemon: `config.resolve` must be valid with P1/P2 stripped and consent + P3–P7 intact.
    let daemon = tammad::start(cfg.clone()).await.unwrap();
    let mut c = client(&daemon).await;
    let resolved = c.call("config.resolve", json!({})).await.unwrap();
    assert_eq!(resolved["valid"], json!(true));
    let d = &resolved["value"]["decisions"];
    assert_eq!(d["consent"], json!(true));
    assert!(d.get("P1").is_none());
    assert!(d.get("P2").is_none());
    assert_eq!(d["P3"]["mode"], json!("recommend"));
    assert_eq!(d["P3"]["deadline_ms"], json!(1200));
    assert_eq!(
        d["P3"]["role_models"]["implementer"]["small"],
        json!("claude-haiku-4-5")
    );
    assert_eq!(d["P4"]["mode"], json!("observe"));
    assert_eq!(d["P4"]["deadline_ms"], json!(1400));
    assert_eq!(d["P4"]["retry_budget"], json!(2));
    assert_eq!(d["P5"]["mode"], json!("observe"));
    assert_eq!(d["P6"]["mode"], json!("off"));
    assert_eq!(d["P7"]["mode"], json!("recommend"));
    assert_eq!(d["P7"]["deadline_ms"], json!(1300));

    // 3. On the next save to any decisions setting, retired P1/P2 rows are dropped from `config_runtime`.
    c.call(
        "config.set_local",
        json!({
            "path": "decisions.P6",
            "value": {"mode": "observe", "thresholds": {}, "deadline_ms": 1500, "retry_budget": 1}
        }),
    )
    .await
    .unwrap();

    // Also check local.toml drops P1/P2 on next save.
    let repo_dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(repo_dir.path().join(".tamma")).unwrap();
    std::fs::write(
        repo_dir.path().join(".tamma/local.toml"),
        r#"[decisions]
consent = true

[decisions.P1]
mode = "observe"
thresholds = {}
deadline_ms = 1500
retry_budget = 1

[decisions.P2]
mode = "observe"
thresholds = {}
deadline_ms = 1500
retry_budget = 1
"#,
    )
    .unwrap();
    c.call(
        "config.set_local",
        json!({
            "repo_path": repo_dir.path().display().to_string(),
            "scope": "local",
            "path": "decisions.P5",
            "value": {"mode": "observe", "thresholds": {}, "deadline_ms": 1500, "retry_budget": 1}
        }),
    )
    .await
    .unwrap();
    let local_toml = std::fs::read_to_string(repo_dir.path().join(".tamma/local.toml")).unwrap();
    assert!(
        !local_toml.contains("P1"),
        "local.toml must drop P1 on save"
    );
    assert!(
        !local_toml.contains("P2"),
        "local.toml must drop P2 on save"
    );
    assert!(local_toml.contains("P5"), "local.toml must keep P5");

    drop(c);
    daemon.shutdown().await;

    // Verify P1/P2 rows were removed from SQLite `config_runtime` while consent + P3–P7 stayed intact.
    let conn = rusqlite::Connection::open(&threads_db).unwrap();
    let mut stmt = conn
        .prepare("SELECT path FROM config_runtime WHERE project_key = 'global' ORDER BY path")
        .unwrap();
    let paths: Vec<String> = stmt
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert!(!paths
        .iter()
        .any(|p| p == "decisions.P1" || p.starts_with("decisions.P1.")));
    assert!(!paths
        .iter()
        .any(|p| p == "decisions.P2" || p.starts_with("decisions.P2.")));
    assert!(paths.iter().any(|p| p == "decisions.consent"));
    assert!(paths.iter().any(|p| p == "decisions.P3"));
    assert!(paths.iter().any(|p| p == "decisions.P6"));

    // Verify `Threads::decision_settings()` returns `Some` with consent=true and all P3–P7 intact.
    let threads =
        tamma_threads::Threads::open(cfg.threads.clone(), tamma_threads::null_sink()).unwrap();
    let settings = threads
        .decision_settings()
        .expect("upgraded v0.1.11 config must produce valid DecisionSettings");
    assert!(settings.consent);
    assert_eq!(
        settings.points["P3"].mode,
        tamma_decide::DecisionMode::Recommend
    );
    assert_eq!(
        settings.points["P4"].mode,
        tamma_decide::DecisionMode::Observe
    );
    assert_eq!(
        settings.points["P6"].mode,
        tamma_decide::DecisionMode::Observe
    );
    assert_eq!(
        settings.points["P7"].mode,
        tamma_decide::DecisionMode::Recommend
    );
    assert!(!settings.points.contains_key("P1"));
    assert!(!settings.points.contains_key("P2"));
}
