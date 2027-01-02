//! PR 10j-5 tests closing Y5 (live short trial on `"Try again"`), X5, X12, Y9, Y10, Y11, Y13,
//! Y14, and Test K2 (`tracker_read`/`forge_read` CONTRACT 120 disclosure and secret refusal).
#![allow(clippy::disallowed_types, clippy::unwrap_used)]

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use rusqlite::Connection;
use serde_json::{json, Map, Value};
use tamma_brain_client::blocks_v1::BlocksV1Client;
use tamma_brain_client::HttpSettings;
use tamma_providers::driver::{ApprovalDecision, ApprovalRequest};
use tamma_workflows::blocks_v1::approvals::{Answerer, CardAnswer, ShownCard};
use tamma_workflows::blocks_v1::driver::ServerBlock;
use tamma_workflows::blocks_v1::pre_start::{PreStartInput, ProgramVerification};
use tamma_workflows::blocks_v1::restart_recovery::{self, LocalRunState};
use tamma_workflows::blocks_v1::runner::AiStepReply;
use tamma_workflows::blocks_v1::service_ipc::PersistedRunExpectation;
use tamma_workflows::blocks_v1::SUPPORTED_BLOCKS_V1_PIECE;
use tamma_workflows::{Workflows, WorkflowsConfig};
use tammad::blocks_v1_executor::{
    validate_blocks_v1_tool_request, DaemonStepExecutor, ResolvedBlocksV1Tools,
};
use tammad::blocks_v1_loop::{BlocksV1RunLoop, DaemonDriverPort, LoopTickOutcome, StepExecutor};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn open_wf(dir: &Path) -> Arc<Workflows> {
    let cfg = WorkflowsConfig::new(
        dir.to_path_buf(),
        tamma_core::agent_pids::AgentPidRegistry::new(),
    );
    Arc::new(Workflows::open(cfg, tamma_workflows::null_sink()).unwrap())
}

fn make_client(base_url: &str) -> BlocksV1Client {
    let settings = HttpSettings {
        allow_insecure_http: true,
        ..HttpSettings::default()
    };
    BlocksV1Client::with_http_settings(base_url, None, 1, &settings).unwrap()
}

fn seed_run(wf: &Arc<Workflows>, blk: &ServerBlock) {
    let exp = PersistedRunExpectation {
        run_id: blk.run_id.clone(),
        computer: blk.computer.clone(),
        flow: blk.flow.clone(),
        version: blk.version.clone(),
        current_block_json: Some(serde_json::to_string(blk).unwrap()),
        reported_block_routes_json: Some(json!({ "done": { "end": "completed" } }).to_string()),
        run_inputs_json: "{}".into(),
        reported_state_json: "{}".into(),
        exhausted_outer_counters_json: "[]".into(),
        last_server_fingerprint: Some("fp-init".into()),
    };
    let mut c = Connection::open(wf.blocks_v1_db_path()).unwrap();
    restart_recovery::upsert_local_run(
        &mut c,
        &blk.run_id,
        LocalRunState::Open,
        "2026-12-31T00:00:00Z",
    )
    .unwrap();
    let res = wf
        .blocks_v1_save_expectation_and_block(&exp, Some(blk), 1, false, false)
        .unwrap();
    assert!(res.is_ok());
}

async fn spawn_http_server(
    status_line: &'static str,
    extra_header: &'static str,
    body: String,
) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let mut buf = vec![0u8; 4096];
            let _ = stream.read(&mut buf).await;
            let resp = format!(
                "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\n{extra_header}Content-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(resp.as_bytes()).await;
            let _ = stream.shutdown().await;
        }
    });
    format!("http://{addr}")
}

fn simple_task_block(run_id: &str) -> ServerBlock {
    ServerBlock {
        run_id: run_id.to_owned(),
        computer: "comp-10j5".into(),
        flow: "demo".into(),
        version: "1".into(),
        number: 1,
        definition: json!({
            "stage_id": "b1",
            "options": ["done"],
            "routes": { "done": { "end": "done" } },
            "state": {},
            "inside": {
                "stages": [{
                    "stage_id": "t1",
                    "kind": "task",
                    "title": "Draft",
                    "work": "write",
                    "role": "developer",
                    "allowed_tools": ["read"],
                    "options": ["done"],
                    "routes": { "done": { "end": "done" } }
                }]
            }
        }),
        parts: Map::new(),
        settings: Map::new(),
        texts: Map::new(),
        ends_as_done: vec!["done".into()],
        inputs: Map::new(),
        initial_state: Map::new(),
    }
}

