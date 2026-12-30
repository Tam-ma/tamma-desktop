//! Live HTTP integration tests against an in-process mock server behaving like today's live
//! gateway (unknown field on `/v1/workflows/active` -> 400, no `blocks_v1` in capabilities,
//! 404 on `/v1/runs/*`), plus rollback, unreadable capabilities, 503, and 404-after-sent tests.
#![allow(clippy::disallowed_types, clippy::unwrap_used, clippy::expect_used)]

use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::sync::Arc;

use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use tamma_brain_client::blocks_v1::{
    BlocksV1Client, RunsCallOutcome, RunsReportRequest, RunsStartOutcome, RunsStartRequest,
    RunsWhereRequest, ServerBlocksSupport,
};
use tamma_brain_client::protocol::ActiveRunsRequest;

/// Server mode toggleable live to simulate upgrade/rollback/unreadable capabilities.
/// 0 = legacy server (no blocks_v1 in capabilities, 400 on unknown active fields, 404 on /v1/runs/*)
/// 1 = blocks_v1 server (advertises blocks_v1, accepts blocks_v1+computer, serves /v1/runs/*)
/// 2 = unreadable capabilities (500 on /v1/capabilities)
/// 3 = blocks_v1 switched off (503 on /v1/runs/start)
struct MockState {
    mode: AtomicU8,
    report_count: AtomicUsize,
}

async fn spawn_mock_gateway(state: Arc<MockState>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let st = Arc::clone(&state);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 16 * 1024];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                if n == 0 {
                    return;
                }
                let raw = String::from_utf8_lossy(&buf[..n]);
                let first_line = raw.lines().next().unwrap_or("");
                let mut parts = first_line.split_whitespace();
                let _method = parts.next().unwrap_or("");
                let path = parts.next().unwrap_or("");
                let body_str = raw.split("\r\n\r\n").nth(1).unwrap_or("");
                let mode = st.mode.load(Ordering::SeqCst);

                let (status, resp_body) = match path {
                    "/v1/capabilities" => match mode {
                        0 => (200, json!({"capabilities": ["reads_stages"]}).to_string()),
                        1 => (
                            200,
                            json!({"capabilities": ["reads_stages", "blocks_v1"]}).to_string(),
                        ),
                        2 => (500, "internal error".to_owned()),
                        _ => (200, json!({"capabilities": ["reads_stages"]}).to_string()),
                    },
                    "/v1/workflows/active" => {
                        let parsed: Value =
                            serde_json::from_str(body_str).unwrap_or_else(|_| json!({}));
                        let obj = parsed.as_object().cloned().unwrap_or_default();
                        if mode != 1 {
                            // Live gateway rejects any field outside device_id/thread_id/project_id
                            // with HTTP 400!
                            let has_unknown = obj.keys().any(|k| {
                                !matches!(k.as_str(), "device_id" | "thread_id" | "project_id")
                            });
                            if has_unknown {
                                (400, json!({"code": "unknown_field"}).to_string())
                            } else {
                                (
                                    200,
                                    json!({"runs": [{"run_id": "legacy-run-1"}]}).to_string(),
                                )
                            }
                        } else {
                            (
                                200,
                                json!({
                                    "runs": [{"run_id": "legacy-run-1"}],
                                    "blocks_v1_runs": [{"run_id": "blk-run-1"}]
                                })
                                .to_string(),
                            )
                        }
                    }
                    "/v1/runs/start" => match mode {
                        0 => (404, "not found".to_owned()),
                        1 => (200, json!({"run_id": "blk-run-1", "number": 1}).to_string()),
                        3 => (503, "temporarily unavailable".to_owned()),
                        _ => (404, "not found".to_owned()),
                    },
                    "/v1/runs/report" => {
                        if mode == 1 {
                            st.report_count.fetch_add(1, Ordering::SeqCst);
                            (
                                200,
                                json!({"run_id": "blk-run-1", "ended": "completed"}).to_string(),
                            )
                        } else {
                            (404, "not found".to_owned())
                        }
                    }
                    "/v1/runs/where" => {
                        if mode == 1 {
                            (200, json!({"run_id": "blk-run-1", "number": 1}).to_string())
                        } else {
                            (404, "not found".to_owned())
                        }
                    }
                    _ => (404, "not found".to_owned()),
                };

                let resp = format!(
                    "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                    resp_body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });
    format!("http://{addr}")
}

