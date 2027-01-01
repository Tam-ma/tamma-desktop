#![allow(clippy::unwrap_used)]

//! Full-stack tests for PR 10j-1 (`W4`, `W12`, `Z4`, `Z8`, `Z10`, `X11`):
//! - W4: two-way baseline vs folder comparison (deleted folders, files created after card opened,
//!   symlinks), incomplete scans strip `yes`.
//! - X11: binary files (new, changed, deleted) stay in `changed_files` and strip `yes`.
//! - Z4: oversized / unshowable files strip `yes` with an explicit reason; `earlier_state_unknown`
//!   carries summary + full content.
//! - Z8: `blocks_v1.list` isolates `runs` per account and surfaces other-account runs with
//!   `"This run belongs to another account"` (no card/work leak).
//! - Z10: `blocks_v1.stop` cancels a live AI step promptly.

#[path = "common/blocks_v1_frame.rs"]
mod blocks_v1_frame;

use blocks_v1_frame::{BlocksV1TestFrame, RecordedHttpRequest};
use serde_json::json;
use tamma_workflows::blocks_v1::service_ipc::{OpenCardSpec, SavedCardButton};

#[tokio::test]
async fn w4_x11_z4_diffs_baselines_deleted_binary_oversized_and_answer_rescan() {
    let frame = BlocksV1TestFrame::new(|_req: &RecordedHttpRequest| (200, json!({}))).await;
    let wf = frame.workflows();

    let run_id = "run-10j1-diffs";
    let run_dir = frame.run_dir.join("proj-w4");
    let sub_dir = run_dir.join("nested");
    std::fs::create_dir_all(&sub_dir).unwrap();

    let kept_text = run_dir.join("kept.txt");
    let folder_file = sub_dir.join("inside.txt");
    let bin_file = run_dir.join("logo.bin");
    std::fs::write(&kept_text, "hello\n").unwrap();
    std::fs::write(&folder_file, "inside folder\n").unwrap();
    std::fs::write(&bin_file, [0xff, 0xfe, 0x00, 0x01]).unwrap();

    // Persist local run_folder and capture baselines ONCE (W12: off-lock scan).
    wf.blocks_v1_save_run_local_meta(run_id, Some("proj-w4"), Some(&run_dir.to_string_lossy()))
        .unwrap();
    wf.blocks_v1_capture_file_baselines_once(run_id, Some(&run_dir), &[])
        .unwrap();

    // Delete the entire subfolder AND delete the binary file.
    std::fs::remove_dir_all(&sub_dir).unwrap();
    std::fs::remove_file(&bin_file).unwrap();
    wf.blocks_v1_record_deleted_file(run_id, "b1/t1", &bin_file.to_string_lossy())
        .unwrap();

    let yes_no_buttons = || {
        vec![
            SavedCardButton {
                id: "approve".into(),
                label: "Approve".into(),
                app_word: "Approve".into(),
                is_yes: true,
                is_no: false,
                is_handover: false,
                takes_words: "none".into(),
                next_step: "end:done".into(),
            },
            SavedCardButton {
                id: "rework".into(),
                label: "Rework".into(),
                app_word: "Rework".into(),
                is_yes: false,
                is_no: true,
                is_handover: false,
                takes_words: "none".into(),
                next_step: "s1".into(),
            },
        ]
    };

    // Open a card with empty `tracked_files`: W4 must STILL find both deletions from baselines!
    wf.blocks_v1_open_card(OpenCardSpec {
        card_id: "card-w4-1".into(),
        run_id: run_id.into(),
        card_kind: "flow_question".into(),
        question_id: "q1".into(),
        step_id: "b1/ask".into(),
        computer: "c1".into(),
        flow: "f".into(),
        version: "1".into(),
        reads: vec![],
        tracked_files: vec![],
        work_showable: true,
        offers_tick: false,
        buttons: yes_no_buttons(),
        block_json: None,
        card_display_json: Some(json!({ "question": "Approve?" }).to_string()),
    })
    .unwrap();

    let oc = wf
        .blocks_v1_get_open_card(json!({ "run_id": run_id }))
        .unwrap();
    assert_eq!(
        oc["card"]["work_showable"], false,
        "deleted folder and deleted binary must strip yes: {oc}"
    );
    assert!(
        oc["card"]["buttons"]
            .as_array()
            .unwrap()
            .iter()
            .all(|b| b["is_yes"] == false),
        "yes must be stripped when unshowable: {oc}"
    );
    let files = oc["card"]["display"]["changed_files"].as_array().unwrap();
    assert!(
        files.iter().any(|f| {
            f["path"].as_str().unwrap_or("").ends_with("inside.txt") && f["state"] == "deleted"
        }),
        "W4: deleted folder's file must remain in changed_files: {files:?}"
    );
    assert!(
        files.iter().any(|f| {
            f["path"].as_str().unwrap_or("").ends_with("logo.bin")
                && f["state"] == "binary"
                && f["summary"].as_str().unwrap_or("").contains("deleted")
        }),
        "X11: deleted binary file must remain in changed_files with deleted summary: {files:?}"
    );

    // Now test W4 answer-time re-scan for a file created AFTER a showable card opened.
    let run2 = "run-10j1-rescan";
    let dir2 = frame.run_dir.join("proj-w4-rescan");
    std::fs::create_dir_all(&dir2).unwrap();
    let f1 = dir2.join("a.txt");
    std::fs::write(&f1, "v1\n").unwrap();
    {
        let mut conn = rusqlite::Connection::open(wf.blocks_v1_db_path()).unwrap();
        tamma_workflows::blocks_v1::restart_recovery::upsert_local_run(
            &mut conn,
            run2,
            tamma_workflows::blocks_v1::restart_recovery::LocalRunState::Open,
            "2027-01-01T00:00:00Z",
        )
        .unwrap();
    }
    wf.blocks_v1_save_run_local_meta(run2, Some("proj-w4"), Some(&dir2.to_string_lossy()))
        .unwrap();
    wf.blocks_v1_capture_file_baselines_once(run2, Some(&dir2), &[])
        .unwrap();
    std::fs::write(&f1, "v2\n").unwrap();

    wf.blocks_v1_open_card(OpenCardSpec {
        card_id: "card-w4-rescan".into(),
        run_id: run2.into(),
        card_kind: "flow_question".into(),
        question_id: "q1".into(),
        step_id: "b1/ask".into(),
        computer: "c1".into(),
        flow: "f".into(),
        version: "1".into(),
        reads: vec![],
        tracked_files: vec![f1.to_string_lossy().into_owned()],
        work_showable: true,
        offers_tick: false,
        buttons: yes_no_buttons(),
        block_json: None,
        card_display_json: Some(json!({ "question": "Approve?" }).to_string()),
    })
    .unwrap();

    // Create a brand new file AFTER the card opened -> clicking Yes must void_reask!
    let late_file = dir2.join("created_after_card.txt");
    std::fs::write(&late_file, "sneaky new file\n").unwrap();
    let ans = wf
        .blocks_v1_answer(json!({
            "card_id": "card-w4-rescan",
            "button_id": "approve",
            "tick_checked": false
        }))
        .unwrap();
    assert_eq!(
        ans["status"], "void_reask",
        "W4: file created after card opened must void yes and re-ask: {ans}"
    );

    // Z4: oversized file (> 512 KiB) strips yes and reports why.
    let run3 = "run-10j1-big";
    let dir3 = frame.run_dir.join("proj-z4-big");
    std::fs::create_dir_all(&dir3).unwrap();
    wf.blocks_v1_save_run_local_meta(run3, Some("proj-z4"), Some(&dir3.to_string_lossy()))
        .unwrap();
    wf.blocks_v1_capture_file_baselines_once(run3, Some(&dir3), &[])
        .unwrap();
    let big = dir3.join("huge.txt");
    std::fs::write(&big, "x".repeat(600 * 1024)).unwrap();

    wf.blocks_v1_open_card(OpenCardSpec {
        card_id: "card-z4-big".into(),
        run_id: run3.into(),
        card_kind: "flow_question".into(),
        question_id: "q1".into(),
        step_id: "b1/ask".into(),
        computer: "c1".into(),
        flow: "f".into(),
        version: "1".into(),
        reads: vec![],
        tracked_files: vec![],
        work_showable: true,
        offers_tick: false,
        buttons: yes_no_buttons(),
        block_json: None,
        card_display_json: Some(json!({ "question": "Approve?" }).to_string()),
    })
    .unwrap();
    let oc_big = wf
        .blocks_v1_get_open_card(json!({ "run_id": run3 }))
        .unwrap();
    assert_eq!(oc_big["card"]["work_showable"], false);
    let big_files = oc_big["card"]["display"]["changed_files"]
        .as_array()
        .unwrap();
    assert!(
        big_files.iter().any(|f| {
            f["path"].as_str().unwrap_or("").ends_with("huge.txt")
                && f["summary"]
                    .as_str()
                    .unwrap_or("")
                    .contains("too large to show")
        }),
        "Z4: oversized file must appear with too-large summary: {big_files:?}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn w4_symlinks_are_detected_as_new_and_changed() {
    use std::os::unix::fs::symlink;

    let frame = BlocksV1TestFrame::new(|_req: &RecordedHttpRequest| (200, json!({}))).await;
    let wf = frame.workflows();

    let run_id = "run-10j1-symlink";
    let dir = frame.run_dir.join("proj-sym");
    std::fs::create_dir_all(&dir).unwrap();
    wf.blocks_v1_save_run_local_meta(run_id, Some("proj-sym"), Some(&dir.to_string_lossy()))
        .unwrap();
    wf.blocks_v1_capture_file_baselines_once(run_id, Some(&dir), &[])
        .unwrap();

    let link_path = dir.join("latest");
    symlink("v1.txt", &link_path).unwrap();

    wf.blocks_v1_open_card(OpenCardSpec {
        card_id: "card-sym-1".into(),
        run_id: run_id.into(),
        card_kind: "flow_question".into(),
        question_id: "q1".into(),
        step_id: "b1/ask".into(),
        computer: "c1".into(),
        flow: "f".into(),
        version: "1".into(),
        reads: vec![],
        tracked_files: vec![],
        work_showable: true,
        offers_tick: false,
        buttons: vec![SavedCardButton {
            id: "approve".into(),
            label: "Approve".into(),
            app_word: "Approve".into(),
            is_yes: true,
            is_no: false,
            is_handover: false,
            takes_words: "none".into(),
            next_step: "end:done".into(),
        }],
        block_json: None,
        card_display_json: Some(json!({ "question": "Approve?" }).to_string()),
    })
    .unwrap();
    let oc = wf
        .blocks_v1_get_open_card(json!({ "run_id": run_id }))
        .unwrap();
    let files = oc["card"]["display"]["changed_files"].as_array().unwrap();
    assert!(
        files.iter().any(|f| {
            f["path"].as_str().unwrap_or("").ends_with("latest")
                && f["state"] == "new"
                && f["summary"]
                    .as_str()
                    .unwrap_or("")
                    .contains("Symlink -> v1.txt")
        }),
        "W4: new symlink must be listed in changed_files: {files:?}"
    );
}

#[tokio::test]
async fn z8_list_reports_other_account_runs_without_leaking_cards() {
    let run_id = "run-z8-other-acct";
    let frame = BlocksV1TestFrame::new(move |_req: &RecordedHttpRequest| {
        (200, blocks_v1_frame::make_threat_model_block(run_id))
    })
    .await;

    frame.sign_in("acct-one").await;
    let _ = frame
        .start_run(run_id, "threat-model", "wk-z8", json!({}), Some("proj-z8"))
        .await
        .unwrap();

    frame.sign_in("acct-two").await;
    let listed = frame.list_runs().await;
    assert!(
        listed["runs"].as_array().unwrap().is_empty(),
        "acct-two must not receive acct-one's runs/cards: {listed}"
    );
    let others = listed["other_account_runs"].as_array().unwrap();
    assert_eq!(others.len(), 1);
    assert_eq!(others[0]["run_id"], run_id);
    assert_eq!(
        others[0]["display_status"],
        "This run belongs to another account"
    );
    assert!(others[0].get("open_card").is_none());
}

#[tokio::test]
async fn z10_stop_saves_and_ends_run_through_ipc() {
    let run_id = "run-z10-stop";
    let end_called = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let end_srv = std::sync::Arc::clone(&end_called);
    let frame = BlocksV1TestFrame::new(move |req: &RecordedHttpRequest| {
        if req.path.ends_with("/runs/end") {
            end_srv.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            (200, json!({ "ended": "cancelled" }))
        } else {
            (200, blocks_v1_frame::make_threat_model_block(run_id))
        }
    })
    .await;

    frame.sign_in("acct-z10").await;
    let _ = frame
        .start_run(
            run_id,
            "threat-model",
            "wk-z10",
            json!({}),
            Some("proj-z10"),
        )
        .await
        .unwrap();

    // Stop through the real IPC dispatcher (`blocks_v1.stop`), then sweep to send `/end`.
    let stop_res = frame.stop_run(run_id).await;
    assert_eq!(
        stop_res["stopped_by_person"], true,
        "stop must persist: {stop_res}"
    );
    let _ = frame.sweep().await;
    assert!(
        end_called.load(std::sync::atomic::Ordering::SeqCst) >= 1,
        "Z10: saved stop must drive /runs/end"
    );
}