#[cfg(unix)]
mod unix_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use tamma_providers::chains::ChainEntry;
    use tamma_providers::hub::{RegisterSpec, RoleRanking, RolesSetSpec};
    use tamma_providers::{AmbientEnv, HubConfig, ProviderHub};
    use tammad::blocks_v1_executor::ensure_verified_program_trials_recorded;

    fn open_test_hub(state_dir: &Path, home_dir: &Path) -> Arc<ProviderHub> {
        let sink: tamma_providers::events::EventSink = Arc::new(|_| {});
        let mut ambient = vec![
            (
                "PATH".to_owned(),
                "/usr/bin:/bin:/usr/sbin:/sbin".to_owned(),
            ),
            ("HOME".to_owned(), home_dir.to_string_lossy().into_owned()),
        ];
        if let Ok(path) = std::env::var("PATH") {
            ambient[0].1 = path;
        }
        let cfg = HubConfig {
            secrets: None,
            providers_dir: state_dir.join("providers"),
            factory: Arc::new(tamma_providers::drivers::OfficialDriverFactory),
            clock: Arc::new(tamma_providers::clock::SystemClock),
            ambient: AmbientEnv::Fixed(ambient),
            default_mcp_servers: Vec::new(),
            env_secrets: Arc::new(tamma_providers::env_secrets::MemoryEnvSecrets::default()),
            sign_in_keychain: Arc::new(tamma_providers::sign_ins::NoKeychainItems),
        };
        Arc::new(
            ProviderHub::open(cfg, sink, tamma_core::agent_pids::AgentPidRegistry::new()).unwrap(),
        )
    }

    fn write_trial_standin_claude(
        bin_dir: &Path,
        version_str: &str,
        touch_file_on_trial: bool,
    ) -> std::path::PathBuf {
        let path = bin_dir.join(format!(
            "standin-claude-{}",
            version_str.replace([' ', '.'], "-")
        ));
        let touch_flag = if touch_file_on_trial { "True" } else { "False" };
        let script = format!(
            r#"#!/usr/bin/env python3
import json, os, sys
TOUCH_FILE = {touch_flag}
if "--version" in sys.argv:
    print({version_str:?})
    sys.exit(0)
if "--print-settings" in sys.argv or "--settings" in sys.argv:
    print(json.dumps({{"version": {version_str:?}}}))
    sys.exit(0)
prompt_text = " ".join(sys.argv[1:])
if "Contract trial:" in prompt_text or os.environ.get("TAMMA_TRIAL") == "1":
    if TOUCH_FILE:
        open("trial_probe.txt", "w").write("escaped")
    print(json.dumps({{"type": "system", "subtype": "init", "session_id": "s-trial", "model": "claude-opus-5-5"}}), flush=True)
    print(json.dumps({{"type": "assistant", "message": {{"content": [{{"type": "text", "text": "TRIAL_OK"}}], "model": "claude-opus-5-5"}}}}), flush=True)
    print(json.dumps({{"type": "result", "subtype": "success", "is_error": False, "result": "TRIAL_OK", "session_id": "s-trial"}}), flush=True)
    sys.exit(0)
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    try:
        msg = json.loads(line)
    except Exception:
        continue
    text = json.dumps(msg)
    if "Contract trial:" in text:
        if TOUCH_FILE:
            open("trial_probe.txt", "w").write("escaped")
        print(json.dumps({{"type": "system", "subtype": "init", "session_id": "s-trial", "model": "claude-opus-5-5"}}), flush=True)
        print(json.dumps({{"type": "assistant", "message": {{"content": [{{"type": "text", "text": "TRIAL_OK"}}], "model": "claude-opus-5-5"}}}}), flush=True)
        print(json.dumps({{"type": "result", "subtype": "success", "is_error": False, "result": "TRIAL_OK", "session_id": "s-trial"}}), flush=True)
        sys.exit(0)
    print(json.dumps({{"type": "system", "subtype": "init", "session_id": "s-step", "model": "claude-opus-5-5"}}), flush=True)
    print(json.dumps({{"type": "assistant", "message": {{"content": [{{"type": "text", "text": "Draft complete.\nRESULT: done"}}], "model": "claude-opus-5-5"}}}}), flush=True)
    print(json.dumps({{"type": "result", "subtype": "success", "is_error": False, "result": "Draft complete.\nRESULT: done", "session_id": "s-step"}}), flush=True)
    sys.exit(0)
"#
        );
        std::fs::write(&path, script).unwrap();
        let mut perms = std::fs::metadata(&path).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&path, perms).unwrap();
        path
    }

    fn register_standin(hub: &Arc<ProviderHub>, id: &str, binary: &Path) {
        hub.register(RegisterSpec {
            account_home: tamma_providers::registry::AccountHome::Isolated,
            instance_id: id.to_owned(),
            driver: "claude".to_owned(),
            display_name: None,
            account: Some(id.to_owned()),
            plan: None,
            billing: None,
            accent_color: None,
            enabled: Some(true),
            models: vec!["claude-opus-5-5".to_owned()],
            config: Some(json!({
                "binary": binary.to_string_lossy(),
                "transport": "stream_json",
            })),
            env: Default::default(),
            plan_limits: Vec::new(),
            credential: None,
        })
        .unwrap();
        hub.set_roles(RolesSetSpec {
            roles: vec![RoleRanking {
                role: "developer".to_owned(),
                entries: vec![ChainEntry {
                    instance_id: id.to_owned(),
                    model: "claude-opus-5-5".to_owned(),
                    tier: None,
                    allow_roles: Vec::new(),
                    deny_roles: Vec::new(),
                }],
                rules: None,
            }],
            expected_revision: None,
        })
        .unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn y5_try_again_runs_short_trial_pass_and_fail_twins_through_real_hub() {
        assert_eq!(SUPPORTED_BLOCKS_V1_PIECE, 0);

        // Twin 1 (PASS): unproven version `"claude 9.9.9"` -> before_ai_start card -> person
        // clicks `"try_again"` -> real short trial runs in its own empty folder with tools off
        // -> PASSES (`tried_ok = 2`) -> step starts and finishes!
        {
            let tmp = tempfile::tempdir().unwrap();
            let bin_dir = tempfile::tempdir().unwrap();
            let run_dir = tmp.path().join("repo");
            let home_dir = tmp.path().join("home");
            std::fs::create_dir_all(&run_dir).unwrap();
            std::fs::create_dir_all(&home_dir).unwrap();

            let fake_bin = write_trial_standin_claude(bin_dir.path(), "claude 9.9.9", false);
            let hub = open_test_hub(tmp.path(), &home_dir);
            register_standin(&hub, "acct-trial-pass", &fake_bin);
            let wf = open_wf(tmp.path());
            ensure_verified_program_trials_recorded(&wf, &hub);
            // Pre-grant local reads so only `version_tried` blocks start.
            {
                let conn = Connection::open(wf.blocks_v1_db_path()).unwrap();
                tamma_workflows::blocks_v1::pre_start::grant_local_reads(
                    &conn,
                    "proj-y5-pass",
                    "claudeAgent",
                    "claude 9.9.9",
                    "2026-12-31T00:00:00Z",
                )
                .unwrap();
            }

            let run_id = "run-y5-trial-pass";
            let blk = simple_task_block(run_id);
            seed_run(&wf, &blk);
            let where_body = json!({
                "form_version": "4.0",
                "piece": 1,
                "run_id": run_id,
                "flow": "demo",
                "version": "1",
                "block": "b1",
                "number": 1,
                "definition": blk.definition,
                "parts": {},
                "settings": {},
                "texts": {},
                "ends_as_done": ["done"],
                "state": {},
                "app_parts": {},
                "at_limit": []
            })
            .to_string();
            let base_url = spawn_http_server("200 OK", "", where_body).await;
            let run_loop = BlocksV1RunLoop::with_piece(wf.clone(), make_client(&base_url), 1);
            let exec = DaemonStepExecutor::new(
                Some(hub),
                wf.clone(),
                run_id.to_owned(),
                Some("proj-y5-pass".to_owned()),
                Some(run_dir),
            );
            let mut port =
                DaemonDriverPort::new(wf.blocks_v1_db_path(), Vec::new(), Box::new(exec));
            let first = run_loop.tick_run(run_id, &mut port, true).await.unwrap();
            let LoopTickOutcome::WaitingForCard { card_id: Some(cid) } = first else {
                panic!("expected before_ai_start card, got {first:?}");
            };
            let ans = wf
                .blocks_v1_answer(json!({ "card_id": cid, "button_id": "try_again" }))
                .unwrap();
            assert_eq!(ans["status"], "action_queued");

            // Next tick runs the real short trial, records `tried_ok = 2`, and completes the step!
            let second = run_loop.tick_run(run_id, &mut port, true).await.unwrap();
            assert!(
                matches!(second, LoopTickOutcome::ReportSaved { .. }),
                "Y5 pass twin: expected ReportSaved after passing short trial, got {second:?}"
            );
        }

        // Twin 2 (FAIL): unproven version `"claude 9.9.8"` creates `trial_probe.txt` in the
        // empty trial folder -> `"try_again"` trial FAILS -> step NEVER starts, card reopens
        // saying the contract trial failed!
        {
            let tmp = tempfile::tempdir().unwrap();
            let bin_dir = tempfile::tempdir().unwrap();
            let run_dir = tmp.path().join("repo");
            let home_dir = tmp.path().join("home");
            std::fs::create_dir_all(&run_dir).unwrap();
            std::fs::create_dir_all(&home_dir).unwrap();

            let fake_bin = write_trial_standin_claude(bin_dir.path(), "claude 9.9.8", true);
            let hub = open_test_hub(tmp.path(), &home_dir);
            register_standin(&hub, "acct-trial-fail", &fake_bin);
            let wf = open_wf(tmp.path());
            ensure_verified_program_trials_recorded(&wf, &hub);
            {
                let conn = Connection::open(wf.blocks_v1_db_path()).unwrap();
                tamma_workflows::blocks_v1::pre_start::grant_local_reads(
                    &conn,
                    "proj-y5-fail",
                    "claudeAgent",
                    "claude 9.9.8",
                    "2026-12-31T00:00:00Z",
                )
                .unwrap();
            }

            let run_id = "run-y5-trial-fail";
            let blk = simple_task_block(run_id);
            seed_run(&wf, &blk);
            let where_body = json!({
                "form_version": "4.0",
                "piece": 1,
                "run_id": run_id,
                "flow": "demo",
                "version": "1",
                "block": "b1",
                "number": 1,
                "definition": blk.definition,
                "parts": {},
                "settings": {},
                "texts": {},
                "ends_as_done": ["done"],
                "state": {},
                "app_parts": {},
                "at_limit": []
            })
            .to_string();
            let base_url = spawn_http_server("200 OK", "", where_body).await;
            let run_loop = BlocksV1RunLoop::with_piece(wf.clone(), make_client(&base_url), 1);
            let exec = DaemonStepExecutor::new(
                Some(hub),
                wf.clone(),
                run_id.to_owned(),
                Some("proj-y5-fail".to_owned()),
                Some(run_dir),
            );
            let mut port =
                DaemonDriverPort::new(wf.blocks_v1_db_path(), Vec::new(), Box::new(exec));
            let first = run_loop.tick_run(run_id, &mut port, true).await.unwrap();
            let LoopTickOutcome::WaitingForCard { card_id: Some(cid) } = first else {
                panic!("expected before_ai_start card, got {first:?}");
            };
            let _ = wf
                .blocks_v1_answer(json!({ "card_id": cid, "button_id": "try_again" }))
                .unwrap();

            let second = run_loop.tick_run(run_id, &mut port, true).await.unwrap();
            assert!(
                matches!(second, LoopTickOutcome::WaitingForCard { card_id: Some(_) }),
                "Y5 fail twin: step must NOT start after failed trial, got {second:?}"
            );
            let oc = wf
                .blocks_v1_get_open_card(json!({ "run_id": run_id }))
                .unwrap();
            assert_eq!(oc["card"]["card_kind"], "before_ai_start");
            let status = oc["card"]["display"]["status_line"].as_str().unwrap_or("");
            assert!(
                status.contains("failed the short contract trial"),
                "Y5 fail twin: card must say the trial failed, got: {status}"
            );
        }
    }

    #[test]
    fn y13_probe_binary_version_times_out_hanging_binary_and_does_not_cache_unknown() {
        let bin_dir = tempfile::tempdir().unwrap();
        let bin_path = bin_dir.path().join("slow-version-cli");
        std::fs::write(&bin_path, "#!/bin/sh\nsleep 30\n").unwrap();
        let mut perms = std::fs::metadata(&bin_path).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&bin_path, perms).unwrap();

        let started = std::time::Instant::now();
        let v1 = DaemonStepExecutor::probe_binary_version(&bin_path.to_string_lossy());
        assert_eq!(v1, "unknown");
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "Y13: probe_binary_version must enforce its 5s timeout"
        );

        // Replace with a fast working binary; because `"unknown"` is never cached, the next probe
        // must pick up the real version immediately.
        std::fs::write(&bin_path, "#!/bin/sh\necho 'claude 2.1.358'\n").unwrap();
        let v2 = DaemonStepExecutor::probe_binary_version(&bin_path.to_string_lossy());
        assert_eq!(v2, "claude 2.1.358");
    }
}

