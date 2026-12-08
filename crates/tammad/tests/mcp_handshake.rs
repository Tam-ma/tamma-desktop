//! #677 over the daemon's IPC: `tamma mcp` reports the harness's tool-list handshake with
//! `provider.mcp.handshake`. Only a nonce a running OpenCode attempt armed counts, once; any
//! number of unknown nonces is ignored and can never evict it (no false "tools hidden").
#![allow(clippy::disallowed_types)]
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::*;
use serde_json::{json, Value};
use tamma_providers::driver::{McpServerSpec, TurnOutcome, TurnRequest};
use tamma_providers::drivers::ScriptedFactory;
use tamma_providers::mcp_visibility::HANDSHAKE_ENV;
use tamma_providers::{AmbientEnv, HubConfig};
use tammad::RunningDaemon;

async fn start(home: &Home, factory: &Arc<ScriptedFactory>) -> RunningDaemon {
    let mut config = home.config();
    config.inject_tamma_mcp = false;
    config.providers = HubConfig {
        providers_dir: home.root.path().join("providers"),
        factory: factory.clone(),
        clock: Arc::new(tamma_providers::clock::SystemClock),
        ambient: AmbientEnv::Fixed(vec![("PATH".into(), "/usr/bin:/bin".into())]),
        default_mcp_servers: vec![McpServerSpec::new("tamma", "/opt/tamma/bin/tamma").arg("mcp")],
        secrets: None,
        env_secrets: Arc::new(tamma_providers::env_secrets::NoKeychain),
        sign_in_keychain: Arc::new(tamma_providers::sign_ins::NoKeychainItems),
    };
    tammad::start(config).await.unwrap()
}

fn done() -> TurnOutcome {
    serde_json::from_value(json!({"output": "done"})).unwrap()
}

fn nonce_of(req: &TurnRequest) -> String {
    req.mcp_servers
        .iter()
        .find(|s| s.name == "tamma")
        .and_then(|s| s.env.get(HANDSHAKE_ENV))
        .expect("the OpenCode attempt's tamma server carries a handshake nonce")
        .clone()
}

async fn run_turn(c: &mut tammad::Client, wf: &str) -> Value {
    c.call(
        "provider.turn.run",
        json!({"workflow_id": wf, "project_id": "oc", "input": "work"}),
    )
    .await
    .unwrap()
}

async fn tools_hidden(c: &mut tammad::Client) -> Value {
    c.call("provider.quota.snapshot", json!({"instance_id": "oc"}))
        .await
        .unwrap()["accounts"][0]["tools_hidden"]
        .clone()
}

#[tokio::test]
async fn an_armed_handshake_counts_once_and_unknown_nonces_cannot_evict_it() {
    let home = Home::new();
    let factory = ScriptedFactory::new();
    let daemon = start(&home, &factory).await;
    let mut c = client(&daemon).await;
    c.call(
        "provider.account.register",
        json!({"instance_id": "oc", "driver": "opencode", "account": "oc", "models": ["m"]}),
    )
    .await
    .unwrap();
    c.call(
        "provider.routing.chain.set",
        json!({"chain": {"id": "oc-chain", "scope": {"project": "oc", "role": "orchestrator"},
               "entries": [{"instance_id": "oc", "model": "m"}]}}),
    )
    .await
    .unwrap();

    // An unknown nonce is accepted and ignored.
    c.call(
        "provider.mcp.handshake",
        json!({"nonce": "never-armed", "tools": 3}),
    )
    .await
    .unwrap();

    // Turn 1: OpenCode never asks `tamma mcp` for its tools (one miss is not enough).
    factory.account("oc").next_turn_from(|_| done());
    run_turn(&mut c, "wf-1").await;
    assert!(tools_hidden(&mut c).await.is_null());

    // Turn 2: the harness lists Tamma's tools, then a local caller floods unknown nonces
    // while the attempt is still running. The real report must survive.
    let (armed_tx, armed_rx) = mpsc::channel::<String>();
    let (go_tx, go_rx) = mpsc::channel::<()>();
    let go_rx = Arc::new(Mutex::new(go_rx));
    factory.account("oc").next_turn_from(move |req| {
        armed_tx.send(nonce_of(req)).unwrap();
        go_rx
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(30))
            .unwrap();
        done()
    });
    let mut runner = client(&daemon).await;
    let turn = tokio::spawn(async move { run_turn(&mut runner, "wf-2").await });
    let nonce = tokio::task::spawn_blocking(move || armed_rx.recv_timeout(WAIT).unwrap())
        .await
        .unwrap();
    c.call(
        "provider.mcp.handshake",
        json!({"nonce": nonce, "tools": 14}),
    )
    .await
    .unwrap();
    // Single use: a second report for the same nonce changes nothing.
    c.call(
        "provider.mcp.handshake",
        json!({"nonce": nonce, "tools": 0}),
    )
    .await
    .unwrap();
    for i in 0..1_100 {
        c.call(
            "provider.mcp.handshake",
            json!({"nonce": format!("bogus-{i}"), "tools": 1}),
        )
        .await
        .unwrap();
    }
    go_tx.send(()).unwrap();
    turn.await.unwrap();
    // Listed: the miss count starts over, so the account is not marked.
    assert!(tools_hidden(&mut c).await.is_null());

    // Turn 3 misses again: still only one miss in a row.
    factory.account("oc").next_turn_from(|_| done());
    run_turn(&mut c, "wf-3").await;
    assert!(tools_hidden(&mut c).await.is_null());
    // Turn 4 misses too: now it is marked.
    factory.account("oc").next_turn_from(|_| done());
    run_turn(&mut c, "wf-4").await;
    assert_eq!(tools_hidden(&mut c).await["reason"], "never_listed");

    // A malformed report is refused.
    assert!(c
        .call("provider.mcp.handshake", json!({"tools": 1}))
        .await
        .is_err());
    daemon.shutdown().await;
}
