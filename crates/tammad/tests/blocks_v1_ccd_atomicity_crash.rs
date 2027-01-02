#![allow(clippy::unwrap_used)]

//! Full-stack tests for `blocks.v1` PR CC-D:
//! - CC6: `mark_ai_start_finished` commits in the SAME transaction as the result/try/card; if
//!   every save fails, the start stays open and blocks any duplicate start across 3 sweeps and a
//!   restart (exactly 1 program start).
//! - CC7: work author and step result commit in ONE transaction (both or none).
//! - CC10: worker crash surfaces only the fixed sentence `"The AI's work broke off."` on the card
//!   and next brief (never raw panic details).
//! - CC12: after a worker crash, any spawned process group is terminated before the next try
//!   begins.

#[cfg(unix)]
#[path = "common/blocks_v1_frame.rs"]
mod blocks_v1_frame;

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

#[cfg(unix)]
use blocks_v1_frame::{make_threat_model_block, BlocksV1TestFrame, RecordedHttpRequest};
use serde_json::{json, Value};
use tamma_brain_client::blocks_v1::{BlocksV1Client, RunsStartRequest};
use tamma_brain_client::HttpSettings;
use tamma_workflows::blocks_v1::approvals::{CardAnswer, ShownCard};
use tamma_workflows::blocks_v1::driver::person_choice_answer;
use tamma_workflows::blocks_v1::pre_start::{PreStartInput, ProgramVerification};
use tamma_workflows::blocks_v1::runner::AiStepReply;
use tamma_workflows::{Workflows, WorkflowsConfig};
use tammad::blocks_v1_loop::{BlocksV1RunLoop, DaemonDriverPort, LoopTickOutcome, StepExecutor};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
#[cfg(unix)]
use tokio_util::sync::CancellationToken;

fn open_wf(dir: &Path) -> Arc<Workflows> {
    let cfg = WorkflowsConfig::new(
        dir.to_path_buf(),
        tamma_core::agent_pids::AgentPidRegistry::new(),
    );
    Arc::new(Workflows::open(cfg, tamma_workflows::null_sink()).unwrap())
}

async fn spawn_single_task_server(run_id: &str) -> String {
    let start_resp = json!({
        "form_version": "4.0",
        "piece": 1,
        "run_id": run_id,
        "flow": "ccd-panic-flow",
        "version": "1.0.0",
        "block": "b1",
        "number": 1,
        "ends_as_done": ["done"],
        "state": {},
        "at_limit": [],
        "parts": {},
        "settings": {},
        "texts": {},
        "app_parts": {},
        "definition": {
            "stage_id": "b1",
            "state": {},
            "inside": {
                "stages": [{
                    "kind": "task",
                    "stage_id": "t1",
                    "title": "Step 1",
                    "work": "write",
                    "brief": "Produce output",
                    "options": ["done"],
                    "routes": { "done": { "end": "done" } }
                }]
            },
            "options": ["done", "stopped"],
            "routes": { "done": { "end": "done" }, "stopped": { "end": "stopped" } }
        }
    });
    let body = serde_json::to_string(&start_resp).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut buf = vec![0u8; 65536];
            let n = stream.read(&mut buf).await.unwrap_or(0);
            if n == 0 {
                continue;
            }
            let resp = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(resp.as_bytes()).await;
        }
    });
    format!("http://{addr}")
}

#[derive(Debug)]
struct SecretPanickingExecutor {
    calls: Arc<AtomicUsize>,
}

