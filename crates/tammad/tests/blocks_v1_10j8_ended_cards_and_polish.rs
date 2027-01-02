//! Regression tests for PR 10j-8 (closing open cards when a run ends + live-run polish).
#![allow(clippy::unwrap_used)]
//!
//! Covers:
//! 1. Condition 1: a card closed because the run ended (`__run_ended__`) is NEVER treated as a
//!    person answer — neither by `last_answer` (`You: ...`), nor by "No, not this", nor by the
//!    end report. An earlier real answered flow card remains the last answer shown.
//! 2. Condition 2: every way a run ends closes its open cards through one helper (`stop` /
//!    `blocks_v1_on_end_accepted`, server's own end / stop from another computer via
//!    `blocks_v1_save_expectation_and_block(..., ended = true)`, refused start acknowledged with
//!    `end_the_run`, and `blocks_v1_mark_run_ended_with_outcome`).
//! 3. Condition 3: an answer/report already on its way when the run ends (`already_ended` /
//!    `run_already_ended` from `/v1/runs/report`) opens NO error card, sends NO second request
//!    after restart, and surfaces the unseen `end_report`.
//! 4. Condition 4: runs that already ended in an older DB (written by `552d862b3`) with a stale
//!    `answered = 0` row in `blocks_v1_open_cards` still hide the stale card and surface their
//!    unseen `end_report`.
//! 5. Condition 5: ending one run closes ONLY that run's cards; a second run's open card stays
//!    untouched.
//! 6. Point 3: `settings_role_display_name` maps canonical roles to the labels shown in Settings
//!    with no backticks in the no-AI-for-role explanation.

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use serde_json::{json, Value};
use tamma_brain_client::blocks_v1::BlocksV1Client;
use tamma_brain_client::HttpSettings;
use tamma_workflows::blocks_v1::approvals::{Answerer, CardAnswer, ShownCard};
use tamma_workflows::blocks_v1::one_move;
use tamma_workflows::blocks_v1::pre_start::{PreStartInput, ProgramVerification};
use tamma_workflows::blocks_v1::restart_recovery::{self, LocalRunState};
use tamma_workflows::blocks_v1::runner::AiStepReply;
use tamma_workflows::blocks_v1::service_ipc::{
    OpenCardSpec, PersistedRunExpectation, SavedCardButton,
};
use tamma_workflows::{Workflows, WorkflowsConfig};
use tammad::blocks_v1_executor::settings_role_display_name;
use tammad::blocks_v1_loop::{BlocksV1RunLoop, DaemonDriverPort, LoopTickOutcome, StepExecutor};

fn open_wf(dir: &Path) -> Arc<Workflows> {
    std::fs::create_dir_all(dir).unwrap();
    Arc::new(
        Workflows::open(
            WorkflowsConfig::new(
                dir.to_path_buf(),
                tamma_core::agent_pids::AgentPidRegistry::new(),
            ),
            tamma_workflows::null_sink(),
        )
        .expect("open workflows"),
    )
}

fn find_run<'a>(list: &'a Value, run_id: &str) -> &'a Value {
    list["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["run_id"] == run_id)
        .unwrap_or_else(|| panic!("run {run_id} not found in blocks_v1.list: {list}"))
}

fn register_run(wf: &Workflows, run_id: &str, acct: &str) {
    wf.blocks_v1_save_run_local_meta(run_id, Some("proj-1"), None)
        .unwrap();
    wf.blocks_v1_save_run_account(run_id, acct).unwrap();
    let mut conn = rusqlite::Connection::open(wf.blocks_v1_db_path()).unwrap();
    restart_recovery::upsert_local_run(
        &mut conn,
        run_id,
        LocalRunState::Open,
        "2027-01-01T00:00:00Z",
    )
    .unwrap();
}