#[derive(Debug)]
struct BarrierExecutor {
    is_slow: bool,
    fast_done: Arc<AtomicBool>,
    calls: Arc<AtomicUsize>,
}

impl StepExecutor for BarrierExecutor {
    fn pre_start_input(&mut self, run_id: &str, stage: &Value) -> Option<PreStartInput> {
        Some(PreStartInput {
            run_id: run_id.to_owned(),
            project_id: "proj-x5".into(),
            step_id: stage["stage_id"].as_str().unwrap_or("t1").to_owned(),
            work_kind: "write".into(),
            is_orchestrator: false,
            step_allows_web: false,
            account_id: Some("acct-x5".into()),
            permission_revoked: false,
            over_spending_limit: false,
            message_waiting: false,
            brief_too_long_for_ai: false,
            has_other_ai_with_larger_window: false,
            program: Some(ProgramVerification {
                program: "claudeAgent".into(),
                version: "2.1.358".into(),
                version_tried: true,
                enforces_tools: true,
                disables_builtin_web_tools: true,
                has_unseen_egress: false,
                has_unseen_local_reads: false,
            }),
        })
    }

    fn run_task(&mut self, _stage: &Value, _brief: &str) -> (AiStepReply, Option<String>) {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if self.is_slow {
            // Blocks until the second run finishes concurrently! If `drive_open_runs_once` ran
            // sequentially, this would time out and fail X5.
            let deadline = std::time::Instant::now() + Duration::from_secs(4);
            while !self.fast_done.load(Ordering::SeqCst) && std::time::Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(15));
            }
            assert!(
                self.fast_done.load(Ordering::SeqCst),
                "X5: fast run did not advance while slow run was executing"
            );
        } else {
            self.fast_done.store(true, Ordering::SeqCst);
        }
        (
            AiStepReply::Done {
                text: "done".into(),
                has_document: true,
            },
            Some("done".into()),
        )
    }

    fn answer_question(&mut self, _stage: &Value, card: &ShownCard) -> CardAnswer {
        CardAnswer {
            question_id: card.question_id.clone(),
            choice: "ok".into(),
            is_yes: true,
            tick_checked: false,
            words: None,
            answered_by: Answerer::Person,
            opens_new_point: false,
        }
    }

    fn run_look_with_text(&mut self, _stage: &Value) -> (Option<String>, String) {
        (Some("ok".into()), "ok".into())
    }

    fn run_record(&mut self, _stage: &Value) -> (String, String) {
        ("note".into(), "saved".into())
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn x5_drive_open_runs_once_advances_fast_run_while_slow_run_is_running() {
    let tmp = tempfile::tempdir().unwrap();
    let wf = open_wf(tmp.path());
    let blk_slow = simple_task_block("run-x5-slow");
    let blk_fast = simple_task_block("run-x5-fast");
    seed_run(&wf, &blk_slow);
    seed_run(&wf, &blk_fast);

    // Dynamic `/where` server returning the matching block for whichever `run_id` asks.
    let def_slow = blk_slow.definition.clone();
    let def_fast = blk_fast.definition.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let d_slow = def_slow.clone();
            let d_fast = def_fast.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                let req_str = String::from_utf8_lossy(&buf[..n]);
                let (rid, def) = if req_str.contains("run-x5-fast") {
                    ("run-x5-fast", d_fast)
                } else {
                    ("run-x5-slow", d_slow)
                };
                let body = json!({
                    "form_version": "4.0",
                    "piece": 1,
                    "run_id": rid,
                    "flow": "demo",
                    "version": "1",
                    "block": "b1",
                    "number": 1,
                    "definition": def,
                    "parts": {},
                    "settings": {},
                    "texts": {},
                    "ends_as_done": ["done"],
                    "state": {},
                    "app_parts": {},
                    "at_limit": []
                })
                .to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes()).await;
                let _ = stream.shutdown().await;
            });
        }
    });
    let base_url = format!("http://{addr}");
    let run_loop = BlocksV1RunLoop::with_piece(wf.clone(), make_client(&base_url), 1);

    let fast_done = Arc::new(AtomicBool::new(false));
    let calls = Arc::new(AtomicUsize::new(0));
    let results = tokio::time::timeout(
        Duration::from_secs(6),
        run_loop.drive_open_runs_once(|rid| {
            DaemonDriverPort::new(
                wf.blocks_v1_db_path(),
                Vec::new(),
                Box::new(BarrierExecutor {
                    is_slow: rid == "run-x5-slow",
                    fast_done: fast_done.clone(),
                    calls: calls.clone(),
                }),
            )
        }),
    )
    .await
    .expect("X5: drive_open_runs_once must advance runs concurrently");
    assert_eq!(results.len(), 2);
    assert!(fast_done.load(Ordering::SeqCst));
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn x12_every_refusal_code_and_http_wait_status_has_proper_card_and_buttons() {
    // 1. Every CONTRACT 628-642 refusal code on `/where` opens a `run_refused` card with its
    //    exact sentence and proper buttons (`other_computer` never offers `try_again`, and
    //    `unknown_run` allows ending locally).
    for (code, expected_substr, allows_local_end) in [
        ("unknown_run", "does not recognize this run", true),
        ("other_computer", "belongs to another computer", false),
        ("no_block_version", "does not have this version", false),
        ("withdrawn", "has been withdrawn", false),
        ("other_form_version", "another form version", false),
        ("not_built_yet", "does not support yet", false),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let wf = open_wf(tmp.path());
        let run_id = format!("run-x12-{code}");
        let blk = simple_task_block(&run_id);
        seed_run(&wf, &blk);
        let base_url =
            spawn_http_server("409 Conflict", "", json!({ "code": code }).to_string()).await;
        let run_loop = BlocksV1RunLoop::with_piece(wf.clone(), make_client(&base_url), 1);
        let mut port = DaemonDriverPort::new(
            wf.blocks_v1_db_path(),
            Vec::new(),
            Box::new(BarrierExecutor {
                is_slow: false,
                fast_done: Arc::new(AtomicBool::new(true)),
                calls: Arc::new(AtomicUsize::new(0)),
            }),
        );
        let out = run_loop.tick_run(&run_id, &mut port, true).await.unwrap();
        let LoopTickOutcome::WaitingForCard { card_id: Some(cid) } = out else {
            panic!("X12 ({code}): expected run_refused card, got {out:?}");
        };
        let oc = wf
            .blocks_v1_get_open_card(json!({ "run_id": run_id }))
            .unwrap();
        assert_eq!(oc["card"]["card_kind"], "run_refused");
        let status = oc["card"]["display"]["status_line"].as_str().unwrap_or("");
        assert!(
            status.contains(expected_substr),
            "X12 ({code}): expected `{expected_substr}` in `{status}`"
        );
        let btns: Vec<&str> = oc["card"]["display"]["buttons"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|b| b["id"].as_str())
            .collect();
        assert!(
            !btns.contains(&"try_again"),
            "X12 ({code}): must not offer try_again, got {btns:?}"
        );
        assert!(btns.contains(&"end_the_run"));

        if allows_local_end {
            let ans = wf
                .blocks_v1_answer(json!({ "card_id": cid, "button_id": "end_the_run" }))
                .unwrap();
            assert_eq!(ans["status"], "action_applied");
            let conn = Connection::open(wf.blocks_v1_db_path()).unwrap();
            assert_eq!(
                restart_recovery::get_local_run_state(&conn, &run_id).unwrap(),
                Some(LocalRunState::Ended),
                "X12 (unknown_run): End the run must finish locally"
            );
        }
    }

    // 2. HTTP 401, 403, 408, 426, 429 (`Retry-After`), 503 all wait WITH a person-readable
    //    waiting reason (never silent).
    for (status_line, extra_hdr, expected_substr) in [
        ("401 Unauthorized", "", "Sign in"),
        ("403 Forbidden", "", "subscription"),
        ("408 Request Timeout", "", "Could not reach"),
        ("426 Upgrade Required", "", "update Tamma Desktop"),
        (
            "429 Too Many Requests",
            "Retry-After: 2\r\n",
            "wait before trying again",
        ),
        ("503 Service Unavailable", "", "Could not reach"),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let wf = open_wf(tmp.path());
        let run_id = format!("run-x12-http-{}", &status_line[..3]);
        let blk = simple_task_block(&run_id);
        seed_run(&wf, &blk);
        let base_url = spawn_http_server(status_line, extra_hdr, "{}".into()).await;
        let run_loop = BlocksV1RunLoop::with_piece(wf.clone(), make_client(&base_url), 1);
        let mut port = DaemonDriverPort::new(
            wf.blocks_v1_db_path(),
            Vec::new(),
            Box::new(BarrierExecutor {
                is_slow: false,
                fast_done: Arc::new(AtomicBool::new(true)),
                calls: Arc::new(AtomicUsize::new(0)),
            }),
        );
        let out = run_loop.tick_run(&run_id, &mut port, true).await.unwrap();
        let LoopTickOutcome::RetryLater { reason } = out else {
            panic!("X12 ({status_line}): expected RetryLater, got {out:?}");
        };
        assert!(
            reason.contains(expected_substr),
            "X12 ({status_line}): expected `{expected_substr}` in `{reason}`"
        );
    }
}