#[tokio::test]
async fn old_server_compatibility_rollback_unreadable_caps_503_and_404_after_sent() {
    let state = Arc::new(MockState {
        mode: AtomicU8::new(0),
        report_count: AtomicUsize::new(0),
    });
    let base_url = spawn_mock_gateway(Arc::clone(&state)).await;

    // Test 1 & 2: Old server rejects unknown fields on `/v1/workflows/active` with 400 and ignores
    // unknown words like `blocks_v1` in `X-Tamma-Client-Capabilities`.
    let client = BlocksV1Client::new(base_url, Some("reads_stages,blocks_v1".into()));
    let cap0 = client.probe_server_capabilities().await;
    assert_eq!(cap0, ServerBlocksSupport::NotSupported);

    let active_req = ActiveRunsRequest {
        device_id: Some("dev-1".into()),
        thread_id: Some("thr-1".into()),
        project_id: Some("proj-1".into()),
    };
    let legacy_active = client
        .active_runs_gated(&active_req, cap0, "comp-1")
        .await
        .expect("old /v1/workflows/active must succeed without blocks_v1/computer");
    assert_eq!(legacy_active["runs"][0]["run_id"], json!("legacy-run-1"));

    // Test 3: On an old server, `/v1/runs/start` returns 404 without a code:
    // - If NEVER sent before (`was_ever_sent = false`) -> `FallBackToOldWay`.
    // - If ALREADY sent before (`was_ever_sent = true`, lost answer) -> `RetryAskAgain`!
    let start_req = RunsStartRequest {
        run_id: "blk-run-1".into(),
        computer: "comp-1".into(),
        flow: "demo".into(),
        inputs: json!({}),
    };
    assert_eq!(
        client.start_run(&start_req, false).await,
        RunsStartOutcome::FallBackToOldWay
    );
    assert_eq!(
        client.start_run(&start_req, true).await,
        RunsStartOutcome::RetryAskAgain
    );

    // Server switched off `blocks_v1` (503) -> ALWAYS `RetryAskAgain` (never falls back to old way).
    state.mode.store(3, Ordering::SeqCst);
    assert_eq!(
        client.start_run(&start_req, false).await,
        RunsStartOutcome::RetryAskAgain
    );
    assert_eq!(
        client.start_run(&start_req, true).await,
        RunsStartOutcome::RetryAskAgain
    );

    // Test 4: Server upgraded to `blocks_v1` (mode 1) -> run opens -> server rolled back (mode 0)
    // -> capabilities re-read per connection detect rollback -> server upgraded again (mode 1) ->
    // `where` and `report` resume cleanly and report is sent ONCE.
    state.mode.store(1, Ordering::SeqCst);
    assert_eq!(
        client.probe_server_capabilities().await,
        ServerBlocksSupport::Supported
    );
    assert!(matches!(
        client.start_run(&start_req, false).await,
        RunsStartOutcome::Block(_)
    ));

    // Roll back to old server: fresh probe sees NotSupported immediately (never cached forever).
    state.mode.store(0, Ordering::SeqCst);
    assert_eq!(
        client.probe_server_capabilities().await,
        ServerBlocksSupport::NotSupported
    );

    // Upgrade back to blocks_v1 server: `where` and `report` succeed once.
    state.mode.store(1, Ordering::SeqCst);
    assert_eq!(
        client.probe_server_capabilities().await,
        ServerBlocksSupport::Supported
    );
    assert!(matches!(
        client
            .where_is_run(&RunsWhereRequest {
                run_id: "blk-run-1".into(),
            })
            .await,
        RunsCallOutcome::Ok(_)
    ));
    assert!(matches!(
        client
            .report_block(&RunsReportRequest {
                computer: "comp-1".into(),
                run_id: "blk-run-1".into(),
                flow: "demo".into(),
                version: "1.0.0".into(),
                block: "b1".into(),
                number: 1,
                result: "done".into(),
                state: json!({}),
            })
            .await,
        RunsCallOutcome::Ok(_)
    ));
    assert_eq!(state.report_count.load(Ordering::SeqCst), 1);

    // Test 5: Unreadable capabilities (500) -> `Unreadable` (treated as "doesn't know it" for new
    // starts, and `/v1/workflows/active` omits `blocks_v1` and `computer`).
    state.mode.store(2, Ordering::SeqCst);
    let cap_err = client.probe_server_capabilities().await;
    assert_eq!(cap_err, ServerBlocksSupport::Unreadable);
    let active_while_unreadable = client
        .active_runs_gated(&active_req, cap_err, "comp-1")
        .await
        .expect("legacy active runs still succeeds when capabilities are unreadable");
    assert_eq!(
        active_while_unreadable["runs"][0]["run_id"],
        json!("legacy-run-1")
    );
}