fn open_flow_card(wf: &Workflows, run_id: &str, card_id: &str, qid: &str, step_id: &str) {
    wf.blocks_v1_open_card(OpenCardSpec {
        card_id: card_id.to_owned(),
        run_id: run_id.to_owned(),
        card_kind: "flow_question".to_owned(),
        question_id: qid.to_owned(),
        step_id: step_id.to_owned(),
        computer: "11111111-1111-4111-8111-111111111111".to_owned(),
        flow: "demo".to_owned(),
        version: "1".to_owned(),
        reads: vec![],
        tracked_files: vec![],
        work_showable: true,
        offers_tick: false,
        buttons: vec![
            SavedCardButton {
                id: "yes_good".to_owned(),
                is_yes: true,
                is_no: false,
                is_handover: false,
                takes_words: "none".to_owned(),
                next_step: "end".to_owned(),
                app_word: "Yes".to_owned(),
                label: "Yes — good".to_owned(),
            },
            SavedCardButton {
                id: "no_stop".to_owned(),
                is_yes: false,
                is_no: true,
                is_handover: false,
                takes_words: "none".to_owned(),
                next_step: "end".to_owned(),
                app_word: "No, end the run".to_owned(),
                label: "No, end the run".to_owned(),
            },
        ],
        block_json: None,
        card_display_json: Some(
            json!({
                "question": "Approve draft?",
                "status_line": "Nothing is open",
            })
            .to_string(),
        ),
    })
    .unwrap();
}

#[test]
fn condition1_and_5_closed_card_not_an_answer_preserves_earlier_answer_and_other_run() {
    let tmp = tempfile::tempdir().unwrap();
    let wf = open_wf(tmp.path());
    let acct = "acct-10j8-c1";

    let run_a = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa1";
    let run_b = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbb2";
    let run_no_prior = "cccccccc-cccc-4ccc-8ccc-ccccccccccc3";

    for r in [run_a, run_b, run_no_prior] {
        register_run(&wf, r, acct);
    }

    // Run A: answer card 1 with "Yes — good", then open card 2 (unanswered).
    open_flow_card(&wf, run_a, "card-a-1", "q1", "b1/ask1");
    let ans = wf
        .blocks_v1_answer(json!({ "card_id": "card-a-1", "button_id": "yes_good" }))
        .unwrap();
    assert_eq!(ans["status"], "accepted");
    open_flow_card(&wf, run_a, "card-a-2", "q2", "b1/ask2");

    // Run B: has an open card that must NOT be affected when Run A ends.
    open_flow_card(&wf, run_b, "card-b-1", "q1", "b1/ask1");

    // Run C: only an unanswered card, NO earlier real answer.
    open_flow_card(&wf, run_no_prior, "card-c-1", "q1", "b1/ask1");

    // End Run A and Run C via `blocks_v1_on_end_accepted` (`blocks_v1.stop`).
    wf.blocks_v1_on_end_accepted(run_a).unwrap();
    wf.blocks_v1_on_end_accepted(run_no_prior).unwrap();

    let list = wf.blocks_v1_list(Some(acct)).unwrap();

    // Run A: open_card is null, end_report surfaces, and earlier real answer is preserved!
    let ra = find_run(&list, run_a);
    assert_eq!(ra["local_state"], "ended");
    assert!(
        ra["open_card"].is_null(),
        "ended run must hide open card: {ra}"
    );
    assert_eq!(ra["end_report"]["outcome"], "stopped");
    assert_eq!(ra["end_report"]["seen"], false);
    assert_eq!(ra["last_answer"]["has_last_answer"], true);
    assert_eq!(
        ra["last_answer"]["last_answer_summary"], "Yes — good",
        "closed card must never replace earlier real answer"
    );

    // Run C: no earlier answer -> closed card is NEVER treated as an answer!
    let rc = find_run(&list, run_no_prior);
    assert_eq!(rc["local_state"], "ended");
    assert!(rc["open_card"].is_null());
    assert_eq!(rc["end_report"]["outcome"], "stopped");
    assert_eq!(
        rc["last_answer"]["has_last_answer"], false,
        "__run_ended__ card must never be treated as an answer"
    );

    // Condition 5: Run B's open card is completely untouched.
    let rb = find_run(&list, run_b);
    assert_eq!(rb["local_state"], "open");
    assert_eq!(rb["open_card"]["card_id"], "card-b-1");
    assert!(rb["end_report"].is_null());
}

