#![allow(clippy::unwrap_used)]

//! Full-stack tests for `blocks.v1` PR 10i5b (BB5, BB6, BB7, BB8, BB9, BB10, BB11):
//! - BB5: Refused report after "Stop it" sends `stopped`; if `stopped` is refused, sends `/end`;
//!   if `/end` is refused, opens a `run_refused` card so the run ends locally only on server
//!   answer or explicit `"End the run"`.
//! - BB6: With a saved Stop, `/end` goes before `/where` so no mismatch card opens in between.
//! - BB7: `"Look again"` at a start mismatch keeps the run in pending starts (no saved block)
//!   and retries `/runs/start` with the exact same `run_id`.
//! - BB8: Multiple messages during a report are queued as a list (never overwriting) and promoted
//!   into open wishes (or `draft_message` on run end) atomically at every end of the report;
//!   `draft_message` is exposed in `blocks_v1.list`, `blocks_v1.open_card`, and `blocks_v1.report`.
//! - BB9: Every send reads live signed-in identity and takes that exact identity's token in one
//!   step; signed out sends zero requests.
//! - BB10: Signed-out `blocks_v1.start` is refused with a clear sentence; another account's
//!   pending start for the same `(work_key, flow)` blocks nobody and names no `run_id`.
//! - BB11: A broken form at `/runs/start` is persisted so `/end` is retried on later sweeps.

#[cfg(unix)]
#[path = "common/blocks_v1_frame.rs"]
mod blocks_v1_frame;

#[cfg(unix)]
use std::sync::atomic::{AtomicUsize, Ordering};
#[cfg(unix)]
use std::sync::Arc;

#[cfg(unix)]
use blocks_v1_frame::{
    make_end_ack_response, make_threat_model_block, BlocksV1TestFrame, RecordedHttpRequest,
};
#[cfg(unix)]
use serde_json::json;

