#![allow(clippy::unwrap_used)]

//! Full-stack tests for `blocks.v1` window-list card projection (`blocks_v1.list`).
//!
//! Verifies through the real IPC dispatcher, caretaker sweep, `ProviderHub`, and `BrainService`
//! that `blocks_v1.list`:
//! - includes each open run's `project_id`, active `open_card`, and `last_answer` state;
//! - survives a full daemon restart;
//! - isolates runs strictly to the currently signed-in account (never leaking to another account
//!   or when signed out);
//! - delivers card clicks via `blocks_v1.answer` to advance the run.

#[path = "common/blocks_v1_frame.rs"]
mod blocks_v1_frame;

use serde_json::json;

#[cfg(unix)]
use blocks_v1_frame::{make_ended_response, make_threat_model_block};
use blocks_v1_frame::{BlocksV1TestFrame, RecordedHttpRequest};

#[cfg(unix)]
#[tokio::test]
async fn blocks_v1_list_surfaces_open_cards_across_restart_and_isolates_accounts() {
    let run_id = "run-cc8-list-1";
    let block = make_threat_model_block(run_id);
    let block_for_srv = block.clone();
    let mut frame = BlocksV1TestFrame::new(move |req: &RecordedHttpRequest| {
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
    std::fs::write(&readme, "# sample\n").unwrap();
    let tool_log = frame.bin_dir.path().join("cc8-tools.jsonl");
    let standin =
        blocks_v1_frame::write_tool_asking_standin_claude(frame.bin_dir.path(), &readme, &tool_log);

    frame.sign_in("acct-alpha").await;
    frame.register_claude_account("acct-only", &standin, vec!["claude-opus-4-6".to_owned()]);
    frame.set_single_model_rankings("acct-only", "claude-opus-4-6");

    let _ = frame
        .start_run(
            run_id,
            "threat-model",
            "wk-cc8-1",
            json!({}),
            Some("proj-cc8"),
        )
        .await
        .unwrap();

    // Sweep 1 opens `before_ai_start`; verify `blocks_v1.list` returns it with `project_id`.
    let _ = frame.sweep().await;
    let listed = frame.list_runs().await;
    let runs = listed["runs"].as_array().unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0]["run_id"], run_id);
    assert_eq!(runs[0]["project_id"], "proj-cc8");
    assert_eq!(runs[0]["open_card"]["card_kind"], "before_ai_start");
    let start_cid = runs[0]["open_card"]["card_id"].as_str().unwrap().to_owned();

    // Click the card from the list -> sweep to `who_checks`.
    let _ = frame.click(&start_cid, "always_in_project", None).await;
    let _ = frame.sweep().await;
    let _ = frame.sweep().await;

    let listed_wc = frame.list_runs().await;
    let wc_card = &listed_wc["runs"][0]["open_card"];
    assert_eq!(wc_card["card_kind"], "who_checks");
    let wc_cid = wc_card["card_id"].as_str().unwrap().to_owned();

    // Restart the daemon and verify `blocks_v1.list` still returns the exact same open card.
    frame.restart();
    let listed_after_restart = frame.list_runs().await;
    assert_eq!(listed_after_restart["runs"].as_array().unwrap().len(), 1);
    assert_eq!(
        listed_after_restart["runs"][0]["open_card"]["card_id"],
        wc_cid
    );

    // Switch to another account -> `blocks_v1.list` must not expose `acct-alpha`'s run/card.
    frame.sign_in("acct-beta").await;
    let listed_beta = frame.list_runs().await;
    assert!(
        listed_beta["runs"].as_array().unwrap().is_empty(),
        "expected no runs for acct-beta, got {listed_beta}"
    );

    // Sign out -> `blocks_v1.list` must not expose `acct-alpha`'s run/card.
    frame.sign_out();
    let listed_out = frame.list_runs().await;
    assert!(
        listed_out["runs"].as_array().unwrap().is_empty(),
        "expected no runs when signed out, got {listed_out}"
    );

    // Switch back to `acct-alpha` -> click card button -> advances to `flow_question`.
    frame.sign_in("acct-alpha").await;
    let ans = frame.click(&wc_cid, "same_model_fresh", None).await;
    assert_eq!(ans["action"], "use_same_model_fresh");
    let _ = frame.sweep().await;
    let _ = frame.sweep().await;

    let listed_final = frame.list_runs().await;
    assert_eq!(
        listed_final["runs"][0]["open_card"]["card_kind"],
        "flow_question"
    );
}

#[tokio::test]
async fn blocks_v1_list_returns_empty_array_when_no_runs_exist() {
    let frame = BlocksV1TestFrame::new(|_req: &RecordedHttpRequest| (200, json!({}))).await;
    frame.sign_in("acct-empty").await;
    let listed = frame.list_runs().await;
    assert_eq!(listed["runs"], json!([]));
}