#[test]
fn condition2_every_end_path_closes_open_cards_and_surfaces_end_report() {
    let tmp = tempfile::tempdir().unwrap();
    let wf = open_wf(tmp.path());
    let acct = "acct-10j8-c2";

    // Path 1: server's own end / stop from another computer via `blocks_v1_save_expectation_and_block(..., ended=true)`
    let run_server_end = "11111111-2222-4333-8444-555555555501";
    register_run(&wf, run_server_end, acct);
    open_flow_card(&wf, run_server_end, "card-srv-1", "q1", "b1/ask1");
    let exp = PersistedRunExpectation {
        run_id: run_server_end.to_owned(),
        computer: "11111111-1111-4111-8111-111111111111".to_owned(),
        flow: "demo".to_owned(),
        version: "1".to_owned(),
        current_block_json: None,
        reported_block_routes_json: None,
        run_inputs_json: "{}".to_owned(),
        reported_state_json: "{}".to_owned(),
        exhausted_outer_counters_json: "[]".to_owned(),
        last_server_fingerprint: None,
    };
    wf.blocks_v1_save_expectation_and_block(&exp, None, 1, true, true)
        .unwrap()
        .unwrap();

    // Path 2: refused start card -> person clicks "End the run"
    let run_refused = "11111111-2222-4333-8444-555555555502";
    register_run(&wf, run_refused, acct);
    let ref_cid = wf
        .blocks_v1_record_refusal_card_for_code(
            run_refused,
            "11111111-1111-4111-8111-111111111111",
            "demo",
            "1",
            "legacy_fallback",
            None,
        )
        .unwrap();
    wf.blocks_v1_answer(json!({ "card_id": ref_cid, "button_id": "end_the_run" }))
        .unwrap();

    // Path 3: explicit `blocks_v1_mark_run_ended_with_outcome`
    let run_explicit = "11111111-2222-4333-8444-555555555503";
    register_run(&wf, run_explicit, acct);
    open_flow_card(&wf, run_explicit, "card-exp-1", "q1", "b1/ask1");
    wf.blocks_v1_mark_run_ended_with_outcome(run_explicit, "broken_off", Some("bad form"))
        .unwrap();

    let list = wf.blocks_v1_list(Some(acct)).unwrap();
    for (rid, expected_outcome) in [
        (run_server_end, "done"),
        (run_refused, "refused"),
        (run_explicit, "broken_off"),
    ] {
        let r = find_run(&list, rid);
        assert_eq!(r["local_state"], "ended", "run {rid} should be ended");
        assert!(
            r["open_card"].is_null(),
            "run {rid} open_card should be null"
        );
        assert_eq!(r["end_report"]["outcome"], expected_outcome);
        let oc = wf
            .blocks_v1_get_open_card(json!({ "run_id": rid }))
            .unwrap();
        assert!(
            oc["card"].is_null(),
            "blocks_v1.open_card must be null for {rid}"
        );
        assert_eq!(oc["end_report"]["outcome"], expected_outcome);
    }
}

