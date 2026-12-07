//! Lawh is only for people signed in with a Tamma account.
//!
//! * Signed out: every `lawh.*` call is refused with `LAWH.SIGNED_OUT` (Desktop hides the
//!   Decisions tab and answers decisions inline through `task.respond`); `lawh.hosted_status`
//!   still answers so Desktop can tell.
//! * Signed in but not opted in (the default): still no Lawh (`LAWH.NOT_ENABLED`) and nothing
//!   is sent; the status says `optedIn: false`.
//! * Opted in: local Lawh works, and hosted requests carry the stored seat plus a DPoP proof
//!   from this device's key, bound to the request path and the seat. Opting out stops it again.
#![allow(clippy::disallowed_types)]
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::{Arc, Mutex};

use common::*;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn seat() -> String {
    // Throwaway, unsigned seat-shaped value made fresh for this run.
    let claims = tamma_brain_client::device::b64e(
        json!({"seat_tier": "pro", "tid": "tenant-1", "sub": uuid::Uuid::new_v4().to_string()})
            .to_string()
            .as_bytes(),
    );
    ["h.", claims.as_str(), ".s"].concat()
}

/// Records the request head of every connection and answers 401.
async fn recorder() -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    let heads = Arc::new(Mutex::new(Vec::new()));
    let h = heads.clone();
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let mut buf = vec![0u8; 16384];
            let n = sock.read(&mut buf).await.unwrap_or(0);
            h.lock()
                .unwrap()
                .push(String::from_utf8_lossy(&buf[..n]).to_string());
            let body = r#"{"error":"UNAUTHENTICATED"}"#;
            let resp = format!("HTTP/1.1 401 X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len());
            let _ = sock.write_all(resp.as_bytes()).await;
        }
    });
    (origin, heads)
}

fn code(e: &tammad::ClientError) -> Value {
    e.rpc()
        .and_then(|r| r.data.clone())
        .map(|d| d["code"].clone())
        .unwrap_or(Value::Null)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn lawh_is_only_for_people_signed_in_with_a_tamma_account() {
    let home = Home::new();
    let mut cfg = home.config();
    cfg.lawh_sign_in_required = true;
    let (origin, heads) = recorder().await;
    cfg.lawh_hosted_origin = Some(origin);
    cfg.schedule_tick = None;
    let d = tammad::start(cfg).await.unwrap();
    let mut c = client(&d).await;

    // Signed out: no Lawh at all, and nothing is sent anywhere.
    for (method, params) in [
        ("lawh.workspaces", json!({})),
        ("lawh.inbox", json!({})),
        (
            "lawh.publish",
            json!({"page": "p", "title": "P", "files": []}),
        ),
        ("lawh.hosted_view", json!({"page": "p"})),
        ("lawh.hosted_sync", json!({})),
        ("reading_room.inbox", json!({})),
    ] {
        let e = c.call(method, params).await.unwrap_err();
        assert_eq!(code(&e), "LAWH.SIGNED_OUT", "{method}");
    }
    let status = c.call("lawh.hosted_status", json!({})).await.unwrap();
    assert_eq!(status["signedIn"], false);
    assert_eq!(status["linked"], false);
    assert!(heads.lock().unwrap().is_empty());

    // Signed in: local Lawh works and hosted requests prove the seat with this device's key.
    let seat = seat();
    c.call(
        "brain.auth.set_session",
        json!({"seat_jwt": seat, "auto_register_device": false}),
    )
    .await
    .unwrap();
    // Signed in, hosted Lawh is still off until the person turns it on.
    for (method, params) in [
        ("lawh.workspaces", json!({})),
        ("lawh.hosted_view", json!({"page": "p"})),
        ("lawh.hosted_sync", json!({})),
    ] {
        let e = c.call(method, params).await.unwrap_err();
        assert_eq!(code(&e), "LAWH.NOT_ENABLED", "{method}");
    }
    let status = c.call("lawh.hosted_status", json!({})).await.unwrap();
    assert_eq!(status["signedIn"], true);
    assert_eq!(status["optedIn"], false);
    assert!(
        heads.lock().unwrap().is_empty(),
        "nothing is sent before opt-in"
    );
    let on = c
        .call("lawh.hosted_consent", json!({"enabled": true}))
        .await
        .unwrap();
    assert_eq!(on["optedIn"], true);
    let ws = c.call("lawh.workspaces", json!({})).await.unwrap();
    assert_eq!(ws["workspaces"][0]["kind"], "personal");
    let status = c.call("lawh.hosted_sync", json!({})).await.unwrap();
    assert_eq!(status["signedIn"], true);
    assert_eq!(status["configured"], true);
    assert_eq!(status["syncError"], "LAWH.HOSTED.HTTP_401");

    let head = heads.lock().unwrap()[0].clone();
    assert!(head.starts_with("GET /api/me HTTP/1.1"));
    let header = |name: &str| {
        head.lines()
            .find_map(|l| {
                let (k, v) = l.split_once(':')?;
                k.trim()
                    .eq_ignore_ascii_case(name)
                    .then(|| v.trim().to_owned())
            })
            .unwrap_or_default()
    };
    assert!(
        header("authorization") == format!("Bearer {seat}"),
        "the seat is sent as the bearer"
    );
    assert!(!header("x-tamma-device-key").is_empty());
    let proof = header("dpop");
    let (payload, sig) = proof.split_once('.').unwrap();
    assert!(!sig.is_empty());
    let claims: Value =
        serde_json::from_slice(&tamma_brain_client::device::b64d(payload).unwrap()).unwrap();
    assert_eq!(claims["htm"], "GET");
    assert_eq!(claims["htu"], "/api/me");
    assert!(claims["ath"] == tamma_brain_client::device::access_hash(&seat));

    // Turned off again: Lawh is refused at once and nothing more is sent.
    let sent = heads.lock().unwrap().len();
    let off = c
        .call("lawh.hosted_consent", json!({"enabled": false}))
        .await
        .unwrap();
    assert_eq!(off["optedIn"], false);
    let e = c.call("lawh.inbox", json!({})).await.unwrap_err();
    assert_eq!(code(&e), "LAWH.NOT_ENABLED");
    let status = c.call("lawh.hosted_status", json!({})).await.unwrap();
    assert_eq!(status["optedIn"], false);
    assert_eq!(heads.lock().unwrap().len(), sent);
    d.shutdown().await;
}
