//! Wave 14C `brain.*` IPC against a real daemon and a loopback mock Brain: Free mode makes
//! zero requests, Paid mode registers the device and drives a full run with recursive
//! sub-workflows, run status never carries directive content, and the seat value never
//! reaches IPC responses or the event store.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::time::Duration;

use common::*;
use serde_json::{json, Value};
use tamma_brain_client::mock::MockBrain;
use tamma_brain_client::RetryPolicy;
use tammad::{Client, ClientError, RunningDaemon};

const MARKER: &str = "SENTINEL-daemon-5b2e-BRIEF";

async fn daemon(home: &Home) -> RunningDaemon {
    let mut cfg = home.config();
    cfg.brain.url_override = None;
    cfg.brain.retry = RetryPolicy {
        attempts: 2,
        base: Duration::from_millis(5),
        max: Duration::from_millis(20),
    };
    tammad::start(cfg).await.unwrap()
}

fn code_of(e: &ClientError) -> String {
    match e {
        ClientError::Rpc(r) => r
            .data
            .as_ref()
            .and_then(|d| d["code"].as_str())
            .unwrap_or_default()
            .to_owned(),
        other => format!("{other}"),
    }
}

async fn all_events(c: &mut Client) -> String {
    let mut out = String::new();
    let mut after = json!("0");
    loop {
        let page = c
            .call("events.replay", json!({"after_seq": after, "limit": 128}))
            .await
            .unwrap();
        out.push_str(&page["events"].to_string());
        if page["has_more"] != true {
            break;
        }
        after = page["next_after_seq"].clone();
    }
    out
}