#[test]
fn condition4_legacy_ended_run_with_stale_open_card_still_shows_end_report() {
    let tmp = tempfile::tempdir().unwrap();
    let wf = open_wf(tmp.path());
    let acct = "acct-10j8-c4";
    let run_legacy = "44444444-4444-4444-8444-444444444404";

    register_run(&wf, run_legacy, acct);
    // Simulate a DB written by `552d862b3`: run ended + unseen end report, then a stale
    // `answered = 0` row still present in `blocks_v1_open_cards`.
    wf.blocks_v1_mark_run_ended_with_outcome(run_legacy, "stopped", None)
        .unwrap();
    let db_path = wf.blocks_v1_db_path();
    let conn = rusqlite::Connection::open(&db_path).unwrap();
    conn.execute(
        "INSERT INTO blocks_v1_open_cards (
            card_id, run_id, card_kind, question_id, step_id,
            computer, flow, version, reads_json, tracked_files_json,
            shown_version, shown_digest, shown_open_points_json,
            work_showable, offers_tick, buttons_json, block_json,
            card_display_json, answered, created_at, block_number
         ) VALUES (
            'stale-legacy-card', ?1, 'flow_question', 'q1', 'b1/ask1',
            'comp', 'demo', '1', '[]', '[]',
            0, '', '[]', 1, 0, '[]', NULL,
            '{\"question\":\"Stale\",\"status_line\":\"Stale\"}', 0, '2027-01-01T00:00:00Z', 1
         )",
        rusqlite::params![run_legacy],
    )
    .unwrap();
    drop(conn);

    let list = wf.blocks_v1_list(Some(acct)).unwrap();
    let r = find_run(&list, run_legacy);
    assert_eq!(r["local_state"], "ended");
    assert!(
        r["open_card"].is_null(),
        "legacy ended run must ignore stale open card"
    );
    assert_eq!(r["end_report"]["outcome"], "stopped");
    assert_eq!(r["end_report"]["seen"], false);

    let oc = wf
        .blocks_v1_get_open_card(json!({ "run_id": run_legacy }))
        .unwrap();
    assert!(oc["card"].is_null());
    assert_eq!(oc["end_report"]["outcome"], "stopped");
}

#[derive(Debug)]
struct NoopExecutor;

impl StepExecutor for NoopExecutor {
    fn pre_start_input(&mut self, run_id: &str, _stage: &Value) -> Option<PreStartInput> {
        Some(PreStartInput {
            run_id: run_id.to_owned(),
            project_id: "proj-1".to_owned(),
            step_id: "t1".to_owned(),
            work_kind: "write".to_owned(),
            is_orchestrator: false,
            step_allows_web: false,
            account_id: Some("acct-1".to_owned()),
            permission_revoked: false,
            over_spending_limit: false,
            message_waiting: false,
            brief_too_long_for_ai: false,
            has_other_ai_with_larger_window: false,
            program: Some(ProgramVerification {
                program: "claude".to_owned(),
                version: "2.1.358".to_owned(),
                version_tried: true,
                enforces_tools: true,
                disables_builtin_web_tools: true,
                has_unseen_egress: false,
                has_unseen_local_reads: false,
            }),
        })
    }

    fn run_task(&mut self, _stage: &Value, _brief: &str) -> (AiStepReply, Option<String>) {
        (
            AiStepReply::Done {
                text: "done".to_owned(),
                has_document: true,
            },
            Some("done".to_owned()),
        )
    }

    fn answer_question(&mut self, _stage: &Value, card: &ShownCard) -> CardAnswer {
        CardAnswer {
            question_id: card.question_id.clone(),
            choice: "yes_good".to_owned(),
            is_yes: true,
            tick_checked: false,
            words: None,
            answered_by: Answerer::Person,
            opens_new_point: false,
        }
    }

    fn run_look_with_text(&mut self, _stage: &Value) -> (Option<String>, String) {
        (None, String::new())
    }

    fn run_record(&mut self, _stage: &Value) -> (String, String) {
        ("done".to_owned(), String::new())
    }
}

async fn read_full_http_request(stream: &mut tokio::net::TcpStream) -> String {
    use tokio::io::AsyncReadExt;
    let mut buf = Vec::with_capacity(4096);
    let mut tmp = [0u8; 2048];
    let mut header_end = None;
    let mut content_len = 0usize;
    loop {
        let Ok(n) = stream.read(&mut tmp).await else {
            break;
        };
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
        if header_end.is_none() {
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                header_end = Some(pos + 4);
                let hdr = String::from_utf8_lossy(&buf[..pos]);
                for line in hdr.lines() {
                    if let Some((k, v)) = line.split_once(':') {
                        if k.eq_ignore_ascii_case("content-length") {
                            content_len = v.trim().parse::<usize>().unwrap_or(0);
                        }
                    }
                }
            }
        }
        if let Some(he) = header_end {
            if buf.len() >= he + content_len {
                break;
            }
        }
    }
    String::from_utf8_lossy(&buf).into_owned()
}

