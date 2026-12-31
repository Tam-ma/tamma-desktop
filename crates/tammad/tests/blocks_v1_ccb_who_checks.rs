#![allow(clippy::unwrap_used)]

//! Full-stack tests for `blocks.v1` check provenance and `"Who may check"` rules (CC1, CC2, CC3, CC11):
//! - CC1: `"same_model_fresh"` ("this time") applies only to one check step and one text version;
//!   a second check step opens a fresh `"who_checks"` card.
//! - CC2: `"i_check_myself"` shows the checked texts whole with exactly two buttons (`check.good`
//!   and `check.not_good`, with `"not_good"` requiring words and never exposing `failed` /
//!   `not_allowed`).
//! - CC3: check results are persisted atomically via `who_checks::record_check_result_in_tx` and
//!   surfaced on every later card and in `blocks_v1.report` as one of the three provenance labels
//!   (`"another model"`, `"the same model, fresh start"`, or `"not checked by a second AI"`).
//! - CC11: `"always_in_project"` is stored as an explicit, inspectable, and revocable project
//!   setting (`blocks_v1.project_who_checks_get` / `blocks_v1.project_who_checks_set`), and is
//!   not offered when no project is attached.

#[path = "common/blocks_v1_frame.rs"]
mod blocks_v1_frame;

use serde_json::json;
#[cfg(unix)]
use serde_json::Value;

#[cfg(unix)]
use blocks_v1_frame::make_ended_response;
use blocks_v1_frame::{BlocksV1TestFrame, RecordedHttpRequest};

#[cfg(unix)]
fn make_two_check_block(run_id: &str) -> Value {
    json!({
        "form_version": "4.0",
        "piece": 1,
        "run_id": run_id,
        "flow": "synthetic-two-checks",
        "version": "1.0.0",
        "block": "b1",
        "number": 1,
        "ends_as_done": ["done"],
        "state": {},
        "at_limit": [],
        "parts": {},
        "settings": {},
        "texts": {
            "q_final": {
                "question": "Approve this synthetic output?",
                "options": { "approve": "Approve", "revise": "Revise" }
            }
        },
        "app_parts": {},
        "definition": {
            "stage_id": "b1",
            "state": {},
            "inside": {
                "stages": [
                    {
                        "kind": "task",
                        "stage_id": "draft",
                        "title": "Draft",
                        "work": "write",
                        "brief": "DRAFT_STEP: prepare synthetic notes",
                        "done_when": "document",
                        "allowed_tools": ["read"],
                        "options": ["done"],
                        "routes": { "done": { "goto": "check_sources" } }
                    },
                    {
                        "kind": "task",
                        "stage_id": "check_sources",
                        "title": "Check Sources",
                        "work": "review",
                        "check": { "good": "ok", "not_good": "needs_changes" },
                        "brief": "REVIEW_STEP: verify sources",
                        "allowed_tools": ["read"],
                        "options": ["ok", "needs_changes", "failed", "not_allowed"],
                        "routes": {
                            "ok": { "goto": "security_review" },
                            "needs_changes": { "goto": "draft" },
                            "failed": { "end": "stopped" },
                            "not_allowed": { "end": "stopped" }
                        }
                    },
                    {
                        "kind": "task",
                        "stage_id": "security_review",
                        "title": "Second Review",
                        "work": "review",
                        "check": { "good": "ok", "not_good": "needs_changes" },
                        "brief": "REVIEW_STEP: second independent check",
                        "allowed_tools": ["read"],
                        "options": ["ok", "needs_changes", "failed", "not_allowed"],
                        "routes": {
                            "ok": { "goto": "ask_person" },
                            "needs_changes": { "goto": "draft" },
                            "failed": { "end": "stopped" },
                            "not_allowed": { "end": "stopped" }
                        }
                    },
                    {
                        "kind": "ask",
                        "stage_id": "ask_person",
                        "who": "person",
                        "title": "Final Approval",
                        "question": "q_final",
                        "no": "revise",
                        "options": ["approve", "revise"],
                        "routes": {
                            "approve": { "end": "done" },
                            "revise": { "goto": "draft" }
                        }
                    }
                ]
            },
            "options": ["done", "stopped"],
            "routes": {
                "done": { "end": "done" },
                "stopped": { "end": "stopped" }
            }
        }
    })
}

