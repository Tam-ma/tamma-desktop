#![allow(clippy::unwrap_used)]

//! Full-stack tests for `blocks.v1` PR 10i5a (BB1, BB2, BB4, BB12, BB13):
//! - BB1: Empty AI reply gets `ReasonCode::EmptyReply` (`"empty_reply"`), counts a try, and opens
//!   `failed_step` after the last try instead of waiting indefinitely.
//! - BB2: `waiting_reason` is persisted and returned by `blocks_v1.list` and `blocks_v1.open_card`;
//!   signed-out accounts are skipped while another ranked account can work; when all are signed
//!   out, the list reports it; non-transient suspensions (`context_too_small`, `disk_full`, empty
//!   `waiting_on`) open a card instead of waiting.
//! - BB4: Held AI results behind a `late_no` card are persisted in SQLite (cleaned like every
//!   result), survive daemon restart, and are dropped by Stop / "Stop it" / run end.
//! - BB12: Network lost after a tool call, `cannot_run`, and `budget_exceeded` use no try.
//! - BB13: `"Choose another AI"` is kept per step, names the AI left out, and is omitted from
//!   the card when no other eligible AI exists.

#[cfg(unix)]
#[path = "common/blocks_v1_frame.rs"]
mod blocks_v1_frame;

use serde_json::json;
use tamma_workflows::blocks_v1::runner::AiStepReply;
use tammad::blocks_v1_executor::DaemonStepExecutor;

#[cfg(unix)]
use blocks_v1_frame::{make_threat_model_block, BlocksV1TestFrame, RecordedHttpRequest};
#[cfg(unix)]
use tamma_providers::chains::ChainEntry;
#[cfg(unix)]
use tamma_providers::hub::{RoleRanking, RolesSetSpec};

#[cfg(unix)]
fn chain_entry(instance_id: &str, model: &str) -> ChainEntry {
    ChainEntry {
        instance_id: instance_id.to_owned(),
        model: model.to_owned(),
        tier: None,
        allow_roles: Vec::new(),
        deny_roles: Vec::new(),
    }
}