async fn spawn_already_ended_report_server(
    where_hits: Arc<AtomicUsize>,
    report_hits: Arc<AtomicUsize>,
    run_id: String,
) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let where_c = where_hits.clone();
            let report_c = report_hits.clone();
            let rid = run_id.clone();
            tokio::spawn(async move {
                use tokio::io::AsyncWriteExt;
                let req = read_full_http_request(&mut stream).await;
                let (status, body) = if req.contains("POST /v1/runs/where") {
                    where_c.fetch_add(1, Ordering::SeqCst);
                    (
                        "200 OK",
                        json!({
                            "form_version": "4.0",
                            "piece": 1,
                            "run_id": rid,
                            "flow": "demo",
                            "version": "1",
                            "number": 1,
                            "block": "b1",
                            "definition": {
                                "stage_id": "b1",
                                "title": "Block 1",
                                "state": {},
                                "options": ["done"],
                                "inside": {
                                    "stages": [
                                        {
                                            "stage_id": "t1",
                                            "kind": "task",
                                            "title": "Work step",
                                            "role": "developer",
                                            "prompt": "Write draft",
                                            "options": ["done"],
                                            "routes": { "done": { "end": "done" } }
                                        }
                                    ]
                                },
                                "routes": { "done": { "end": "completed" } }
                            },
                            "parts": {},
                            "settings": {},
                            "texts": {},
                            "ends_as_done": ["done"],
                            "state": {},
                            "at_limit": [],
                            "app_parts": {}
                        })
                        .to_string(),
                    )
                } else {
                    report_c.fetch_add(1, Ordering::SeqCst);
                    (
                        "200 OK",
                        json!({
                            "run_id": rid,
                            "flow": "demo",
                            "version": "1",
                            "number": 1,
                            "ended": "cancelled",
                            "state": {}
                        })
                        .to_string(),
                    )
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes()).await;
                let _ = stream.shutdown().await;
            });
        }
    });
    format!("http://{addr}")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn condition3_inflight_answer_when_run_ends_no_error_card_no_resend_after_restart() {
    let tmp = tempfile::tempdir().unwrap();
    let wf = open_wf(tmp.path());
    let acct = "acct-10j8-c3";
    let run_id = "33333333-3333-4333-8333-333333333303";

    register_run(&wf, run_id, acct);
    open_flow_card(&wf, run_id, "card-c3-1", "q1", "b1/ask1");
    let ans = wf
        .blocks_v1_answer(json!({ "card_id": "card-c3-1", "button_id": "yes_good" }))
        .unwrap();
    assert_eq!(ans["status"], "accepted");

    // Persist a saved expectation AND a pending report (simulating an answer already on its way).
    let exp = PersistedRunExpectation {
        run_id: run_id.to_owned(),
        computer: "11111111-1111-4111-8111-111111111111".to_owned(),
        flow: "demo".to_owned(),
        version: "1".to_owned(),
        current_block_json: Some(
            json!({ "number": 1, "flow": "demo", "version": "1" }).to_string(),
        ),
        reported_block_routes_json: None,
        run_inputs_json: "{}".to_owned(),
        reported_state_json: "{}".to_owned(),
        exhausted_outer_counters_json: "[]".to_owned(),
        last_server_fingerprint: None,
    };
    wf.blocks_v1_save_expectation_and_block(&exp, None, 1, false, false)
        .unwrap()
        .unwrap();

    // Save a valid `RunsReportRequest` via `one_move::save_pending_report`.
    let db_path = wf.blocks_v1_db_path();
    {
        let mut conn = rusqlite::Connection::open(&db_path).unwrap();
        let report_body = json!({
            "computer": "11111111-1111-4111-8111-111111111111",
            "run_id": run_id,
            "flow": "demo",
            "version": "1",
            "block": "b1",
            "number": 1,
            "result": "done",
            "state": {},
        })
        .to_string();
        one_move::save_pending_report(&mut conn, run_id, &report_body, "2027-01-01T00:00:00Z")
            .unwrap();
    }

    let where_hits = Arc::new(AtomicUsize::new(0));
    let report_hits = Arc::new(AtomicUsize::new(0));
    let url = spawn_already_ended_report_server(
        where_hits.clone(),
        report_hits.clone(),
        run_id.to_owned(),
    )
    .await;
    let settings = HttpSettings {
        allow_insecure_http: true,
        ..HttpSettings::default()
    };
    let client = BlocksV1Client::with_http_settings(&url, None, 1, &settings).unwrap();

    let run_loop = BlocksV1RunLoop::with_piece(wf.clone(), client, 1);
    let mut port =
        DaemonDriverPort::new(wf.blocks_v1_db_path(), Vec::new(), Box::new(NoopExecutor));
    let out = run_loop.tick_run(run_id, &mut port, true).await.unwrap();
    assert!(
        matches!(out, LoopTickOutcome::RunEnded { .. }),
        "expected RunEnded on already_ended report reply, got {out:?}"
    );
    assert_eq!(report_hits.load(Ordering::SeqCst), 1);
    let where_before_restart = where_hits.load(Ordering::SeqCst);

    // No error card, end_report shows!
    let list = wf.blocks_v1_list(Some(acct)).unwrap();
    let r = find_run(&list, run_id);
    assert_eq!(r["local_state"], "ended");
    assert!(r["open_card"].is_null(), "must not open an error card");
    assert!(
        !r["end_report"].is_null(),
        "end_report must surface when in-flight report learns run ended"
    );
    assert_eq!(r["end_report"]["seen"], false);

    // Simulate a restart: fresh Workflows + fresh BlocksV1RunLoop on the same DB.
    drop(run_loop);
    drop(wf);
    let wf2 = open_wf(tmp.path());
    let client2 = BlocksV1Client::with_http_settings(&url, None, 1, &settings).unwrap();
    let run_loop2 = BlocksV1RunLoop::with_piece(wf2.clone(), client2, 1);
    let mut port2 =
        DaemonDriverPort::new(wf2.blocks_v1_db_path(), Vec::new(), Box::new(NoopExecutor));
    let out2 = run_loop2.tick_run(run_id, &mut port2, true).await.unwrap();
    assert!(
        matches!(out2, LoopTickOutcome::RunEnded { .. }),
        "restarted tick must stay ended, got {out2:?}"
    );
    assert_eq!(
        report_hits.load(Ordering::SeqCst),
        1,
        "must NOT send a second /report after restart"
    );
    assert_eq!(
        where_hits.load(Ordering::SeqCst),
        where_before_restart,
        "must NOT send a /where after restart for an ended run"
    );
    let list2 = wf2.blocks_v1_list(Some(acct)).unwrap();
    let r2 = find_run(&list2, run_id);
    assert!(r2["open_card"].is_null());
    assert!(!r2["end_report"].is_null());
}

#[test]
fn point3_settings_role_display_names_match_settings_and_have_no_backticks() {
    for (id, expected) in [
        ("orchestrator", "Orchestrator"),
        ("product_owner", "Product owner"),
        ("developer", "Developer"),
        ("devops", "DevOps"),
        ("sre", "SRE"),
        ("tester", "Tester"),
        ("architect", "Architect"),
        ("reviewer", "Reviewer"),
        ("pentester", "Pentester"),
        ("tech_writer", "Tech writer"),
        ("ux_designer", "UX designer"),
        ("researcher", "Researcher"),
        ("dba", "DBA"),
        ("scrum_master", "Scrum master"),
        ("support", "Support"),
        ("custom_role", "custom_role"),
    ] {
        let label = settings_role_display_name(id);
        assert_eq!(label, expected);
        assert!(!label.contains('`'));
    }
}