#[cfg(unix)]
#[tokio::test]
async fn bb5_refused_report_after_stop_it_sends_stopped_then_end_and_refused_end_opens_card() {
    let run_id = "run-10i5b-bb5";
    let block = make_threat_model_block(run_id);
    let report_calls = Arc::new(AtomicUsize::new(0));
    let report_calls_bg = Arc::clone(&report_calls);

    let frame = BlocksV1TestFrame::new(move |req: &RecordedHttpRequest| {
        if req.path.ends_with("/runs/start") || req.path.ends_with("/where") {
            (200, block.clone())
        } else if req.path.ends_with("/runs/report") {
            report_calls_bg.fetch_add(1, Ordering::SeqCst);
            (400, json!({ "code": "invalid_result" }))
        } else if req.path.ends_with("/runs/end") {
            (400, json!({ "code": "invalid_result" }))
        } else {
            (200, json!({}))
        }
    })
    .await;

    frame.sign_in("acct-bb5").await;
    let _ = frame
        .start_run(
            run_id,
            "threat-model",
            "wk-bb5",
            json!({}),
            Some("proj-bb5"),
        )
        .await
        .unwrap();

    // Persist a non-`stopped` pending report AND `late_no_stop_pressed = true` (simulating
    // "Stop it" pressed while the normal report was in flight).
    let pending_rep = json!({
        "computer": "desktop",
        "run_id": run_id,
        "flow": "threat-model",
        "version": "1.0.0",
        "block": "b1",
        "number": 1,
        "result": "done",
        "state": { "k": "v" }
    });
    {
        let conn = rusqlite::Connection::open(frame.workflows().blocks_v1_db_path()).unwrap();
        let mut mv = tamma_workflows::blocks_v1::one_move::load_state(&conn, run_id).unwrap();
        mv.pending_report = Some(pending_rep.to_string());
        mv.late_no_stop_pressed = true;
        tamma_workflows::blocks_v1::one_move::save_state(&conn, &mv, "2027-01-01T12:00:00Z")
            .unwrap();
    }

    frame.server.clear_requests();
    let _ = frame.sweep().await;

    // 1. Both the original report AND the rewritten `stopped` report were sent, followed by `/end`.
    let reqs = frame.server.requests();
    let report_reqs: Vec<_> = reqs
        .iter()
        .filter(|r| r.path.ends_with("/runs/report"))
        .collect();
    assert!(
        report_reqs.len() >= 2,
        "expected both original report and `stopped` report to be sent, got {report_reqs:?}"
    );
    assert_eq!(report_reqs[0].body["result"].as_str(), Some("done"));
    assert_eq!(report_reqs[1].body["result"].as_str(), Some("stopped"));
    assert_eq!(report_reqs[1].body["state"], json!({}));
    assert!(
        reqs.iter().any(|r| r.path.ends_with("/runs/end")),
        "expected /runs/end after refused `stopped` report, got {reqs:?}"
    );

    // 2. Because `/end` was also refused, the run is NOT silently ended locally; a `run_refused`
    // card is open telling the person the server may not know it.
    let open = frame.open_card(run_id).await;
    assert_eq!(
        open["card"]["card_kind"].as_str(),
        Some("run_refused"),
        "expected run_refused card after refused /end, got {open:?}"
    );
    let status_line = open["card"]["display"]["status_line"]
        .as_str()
        .unwrap_or("");
    assert!(
        status_line.contains("may not know"),
        "expected card to warn server may not know, got {status_line:?}"
    );

    // 3. Clicking `"end_the_run"` on that card ends the run locally!
    let cid = open["card"]["card_id"].as_str().unwrap().to_owned();
    let _ = frame.click(&cid, "end_the_run", None).await;
    let list = frame.list_runs().await;
    let row = list["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["run_id"].as_str() == Some(run_id))
        .unwrap();
    assert_eq!(row["local_state"].as_str(), Some("ended"));
}

#[cfg(unix)]
#[tokio::test]
async fn bb6_saved_stop_sends_end_before_where_without_mismatch_card() {
    let run_id = "run-10i5b-bb6";
    let block = make_threat_model_block(run_id);
    let mut bad_where = block.clone();
    bad_where["number"] = json!(99);

    let mut frame = BlocksV1TestFrame::new(move |req: &RecordedHttpRequest| {
        if req.path.ends_with("/runs/start") {
            (200, block.clone())
        } else if req.path.ends_with("/where") {
            (200, bad_where.clone())
        } else if req.path.ends_with("/runs/end") {
            (200, make_end_ack_response(run_id, "cancelled"))
        } else {
            (200, json!({}))
        }
    })
    .await;

    frame.sign_in("acct-bb6").await;
    let _ = frame
        .start_run(
            run_id,
            "threat-model",
            "wk-bb6",
            json!({}),
            Some("proj-bb6"),
        )
        .await
        .unwrap();

    // Restart so `where` has NOT been checked in this session, then press Stop.
    frame.restart();
    let _ = frame.stop_run(run_id).await;

    frame.server.clear_requests();
    let _ = frame.sweep().await;

    let reqs = frame.server.requests();
    assert!(
        !reqs.iter().any(|r| r.path.ends_with("/where")),
        "expected /end before /where on saved Stop, got {reqs:?}"
    );
    assert!(
        reqs.iter().any(|r| r.path.ends_with("/runs/end")),
        "expected /runs/end to be sent, got {reqs:?}"
    );
    assert!(
        frame.open_card(run_id).await["card"].is_null(),
        "expected no mismatch card opened on saved Stop"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn bb7_look_again_at_start_mismatch_retries_start_with_same_run_id() {
    let run_id = "run-10i5b-bb7";
    let valid_block = make_threat_model_block(run_id);
    let mut mismatch_block = valid_block.clone();
    // State key colliding with a run input triggers `RunsStartCheckedErr::MismatchCard`.
    mismatch_block["state"] = json!({ "topic": "auth" });

    let start_calls = Arc::new(AtomicUsize::new(0));
    let start_calls_bg = Arc::clone(&start_calls);
    let frame = BlocksV1TestFrame::new(move |req: &RecordedHttpRequest| {
        if req.path.ends_with("/runs/start") {
            let n = start_calls_bg.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                (200, mismatch_block.clone())
            } else {
                (200, valid_block.clone())
            }
        } else {
            (200, json!({}))
        }
    })
    .await;

    frame.sign_in("acct-bb7").await;
    let _ = frame
        .start_run(
            run_id,
            "threat-model",
            "wk-bb7",
            json!({ "topic": "auth" }),
            Some("proj-bb7"),
        )
        .await
        .unwrap();

    // First `/runs/start` hit a mismatch -> `where_block_mismatch` card is open!
    let open = frame.open_card(run_id).await;
    assert_eq!(
        open["card"]["card_kind"].as_str(),
        Some("where_block_mismatch"),
        "expected where_block_mismatch card, got {open:?}"
    );

    // Click `"look_again"`, then sweep -> pending start (no saved block) is retried with SAME run_id!
    let cid = open["card"]["card_id"].as_str().unwrap().to_owned();
    let _ = frame.click(&cid, "look_again", None).await;
    let _ = frame.sweep().await;

    assert!(
        start_calls.load(Ordering::SeqCst) >= 2,
        "expected /runs/start to be retried after Look again"
    );
    let exp = frame
        .workflows()
        .blocks_v1_load_expectation(run_id)
        .unwrap();
    assert!(
        exp.and_then(|e| e.current_block_json).is_some(),
        "expected valid block saved after Look again retry"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn bb8_multiple_messages_during_report_promoted_on_refusal_and_draft_shown_after_end() {
    let run_id_1 = "run-10i5b-bb8-refused";
    let run_id_2 = "run-10i5b-bb8-ended";
    let blk1 = make_threat_model_block(run_id_1);
    let blk2 = make_threat_model_block(run_id_2);

    let frame = BlocksV1TestFrame::new(move |req: &RecordedHttpRequest| {
        if req.path.ends_with("/runs/start") || req.path.ends_with("/where") {
            let rid = req
                .body
                .get("run_id")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if rid == run_id_2 {
                (200, blk2.clone())
            } else {
                (200, blk1.clone())
            }
        } else {
            (200, json!({}))
        }
    })
    .await;

    frame.sign_in("acct-bb8").await;
    let _ = frame
        .start_run(
            run_id_1,
            "threat-model",
            "wk-bb8-1",
            json!({}),
            Some("proj-bb8"),
        )
        .await
        .unwrap();
    let _ = frame
        .start_run(
            run_id_2,
            "threat-model",
            "wk-bb8-2",
            json!({}),
            Some("proj-bb8"),
        )
        .await
        .unwrap();

    // 1. Mark report in flight on run 1, queue TWO messages, then refuse the report:
    // BOTH messages must become open wishes in `blocks_v1_wishes` atomically!
    {
        let conn = rusqlite::Connection::open(frame.workflows().blocks_v1_db_path()).unwrap();
        let mut mv = tamma_workflows::blocks_v1::one_move::load_state(&conn, run_id_1).unwrap();
        mv.report_in_flight = true;
        tamma_workflows::blocks_v1::one_move::save_state(&conn, &mv, "2027-01-01T12:00:00Z")
            .unwrap();
    }
    let m1 = frame.send_message(run_id_1, "First report-time note").await;
    let m2 = frame
        .send_message(run_id_1, "Second report-time note")
        .await;
    assert_eq!(m1["held_during_report"], json!(true));
    assert_eq!(m2["held_during_report"], json!(true));

    frame
        .workflows()
        .blocks_v1_on_report_clearly_refused(run_id_1)
        .unwrap();
    {
        let conn = rusqlite::Connection::open(frame.workflows().blocks_v1_db_path()).unwrap();
        let wishes = tamma_workflows::blocks_v1::open_wish::list_wishes(&conn, run_id_1).unwrap();
        let texts: Vec<&str> = wishes.iter().map(|w| w.words.as_str()).collect();
        assert!(
            texts.contains(&"First report-time note") && texts.contains(&"Second report-time note"),
            "expected BOTH report-time messages promoted to open wishes, got {texts:?}"
        );
    }

    // 2. Mark report in flight on run 2, queue TWO messages, then end the run:
    // BOTH messages must appear in `draft_message` across `list`, `open_card`, and `report`!
    {
        let conn = rusqlite::Connection::open(frame.workflows().blocks_v1_db_path()).unwrap();
        let mut mv = tamma_workflows::blocks_v1::one_move::load_state(&conn, run_id_2).unwrap();
        mv.report_in_flight = true;
        tamma_workflows::blocks_v1::one_move::save_state(&conn, &mv, "2027-01-01T12:00:00Z")
            .unwrap();
    }
    let _ = frame.send_message(run_id_2, "After-end note A").await;
    let _ = frame.send_message(run_id_2, "After-end note B").await;
    frame
        .workflows()
        .blocks_v1_on_end_accepted(run_id_2)
        .unwrap();

    let list = frame.list_runs().await;
    let row2 = list["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["run_id"].as_str() == Some(run_id_2))
        .unwrap();
    let draft_list = row2["draft_message"].as_str().unwrap_or("");
    assert!(
        draft_list.contains("After-end note A") && draft_list.contains("After-end note B"),
        "expected both messages in list draft_message, got {row2:?}"
    );
    let open2 = frame.open_card(run_id_2).await;
    assert_eq!(open2["draft_message"].as_str(), Some(draft_list));
    let rep2 = frame.report(run_id_2).await;
    assert_eq!(rep2["draft_message"].as_str(), Some(draft_list));
}

#[cfg(unix)]
#[tokio::test]
async fn bb9_and_bb10_signed_out_start_refused_and_other_account_pending_start_never_blocks() {
    let run_a = "run-10i5b-acct-a";
    let run_b = "run-10i5b-acct-b";
    let blk_b = make_threat_model_block(run_b);

    let frame = BlocksV1TestFrame::new(move |req: &RecordedHttpRequest| {
        if req.path.ends_with("/runs/start") {
            let rid = req
                .body
                .get("run_id")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if rid == run_a {
                (503, json!({ "error": "temporary_outage" }))
            } else {
                (200, blk_b.clone())
            }
        } else {
            (200, json!({}))
        }
    })
    .await;

    // 1. BB10: Starting while signed out is refused with a clear sentence.
    let err = frame
        .start_run(
            run_a,
            "threat-model",
            "wk-shared",
            json!({}),
            Some("proj-bb10"),
        )
        .await
        .expect_err("signed-out start must be refused");
    assert!(
        err.message.contains("Sign in"),
        "expected clear sign-in refusal sentence, got {:?}",
        err.message
    );

    // 2. Sign in as `acct-a`, start `(wk-shared, threat-model)` -> 503 leaves a pending start for `acct-a`.
    frame.sign_in("acct-a").await;
    let _ = frame
        .start_run(
            run_a,
            "threat-model",
            "wk-shared",
            json!({}),
            Some("proj-bb10"),
        )
        .await
        .unwrap();

    // 3. Switch to `acct-b`, start the SAME `(wk-shared, threat-model)` -> succeeds cleanly!
    frame.sign_in("acct-b").await;
    let res_b = frame
        .start_run(
            run_b,
            "threat-model",
            "wk-shared",
            json!({}),
            Some("proj-bb10"),
        )
        .await
        .unwrap();
    assert_eq!(res_b["run_id"].as_str(), Some(run_b));
    assert!(
        res_b["outcome"]
            .as_str()
            .unwrap_or("")
            .contains("BlockReady"),
        "expected acct-b start to succeed without being blocked by acct-a, got {res_b:?}"
    );

    // 4. BB9: Sign out completely -> caretaker sweep sends ZERO HTTP requests!
    frame.sign_out();
    frame.server.clear_requests();
    let _ = frame.sweep().await;
    assert!(
        frame.server.requests().is_empty(),
        "expected zero HTTP requests while signed out, got {:?}",
        frame.server.requests()
    );
}

#[cfg(unix)]
#[tokio::test]
async fn bb11_broken_form_at_start_is_saved_so_end_is_retried_on_later_sweep() {
    let run_id = "run-10i5b-bb11";
    let mut broken_block = make_threat_model_block(run_id);
    // Corrupt the stage list so validation rejects the block at `/runs/start`.
    broken_block["definition"]["inside"]["stages"] = json!([]);

    let end_calls = Arc::new(AtomicUsize::new(0));
    let end_calls_bg = Arc::clone(&end_calls);
    let frame = BlocksV1TestFrame::new(move |req: &RecordedHttpRequest| {
        if req.path.ends_with("/runs/start") {
            (200, broken_block.clone())
        } else if req.path.ends_with("/runs/end") {
            let n = end_calls_bg.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                (503, json!({ "error": "try_again" }))
            } else {
                (200, make_end_ack_response(run_id, "cancelled"))
            }
        } else {
            (200, json!({}))
        }
    })
    .await;

    frame.sign_in("acct-bb11").await;
    let _ = frame
        .start_run(
            run_id,
            "threat-model",
            "wk-bb11",
            json!({}),
            Some("proj-bb11"),
        )
        .await
        .unwrap();
    assert_eq!(end_calls.load(Ordering::SeqCst), 1);

    // Next sweep must retry `/runs/end` (even though `/runs/start` produced a broken form with
    // no valid block) and mark the run ended once `/runs/end` returns 200!
    let _ = frame.sweep().await;
    assert_eq!(
        end_calls.load(Ordering::SeqCst),
        2,
        "expected caretaker sweep to retry /runs/end after broken-form start"
    );
    let list = frame.list_runs().await;
    let row = list["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["run_id"].as_str() == Some(run_id))
        .unwrap();
    assert_eq!(row["local_state"].as_str(), Some("ended"));
}