fn start_params(wait: bool) -> Value {
    json!({
        "workflow_id": "feature.v1",
        "issue": {"title": "Fix retry loop", "summary": "Backoff never resets", "labels": ["bug"], "language": "rust"},
        "wait": wait,
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn brain_ipc_free_then_paid_full_run() {
    let claims = tamma_brain_client::device::b64e(br#"{"seat_tier":"team"}"#);
    let fixture = ["h.", claims.as_str(), ".s"].concat();
    let mock = MockBrain::start(&fixture, MARKER).await.unwrap();
    let home = Home::new();
    let d = daemon(&home).await;
    let mut c = client(&d).await;

    // ── status: Free by default, no credential fields ────────────────────────────────────
    let st = c.call("brain.status", json!({})).await.unwrap();
    assert_eq!(st["mode"], "free_basic_local");
    assert_eq!(st["tamma_ai_enabled"], false);
    assert_eq!(st["brain_url"], "https://brain.tamma.dev");
    assert_eq!(st["signed_in"], false);
    assert_eq!(st["device_registered"], false);
    assert_eq!(st["seat_tier"], "free");
    assert!(st["device_id"].as_str().unwrap().starts_with("dev-"));
    assert_eq!(st["key_thumbprint"].as_str().unwrap().len(), 43);

    // ── configure validation ─────────────────────────────────────────────────────────────
    let e = c
        .call(
            "brain.configure",
            json!({"brain_url": "http://brain.example.com"}),
        )
        .await
        .unwrap_err();
    assert_eq!(code_of(&e), "BRAIN.INVALID_URL");
    let e = c
        .call(
            "brain.configure",
            json!({"tamma_ai_enabled": true, "workflow": {}}),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(e, ClientError::Rpc(ref r) if r.code == -32602),
        "{e:?}"
    );
    let st = c
        .call("brain.configure", json!({"brain_url": mock.url()}))
        .await
        .unwrap();
    assert_eq!(st["brain_url"], mock.url());
    assert_eq!(st["mode"], "free_basic_local");

    // ── sign in (stored 0600, never echoed) ──────────────────────────────────────────────
    let st = c
        .call(
            "brain.auth.set_session",
            json!({"seat_jwt": fixture, "auto_register_device": true}),
        )
        .await
        .unwrap();
    assert_eq!(st["signed_in"], true);
    assert_eq!(st["seat_tier"], "team");
    assert!(!st.to_string().contains(&fixture));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let meta = std::fs::metadata(home.root.path().join("brain").join("session.dat")).unwrap();
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);
    }

    // ── Free mode: run.start fails locally, zero requests reach the Brain ────────────────
    let e = c
        .call("brain.run.start", start_params(true))
        .await
        .unwrap_err();
    assert_eq!(code_of(&e), "ENTITLEMENT.TAMMA_AI_REQUIRED");
    let e = c
        .call("brain.device.register", json!({}))
        .await
        .unwrap_err();
    assert_eq!(code_of(&e), "ENTITLEMENT.TAMMA_AI_REQUIRED");
    assert_eq!(
        mock.request_count(),
        0,
        "auto-register must not fire in Free mode"
    );

    // ── custom workflow definitions are refused by shape ─────────────────────────────────
    for extra in ["definition", "graph", "steps", "yaml"] {
        let mut p = start_params(true);
        p[extra] = json!({"nodes": []});
        let e = c.call("brain.run.start", p).await.unwrap_err();
        assert!(
            matches!(e, ClientError::Rpc(ref r) if r.code == -32602),
            "{extra}: {e:?}"
        );
    }

    // ── Paid mode ────────────────────────────────────────────────────────────────────────
    let st = c
        .call("brain.configure", json!({"tamma_ai_enabled": true}))
        .await
        .unwrap();
    assert_eq!(st["mode"], "paid_tamma_ai");
    let e = c
        .call("brain.run.start", start_params(true))
        .await
        .unwrap_err();
    assert_eq!(code_of(&e), "BRAIN.DEVICE_NOT_REGISTERED");
    let reg = c
        .call("brain.device.register", json!({"label": "CI runner"}))
        .await
        .unwrap();
    assert_eq!(reg["device_registered"], true);
    assert_eq!(reg["device_id"], st["device_id"]);
    assert_eq!(reg["key_thumbprint"], st["key_thumbprint"]);

    let run = c.call("brain.run.start", start_params(true)).await.unwrap();
    assert_eq!(run["status"], "completed", "{run}");
    assert_eq!(run["children"].as_array().unwrap().len(), 2);
    assert_eq!(run["children_completed"], 2);
    assert!(mock.fan_in_verified());
    let run_id = run["run_id"].as_str().unwrap().to_owned();

    let status = c
        .call("brain.run.status", json!({"run_id": run_id}))
        .await
        .unwrap();
    let text = status.to_string();
    for banned in [
        MARKER,
        "compiled_brief",
        "acceptance_checks",
        "exact_calls",
        "watermark",
        "run_token",
    ] {
        assert!(!text.contains(banned), "{banned} leaked: {text}");
    }
    assert_eq!(status["workflow_id"], "feature.v1");
    assert_eq!(status["pack_version"], "core@2026.11");
    assert!(status["receipt_chain_hash"].as_str().is_some());
    for child in status["children"].as_array().unwrap() {
        assert_eq!(child["parent_run_id"], json!(run_id));
        assert_eq!(child["depth"], 1);
    }
    let list = c
        .call("brain.run.list", json!({"limit": 10}))
        .await
        .unwrap();
    assert_eq!(list["count"], 3);
    let kids = c
        .call("brain.run.list", json!({"parent_run_id": run_id}))
        .await
        .unwrap();
    assert_eq!(kids["count"], 2);
    let cancel = c
        .call("brain.run.cancel", json!({"run_id": run_id}))
        .await
        .unwrap();
    assert_eq!(cancel["cancelled"], false);
    let e = c
        .call("brain.run.status", json!({"run_id": "nope"}))
        .await
        .unwrap_err();
    assert_eq!(code_of(&e), "BRAIN.NOT_FOUND");

    // ── revoke → later calls are refused ─────────────────────────────────────────────────
    let rv = c.call("brain.device.revoke", json!({})).await.unwrap();
    assert_eq!(rv["revoked"], true);
    let st = c.call("brain.status", json!({})).await.unwrap();
    assert_eq!(st["device_registered"], false);

    // ── nothing secret or directive-derived reached the event store ──────────────────────
    let events = all_events(&mut c).await;
    assert!(!events.contains(MARKER));
    assert!(!events.contains(&fixture));

    let st = c.call("brain.auth.clear_session", json!({})).await.unwrap();
    assert_eq!(st["signed_in"], false);
    assert_eq!(st["cleared"], true);
    drop(c);
    d.shutdown().await;

    // Raw bytes of the whole Brain directory never contain the sentinel.
    for entry in std::fs::read_dir(home.root.path().join("brain")).unwrap() {
        let path = entry.unwrap().path();
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(
            bytes
                .windows(MARKER.len())
                .filter(|w| *w == MARKER.as_bytes())
                .count(),
            0,
            "{}",
            path.display()
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hello_advertises_brain_feature() {
    let home = Home::new();
    let d = daemon(&home).await;
    let c = client(&d).await;
    let features = c
        .ack
        .as_ref()
        .map(|a| a.capabilities.features.clone())
        .unwrap_or_default();
    assert!(features.iter().any(|f| f == "brain"), "{features:?}");
    drop(c);
    d.shutdown().await;
}