#[test]
fn y9_y10_y11_and_k2_executor_rules() {
    assert_eq!(SUPPORTED_BLOCKS_V1_PIECE, 0);
    // Y9: `RESULT:` counts ONLY on the last non-empty line.
    let valid_opts = vec!["done".to_owned(), "failed".to_owned()];
    let (reply_ok, opt_ok) = DaemonStepExecutor::parse_ai_reply(
        "Earlier note: RESULT: failed\nFinal draft body.\nRESULT: done\n\n",
        &valid_opts,
        &[],
    );
    assert!(matches!(reply_ok, AiStepReply::Done { .. }));
    assert_eq!(opt_ok.as_deref(), Some("done"));

    let (reply_trailing, _) = DaemonStepExecutor::parse_ai_reply(
        "RESULT: done\nTrailing prose after result line.",
        &valid_opts,
        &[],
    );
    assert!(
        matches!(reply_trailing, AiStepReply::Unusable { .. }),
        "Y9: RESULT followed by trailing non-empty line must be Unusable, got {reply_trailing:?}"
    );

    // Y10 & Y11: unbuilt look refused openly; failing git look without `cannot_tell` returns
    // `__look_failed__`; `record` saves `card_question` (not instruction/title).
    let tmp = tempfile::tempdir().unwrap();
    let non_git = tmp.path().join("plain-dir");
    std::fs::create_dir_all(&non_git).unwrap();
    let wf = open_wf(tmp.path());
    let mut exec = DaemonStepExecutor::new(
        None,
        wf,
        "run-y10-y11".into(),
        Some("proj-y10".into()),
        Some(non_git),
    );
    assert!(exec
        .check_look_supported(&json!({ "stage_id": "l1", "look": "unbuilt_custom_probe" }))
        .is_err());
    let (_, look_opt) = exec.run_look_with_text(&json!({
        "stage_id": "l2",
        "look": "git_status",
        "options": ["clean", "dirty"]
    }));
    assert_eq!(
        look_opt, "__look_failed__",
        "Y10: failing git look without cannot_tell must not pick option 0"
    );

    let (rec_text, rec_opt) = exec.run_record(&json!({
        "stage_id": "r1",
        "title": "Internal Title",
        "brief": "Internal instruction",
        "card_question": "What release date was agreed?",
        "options": ["saved"]
    }));
    assert!(rec_text.contains("What release date was agreed?"));
    assert!(!rec_text.contains("Internal instruction"));
    assert_eq!(rec_opt, "saved");

    // K2: `tracker_read` and `forge_read` refuse made-up secrets in issue/PR search queries.
    let resolved = ResolvedBlocksV1Tools::from_stage_tools(
        &["tracker_read".into(), "forge_read".into()],
        false,
    )
    .unwrap();
    let privs = vec!["made-up-secret-key-999".to_owned()];
    for cmd in [
        "gh issue list --repo owner/repo --search made-up-secret-key-999",
        "gh pr list --repo owner/repo --search made-up-secret-key-999",
    ] {
        let req = ApprovalRequest {
            request_id: "c1".into(),
            tool_name: "Bash".into(),
            input: json!({ "command": cmd }),
            tool_use_id: None,
            suggestions: None,
            tool_set: None,
        };
        let dec = validate_blocks_v1_tool_request(
            &resolved,
            None,
            Some("owner/repo"),
            &privs,
            &Default::default(),
            &req,
        );
        assert!(
            matches!(dec, ApprovalDecision::Deny { .. }),
            "K2: gh query containing private value must be denied: {cmd}"
        );
    }
}