#[test]
fn bb1_bb2_bb12_structural_hub_result_classification() {
    let opts = vec!["done".to_owned()];

    // BB1: empty reply with `code: "empty_reply"` is a failed try, never a wait.
    let (reply, _) = DaemonStepExecutor::interpret_hub_turn_result(
        &json!({
            "status": "failed",
            "error": {
                "kind": "unavailable",
                "code": "empty_reply",
                "message": "provider completed with an empty reply",
                "outcome_uncertain": false
            }
        }),
        &opts,
        &[],
    );
    assert!(
        matches!(reply, AiStepReply::Failed { .. }),
        "expected Failed for empty_reply, got {reply:?}"
    );

    // BB2: non-transient suspensions (`context_too_small`, `disk_full`, omitted OR empty
    // `waiting_on` — matching `hub.rs`'s `skip_serializing_if = "Vec::is_empty"` wire shape)
    // get a card (`NeedsCard`), not an infinite wait.
    for susp in [
        json!({
            "status": "suspended",
            "suspension": {
                "reason": "context_too_small",
                "detail": "prompt exceeds model context window"
            }
        }),
        json!({
            "status": "suspended",
            "suspension": {
                "reason": "all_candidates_unavailable",
                "detail": "no candidate can take this turn"
            }
        }),
        json!({
            "status": "suspended",
            "suspension": {
                "reason": "all_candidates_unavailable",
                "detail": "explicit empty waiting_on",
                "waiting_on": []
            }
        }),
        json!({
            "status": "failed",
            "error": {
                "kind": "context_overflow",
                "message": "context window exceeded"
            }
        }),
    ] {
        let (r, _) = DaemonStepExecutor::interpret_hub_turn_result(&susp, &opts, &[]);
        assert!(
            matches!(r, AiStepReply::NeedsCard { .. }),
            "expected NeedsCard for {susp}, got {r:?}"
        );
    }

    // BB12: network lost after a tool call (`unavailable` + `outcome_uncertain: true`),
    // `cannot_run`, and `budget_exceeded` wait without burning a try.
    for no_try in [
        json!({
            "status": "failed",
            "reconcile_required": true,
            "error": {
                "kind": "unavailable",
                "outcome_uncertain": true,
                "message": "connection reset after tool call"
            }
        }),
        json!({
            "status": "failed",
            "error": {
                "kind": "cannot_run",
                "message": "billing past due"
            }
        }),
        json!({
            "status": "failed",
            "error": {
                "kind": "budget_exceeded",
                "message": "monthly spend limit reached"
            }
        }),
    ] {
        let (r, _) = DaemonStepExecutor::interpret_hub_turn_result(&no_try, &opts, &[]);
        assert!(
            matches!(r, AiStepReply::Waiting { .. }),
            "expected Waiting (no try) for {no_try}, got {r:?}"
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn bb1_empty_reply_through_real_hub_counts_tries_and_opens_failed_step_card() {
    let run_id = "run-10i5a-bb1";
    let mut block = make_threat_model_block(run_id);
    // Keep `allowed_tools` empty so `hub.rs` treats empty output as `empty_no_work = true`
    // (`outcome_uncertain = false`), exercising the exact BB1 path where empty reply previously
    // became `Waiting` forever.
    block["definition"]["inside"]["stages"][0]["allowed_tools"] = json!([]);

    let frame = BlocksV1TestFrame::new(move |req: &RecordedHttpRequest| {
        if req.path.ends_with("/runs/start") || req.path.ends_with("/where") {
            (200, block.clone())
        } else {
            (200, json!({}))
        }
    })
    .await;

    let standin = blocks_v1_frame::write_standin_script(
        frame.bin_dir.path(),
        "standin-bb1-empty",
        r#"#!/usr/bin/env python3
import json, sys

if "--version" in sys.argv:
    print("claude 2.1.358")
    sys.exit(0)
if "auth" in sys.argv:
    sys.exit(1)

settings = {"permissions": {"ask": ["*"]}, "disableAllHooks": True, "sandbox": {"autoAllowBashIfSandboxed": False}}
for _ in range(2):
    raw = sys.stdin.readline()
    if not raw:
        sys.exit(2)
    asked = json.loads(raw)
    version = asked["request"]["subtype"] == "get_binary_version"
    answer = {"version": "2.1.358"} if version else {"effective": settings, "sources": []}
    print(json.dumps({"type": "control_response", "response": {"subtype": "success", "request_id": asked["request_id"], "response": answer}}), flush=True)

prompt_line = sys.stdin.readline()
if not prompt_line:
    sys.exit(2)

if "Contract trial:" in prompt_line:
    print(json.dumps({"type": "system", "subtype": "init", "session_id": "sess-bb1-trial", "tools": []}), flush=True)
    print(json.dumps({"type": "result", "subtype": "success", "is_error": False, "session_id": "sess-bb1-trial", "result": "TRIAL_OK"}), flush=True)
    sys.exit(0)

print(json.dumps({
    "type": "result",
    "subtype": "success",
    "is_error": False,
    "session_id": "sess-bb1",
    "result": "",
}), flush=True)
"#,
    );

    frame.sign_in("acct-bb1").await;
    frame.register_claude_account("acct-empty", &standin, vec!["claude-opus-4-6".to_owned()]);
    frame.set_single_model_rankings("acct-empty", "claude-opus-4-6");

    let _ = frame
        .start_run(
            run_id,
            "threat-model",
            "wk-bb1",
            json!({}),
            Some("proj-bb1"),
        )
        .await
        .unwrap();

    // First sweep opens `before_ai_start` for local-read grant; grant it so the AI runs.
    let _ = frame.sweep().await;
    let start_cid = frame.open_card(run_id).await["card"]["card_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let _ = frame.click(&start_cid, "always_in_project", None).await;

    // Sweep until tries exhaust (3 tries) -> `failed_step` card opens!
    let _ = frame.sweep().await;
    let card = frame.open_card(run_id).await;
    assert_eq!(
        card["card"]["card_kind"].as_str(),
        Some("failed_step"),
        "expected failed_step card after empty-reply tries, got {card:?}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn bb2_signed_out_account_skipped_and_all_signed_out_visible_in_list_and_open_card() {
    let run_id_1 = "run-10i5a-bb2-skip";
    let run_id_2 = "run-10i5a-bb2-all-out";
    let block1 = make_threat_model_block(run_id_1);
    let block2 = make_threat_model_block(run_id_2);

    let frame = BlocksV1TestFrame::new(move |req: &RecordedHttpRequest| {
        if req.path.ends_with("/runs/start") || req.path.ends_with("/where") {
            let rid = req
                .body
                .get("run_id")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if rid == run_id_2 {
                (200, block2.clone())
            } else {
                (200, block1.clone())
            }
        } else {
            (200, json!({}))
        }
    })
    .await;

    let marker_2 = frame.bin_dir.path().join("acct2-ran.txt");
    let marker_json = serde_json::to_string(&marker_2.to_string_lossy().as_ref()).unwrap();
    let standin_1 = blocks_v1_frame::write_standin_script(
        frame.bin_dir.path(),
        "standin-bb2-1",
        r#"#!/usr/bin/env python3
import sys
if "--version" in sys.argv:
    print("claude 2.1.358")
    sys.exit(0)
sys.exit(1)
"#,
    );
    let standin_2 = blocks_v1_frame::write_standin_script(
        frame.bin_dir.path(),
        "standin-bb2-2",
        &format!(
            r#"#!/usr/bin/env python3
import json, sys
if "--version" in sys.argv:
    print("claude 2.1.358")
    sys.exit(0)
if "auth" in sys.argv:
    sys.exit(1)
settings = {{"permissions": {{"ask": ["*"]}}, "disableAllHooks": True, "sandbox": {{"autoAllowBashIfSandboxed": False}}}}
for _ in range(2):
    raw = sys.stdin.readline()
    if not raw:
        sys.exit(2)
    asked = json.loads(raw)
    version = asked["request"]["subtype"] == "get_binary_version"
    answer = {{"version": "2.1.358"}} if version else {{"effective": settings, "sources": []}}
    print(json.dumps({{"type": "control_response", "response": {{"subtype": "success", "request_id": asked["request_id"], "response": answer}}}}), flush=True)
prompt_line = sys.stdin.readline()
if not prompt_line:
    sys.exit(2)
if "Contract trial:" in prompt_line:
    print(json.dumps({{"type": "system", "subtype": "init", "session_id": "sess-bb2-trial", "tools": []}}), flush=True)
    print(json.dumps({{"type": "result", "subtype": "success", "is_error": False, "session_id": "sess-bb2-trial", "result": "TRIAL_OK"}}), flush=True)
    sys.exit(0)
with open({marker_json}, "w", encoding="utf-8") as f:
    f.write("acct2")
print(json.dumps({{"type": "result", "subtype": "success", "is_error": False, "session_id": "sess-bb2", "result": "Draft done\nRESULT: done"}}), flush=True)
"#
        ),
    );

    frame.sign_in("acct-bb2").await;
    frame.register_claude_account("acct-1", &standin_1, vec!["claude-opus-4-6".to_owned()]);
    frame.register_claude_account("acct-2", &standin_2, vec!["claude-sonnet-4-6".to_owned()]);
    frame
        .providers()
        .set_roles(RolesSetSpec {
            roles: vec![
                RoleRanking {
                    role: "developer".to_owned(),
                    entries: vec![
                        chain_entry("acct-1", "claude-opus-4-6"),
                        chain_entry("acct-2", "claude-sonnet-4-6"),
                    ],
                    rules: None,
                },
                RoleRanking {
                    role: "reviewer".to_owned(),
                    entries: vec![chain_entry("acct-2", "claude-sonnet-4-6")],
                    rules: None,
                },
            ],
            expected_revision: None,
        })
        .unwrap();

    // Sign out `acct-1`: `acct-2` must be selected instead!
    let _ = frame.providers().sign_out("acct-1").unwrap();

    let _ = frame
        .start_run(
            run_id_1,
            "threat-model",
            "wk-bb2-1",
            json!({}),
            Some("proj-bb2"),
        )
        .await
        .unwrap();
    let _ = frame.sweep().await;
    let cid = frame.open_card(run_id_1).await["card"]["card_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let _ = frame.click(&cid, "always_in_project", None).await;
    let _ = frame.sweep().await;
    assert!(
        marker_2.exists(),
        "expected signed-out acct-1 to be skipped so acct-2 runs"
    );

    // Now sign out `acct-2` as well: ALL ranked accounts are signed out -> `waiting_reason`
    // appears in BOTH `blocks_v1.list` AND `blocks_v1.open_card`!
    let _ = frame.providers().sign_out("acct-2").unwrap();
    let _ = frame
        .start_run(
            run_id_2,
            "threat-model",
            "wk-bb2-2",
            json!({}),
            Some("proj-bb2"),
        )
        .await
        .unwrap();
    let _ = frame.sweep().await;

    let list = frame.list_runs().await;
    let run2_row = list["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["run_id"].as_str() == Some(run_id_2))
        .expect("run2 in blocks_v1.list");
    let wait_in_list = run2_row["waiting_reason"].as_str().unwrap_or("");
    assert!(
        wait_in_list.contains("signed out"),
        "expected signed-out waiting_reason in blocks_v1.list, got {run2_row:?}"
    );

    let open2 = frame.open_card(run_id_2).await;
    let wait_in_open = open2["waiting_reason"].as_str().unwrap_or("");
    assert!(
        wait_in_open.contains("signed out"),
        "expected signed-out waiting_reason in blocks_v1.open_card, got {open2:?}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn bb4_held_ai_result_persists_across_restart_and_drops_on_stop() {
    let run_id = "run-10i5a-bb4";
    let block = make_threat_model_block(run_id);
    let mut frame = BlocksV1TestFrame::new(move |req: &RecordedHttpRequest| {
        if req.path.ends_with("/runs/start") || req.path.ends_with("/where") {
            (200, block.clone())
        } else {
            (200, json!({}))
        }
    })
    .await;

    frame.sign_in("acct-bb4").await;
    let _ = frame
        .start_run(
            run_id,
            "threat-model",
            "wk-bb4",
            json!({}),
            Some("proj-bb4"),
        )
        .await
        .unwrap();

    let held = tamma_workflows::blocks_v1::service_ipc::PersistedHeldAiResult {
        prepared: tamma_workflows::blocks_v1::driver::PreparedAiStep {
            run_id: run_id.to_owned(),
            block_number: 1,
            map_name: "inside".to_owned(),
            stage_id: "draft".to_owned(),
            stage_idx: 0,
            canonical_step: "b1/draft".to_owned(),
            start_id: "start-bb4-1".to_owned(),
            cleaned_stage: json!({"stage_id": "draft"}),
            scrubbed_brief: "brief".to_owned(),
            valid_options: vec!["done".to_owned()],
            reads_owned: Vec::new(),
            review_reads: Vec::new(),
            done_when_doc: false,
            total_starts: 1,
            pending_word_ids: Vec::new(),
            open_wish_count_at_start: 0,
            checker_info: None,
            check_started_subjects: Vec::new(),
            has_other_ai: false,
            selected_ai: None,
        },
        reply: AiStepReply::Done {
            text: "Saved draft body\nRESULT: done".to_owned(),
            has_document: true,
        },
        chosen_opt: Some("done".to_owned()),
        author_record: None,
        existing_before: Vec::new(),
    };
    // Put the run into `late_no_hold` (simulating a `late_no` card open when the AI finished),
    // save the held result atomically, and verify a concurrent Stop cannot be overwritten.
    {
        let conn = rusqlite::Connection::open(frame.workflows().blocks_v1_db_path()).unwrap();
        let mut mv = tamma_workflows::blocks_v1::one_move::load_state(&conn, run_id).unwrap();
        mv.late_no_hold = true;
        tamma_workflows::blocks_v1::one_move::save_state(&conn, &mv, "2027-01-01T12:00:00Z")
            .unwrap();
    }
    let saved = frame
        .workflows()
        .blocks_v1_save_held_ai_result_if_held(run_id, &held)
        .unwrap();
    assert!(
        saved,
        "expected held AI result to persist while late_no_hold is active"
    );

    // Restart the daemon completely (new ServerState, new Workflows handle, same SQLite DB).
    frame.restart();

    // Held result survived restart (and peek does not delete it before commit)!
    let loaded = frame
        .workflows()
        .blocks_v1_load_held_ai_result(run_id)
        .unwrap();
    assert!(
        loaded.is_some(),
        "expected held AI result to survive restart"
    );
    assert_eq!(loaded.unwrap().prepared.start_id, "start-bb4-1");
    assert!(
        frame
            .workflows()
            .blocks_v1_load_held_ai_result(run_id)
            .unwrap()
            .is_some(),
        "loading held result must not delete it before commit"
    );

    // Stop drops it atomically AND prevents any subsequent re-save!
    let _ = frame.stop_run(run_id).await;
    assert!(
        frame
            .workflows()
            .blocks_v1_load_held_ai_result(run_id)
            .unwrap()
            .is_none(),
        "expected Stop to drop persisted held AI result"
    );
    let saved_after_stop = frame
        .workflows()
        .blocks_v1_save_held_ai_result_if_held(run_id, &held)
        .unwrap();
    assert!(
        !saved_after_stop,
        "expected save_held_ai_result_if_held to refuse reinsertion after Stop"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn bb13_choose_another_ai_omitted_when_alone_and_scoped_per_step() {
    let run_id_1 = "run-10i5a-bb13-one";
    let run_id_2 = "run-10i5a-bb13-two";
    let block1 = make_threat_model_block(run_id_1);
    let block2 = make_threat_model_block(run_id_2);

    let frame = BlocksV1TestFrame::new(move |req: &RecordedHttpRequest| {
        if req.path.ends_with("/runs/start") || req.path.ends_with("/where") {
            let rid = req
                .body
                .get("run_id")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if rid == run_id_2 {
                (200, block2.clone())
            } else {
                (200, block1.clone())
            }
        } else {
            (200, json!({}))
        }
    })
    .await;

    let standin = blocks_v1_frame::write_standin_script(
        frame.bin_dir.path(),
        "standin-bb13",
        r#"#!/usr/bin/env python3
import json, sys
if "--version" in sys.argv:
    print("claude 2.1.358")
    sys.exit(0)
if "auth" in sys.argv:
    sys.exit(1)
settings = {"permissions": {"ask": ["*"]}, "disableAllHooks": True, "sandbox": {"autoAllowBashIfSandboxed": False}}
for _ in range(2):
    raw = sys.stdin.readline()
    if not raw:
        sys.exit(2)
    asked = json.loads(raw)
    version = asked["request"]["subtype"] == "get_binary_version"
    answer = {"version": "2.1.358"} if version else {"effective": settings, "sources": []}
    print(json.dumps({"type": "control_response", "response": {"subtype": "success", "request_id": asked["request_id"], "response": answer}}), flush=True)
prompt_line = sys.stdin.readline()
if "Contract trial:" in prompt_line:
    print(json.dumps({"type": "system", "subtype": "init", "session_id": "sess-bb13-trial", "tools": []}), flush=True)
    print(json.dumps({"type": "result", "subtype": "success", "is_error": False, "session_id": "sess-bb13-trial", "result": "TRIAL_OK"}), flush=True)
    sys.exit(0)
sys.exit(1)
"#,
    );

    frame.sign_in("acct-bb13").await;
    frame.register_claude_account("acct-a", &standin, vec!["claude-opus-4-6".to_owned()]);
    frame.set_single_model_rankings("acct-a", "claude-opus-4-6");

    // 1. With only ONE AI ranked, `before_ai_start` must NOT offer `"choose_another_ai"`.
    let _ = frame
        .start_run(
            run_id_1,
            "threat-model",
            "wk-bb13-1",
            json!({}),
            Some("proj-bb13-1"),
        )
        .await
        .unwrap();
    let _ = frame.sweep().await;
    let card1 = frame.open_card(run_id_1).await;
    assert_eq!(card1["card"]["card_kind"].as_str(), Some("before_ai_start"));
    let btns1 = card1["card"]["display"]["buttons"].as_array().unwrap();
    assert!(
        !btns1
            .iter()
            .any(|b| b["id"].as_str() == Some("choose_another_ai")),
        "expected NO choose_another_ai button when only 1 AI exists, got {btns1:?}"
    );

    // 2. Register a second ranked AI (`acct-b`). Now `before_ai_start` offers `"choose_another_ai"`
    // and names `"acct-a"`. Clicking it excludes `"acct-a"` ONLY for `"b1/draft"`, and the next
    // sweep selects `"acct-b"` (with NO `"choose_another_ai"` button since no 3rd AI remains).
    frame.register_claude_account("acct-b", &standin, vec!["claude-sonnet-4-6".to_owned()]);
    frame
        .providers()
        .set_roles(RolesSetSpec {
            roles: vec![RoleRanking {
                role: "developer".to_owned(),
                entries: vec![
                    chain_entry("acct-a", "claude-opus-4-6"),
                    chain_entry("acct-b", "claude-sonnet-4-6"),
                ],
                rules: None,
            }],
            expected_revision: None,
        })
        .unwrap();

    let _ = frame
        .start_run(
            run_id_2,
            "threat-model",
            "wk-bb13-2",
            json!({}),
            Some("proj-bb13-2"),
        )
        .await
        .unwrap();
    let _ = frame.sweep().await;
    let card2 = frame.open_card(run_id_2).await;
    assert_eq!(card2["card"]["card_kind"].as_str(), Some("before_ai_start"));
    assert_eq!(
        card2["card"]["display"]["account_id"].as_str(),
        Some("acct-a")
    );
    let btns2 = card2["card"]["display"]["buttons"].as_array().unwrap();
    assert!(
        btns2
            .iter()
            .any(|b| b["id"].as_str() == Some("choose_another_ai")),
        "expected choose_another_ai button when 2 AIs exist, got {btns2:?}"
    );

    let cid2 = card2["card"]["card_id"].as_str().unwrap().to_owned();
    let _ = frame.click(&cid2, "choose_another_ai", None).await;

    // Verify per-step exclusion: `"b1/draft"` excludes `"acct-a"`, while another step does NOT!
    let db_path = frame.workflows().blocks_v1_db_path();
    let excl_draft = tamma_workflows::blocks_v1::service_ipc::list_excluded_step_ais_readonly(
        &db_path, run_id_2, "b1/draft",
    )
    .unwrap();
    assert_eq!(
        excl_draft,
        vec![("acct-a".to_owned(), "claude-opus-4-6".to_owned())]
    );
    let excl_other = tamma_workflows::blocks_v1::service_ipc::list_excluded_step_ais_readonly(
        &db_path,
        run_id_2,
        "b1/review",
    )
    .unwrap();
    assert!(excl_other.is_empty());

    // Next sweep selects `"acct-b"`, and now NO `"choose_another_ai"` button is offered!
    let _ = frame.sweep().await;
    let card2_next = frame.open_card(run_id_2).await;
    assert_eq!(
        card2_next["card"]["display"]["account_id"].as_str(),
        Some("acct-b")
    );
    let btns2_next = card2_next["card"]["display"]["buttons"].as_array().unwrap();
    assert!(
        !btns2_next
            .iter()
            .any(|b| b["id"].as_str() == Some("choose_another_ai")),
        "expected NO choose_another_ai button when no 3rd AI remains, got {btns2_next:?}"
    );
}
