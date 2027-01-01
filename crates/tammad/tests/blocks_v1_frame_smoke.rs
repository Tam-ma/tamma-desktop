#![allow(clippy::unwrap_used)]

//! Full-stack smoke tests for the reusable `blocks.v1` test frame (`common/blocks_v1_frame.rs`).
//!
//! Exercises the real IPC dispatcher, caretaker sweep, `ProviderHub` + stand-in Claude binary
//! with real `can_use_tool` permission requests, daemon restart, Brain account switch, card
//! clicks, and server refusal handling while `SUPPORTED_BLOCKS_V1_PIECE` remains `0`.

#[path = "common/blocks_v1_frame.rs"]
mod blocks_v1_frame;

use serde_json::json;
#[cfg(unix)]
use serde_json::Value;
use tamma_workflows::blocks_v1::SUPPORTED_BLOCKS_V1_PIECE;

#[cfg(unix)]
use blocks_v1_frame::{make_ended_response, make_threat_model_block};
use blocks_v1_frame::{BlocksV1TestFrame, RecordedHttpRequest};

#[tokio::test]
async fn production_ipc_dispatch_keeps_piece_switch_disabled() {
    assert_eq!(SUPPORTED_BLOCKS_V1_PIECE, 0);
    let frame = BlocksV1TestFrame::new(|_req| (200, json!({}))).await;
    let err = tammad::ipc::blocks_v1::dispatch(
        &frame.state,
        "blocks_v1.start",
        Some(json!({ "flow": "threat-model", "work_key": "wk-off" })),
    )
    .await
    .unwrap_err();
    assert!(!err.message.is_empty());
}

