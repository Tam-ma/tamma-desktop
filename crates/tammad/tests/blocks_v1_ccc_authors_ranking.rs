#![allow(clippy::unwrap_used)]

//! Full-stack tests for CC4, CC5, CC9, and CC13 using `BlocksV1TestFrame`:
//! - CC4: records author under full canonical `block/step` name; unknown/empty author fails closed
//!   to `"who_checks"` (never letting any AI check automatically).
//! - CC5: uses the step's own `role` ranking first (falling back to `reviewer`/`developer` only
//!   when unknown), and never falls back to unranked accounts/models.
//! - CC9: `"who_checks"` offers the 4 CONTRACT choices (`same_model_fresh`, `always_in_project`
//!   when project is set, `i_check_myself` when `check` is set, `wait`, `end_the_run`) and never
//!   offers `"choose_another_ai"`.
//! - CC13: when no AI is connected, the start card states truthfully why and names
//!   `Settings → AI accounts`.

#[path = "common/blocks_v1_frame.rs"]
mod blocks_v1_frame;

use serde_json::json;
#[cfg(unix)]
use serde_json::Value;

use blocks_v1_frame::{make_threat_model_block, BlocksV1TestFrame, RecordedHttpRequest};

#[tokio::test]
async fn cc13_no_connected_ai_opens_truthful_card_naming_settings() {
    let run_id = "run-cc13-no-ai";
    let block = make_threat_model_block(run_id);
    let frame = BlocksV1TestFrame::new(move |req: &RecordedHttpRequest| {
        if req.path.ends_with("/runs/start") || req.path.ends_with("/where") {
            (200, block.clone())
        } else {
            (200, json!({}))
        }
    })
    .await;

    frame.sign_in("acct-cc13").await;
    let _ = frame
        .start_run(
            run_id,
            "threat-model",
            "wk-cc13",
            json!({}),
            Some("proj-cc13"),
        )
        .await
        .unwrap();

    let _ = frame.sweep().await;
    let card = frame.open_card(run_id).await;
    assert_eq!(card["card"]["card_kind"], "before_ai_start");
    let status_line = card["card"]["display"]["status_line"]
        .as_str()
        .unwrap_or("");
    assert!(
        status_line.contains("Settings → AI accounts"),
        "expected truthful no-AI reason naming Settings → AI accounts, got {status_line:?}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn cc9_and_cc4_who_checks_has_contract_buttons_without_choose_another_ai_and_unknown_author_blocks(
) {
    let run_id = "run-cc9-cc4";
    let block = make_threat_model_block(run_id);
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
    let tool_log = frame.bin_dir.path().join("cc9-tools.jsonl");
    let standin =
        blocks_v1_frame::write_tool_asking_standin_claude(frame.bin_dir.path(), &readme, &tool_log);

    frame.sign_in("acct-cc9").await;
    frame.register_claude_account("acct-only", &standin, vec!["claude-opus-4-6".to_owned()]);
    frame.set_single_model_rankings("acct-only", "claude-opus-4-6");

    let _ = frame
        .start_run(
            run_id,
            "threat-model",
            "wk-cc9",
            json!({}),
            Some("proj-cc9"),
        )
        .await
        .unwrap();

    // Approve local reads -> run `draft` -> reach `review` -> `who_checks`.
    let _ = frame.sweep().await;
    let start_cid = frame.open_card(run_id).await["card"]["card_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let _ = frame.click(&start_cid, "always_in_project", None).await;
    let _ = frame.sweep().await;
    let _ = frame.sweep().await;

    // CC4: verify `draft` author was recorded under full canonical `b1/draft`.
    let conn = rusqlite::Connection::open(frame.workflows().blocks_v1_db_path()).unwrap();
    let recorded_item_key: String = conn
        .query_row(
            "SELECT item_key FROM blocks_v1_work_authors WHERE run_id = ?1 LIMIT 1",
            rusqlite::params![run_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(recorded_item_key, "b1/draft");

    // CC9: `who_checks` has CONTRACT buttons and NEVER `choose_another_ai`.
    let wc = frame.open_card(run_id).await;
    assert_eq!(wc["card"]["card_kind"], "who_checks");
    let btn_ids: Vec<&str> = wc["card"]["display"]["buttons"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|b| b.get("id").and_then(Value::as_str))
        .collect();
    assert!(btn_ids.contains(&"same_model_fresh"));
    assert!(btn_ids.contains(&"always_in_project"));
    assert!(btn_ids.contains(&"i_check_myself"));
    assert!(btn_ids.contains(&"wait"));
    assert!(btn_ids.contains(&"end_the_run"));
    assert!(
        !btn_ids.contains(&"choose_another_ai"),
        "choose_another_ai must not be offered on who_checks: {btn_ids:?}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn cc4_unknown_author_opens_who_checks_even_when_second_model_is_ranked() {
    let run_id = "run-cc4-unknown-author";
    let mut block = make_threat_model_block(run_id);
    // Insert a pause question between `draft` and `review` so the test can set the recorded author
    // to unknown before `review` starts (since `sweep()` runs to quiescence).
    block["texts"]["q_mid"] = json!({
        "question": "Proceed to review?",
        "options": { "proceed": "Proceed" }
    });
    let stages = block["definition"]["inside"]["stages"]
        .as_array_mut()
        .unwrap();
    stages[0]["routes"]["done"]["goto"] = json!("ask_mid");
    stages.insert(
        1,
        json!({
            "kind": "ask",
            "stage_id": "ask_mid",
            "who": "person",
            "title": "Continue",
            "question": "q_mid",
            "no": "proceed",
            "options": ["proceed"],
            "routes": { "proceed": { "goto": "review" } }
        }),
    );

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
    let tool_log = frame.bin_dir.path().join("cc4-unknown-tools.jsonl");
    let standin =
        blocks_v1_frame::write_tool_asking_standin_claude(frame.bin_dir.path(), &readme, &tool_log);

    frame.sign_in("acct-cc4").await;
    frame.register_claude_account(
        "acct-two",
        &standin,
        vec!["claude-opus-4-6".to_owned(), "claude-sonnet-4-6".to_owned()],
    );
    let opus = tamma_providers::chains::ChainEntry {
        instance_id: "acct-two".to_owned(),
        model: "claude-opus-4-6".to_owned(),
        tier: None,
        allow_roles: Vec::new(),
        deny_roles: Vec::new(),
    };
    let sonnet = tamma_providers::chains::ChainEntry {
        instance_id: "acct-two".to_owned(),
        model: "claude-sonnet-4-6".to_owned(),
        tier: None,
        allow_roles: Vec::new(),
        deny_roles: Vec::new(),
    };
    frame
        .providers()
        .set_roles(tamma_providers::hub::RolesSetSpec {
            roles: vec![
                tamma_providers::hub::RoleRanking {
                    role: "developer".to_owned(),
                    entries: vec![opus.clone()],
                    rules: None,
                },
                tamma_providers::hub::RoleRanking {
                    role: "reviewer".to_owned(),
                    entries: vec![opus, sonnet],
                    rules: None,
                },
            ],
            expected_revision: None,
        })
        .unwrap();

    let _ = frame
        .start_run(
            run_id,
            "threat-model",
            "wk-cc4-unk",
            json!({}),
            Some("proj-cc4"),
        )
        .await
        .unwrap();

    let _ = frame.sweep().await;
    let start_cid = frame.open_card(run_id).await["card"]["card_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let _ = frame.click(&start_cid, "always_in_project", None).await;
    // Sweep runs `draft` and pauses at `ask_mid`.
    let _ = frame.sweep().await;
    let mid_card = frame.open_card(run_id).await;
    assert_eq!(mid_card["card"]["card_kind"], "flow_question");
    let mid_cid = mid_card["card"]["card_id"].as_str().unwrap().to_owned();

    // Mark the recorded author of `b1/draft` as unknown before `review` starts.
    {
        let conn = rusqlite::Connection::open(frame.workflows().blocks_v1_db_path()).unwrap();
        let updated = conn
            .execute(
                "UPDATE blocks_v1_work_authors SET model = '__unknown_author__' WHERE run_id = ?1 AND item_key = 'b1/draft'",
                rusqlite::params![run_id],
            )
            .unwrap();
        assert!(updated >= 1, "expected b1/draft author row");
    }

    let _ = frame.click(&mid_cid, "proceed", None).await;
    let _ = frame.sweep().await;
    let wc = frame.open_card(run_id).await;
    assert_eq!(wc["card"]["card_kind"], "who_checks");
    let status_line = wc["card"]["display"]["status_line"].as_str().unwrap_or("");
    assert!(
        status_line.contains("author of this work is unknown"),
        "expected unknown-author reason, got {status_line:?}"
    );
}
