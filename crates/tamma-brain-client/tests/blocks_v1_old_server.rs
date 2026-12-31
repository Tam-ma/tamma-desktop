//! Live HTTP integration tests against an in-process mock server behaving like today's live
//! gateway (unknown field on `/v1/workflows/active` -> 400, no `blocks_v1` in capabilities,
//! 404 on `/v1/runs/*`), plus:
//! - Hanging server timeout (never hangs forever; returns `RetryAskAgain`)
//! - Redirect to another address (never followed; bearer token must NOT leak there)
//! - HTTP 429 with error code + `Retry-After` on `start` and `report` -> `RetryAskAgain`
//! - HTTP 403 `ENTITLEMENT.TAMMA_AI_REQUIRED` -> `SubscriptionRequired`, then same report again
//! - `/v1/workflows/active` response without `runs` field -> `runs: None` (never empty list)
//! - `can_fall_back_to_old_way` refusing fallback when catalog entry has `form_version`
#![allow(clippy::disallowed_types, clippy::unwrap_used, clippy::expect_used)]

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use tamma_brain_client::blocks_v1::{
    can_fall_back_to_old_way, parse_blocks_v1_200_answer, BlocksV1Client, RequestAuth,
    Runs200Answer, Runs200Endpoint, RunsCallOutcome, RunsReportRequest, RunsStartOutcome,
    RunsStartRequest, RunsWhereRequest, ServerBlocksSupport,
};
use tamma_brain_client::client::HttpSettings;
use tamma_brain_client::protocol::ActiveRunsRequest;

struct MockState {
    mode: AtomicU8,
    report_count: AtomicUsize,
    request_count: AtomicUsize,
    auth_failures: AtomicUsize,
    cap_header_failures: AtomicUsize,
    redirect_target: String,
    redirect_target_hit: AtomicBool,
}