impl StepExecutor for SecretPanickingExecutor {
    fn pre_start_input(&mut self, run_id: &str, stage: &Value) -> Option<PreStartInput> {
        Some(PreStartInput {
            run_id: run_id.to_owned(),
            step_id: stage["stage_id"].as_str().unwrap_or("t1").to_owned(),
            work_kind: "write".to_owned(),
            project_id: "proj-cc10".to_owned(),
            is_orchestrator: false,
            account_id: Some("acct-cc10".to_owned()),
            permission_revoked: false,
            over_spending_limit: false,
            program: Some(ProgramVerification {
                program: "claudeAgent".to_owned(),
                version: "2.1.358".to_owned(),
                version_tried: true,
                enforces_tools: true,
                disables_builtin_web_tools: true,
                has_unseen_egress: false,
                has_unseen_local_reads: false,
            }),
            step_allows_web: false,
            brief_too_long_for_ai: false,
            has_other_ai_with_larger_window: false,
            message_waiting: false,
        })
    }

    fn run_task(&mut self, _stage: &Value, _brief: &str) -> (AiStepReply, Option<String>) {
        self.calls.fetch_add(1, Ordering::SeqCst);
        panic!("INTERNAL_PANIC_STACK_DETAIL_999");
    }

    fn answer_question(&mut self, _stage: &Value, card: &ShownCard) -> CardAnswer {
        person_choice_answer(&card.question_id, "", false)
    }

    fn run_look_with_text(&mut self, _stage: &Value) -> (Option<String>, String) {
        (None, String::new())
    }

    fn run_record(&mut self, _stage: &Value) -> (String, String) {
        (String::new(), String::new())
    }
}

#[tokio::test]
async fn cc10_worker_panic_shows_only_fixed_sentence_without_raw_panic_details() {
    let tmp = tempfile::tempdir().unwrap();
    let wf = open_wf(tmp.path());
    let run_id = "run-cc10-fixed-crash-sentence";
    let base_url = spawn_single_task_server(run_id).await;
    let client = BlocksV1Client::with_http_settings(
        &base_url,
        None,
        1,
        &HttpSettings {
            allow_insecure_http: true,
            ..HttpSettings::default()
        },
    )
    .unwrap();
    let run_loop = BlocksV1RunLoop::with_piece(wf.clone(), client, 1);
    run_loop
        .start_run(
            &RunsStartRequest {
                run_id: run_id.to_owned(),
                computer: "cmp".into(),
                flow: "ccd-panic-flow".into(),
                inputs: json!({}),
            },
            "wk-cc10",
        )
        .await
        .unwrap();

    let calls = Arc::new(AtomicUsize::new(0));
    let mut port = DaemonDriverPort::new(
        wf.blocks_v1_db_path(),
        Vec::new(),
        Box::new(SecretPanickingExecutor {
            calls: calls.clone(),
        }),
    );

    let _ = run_loop.tick_run(run_id, &mut port, false).await.unwrap();
    let _ = run_loop.tick_run(run_id, &mut port, false).await.unwrap();
    let t3 = run_loop.tick_run(run_id, &mut port, false).await.unwrap();
    assert!(matches!(t3, LoopTickOutcome::WaitingForCard { .. }));
    assert_eq!(calls.load(Ordering::SeqCst), 3);

    let card = wf
        .blocks_v1_get_open_card(json!({ "run_id": run_id }))
        .unwrap();
    assert_eq!(card["card"]["card_kind"], "failed_step");
    let status_line = card["card"]["display"]["status_line"]
        .as_str()
        .unwrap_or("");
    assert_eq!(status_line, "The AI's work broke off.");
    assert!(!status_line.contains("INTERNAL_PANIC_STACK_DETAIL_999"));
    assert!(!status_line.contains("panicked"));
}