#[cfg(unix)]
#[tokio::test]
async fn cc1_and_cc3_same_model_this_time_is_scoped_to_one_check_and_records_provenance() {
    let run_id = "run-cc1-cc3";
    let block = make_two_check_block(run_id);
    let frame = BlocksV1TestFrame::new(move |req: &RecordedHttpRequest| {
        if req.path.ends_with("/runs/start") || req.path.ends_with("/where") {
            (200, block.clone())
        } else if req.path.ends_with("/report") {
            (
                200,
                make_ended_response(run_id, "synthetic-two-checks", "1.0.0", 2, "done"),
            )
        } else {
            (200, json!({}))
        }
    })
    .await;

    let readme = frame.run_dir.join("README.md");
    std::fs::write(&readme, "# sample\n").unwrap();
    let tool_log = frame.bin_dir.path().join("cc1-tools.jsonl");
    let standin =
        blocks_v1_frame::write_tool_asking_standin_claude(frame.bin_dir.path(), &readme, &tool_log);

    frame.sign_in("acct-cc1").await;
    frame.register_claude_account("acct-only", &standin, vec!["claude-opus-4-6".to_owned()]);
    frame.set_single_model_rankings("acct-only", "claude-opus-4-6");

    let _ = frame
        .start_run(
            run_id,
            "synthetic-two-checks",
            "wk-cc1",
            json!({}),
            Some("proj-cc1"),
        )
        .await
        .unwrap();

    // Approve local reads for the project, run `draft`, reach `check_sources` -> `who_checks` #1.
    let _ = frame.sweep().await;
    let start_cid = frame.open_card(run_id).await["card"]["card_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let _ = frame.click(&start_cid, "always_in_project", None).await;
    let _ = frame.sweep().await;
    let _ = frame.sweep().await;

    let wc1 = frame.open_card(run_id).await;
    assert_eq!(wc1["card"]["card_kind"], "who_checks");
    assert!(wc1["card"]["step_id"]
        .as_str()
        .unwrap()
        .ends_with("check_sources"));
    let wc1_cid = wc1["card"]["card_id"].as_str().unwrap().to_owned();

    // Click "this time" (`same_model_fresh`) on `check_sources`.
    let _ = frame.click(&wc1_cid, "same_model_fresh", None).await;
    let _ = frame.sweep().await;
    let _ = frame.sweep().await;

    // CC1: `security_review` MUST open a NEW `who_checks` card (not reuse `check_sources`'s click).
    let wc2 = frame.open_card(run_id).await;
    assert_eq!(wc2["card"]["card_kind"], "who_checks");
    assert_ne!(wc2["card"]["card_id"], wc1_cid);
    assert!(wc2["card"]["step_id"]
        .as_str()
        .unwrap()
        .ends_with("security_review"));
    let wc2_cid = wc2["card"]["card_id"].as_str().unwrap().to_owned();

    // Approve `security_review` for this time -> sweep to `ask_person`.
    let _ = frame.click(&wc2_cid, "same_model_fresh", None).await;
    let _ = frame.sweep().await;
    let _ = frame.sweep().await;

    let final_card = frame.open_card(run_id).await;
    assert_eq!(final_card["card"]["card_kind"], "flow_question");
    // CC3: later card surfaces the recorded check provenance.
    assert_eq!(
        final_card["card"]["display"]["checked_by"],
        "the same model, fresh start"
    );
    let card_checks = final_card["card"]["display"]["checks"].as_array().unwrap();
    assert_eq!(card_checks.len(), 2);

    // Approve and verify `blocks_v1.report` carries the same provenance.
    let final_cid = final_card["card"]["card_id"].as_str().unwrap().to_owned();
    let _ = frame.click(&final_cid, "approve", None).await;
    let _ = frame.sweep().await;

    let rep = frame.report(run_id).await;
    assert_eq!(rep["checked_by"], "the same model, fresh start");
    assert_eq!(rep["checks"].as_array().unwrap().len(), 2);
}

#[cfg(unix)]
#[tokio::test]
async fn cc2_and_cc3_i_check_myself_shows_full_text_with_two_buttons_and_stays_not_checked_by_second_ai(
) {
    let run_id = "run-cc2-person-check";
    let block = make_two_check_block(run_id);
    let frame = BlocksV1TestFrame::new(move |req: &RecordedHttpRequest| {
        if req.path.ends_with("/runs/start") || req.path.ends_with("/where") {
            (200, block.clone())
        } else {
            (200, json!({}))
        }
    })
    .await;

    let readme = frame.run_dir.join("README.md");
    std::fs::write(&readme, "# sample\n").unwrap();
    let tool_log = frame.bin_dir.path().join("cc2-tools.jsonl");
    let standin =
        blocks_v1_frame::write_tool_asking_standin_claude(frame.bin_dir.path(), &readme, &tool_log);

    frame.sign_in("acct-cc2").await;
    frame.register_claude_account("acct-only", &standin, vec!["claude-opus-4-6".to_owned()]);
    frame.set_single_model_rankings("acct-only", "claude-opus-4-6");

    let _ = frame
        .start_run(
            run_id,
            "synthetic-two-checks",
            "wk-cc2",
            json!({}),
            Some("proj-cc2"),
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
    let _ = frame.sweep().await;

    let wc1 = frame.open_card(run_id).await;
    assert_eq!(wc1["card"]["card_kind"], "who_checks");
    let wc1_cid = wc1["card"]["card_id"].as_str().unwrap().to_owned();

    // Person chooses `"i_check_myself"`.
    let _ = frame.click(&wc1_cid, "i_check_myself", None).await;
    let _ = frame.sweep().await;

    let pc = frame.open_card(run_id).await;
    assert_eq!(pc["card"]["card_kind"], "flow_question");
    assert!(pc["card"]["card_id"]
        .as_str()
        .unwrap()
        .starts_with("person_check:"));

    // CC2: checked texts are shown whole.
    let work_items = pc["card"]["display"]["work_items"].as_array().unwrap();
    assert!(!work_items.is_empty(), "expected full checked work_items");
    assert!(
        work_items[0]["content"]
            .as_str()
            .unwrap_or("")
            .contains("Draft completed"),
        "expected draft text in work_items, got {work_items:?}"
    );

    // CC2: EXACTLY TWO buttons (`ok` and `needs_changes`), never `failed` or `not_allowed`;
    // `needs_changes` requires words (`must_be_filled`).
    let btns = pc["card"]["buttons"].as_array().unwrap();
    assert_eq!(btns.len(), 2, "expected exactly 2 buttons, got {btns:?}");
    assert_eq!(btns[0]["id"], "ok");
    assert_eq!(btns[0]["is_yes"], true);
    assert_eq!(btns[1]["id"], "needs_changes");
    assert_eq!(btns[1]["is_no"], true);
    assert_eq!(btns[1]["takes_words"], "must_be_filled");

    // Clicking `needs_changes` without words is refused; clicking `ok` succeeds and keeps
    // `"not checked by a second AI"` in the report (CC3).
    let pc_cid = pc["card"]["card_id"].as_str().unwrap().to_owned();
    let empty_no = frame.click(&pc_cid, "needs_changes", None).await;
    assert_eq!(empty_no["status"], "words_required");

    let ok_ans = frame.click(&pc_cid, "ok", None).await;
    assert_eq!(ok_ans["status"], "accepted");

    let rep = frame.report(run_id).await;
    assert_eq!(rep["checked_by"], "not checked by a second AI");
}

#[tokio::test]
async fn cc11_project_who_checks_setting_is_inspectable_and_revocable_via_ipc() {
    let frame = BlocksV1TestFrame::new(|_req: &RecordedHttpRequest| (200, json!({}))).await;
    let initial = frame
        .ipc(
            "blocks_v1.project_who_checks_get",
            json!({ "project_id": "proj-cc11" }),
        )
        .await
        .unwrap();
    assert_eq!(initial["allow_same_model_fresh"], false);

    let enabled = frame
        .ipc(
            "blocks_v1.project_who_checks_set",
            json!({ "project_id": "proj-cc11", "allow_same_model_fresh": true }),
        )
        .await
        .unwrap();
    assert_eq!(enabled["allow_same_model_fresh"], true);

    let read_enabled = frame
        .ipc(
            "blocks_v1.project_who_checks_get",
            json!({ "project_id": "proj-cc11" }),
        )
        .await
        .unwrap();
    assert_eq!(read_enabled["allow_same_model_fresh"], true);

    let revoked = frame
        .ipc(
            "blocks_v1.project_who_checks_set",
            json!({ "project_id": "proj-cc11", "allow_same_model_fresh": false }),
        )
        .await
        .unwrap();
    assert_eq!(revoked["allow_same_model_fresh"], false);

    let read_revoked = frame
        .ipc(
            "blocks_v1.project_who_checks_get",
            json!({ "project_id": "proj-cc11" }),
        )
        .await
        .unwrap();
    assert_eq!(read_revoked["allow_same_model_fresh"], false);
}