#[tokio::test]
async fn frame_handles_server_refusal_through_ipc() {
    let frame = BlocksV1TestFrame::new(|req: &RecordedHttpRequest| {
        if req.path.ends_with("/runs/start") {
            (
                409,
                json!({
                    "code": "not_built_yet",
                    "message": "Server refused start",
                }),
            )
        } else {
            (200, json!({}))
        }
    })
    .await;
    frame.sign_in("acct-refusal").await;

    let start_res = frame
        .start_run(
            "run-frame-refused",
            "threat-model",
            "wk-frame-refused",
            json!({}),
            Some("proj-refused"),
        )
        .await
        .unwrap();
    assert_eq!(start_res["run_id"], "run-frame-refused");
    assert!(
        start_res["outcome"]
            .as_str()
            .unwrap_or("")
            .contains("Refused"),
        "expected Refused outcome, got {start_res}"
    );
    let start_reqs: Vec<_> = frame
        .server
        .requests()
        .into_iter()
        .filter(|r| r.path.ends_with("/runs/start"))
        .collect();
    assert_eq!(start_reqs.len(), 1);
    assert!(
        start_reqs[0]
            .authorization
            .as_deref()
            .is_some_and(|a| a.starts_with("DPoP ") || a.starts_with("Bearer ")),
        "expected real seat auth header on /runs/start"
    );
    assert!(
        start_reqs[0].dpop.is_some(),
        "expected real DPoP proof header on /runs/start"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn frame_runs_full_ipc_caretaker_flow_with_tool_request_restart_and_account_switch() {
    let run_id = "run-frame-full-1";
    let block = make_threat_model_block(run_id);
    let block_for_srv = block.clone();
    let frame = &mut BlocksV1TestFrame::new(move |req: &RecordedHttpRequest| {
        if req.path.ends_with("/runs/start") || req.path.ends_with("/where") {
            (200, block_for_srv.clone())
        } else if req.path.ends_with("/report") {
            (
                200,
                make_ended_response(run_id, "threat-model", "1.0.0", 2, "done"),
            )
        } else {
            (200, json!({}))
        }
    })
    .await;

    let readme = frame.run_dir.join("README.md");
    std::fs::write(&readme, "# sample project\n").unwrap();
    let tool_log = frame.bin_dir.path().join("tool-decisions.jsonl");
    let standin =
        blocks_v1_frame::write_tool_asking_standin_claude(frame.bin_dir.path(), &readme, &tool_log);

    frame.sign_in("acct-alpha").await;
    frame.register_claude_account("acct-only", &standin, vec!["claude-opus-4-6".to_owned()]);
    frame.set_single_model_rankings("acct-only", "claude-opus-4-6");

    // 1. Start via real IPC `blocks_v1.start`.
    let started = frame
        .start_run(
            run_id,
            "threat-model",
            "wk-frame-full-1",
            json!({}),
            Some("proj-frame-1"),
        )
        .await
        .unwrap();
    assert_eq!(started["run_id"], run_id);

    // 2. Caretaker sweep 1 opens the real `before_ai_start` local-read permission card; person
    //    clicks `"always_in_project"` via IPC, then caretaker runs `draft` (stand-in asks for
    //    `Read` tool via `can_use_tool`) and advances to `review`, which opens `who_checks`.
    let _ = frame.sweep().await;
    let start_card = frame.open_card(run_id).await;
    assert_eq!(start_card["card"]["card_kind"], "before_ai_start");
    let start_cid = start_card["card"]["card_id"].as_str().unwrap().to_owned();
    let _ = frame.click(&start_cid, "always_in_project", None).await;

    let _ = frame.sweep().await;
    let _ = frame.sweep().await;
    let wc = frame.open_card(run_id).await;
    assert_eq!(wc["card"]["card_kind"], "who_checks");
    let wc_cid = wc["card"]["card_id"].as_str().unwrap().to_owned();

    // Verify the stand-in's real `can_use_tool` Read request inside `run_dir` was allowed.
    let tool_log_text = std::fs::read_to_string(&tool_log).unwrap();
    let decision: Value = serde_json::from_str(tool_log_text.lines().next().unwrap()).unwrap();
    assert_eq!(
        decision.pointer("/response/response/behavior"),
        Some(&json!("allow")),
        "expected Read inside run_dir to be allowed, got {decision}"
    );

    // 3. Simulate a full daemon restart while `who_checks` is open, then sweep again:
    //    same open card must remain untouched (no replacement, no duplicate AI start).
    frame.restart();
    let _ = frame.sweep().await;
    let wc_after_restart = frame.open_card(run_id).await;
    assert_eq!(wc_after_restart["card"]["card_id"], wc_cid);

    // 4. Switch Brain account to `acct-beta` and sweep: ZERO server requests for `acct-alpha`'s
    //    run may be sent while `acct-beta` is signed in.
    frame.sign_in("acct-beta").await;
    frame.server.clear_requests();
    let _ = frame.sweep().await;
    assert!(
        frame.server.requests().is_empty(),
        "expected zero server requests for acct-alpha run while acct-beta is signed in, got {:?}",
        frame.server.requests()
    );

    // 5. Switch back to `acct-alpha`, click `same_model_fresh` via IPC, approve `review`'s
    //    `before_ai_start` card, sweep to `ask_person`, click `approve` via IPC, and sweep to
    //    send `/report` and finish the run.
    frame.sign_in("acct-alpha").await;
    let ans = frame.click(&wc_cid, "same_model_fresh", None).await;
    assert_eq!(ans["action"], "use_same_model_fresh");

    let _ = frame.sweep().await;
    let review_start = frame.open_card(run_id).await;
    if review_start["card"]["card_kind"] == "before_ai_start" {
        let cid = review_start["card"]["card_id"].as_str().unwrap().to_owned();
        let _ = frame.click(&cid, "yes", None).await;
        let _ = frame.sweep().await;
    }
    let _ = frame.sweep().await;
    let final_card = frame.open_card(run_id).await;
    assert_eq!(final_card["card"]["card_kind"], "flow_question");
    let final_cid = final_card["card"]["card_id"].as_str().unwrap().to_owned();

    let _ = frame.click(&final_cid, "approve", None).await;
    let _ = frame.sweep().await;

    let report_reqs: Vec<_> = frame
        .server
        .requests()
        .into_iter()
        .filter(|r| r.path.ends_with("/report"))
        .collect();
    assert_eq!(report_reqs.len(), 1, "expected exactly one /report request");
    assert!(report_reqs[0].dpop.is_some());
}

#[cfg(unix)]
#[tokio::test]
async fn symlinked_run_folder_is_canonicalized_for_provider_turn_root() {
    let run_id = "run-symlink-root";
    let block = make_threat_model_block(run_id);
    let mut frame = BlocksV1TestFrame::new(move |req: &RecordedHttpRequest| {
        if req.path.ends_with("/runs/start") || req.path.ends_with("/where") {
            (200, block.clone())
        } else {
            (200, json!({}))
        }
    })
    .await;

    let readme = frame.run_dir.join("README.md");
    std::fs::write(&readme, "# sample\n").unwrap();
    let symlink_root = frame.state_dir.path().join("repo-symlink");
    std::os::unix::fs::symlink(&frame.run_dir, &symlink_root).unwrap();
    frame.run_dir = symlink_root;

    let tool_log = frame.bin_dir.path().join("symlink-tools.jsonl");
    let standin = blocks_v1_frame::write_tool_asking_standin_claude(
        frame.bin_dir.path(),
        &frame.run_dir.join("README.md"),
        &tool_log,
    );

    frame.sign_in("acct-symlink").await;
    frame.register_claude_account("acct-only", &standin, vec!["claude-opus-4-6".to_owned()]);
    frame.set_single_model_rankings("acct-only", "claude-opus-4-6");

    let _ = frame
        .start_run(
            run_id,
            "threat-model",
            "wk-symlink",
            json!({}),
            Some("proj-symlink"),
        )
        .await
        .unwrap();

    let _ = frame.sweep().await;
    let start_cid = frame.open_card(run_id).await["card"]["card_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let _ = frame.click(&start_cid, "always_in_project", None).await;
    let _ = frame.sweep().await;

    // `draft` must succeed through ProviderHub (not fail with `failed_step` / non-canonical cwd)
    // and reach `review`'s `who_checks` card.
    let card = frame.open_card(run_id).await;
    assert_eq!(card["card"]["card_kind"], "who_checks");
}