async fn spawn_sink_server(hit_flag: Arc<AtomicBool>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            hit_flag.store(true, Ordering::SeqCst);
            let _ = sock
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}")
                .await;
        }
    });
    format!("http://{addr}")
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
                let method = parts.next().unwrap_or("");
                let path = parts.next().unwrap_or("");
                let expected_dpop = format!("x-tamma-dpop: proof:{method}:{path}");
                let has_bearer = raw
                    .lines()
                    .any(|l| l.eq_ignore_ascii_case("authorization: bearer seat-tok-1"));
                let has_dpop = raw.lines().any(|l| l.eq_ignore_ascii_case(&expected_dpop));
                st.request_count.fetch_add(1, Ordering::SeqCst);
                if !(has_bearer && has_dpop) {
                    st.auth_failures.fetch_add(1, Ordering::SeqCst);
                }
                let body_str = raw.split("\r\n\r\n").nth(1).unwrap_or("");
                let mode = st.mode.load(Ordering::SeqCst);

                // Mode 4: accept connection and hold open for 10s (tests 350ms request timeout).
                if mode == 4 {
                    tokio::time::sleep(Duration::from_secs(10)).await;
                    return;
                }
                // Mode 5: redirect to another address (tests Policy::none(), token must not go there).
                if mode == 5 {
                    let resp = format!(
                        "HTTP/1.1 302 Found\r\nLocation: {}/steal\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        st.redirect_target
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                    return;
                }

                let (status, extra_hdr, resp_body) = match path {
                    "/v1/capabilities" => match mode {
                        0 => (
                            200,
                            "",
                            json!({"capabilities": ["reads_stages"]}).to_string(),
                        ),
                        1 | 6 | 7 | 8 => (
                            200,
                            "",
                            json!({"capabilities": ["reads_stages", "blocks_v1"]}).to_string(),
                        ),
                        2 => (500, "", "internal error".to_owned()),
                        _ => (
                            200,
                            "",
                            json!({"capabilities": ["reads_stages"]}).to_string(),
                        ),
                    },
                    "/v1/workflows/active" => {
                        let cap_line = raw
                            .lines()
                            .find(|l| {
                                l.to_ascii_lowercase()
                                    .starts_with("x-tamma-client-capabilities:")
                            })
                            .unwrap_or("");
                        let has_blocks_cap = cap_line
                            .split(':')
                            .nth(1)
                            .unwrap_or("")
                            .split(',')
                            .any(|t| t.trim() == "blocks_v1");
                        let expect_blocks_cap = mode == 1 || mode == 8;
                        if has_blocks_cap != expect_blocks_cap {
                            st.cap_header_failures.fetch_add(1, Ordering::SeqCst);
                        }
                        if mode == 8 {
                            // Subscription ended: response has `blocks_v1_runs` + `more` and NO `runs` field!
                            (
                                200,
                                "",
                                json!({"blocks_v1_runs": [{"run_id": "blk-run-1"}], "more": false})
                                    .to_string(),
                            )
                        } else {
                            let parsed: Value =
                                serde_json::from_str(body_str).unwrap_or_else(|_| json!({}));
                            let obj = parsed.as_object().cloned().unwrap_or_default();
                            if mode != 1 {
                                let has_unknown = obj.keys().any(|k| {
                                    !matches!(k.as_str(), "device_id" | "thread_id" | "project_id")
                                });
                                if has_unknown {
                                    (400, "", json!({"code": "unknown_field"}).to_string())
                                } else {
                                    (
                                        200,
                                        "",
                                        json!({"runs": [{"run_id": "legacy-run-1"}]}).to_string(),
                                    )
                                }
                            } else {
                                (
                                    200,
                                    "",
                                    json!({
                                        "runs": [{"run_id": "legacy-run-1"}],
                                        "blocks_v1_runs": [{"run_id": "blk-run-1"}],
                                        "more": false
                                    })
                                    .to_string(),
                                )
                            }
                        }
                    }
                    "/v1/runs/start" => match mode {
                        0 => (404, "", "not found".to_owned()),
                        1 => (200, "", sample_block_200().to_string()),
                        3 => (503, "", "temporarily unavailable".to_owned()),
                        6 => (
                            429,
                            "Retry-After: 7\r\n",
                            json!({"code": "rate_limited"}).to_string(),
                        ),
                        7 => (
                            403,
                            "",
                            json!({"code": "ENTITLEMENT.TAMMA_AI_REQUIRED"}).to_string(),
                        ),
                        _ => (404, "", "not found".to_owned()),
                    },
                    "/v1/runs/report" => match mode {
                        1 => {
                            st.report_count.fetch_add(1, Ordering::SeqCst);
                            (200, "", sample_ended_200().to_string())
                        }
                        6 => (
                            429,
                            "Retry-After: 3\r\n",
                            json!({"code": "rate_limited"}).to_string(),
                        ),
                        7 => (
                            403,
                            "",
                            json!({"code": "ENTITLEMENT.TAMMA_AI_REQUIRED"}).to_string(),
                        ),
                        _ => (404, "", "not found".to_owned()),
                    },
                    "/v1/runs/where" => {
                        if mode == 1 {
                            (200, "", sample_block_200().to_string())
                        } else {
                            (404, "", "not found".to_owned())
                        }
                    }
                    _ => (404, "", "not found".to_owned()),
                };

                let resp = format!(
                    "HTTP/1.1 {status} OK\r\n{extra_hdr}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                    resp_body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });
    format!("http://{addr}")
}

#[tokio::test]
async fn old_server_compatibility_timeout_redirect_429_403_and_missing_runs() {
    let sink_hit = Arc::new(AtomicBool::new(false));
    let redirect_target = spawn_sink_server(Arc::clone(&sink_hit)).await;
    let state = Arc::new(MockState {
        mode: AtomicU8::new(0),
        report_count: AtomicUsize::new(0),
        request_count: AtomicUsize::new(0),
        auth_failures: AtomicUsize::new(0),
        cap_header_failures: AtomicUsize::new(0),
        redirect_target,
        redirect_target_hit: AtomicBool::new(false),
    });
    let base_url = spawn_mock_gateway(Arc::clone(&state)).await;

    let fast_settings = HttpSettings {
        connect_timeout: Duration::from_secs(2),
        request_timeout: Duration::from_millis(350),
        allow_insecure_http: false,
    };
    let client = BlocksV1Client::with_http_settings(
        base_url,
        Some("reads_stages".into()),
        1,
        &fast_settings,
    )
    .unwrap()
    .with_auth(RequestAuth {
        bearer_token: Some("seat-tok-1".into()),
        dpop_signer: Some(Arc::new(|method, path| format!("proof:{method}:{path}"))),
        dynamic_auth: None,
    });

    // Test 1 & 2: Old server rejects unknown fields on `/v1/workflows/active` with 400.
    let active_req = ActiveRunsRequest {
        device_id: Some("dev-1".into()),
        thread_id: Some("thr-1".into()),
        project_id: Some("proj-1".into()),
    };
    let (cap0, legacy_active) = client
        .active_runs_fresh(&active_req, "comp-1")
        .await
        .expect("old /v1/workflows/active must succeed without blocks_v1/computer");
    assert_eq!(cap0, ServerBlocksSupport::NotSupported);
    assert_eq!(
        legacy_active.runs.as_ref().unwrap()[0]["run_id"],
        json!("legacy-run-1")
    );

    // Test 3: 404 without code -> FallBackToOldWay only if never sent AND catalog entry has no form_version.
    let start_req = RunsStartRequest {
        run_id: "blk-run-1".into(),
        computer: "comp-1".into(),
        flow: "demo".into(),
        inputs: json!({}),
    };
    let first_404 = client.start_run(&start_req, false).await;
    assert_eq!(first_404, RunsStartOutcome::FallBackToOldWay);
    assert!(can_fall_back_to_old_way(&first_404, false));
    assert!(!can_fall_back_to_old_way(&first_404, true));
    assert_eq!(
        client.start_run(&start_req, true).await,
        RunsStartOutcome::RetryAskAgain {
            retry_after_ms: None
        }
    );

    // 503 -> RetryAskAgain.
    state.mode.store(3, Ordering::SeqCst);
    assert_eq!(
        client.start_run(&start_req, false).await,
        RunsStartOutcome::RetryAskAgain {
            retry_after_ms: None
        }
    );

    // Hanging server (accepts connection, holds 10s) -> must time out via 350ms request_timeout
    // well under 2s and return RetryAskAgain.
    state.mode.store(4, Ordering::SeqCst);
    let t0 = std::time::Instant::now();
    assert_eq!(
        client.start_run(&start_req, false).await,
        RunsStartOutcome::RetryAskAgain {
            retry_after_ms: None
        }
    );
    assert!(
        t0.elapsed() < Duration::from_secs(2),
        "request_timeout must fire before the server closes the hanging socket"
    );

    // Redirect to another address -> NOT followed; bearer token never reaches sink server.
    state.mode.store(5, Ordering::SeqCst);
    assert_eq!(
        client.start_run(&start_req, false).await,
        RunsStartOutcome::RetryAskAgain {
            retry_after_ms: None
        }
    );
    assert!(
        !sink_hit.load(Ordering::SeqCst) && !state.redirect_target_hit.load(Ordering::SeqCst),
        "redirect target must never be contacted"
    );

    // 429 with error code + Retry-After on BOTH `start` and `report` -> RetryAskAgain (NOT Refused).
    state.mode.store(6, Ordering::SeqCst);
    assert_eq!(
        client.start_run(&start_req, false).await,
        RunsStartOutcome::RetryAskAgain {
            retry_after_ms: Some(7_000)
        }
    );
    let report_req = RunsReportRequest {
        computer: "comp-1".into(),
        run_id: "blk-run-1".into(),
        flow: "demo".into(),
        version: "1.0.0".into(),
        block: "b1".into(),
        number: 1,
        result: "done".into(),
        state: json!({}),
    };
    assert_eq!(
        client.report_block(&report_req).await,
        RunsCallOutcome::RetryAskAgain {
            retry_after_ms: Some(3_000)
        }
    );

    // 403 ENTITLEMENT.TAMMA_AI_REQUIRED -> SubscriptionRequired, then same report succeeds after paying.
    state.mode.store(7, Ordering::SeqCst);
    assert_eq!(
        client.report_block(&report_req).await,
        RunsCallOutcome::SubscriptionRequired
    );
    state.mode.store(1, Ordering::SeqCst);
    assert!(matches!(
        client.report_block(&report_req).await,
        RunsCallOutcome::Ok(_)
    ));
    assert_eq!(state.report_count.load(Ordering::SeqCst), 1);

    // List without `runs` field (e.g. after subscription end) -> `runs: None` (never `Some(vec![])`).
    state.mode.store(8, Ordering::SeqCst);
    let (_cap8, no_runs_list) = client
        .active_runs_fresh(&active_req, "comp-1")
        .await
        .unwrap();
    assert_eq!(no_runs_list.runs, None);
    assert_eq!(
        no_runs_list.blocks_v1_runs.as_ref().unwrap()[0]["run_id"],
        json!("blk-run-1")
    );

    // Rollback + where check + unreadable capabilities.
    state.mode.store(1, Ordering::SeqCst);
    assert!(matches!(
        client
            .where_is_run(&RunsWhereRequest {
                run_id: "blk-run-1".into(),
            })
            .await,
        RunsCallOutcome::Ok(_)
    ));
    state.mode.store(2, Ordering::SeqCst);
    let (cap_err, active_while_unreadable) = client
        .active_runs_fresh(&active_req, "comp-1")
        .await
        .unwrap();
    assert_eq!(cap_err, ServerBlocksSupport::Unreadable);
    assert_eq!(
        active_while_unreadable.runs.as_ref().unwrap()[0]["run_id"],
        json!("legacy-run-1")
    );

    // Every request carried valid Bearer + method/path-bound DPoP headers, and every
    // `/v1/workflows/active` call matched the expected `blocks_v1` capability header gating.
    assert!(state.request_count.load(Ordering::SeqCst) >= 12);
    assert_eq!(state.auth_failures.load(Ordering::SeqCst), 0);
    assert_eq!(state.cap_header_failures.load(Ordering::SeqCst), 0);
}

fn sample_block_200() -> Value {
    json!({
        "run_id": "blk-run-1",
        "flow": "sample-flow",
        "version": "1.0.0",
        "number": 1,
        "block": "plan",
        "form_version": "4.0",
        "piece": 1,
        "definition": { "stage_id": "plan" },
        "app_parts": {},
        "ends_as_done": ["done"],
        "parts": {},
        "settings": {},
        "texts": {},
        "state": {},
        "at_limit": []
    })
}

fn sample_ended_200() -> Value {
    json!({
        "run_id": "blk-run-1",
        "flow": "sample-flow",
        "version": "1.0.0",
        "number": 1,
        "ended": "completed",
        "state": {}
    })
}

fn wrong_type_for(v: &Value) -> Value {
    match v {
        Value::String(_) => json!(42),
        Value::Number(_) => json!("not-a-number"),
        Value::Bool(_) => json!("not-a-bool"),
        Value::Array(_) => json!({}),
        Value::Object(_) => json!([]),
        Value::Null => json!(1),
    }
}

#[test]
fn strict_200_answer_parser_rejects_every_missing_null_wrong_type_extra_and_mixed_field() {
    let valid_block = sample_block_200();
    let valid_ended = sample_ended_200();
    let valid_end_ack = json!({
        "run_id": "blk-run-1",
        "ended": "cancelled"
    });
    let valid_list = json!({
        "blocks_v1_runs": [
            {
                "run_id": "blk-run-1",
                "flow": "sample-flow",
                "version": "1.0.0",
                "block": "plan",
                "on_this_computer": true
            },
            {
                "run_id": "blk-damaged-1"
            }
        ],
        "more": false
    });

    // 1. Valid answers pass on their matching endpoints.
    assert!(matches!(
        parse_blocks_v1_200_answer(Runs200Endpoint::Start, &valid_block),
        Ok(Runs200Answer::Block(_))
    ));
    assert!(matches!(
        parse_blocks_v1_200_answer(Runs200Endpoint::Report, &valid_block),
        Ok(Runs200Answer::Block(_))
    ));
    assert!(matches!(
        parse_blocks_v1_200_answer(Runs200Endpoint::Report, &valid_ended),
        Ok(Runs200Answer::Ended(_))
    ));
    assert!(matches!(
        parse_blocks_v1_200_answer(Runs200Endpoint::Where, &valid_block),
        Ok(Runs200Answer::Block(_))
    ));
    assert!(matches!(
        parse_blocks_v1_200_answer(Runs200Endpoint::Where, &valid_ended),
        Ok(Runs200Answer::Ended(_))
    ));
    assert!(matches!(
        parse_blocks_v1_200_answer(Runs200Endpoint::End, &valid_end_ack),
        Ok(Runs200Answer::EndAck { .. })
    ));
    assert!(matches!(
        parse_blocks_v1_200_answer(Runs200Endpoint::OpenRunsList, &valid_list),
        Ok(Runs200Answer::OpenRunsList { .. })
    ));

    // 2. Programmatic mutation of EVERY field on EVERY answer kind:
    //    (a) left out, (b) replaced with null, (c) replaced with another JSON type,
    //    (d) one extra field added.
    let specimens = [
        ("block/start", Runs200Endpoint::Start, &valid_block),
        ("block/report", Runs200Endpoint::Report, &valid_block),
        ("ended/report", Runs200Endpoint::Report, &valid_ended),
        ("ended/where", Runs200Endpoint::Where, &valid_ended),
        ("end_ack/end", Runs200Endpoint::End, &valid_end_ack),
        ("list/open", Runs200Endpoint::OpenRunsList, &valid_list),
    ];

    for (label, ep, base) in specimens {
        let obj = base.as_object().unwrap();
        for (key, orig_val) in obj {
            // (a) Left out
            let mut missing = obj.clone();
            missing.remove(key);
            assert!(
                parse_blocks_v1_200_answer(ep, &Value::Object(missing)).is_err(),
                "{label}: missing `{key}` must be rejected"
            );
            // (b) Null
            let mut nulled = obj.clone();
            nulled.insert(key.clone(), Value::Null);
            assert!(
                parse_blocks_v1_200_answer(ep, &Value::Object(nulled)).is_err(),
                "{label}: null `{key}` must be rejected"
            );
            // (c) Wrong JSON type
            let mut wrong = obj.clone();
            wrong.insert(key.clone(), wrong_type_for(orig_val));
            assert!(
                parse_blocks_v1_200_answer(ep, &Value::Object(wrong)).is_err(),
                "{label}: wrong type for `{key}` must be rejected"
            );
        }
        // (d) One extra unknown field
        let mut extra = obj.clone();
        extra.insert("unexpected_extra_field".into(), json!(true));
        assert!(
            parse_blocks_v1_200_answer(ep, &Value::Object(extra)).is_err(),
            "{label}: extra field must be rejected"
        );
    }

    // 3. Complete block with extra `ended: null` or `ended: "completed"` (mixed kinds) MUST fail!
    let mut block_with_null_ended = valid_block.as_object().unwrap().clone();
    block_with_null_ended.insert("ended".into(), Value::Null);
    assert!(parse_blocks_v1_200_answer(
        Runs200Endpoint::Report,
        &Value::Object(block_with_null_ended)
    )
    .is_err());
    let mut block_with_str_ended = valid_block.as_object().unwrap().clone();
    block_with_str_ended.insert("ended".into(), json!("completed"));
    assert!(parse_blocks_v1_200_answer(
        Runs200Endpoint::Report,
        &Value::Object(block_with_str_ended)
    )
    .is_err());

    // 4. Repeated `start` accepts an `Ended` run (`repeated-start.json`), while cross-endpoint
    //    mismatches MUST fail!
    assert!(matches!(
        parse_blocks_v1_200_answer(Runs200Endpoint::Start, &valid_ended),
        Ok(Runs200Answer::Ended(_))
    ));
    assert!(parse_blocks_v1_200_answer(Runs200Endpoint::Start, &valid_end_ack).is_err());
    assert!(parse_blocks_v1_200_answer(Runs200Endpoint::Report, &valid_end_ack).is_err());
    assert!(parse_blocks_v1_200_answer(Runs200Endpoint::Where, &valid_end_ack).is_err());
    assert!(parse_blocks_v1_200_answer(Runs200Endpoint::End, &valid_block).is_err());
    assert!(parse_blocks_v1_200_answer(Runs200Endpoint::End, &valid_ended).is_err());

    // 5. Mutating every field inside a normal `blocks_v1_runs` item (missing, null, wrong type,
    //    extra) MUST also fail!
    let base_item = valid_list["blocks_v1_runs"][0].as_object().unwrap();
    for (key, orig_val) in base_item {
        for (mut_kind, mutated_item) in [
            ("missing", {
                let mut m = base_item.clone();
                m.remove(key);
                Value::Object(m)
            }),
            ("null", {
                let mut m = base_item.clone();
                m.insert(key.clone(), Value::Null);
                Value::Object(m)
            }),
            ("wrong_type", {
                let mut m = base_item.clone();
                m.insert(key.clone(), wrong_type_for(orig_val));
                Value::Object(m)
            }),
        ] {
            let list_val = json!({ "blocks_v1_runs": [mutated_item], "more": false });
            assert!(
                parse_blocks_v1_200_answer(Runs200Endpoint::OpenRunsList, &list_val).is_err(),
                "list item {mut_kind} `{key}` must be rejected"
            );
        }
    }
    let mut extra_item = base_item.clone();
    extra_item.insert("extra".into(), json!(1));
    assert!(parse_blocks_v1_200_answer(
        Runs200Endpoint::OpenRunsList,
        &json!({ "blocks_v1_runs": [Value::Object(extra_item)], "more": false })
    )
    .is_err());
}

#[test]
fn semantic_200_checks_return_contradiction_card_and_raw_fingerprint_is_canonical() {
    use std::collections::BTreeSet;
    use tamma_brain_client::blocks_v1::{
        check_server_answer_against_local_record, raw_server_fingerprint, AnswerConsistencyOutcome,
        LocalRunExpectation, Runs200Answer,
    };

    // Raw server fingerprint is canonical across key orderings (no private value stored).
    let fp1 = raw_server_fingerprint(&json!({ "b": 2, "a": { "y": "secret", "x": 1 } }));
    let fp2 = raw_server_fingerprint(&json!({ "a": { "x": 1, "y": "secret" }, "b": 2 }));
    assert_eq!(fp1.len(), 64);
    assert_eq!(fp1, fp2);
    assert!(!fp1.contains("secret"));

    let base_block = |block_name: &str, state: Value, at_limit: Value, with_partly: bool| {
        let mut stage = json!({
            "stage_id": "s_write",
            "kind": "task",
            "work": "write_text",
            "options": ["done", "not_allowed"],
            "routes": { "done": { "end": "done" }, "not_allowed": { "end": "stopped" } }
        });
        if with_partly {
            stage["partly"] = json!([]);
        }
        Runs200Answer::Block(json!({
            "run_id": "r1",
            "flow": "demo",
            "version": "1.0.0",
            "number": 2,
            "block": block_name,
            "form_version": "4.0",
            "piece": 1,
            "definition": {
                "stage_id": block_name,
                "routes": {
                    "done": {
                        "loop": "outer_tries",
                        "goto": block_name,
                        "else": { "end": "stopped" }
                    }
                },
                "inside": {
                    "stages": [stage]
                }
            },
            "app_parts": {},
            "ends_as_done": ["done"],
            "parts": {},
            "settings": {},
            "texts": {},
            "state": state,
            "at_limit": at_limit,
        }))
    };

    // 1a. After `stopped`, a new Block is a contradiction (only Ended is allowed).
    let mut routes = serde_json::Map::new();
    routes.insert("done".into(), json!({ "goto": "review" }));
    routes.insert(
        "retry".into(),
        json!({ "reset": ["outer_tries"], "goto": "write" }),
    );
    let exp_stopped = LocalRunExpectation {
        reported_result: Some("stopped".into()),
        reported_block_routes: Some(routes.clone()),
        ..Default::default()
    };
    assert!(matches!(
        check_server_answer_against_local_record(
            &base_block("review", json!({}), json!([]), true),
            &exp_stopped
        ),
        AnswerConsistencyOutcome::ContradictionShowMismatchCard { .. }
    ));
    assert_eq!(
        check_server_answer_against_local_record(
            &Runs200Answer::Ended(json!({
                "run_id": "r1", "flow": "demo", "version": "1.0.0",
                "number": 1, "ended": "stopped", "state": {}
            })),
            &exp_stopped
        ),
        AnswerConsistencyOutcome::Consistent
    );
    // `stopped` cannot end with `"completed"`!
    assert!(matches!(
        check_server_answer_against_local_record(
            &Runs200Answer::Ended(json!({
                "run_id": "r1", "flow": "demo", "version": "1.0.0",
                "number": 1, "ended": "completed", "state": {}
            })),
            &exp_stopped
        ),
        AnswerConsistencyOutcome::ContradictionShowMismatchCard { .. }
    ));

    // 1b. After `done` -> `goto: "review"`, jumping to `"other"` OR ending with unreachable
    //     `"completed"` contradicts; `"review"` or `ended: "cancelled"` is consistent.
    let exp_done = LocalRunExpectation {
        reported_result: Some("done".into()),
        reported_block_routes: Some(routes.clone()),
        run_input_names: BTreeSet::from(["topic".to_owned()]),
        exhausted_outer_counters: BTreeSet::from(["outer_tries".to_owned()]),
        known_outer_counters_in_block: BTreeSet::new(),
        ..Default::default()
    };
    assert!(matches!(
        check_server_answer_against_local_record(
            &base_block("other", json!({}), json!(["outer_tries"]), true),
            &exp_done
        ),
        AnswerConsistencyOutcome::ContradictionShowMismatchCard { .. }
    ));
    assert!(matches!(
        check_server_answer_against_local_record(
            &Runs200Answer::Ended(json!({
                "run_id": "r1", "flow": "demo", "version": "1.0.0",
                "number": 1, "ended": "completed", "state": {}
            })),
            &exp_done
        ),
        AnswerConsistencyOutcome::ContradictionShowMismatchCard { .. }
    ));
    assert_eq!(
        check_server_answer_against_local_record(
            &Runs200Answer::Ended(json!({
                "run_id": "r1", "flow": "demo", "version": "1.0.0",
                "number": 1, "ended": "cancelled", "state": {}
            })),
            &exp_done
        ),
        AnswerConsistencyOutcome::Consistent
    );

    // 2. State key colliding with a run input (`topic`) -> contradiction.
    assert!(matches!(
        check_server_answer_against_local_record(
            &base_block(
                "review",
                json!({ "topic": "hijacked" }),
                json!(["outer_tries"]),
                true
            ),
            &exp_done
        ),
        AnswerConsistencyOutcome::ContradictionShowMismatchCard { .. }
    ));

    // 3. Writing task missing `partly` -> contradiction.
    assert!(matches!(
        check_server_answer_against_local_record(
            &base_block("review", json!({}), json!(["outer_tries"]), false),
            &exp_done
        ),
        AnswerConsistencyOutcome::ContradictionShowMismatchCard { .. }
    ));

    // 4. Exhausted outer counter missing from `at_limit` without reset -> contradiction; with
    //    `reset` on the taken route (`retry`) -> consistent!
    assert!(matches!(
        check_server_answer_against_local_record(
            &base_block("review", json!({}), json!([]), true),
            &exp_done
        ),
        AnswerConsistencyOutcome::ContradictionShowMismatchCard { .. }
    ));
    assert_eq!(
        check_server_answer_against_local_record(
            &base_block("review", json!({}), json!(["outer_tries"]), true),
            &exp_done
        ),
        AnswerConsistencyOutcome::Consistent
    );
    let exp_reset = LocalRunExpectation {
        reported_result: Some("retry".into()),
        reported_block_routes: Some(routes),
        exhausted_outer_counters: BTreeSet::from(["outer_tries".to_owned()]),
        ..Default::default()
    };
    assert_eq!(
        check_server_answer_against_local_record(
            &base_block("write", json!({}), json!([]), true),
            &exp_reset
        ),
        AnswerConsistencyOutcome::Consistent
    );
    // Unreachable reset on an already-exhausted loop node MUST NOT excuse missing `at_limit`!
    let mut exhausted_loop_routes = serde_json::Map::new();
    exhausted_loop_routes.insert(
        "loop_again".into(),
        json!({
            "loop": "outer_tries",
            "reset": ["outer_tries"],
            "goto": "write",
            "else": { "goto": "review" }
        }),
    );
    let exp_exhausted_loop = LocalRunExpectation {
        reported_result: Some("loop_again".into()),
        reported_block_routes: Some(exhausted_loop_routes),
        exhausted_outer_counters: BTreeSet::from(["outer_tries".to_owned()]),
        ..Default::default()
    };
    assert!(matches!(
        check_server_answer_against_local_record(
            &base_block("review", json!({}), json!([]), true),
            &exp_exhausted_loop
        ),
        AnswerConsistencyOutcome::ContradictionShowMismatchCard { .. }
    ));

    // Missing `reported_block_routes` or existing route map lacking the reported result fails
    // closed for both `Ended` (other than `cancelled`) and `Block`, while `ended: "cancelled"`
    // still enforces Check 2 (`state` vs `run_input_names`).
    let mut partial_routes = serde_json::Map::new();
    partial_routes.insert("other_result".into(), json!({ "goto": "review" }));
    for exp_missing in [
        LocalRunExpectation {
            reported_result: Some("unknown_res".into()),
            reported_block_routes: None,
            run_input_names: BTreeSet::from(["topic".to_owned()]),
            ..Default::default()
        },
        LocalRunExpectation {
            reported_result: Some("unknown_res".into()),
            reported_block_routes: Some(partial_routes),
            run_input_names: BTreeSet::from(["topic".to_owned()]),
            ..Default::default()
        },
    ] {
        assert!(matches!(
            check_server_answer_against_local_record(
                &Runs200Answer::Ended(json!({
                    "run_id": "r1", "flow": "demo", "version": "1.0.0",
                    "number": 1, "ended": "completed", "state": {}
                })),
                &exp_missing
            ),
            AnswerConsistencyOutcome::ContradictionShowMismatchCard { .. }
        ));
        assert!(matches!(
            check_server_answer_against_local_record(
                &base_block("review", json!({}), json!([]), true),
                &exp_missing
            ),
            AnswerConsistencyOutcome::ContradictionShowMismatchCard { .. }
        ));
        assert_eq!(
            check_server_answer_against_local_record(
                &Runs200Answer::Ended(json!({
                    "run_id": "r1", "flow": "demo", "version": "1.0.0",
                    "number": 1, "ended": "cancelled", "state": {}
                })),
                &exp_missing
            ),
            AnswerConsistencyOutcome::Consistent
        );
        assert!(matches!(
            check_server_answer_against_local_record(
                &Runs200Answer::Ended(json!({
                    "run_id": "r1", "flow": "demo", "version": "1.0.0",
                    "number": 1, "ended": "cancelled", "state": { "topic": "hijacked" }
                })),
                &exp_missing
            ),
            AnswerConsistencyOutcome::ContradictionShowMismatchCard { .. }
        ));
    }
}

#[tokio::test]
async fn checked_send_loop_wires_semantic_200_ask_where_counter_reset_and_exact_if_eval() {
    use std::collections::BTreeSet;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use tamma_brain_client::blocks_v1::{
        check_server_answer_against_local_record, update_exhausted_outer_counters,
        AnswerConsistencyOutcome, CheckedServerOutcome, LocalRunExpectation, Runs200Answer,
        RunsReportRequest,
    };

    // 1. Exact `if` evaluation (`is` does NOT coerce 1 to true; `at_least` checks numbers; missing
    //    field leaves both branches reachable).
    let mut if_routes = serde_json::Map::new();
    if_routes.insert(
        "done".into(),
        json!({
            "if": { "field": "flag", "is": true },
            "then": { "goto": "then_block" },
            "else": { "goto": "else_block" }
        }),
    );
    let make_blk = |name: &str, at_limit: Value, mentions_outer: bool| {
        let def_routes = if mentions_outer {
            json!({ "done": { "loop": "outer_a", "goto": "work", "else": { "end": "completed" } } })
        } else {
            json!({ "done": { "goto": "final_block" } })
        };
        Runs200Answer::Block(json!({
            "run_id": "r-if",
            "flow": "demo",
            "version": "1.0.0",
            "number": 2,
            "block": name,
            "definition": { "stage_id": name, "routes": def_routes, "inside": { "stages": [] } },
            "parts": {},
            "settings": {},
            "texts": {},
            "ends_as_done": ["done"],
            "state": {},
            "at_limit": at_limit,
        }))
    };

    // `flag: 1` is NOT `true`, so ONLY `else_block` is reachable; `then_block` triggers mismatch!
    let mut state_one = serde_json::Map::new();
    state_one.insert("flag".into(), json!(1));
    let exp_one = LocalRunExpectation {
        reported_result: Some("done".into()),
        reported_block_routes: Some(if_routes.clone()),
        reported_state: state_one,
        ..Default::default()
    };
    assert!(matches!(
        check_server_answer_against_local_record(
            &make_blk("then_block", json!([]), false),
            &exp_one
        ),
        AnswerConsistencyOutcome::ContradictionShowMismatchCard { .. }
    ));
    assert_eq!(
        check_server_answer_against_local_record(
            &make_blk("else_block", json!([]), false),
            &exp_one
        ),
        AnswerConsistencyOutcome::Consistent
    );

    // Missing `flag` leaves BOTH branches reachable.
    let exp_missing = LocalRunExpectation {
        reported_result: Some("done".into()),
        reported_block_routes: Some(if_routes),
        ..Default::default()
    };
    assert_eq!(
        check_server_answer_against_local_record(
            &make_blk("then_block", json!([]), false),
            &exp_missing
        ),
        AnswerConsistencyOutcome::Consistent
    );
    assert_eq!(
        check_server_answer_against_local_record(
            &make_blk("else_block", json!([]), false),
            &exp_missing
        ),
        AnswerConsistencyOutcome::Consistent
    );

    // 2. Counter lifecycle across intermediate block that doesn't name it:
    //    used up -> reset on a way whose next block (`middle`) doesn't name `outer_a` ->
    //    `outer_a` is used again two blocks later with `at_limit: []` -> NO mismatch card!
    let mut reset_routes = serde_json::Map::new();
    reset_routes.insert(
        "done".into(),
        json!({
            "if": { "field": "unknown_branch", "is": true },
            "then": { "reset": ["outer_a"], "goto": "middle" },
            "else": { "goto": "middle" }
        }),
    );
    let mut tracked = LocalRunExpectation {
        exhausted_outer_counters: BTreeSet::from(["outer_a".to_owned()]),
        ..Default::default()
    };
    let Runs200Answer::Block(middle_blk) = make_blk("middle", json!([]), false) else {
        unreachable!()
    };
    update_exhausted_outer_counters(
        &mut tracked,
        Some("done"),
        Some(&reset_routes),
        Some(&middle_blk),
    );
    assert!(
        !tracked.exhausted_outer_counters.contains("outer_a"),
        "counter reset on any possible way must be removed from exhausted_outer_counters"
    );
    let mut middle_routes = serde_json::Map::new();
    middle_routes.insert("done".into(), json!({ "goto": "later_uses_outer" }));
    tracked.reported_result = Some("done".into());
    tracked.reported_block_routes = Some(middle_routes);
    assert_eq!(
        check_server_answer_against_local_record(
            &make_blk("later_uses_outer", json!([]), true),
            &tracked
        ),
        AnswerConsistencyOutcome::Consistent,
        "counter reset two blocks earlier must NOT trigger mismatch card when used again"
    );

    // 3. Real HTTP send loop (`send_report_checked`):
    //    - Call 1 returns 409 `not_this_step` -> client automatically queries `POST /v1/runs/where`
    //      and returns `RecoveredFromWhere` with `raw_fingerprint`.
    //    - Call 2 returns a valid-form 200 whose `state` collides with a run input ->
    //      `MismatchCard` (never auto-ends).
    let report_calls = Arc::new(AtomicUsize::new(0));
    let where_calls = Arc::new(AtomicUsize::new(0));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let rc = report_calls.clone();
    let wc = where_calls.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let rc = rc.clone();
            let wc = wc.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 16 * 1024];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req_text = String::from_utf8_lossy(&buf[..n]);
                let first_line = req_text.lines().next().unwrap_or("");
                let (status_line, body) = if first_line.contains("/v1/runs/where") {
                    wc.fetch_add(1, Ordering::SeqCst);
                    (
                        "HTTP/1.1 200 OK",
                        json!({
                            "form_version": "4.0",
                            "piece": 1,
                            "app_parts": {},
                            "run_id": "r-loop",
                            "flow": "demo",
                            "version": "1.0.0",
                            "number": 2,
                            "block": "b2",
                            "definition": { "stage_id": "b2", "routes": { "done": { "end": "completed" } }, "inside": { "stages": [] } },
                            "parts": {},
                            "settings": {},
                            "texts": {},
                            "ends_as_done": ["done"],
                            "state": {},
                            "at_limit": []
                        })
                        .to_string(),
                    )
                } else {
                    let call_idx = rc.fetch_add(1, Ordering::SeqCst);
                    if call_idx == 0 {
                        (
                            "HTTP/1.1 409 Conflict",
                            json!({ "code": "not_this_step", "message": "already moved" })
                                .to_string(),
                        )
                    } else {
                        (
                            "HTTP/1.1 200 OK",
                            json!({
                                "form_version": "4.0",
                                "piece": 1,
                                "app_parts": {},
                                "run_id": "r-loop",
                                "flow": "demo",
                                "version": "1.0.0",
                                "number": 2,
                                "block": "b2",
                                "definition": { "stage_id": "b2", "routes": { "done": { "end": "completed" } }, "inside": { "stages": [] } },
                                "parts": {},
                                "settings": {},
                                "texts": {},
                                "ends_as_done": ["done"],
                                "state": { "topic": "collides_with_input" },
                                "at_limit": []
                            })
                            .to_string(),
                        )
                    }
                };
                let resp = format!(
                    "{status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });
    let base = format!("http://{addr}");
    let client = BlocksV1Client::new(base, None, 1).unwrap();
    let mut routes_ok = serde_json::Map::new();
    routes_ok.insert("done".into(), json!({ "goto": "b2" }));
    let mut local = LocalRunExpectation {
        reported_block_routes: Some(routes_ok),
        run_input_names: BTreeSet::from(["topic".to_owned()]),
        ..Default::default()
    };
    let req = RunsReportRequest {
        computer: "comp-1".into(),
        run_id: "r-loop".into(),
        flow: "demo".into(),
        version: "1.0.0".into(),
        block: "b1".into(),
        number: 1,
        result: "done".into(),
        state: json!({}),
    };
    let out1 = client.send_report_checked(&req, &mut local).await;
    assert!(
        matches!(
            out1,
            CheckedServerOutcome::RecoveredFromWhere { ref code, ref raw_fingerprint, .. }
                if code == "not_this_step" && raw_fingerprint.len() == 64
        ),
        "expected RecoveredFromWhere after 409 not_this_step, got {out1:?}"
    );
    assert_eq!(where_calls.load(Ordering::SeqCst), 1);

    let out2 = client.send_report_checked(&req, &mut local).await;
    assert!(
        matches!(
            out2,
            CheckedServerOutcome::MismatchCard { ref raw_fingerprint, .. }
                if raw_fingerprint.len() == 64
        ),
        "expected MismatchCard on state/input collision, got {out2:?}"
    );
}