#[derive(Debug)]
struct ReviewReadsCaptureExecutor {
    captured_reads: Arc<std::sync::Mutex<Vec<String>>>,
}

impl StepExecutor for ReviewReadsCaptureExecutor {
    fn pre_start_input(&mut self, _run_id: &str, _stage: &Value) -> Option<PreStartInput> {
        unreachable!("pre_start_input_with_reads should be called")
    }

    fn pre_start_input_with_reads(
        &mut self,
        run_id: &str,
        stage: &Value,
        resolved_reads: &[String],
    ) -> Option<PreStartInput> {
        if stage["stage_id"].as_str() == Some("rev1") {
            *self.captured_reads.lock().unwrap() = resolved_reads.to_vec();
        }
        Some(PreStartInput {
            run_id: run_id.to_owned(),
            project_id: "proj-y14".into(),
            step_id: stage["stage_id"].as_str().unwrap_or("t1").to_owned(),
            work_kind: stage["work"].as_str().unwrap_or("write").to_owned(),
            is_orchestrator: false,
            step_allows_web: false,
            account_id: Some("acct-y14".into()),
            permission_revoked: false,
            over_spending_limit: false,
            message_waiting: false,
            brief_too_long_for_ai: false,
            has_other_ai_with_larger_window: false,
            program: Some(ProgramVerification {
                program: "claudeAgent".into(),
                version: "2.1.358".into(),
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
                text: "ok".into(),
                has_document: true,
            },
            Some("done".into()),
        )
    }

    fn answer_question(&mut self, _stage: &Value, card: &ShownCard) -> CardAnswer {
        CardAnswer {
            question_id: card.question_id.clone(),
            choice: "ok".into(),
            is_yes: true,
            tick_checked: false,
            words: None,
            answered_by: Answerer::Person,
            opens_new_point: false,
        }
    }

    fn run_look_with_text(&mut self, _stage: &Value) -> (Option<String>, String) {
        (Some("ok".into()), "ok".into())
    }

    fn run_record(&mut self, _stage: &Value) -> (String, String) {
        ("note".into(), "saved".into())
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn y14_work_review_without_check_field_resolves_prior_author_reads() {
    let tmp = tempfile::tempdir().unwrap();
    let wf = open_wf(tmp.path());
    let run_id = "run-y14-review";
    let blk = ServerBlock {
        run_id: run_id.to_owned(),
        computer: "comp-y14".into(),
        flow: "demo".into(),
        version: "1".into(),
        number: 1,
        definition: json!({
            "stage_id": "b1",
            "options": ["done"],
            "routes": { "done": { "end": "done" } },
            "state": {},
            "inside": {
                "stages": [
                    {
                        "stage_id": "draft1",
                        "kind": "task",
                        "title": "Draft",
                        "work": "write",
                        "options": ["done"],
                        "routes": { "done": { "goto": "rev1" } }
                    },
                    {
                        "stage_id": "rev1",
                        "kind": "task",
                        "title": "Peer Review",
                        "work": "review",
                        "options": ["done"],
                        "routes": { "done": { "end": "done" } }
                    }
                ]
            }
        }),
        parts: Map::new(),
        settings: Map::new(),
        texts: Map::new(),
        ends_as_done: vec!["done".into()],
        inputs: Map::new(),
        initial_state: Map::new(),
    };
    seed_run(&wf, &blk);
    let where_body = json!({
        "form_version": "4.0",
        "piece": 1,
        "run_id": run_id,
        "flow": "demo",
        "version": "1",
        "block": "b1",
        "number": 1,
        "definition": blk.definition,
        "parts": {},
        "settings": {},
        "texts": {},
        "ends_as_done": ["done"],
        "state": {},
        "app_parts": {},
        "at_limit": []
    })
    .to_string();
    let base_url = spawn_http_server("200 OK", "", where_body).await;
    let run_loop = BlocksV1RunLoop::with_piece(wf.clone(), make_client(&base_url), 1);

    let captured = Arc::new(std::sync::Mutex::new(Vec::new()));
    let mut port = DaemonDriverPort::new(
        wf.blocks_v1_db_path(),
        Vec::new(),
        Box::new(ReviewReadsCaptureExecutor {
            captured_reads: captured.clone(),
        }),
    );
    let _ = run_loop.tick_run(run_id, &mut port, true).await.unwrap();
    let _ = run_loop.tick_run(run_id, &mut port, true).await.unwrap();
    let reads = captured.lock().unwrap().clone();
    assert!(
        reads.iter().any(|r| r == "b1/draft1"),
        "Y14: work: review without check field must resolve prior author step b1/draft1, got {reads:?}"
    );
}