#[cfg(unix)]
#[tokio::test]
async fn cc6_failed_save_keeps_start_open_across_sweeps_and_restart_with_one_program_start() {
    let run_id = "run-cc6-failed-save";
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
    let starts_log = frame.bin_dir.path().join("cc6-starts.log");
    let log_json = serde_json::to_string(&starts_log.to_string_lossy().as_ref()).unwrap();
    let standin = blocks_v1_frame::write_standin_script(
        frame.bin_dir.path(),
        "standin-cc6",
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
    print(json.dumps({{"type": "system", "subtype": "init", "session_id": "sess-cc6-trial", "tools": []}}), flush=True)
    print(json.dumps({{"type": "result", "subtype": "success", "is_error": False, "session_id": "sess-cc6-trial", "result": "TRIAL_OK"}}), flush=True)
    sys.exit(0)
with open({log_json}, "a", encoding="utf-8") as f:
    f.write("started\n")
print(json.dumps({{
    "type": "result",
    "subtype": "success",
    "is_error": False,
    "session_id": "sess-cc6",
    "result": "Draft complete\nRESULT: done",
}}), flush=True)
"#
        ),
    );

    frame.sign_in("acct-cc6").await;
    frame.register_claude_account("acct-only", &standin, vec!["claude-opus-4-6".to_owned()]);
    frame.set_single_model_rankings("acct-only", "claude-opus-4-6");

    let _ = frame
        .start_run(
            run_id,
            "threat-model",
            "wk-cc6",
            json!({}),
            Some("proj-cc6"),
        )
        .await
        .unwrap();

    // Approve local reads on the `before_ai_start` card first so `draft` actually launches.
    let _ = frame.sweep().await;
    let start_cid = frame.open_card(run_id).await["card"]["card_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let _ = frame.click(&start_cid, "always_in_project", None).await;

    // Make EVERY save (texts, tries, open cards) fail via SQLite triggers before running `draft`.
    {
        let conn = rusqlite::Connection::open(frame.workflows().blocks_v1_db_path()).unwrap();
        conn.execute_batch(
            "CREATE TRIGGER fail_texts BEFORE INSERT ON blocks_v1_texts
             BEGIN SELECT RAISE(ABORT, 'simulated save failure: texts'); END;
             CREATE TRIGGER fail_tries BEFORE INSERT ON blocks_v1_step_tries
             BEGIN SELECT RAISE(ABORT, 'simulated save failure: tries'); END;
             CREATE TRIGGER fail_cards BEFORE INSERT ON blocks_v1_open_cards
             BEGIN SELECT RAISE(ABORT, 'simulated save failure: cards'); END;",
        )
        .unwrap();
    }

    // Three sweeps + full daemon restart + another sweep while every save fails:
    // the stand-in program must start AT MOST ONCE (never a second start by itself)!
    let _ = frame.sweep().await;
    let _ = frame.sweep().await;
    let _ = frame.sweep().await;
    frame.restart();
    let _ = frame.sweep().await;

    let starts_count = std::fs::read_to_string(&starts_log)
        .unwrap_or_default()
        .lines()
        .count();
    assert_eq!(
        starts_count, 1,
        "AI program must start exactly once across 3 sweeps and a restart when every save fails"
    );

    // The `blocks_v1_ai_starts` row must still be open (`finished_at IS NULL`).
    {
        let conn = rusqlite::Connection::open(frame.workflows().blocks_v1_db_path()).unwrap();
        let unfinished: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM blocks_v1_ai_starts WHERE run_id = ?1 AND finished_at IS NULL",
                rusqlite::params![run_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(unfinished, 1, "AI start row must stay open when save fails");

        // Now restore writability and verify the next sweep shows `old_ai_running` card instead of
        // silently starting the AI a second time by itself.
        conn.execute_batch(
            "DROP TRIGGER fail_texts;
             DROP TRIGGER fail_tries;
             DROP TRIGGER fail_cards;",
        )
        .unwrap();
    }

    let _ = frame.sweep().await;
    let card = frame.open_card(run_id).await;
    assert_eq!(card["card"]["card_kind"], "old_ai_running");
    let starts_after = std::fs::read_to_string(&starts_log)
        .unwrap_or_default()
        .lines()
        .count();
    assert_eq!(
        starts_after, 1,
        "restoring writability must show old_ai_running card without auto-starting AI a second time"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn cc7_author_and_result_commit_atomically_both_or_none() {
    let run_id = "run-cc7-atomic-author";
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
    let tool_log = frame.bin_dir.path().join("cc7-tools.jsonl");
    let standin =
        blocks_v1_frame::write_tool_asking_standin_claude(frame.bin_dir.path(), &readme, &tool_log);

    frame.sign_in("acct-cc7").await;
    frame.register_claude_account("acct-only", &standin, vec!["claude-opus-4-6".to_owned()]);
    frame.set_single_model_rankings("acct-only", "claude-opus-4-6");

    let _ = frame
        .start_run(
            run_id,
            "threat-model",
            "wk-cc7",
            json!({}),
            Some("proj-cc7"),
        )
        .await
        .unwrap();

    let _ = frame.sweep().await;
    let start_cid = frame.open_card(run_id).await["card"]["card_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let _ = frame.click(&start_cid, "always_in_project", None).await;

    // Make `blocks_v1_work_authors` fail: BOTH result text and author must roll back atomically!
    {
        let conn = rusqlite::Connection::open(frame.workflows().blocks_v1_db_path()).unwrap();
        conn.execute_batch(
            "CREATE TRIGGER fail_authors BEFORE INSERT ON blocks_v1_work_authors
             BEGIN SELECT RAISE(ABORT, 'simulated author write failure'); END;",
        )
        .unwrap();
    }

    let _ = frame.sweep().await;
    let failed_card = frame.open_card(run_id).await;
    assert_eq!(failed_card["card"]["card_kind"], "failed_step");
    let failed_cid = failed_card["card"]["card_id"].as_str().unwrap().to_owned();

    {
        let conn = rusqlite::Connection::open(frame.workflows().blocks_v1_db_path()).unwrap();
        let text_rows: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM blocks_v1_texts WHERE run_id = ?1 AND step_id = 'b1/draft'",
                rusqlite::params![run_id],
                |r| r.get(0),
            )
            .unwrap();
        let author_rows: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM blocks_v1_work_authors WHERE run_id = ?1 AND item_key = 'b1/draft'",
                rusqlite::params![run_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            text_rows, 0,
            "result text must roll back when author write fails"
        );
        assert_eq!(author_rows, 0, "author row must not exist on rollback");

        conn.execute_batch("DROP TRIGGER fail_authors;").unwrap();
    }

    // Retry succeeds -> BOTH text and author commit together in one transaction.
    let _ = frame.click(&failed_cid, "try_again", None).await;
    let _ = frame.sweep().await;
    {
        let conn = rusqlite::Connection::open(frame.workflows().blocks_v1_db_path()).unwrap();
        let text_ver: i64 = conn
            .query_row(
                "SELECT version FROM blocks_v1_texts WHERE run_id = ?1 AND step_id = 'b1/draft' ORDER BY version DESC LIMIT 1",
                rusqlite::params![run_id],
                |r| r.get(0),
            )
            .unwrap();
        let author_ver: i64 = conn
            .query_row(
                "SELECT version FROM blocks_v1_work_authors WHERE run_id = ?1 AND item_key = 'b1/draft' ORDER BY version DESC LIMIT 1",
                rusqlite::params![run_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(text_ver, author_ver);
    }
}

#[cfg(unix)]
#[derive(Debug)]
struct GroupSpawningPanickingExecutor {
    spawned: Arc<std::sync::Mutex<Option<(u32, u64)>>>,
}

#[cfg(unix)]
impl StepExecutor for GroupSpawningPanickingExecutor {
    fn pre_start_input(&mut self, run_id: &str, stage: &Value) -> Option<PreStartInput> {
        Some(PreStartInput {
            run_id: run_id.to_owned(),
            step_id: stage["stage_id"].as_str().unwrap_or("t1").to_owned(),
            work_kind: "write".to_owned(),
            project_id: "proj-cc12".to_owned(),
            is_orchestrator: false,
            account_id: Some("acct-cc12".to_owned()),
            permission_revoked: false,
            over_spending_limit: false,
            program: Some(ProgramVerification {
                program: "claudeAgent".to_owned(),
                version: "2.1.358".to_owned(),
                version_tried: true,
                enforces_tools: true,
                disables_builtin_web_tools: true,
                has_unseen_egress: false,
                has_unseen_local_reads: false,
            }),
            step_allows_web: false,
            brief_too_long_for_ai: false,
            has_other_ai_with_larger_window: false,
            message_waiting: false,
        })
    }

    fn run_task(&mut self, _stage: &Value, _brief: &str) -> (AiStepReply, Option<String>) {
        unreachable!("cancellable variant is called")
    }

    fn run_task_cancellable(
        &mut self,
        _stage: &Value,
        _brief: &str,
        _canonical_reads: &[String],
        _cancel: CancellationToken,
        on_pid: Arc<dyn Fn(u32, u64) + Send + Sync>,
    ) -> (AiStepReply, Option<String>) {
        use std::os::unix::process::CommandExt;
        use tamma_workflows::processes::{OsProcesses, ProcessControl, Seen};

        // Spawn a sleeper leading its own process group, report its PID+start_time, then panic!
        #[allow(clippy::disallowed_types)]
        let child = std::process::Command::new("/bin/sleep")
            .arg("60")
            .process_group(0)
            .spawn()
            .unwrap();
        let pid = child.id();
        // Detach child handle so it survives the worker thread's panic unless CC12 kills its group.
        std::mem::forget(child);
        let start_time = match OsProcesses.seen(pid) {
            Seen::Alive(st) => st,
            other => panic!("expected newly spawned sleeper alive, got {other:?}"),
        };
        *self.spawned.lock().unwrap() = Some((pid, start_time));
        on_pid(pid, start_time);
        panic!("simulated worker crash with live process group");
    }

    fn answer_question(&mut self, _stage: &Value, card: &ShownCard) -> CardAnswer {
        person_choice_answer(&card.question_id, "", false)
    }

    fn run_look_with_text(&mut self, _stage: &Value) -> (Option<String>, String) {
        (None, String::new())
    }

    fn run_record(&mut self, _stage: &Value) -> (String, String) {
        (String::new(), String::new())
    }
}

#[cfg(unix)]
#[tokio::test]
async fn cc12_worker_panic_terminates_process_group_before_next_try() {
    use tamma_workflows::processes::{OsProcesses, ProcessControl};

    let tmp = tempfile::tempdir().unwrap();
    let wf = open_wf(tmp.path());
    let run_id = "run-cc12-pgrp-kill";
    let base_url = spawn_single_task_server(run_id).await;
    let client = BlocksV1Client::with_http_settings(
        &base_url,
        None,
        1,
        &HttpSettings {
            allow_insecure_http: true,
            ..HttpSettings::default()
        },
    )
    .unwrap();
    let run_loop = BlocksV1RunLoop::with_piece(wf.clone(), client, 1);
    run_loop
        .start_run(
            &RunsStartRequest {
                run_id: run_id.to_owned(),
                computer: "cmp".into(),
                flow: "ccd-panic-flow".into(),
                inputs: json!({}),
            },
            "wk-cc12",
        )
        .await
        .unwrap();

    let spawned = Arc::new(std::sync::Mutex::new(None::<(u32, u64)>));
    let mut port = DaemonDriverPort::new(
        wf.blocks_v1_db_path(),
        Vec::new(),
        Box::new(GroupSpawningPanickingExecutor {
            spawned: spawned.clone(),
        }),
    );

    // Tick 1 panics while `/bin/sleep 60` leads its own process group.
    let _ = run_loop.tick_run(run_id, &mut port, false).await.unwrap();

    let (pid, start_time) = spawned
        .lock()
        .unwrap()
        .expect("sleeper PID must have been recorded before panic");
    // CC12: process group must already be terminated before tick_run returns for the next try!
    assert!(
        OsProcesses.seen(pid).gone_for(start_time) || OsProcesses.group_alive(pid) == Some(false),
        "crashed worker's process group (pid {pid}) must be terminated before next try"
    );
}
