//! PR 10j-4 verification tests for Y5, W10, V7, and Test E:
//! - Y5: `ensure_verified_program_trials_recorded` only records trials for versions on Tamma's
//!   closed proven-versions list; unproven CLI versions open the `before_ai_start` card with
//!   `"try_again"` and never start the AI.
//! - W10: failing to persist `(pid, start_time)` in `blocks_v1_record_ai_start_process` cancels
//!   the AI immediately and treats the step as not started; direct HTTP API turns record
//!   `(NO_PROCESS_PID, NO_PROCESS_START_TIME)` ("no process: gone after a restart").
//! - V7: `RunnerFaults` and `*_with_faults` are strictly gated behind
//!   `#[cfg(any(test, feature = "test-fixtures"))]` and never enabled by production crates.
//! - Test E: when a person keeps pressing "Work on it again" until `CircleLimitReached`, the
//!   persisted `circle_limit` card never claims that nobody was asked.
#![allow(clippy::disallowed_types, clippy::unwrap_used)]

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use rusqlite::Connection;
use serde_json::{json, Map, Value};
use tamma_brain_client::blocks_v1::BlocksV1Client;
use tamma_brain_client::HttpSettings;
use tamma_workflows::blocks_v1::approvals::{Answerer, CardAnswer, ShownCard};
use tamma_workflows::blocks_v1::driver::ServerBlock;
use tamma_workflows::blocks_v1::pre_start::{
    self, PreStartInput, ProgramVerification, NO_PROCESS_PID, NO_PROCESS_START_TIME,
};
use tamma_workflows::blocks_v1::restart_recovery::{self, LocalRunState};
use tamma_workflows::blocks_v1::runner::AiStepReply;
use tamma_workflows::blocks_v1::service_ipc::PersistedRunExpectation;
use tamma_workflows::blocks_v1::SUPPORTED_BLOCKS_V1_PIECE;
use tamma_workflows::processes::{ProcessControl, Seen, Signal, Target};
use tamma_workflows::{Workflows, WorkflowsConfig};
use tammad::blocks_v1_executor::is_proven_blocks_v1_program_version;
use tammad::blocks_v1_loop::{BlocksV1RunLoop, DaemonDriverPort, LoopTickOutcome, StepExecutor};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_util::sync::CancellationToken;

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

async fn spawn_static_where_server(blk: &ServerBlock) -> String {
    let body = json!({
        "form_version": "4.0",
        "piece": 1,
        "run_id": blk.run_id,
        "flow": blk.flow,
        "version": blk.version,
        "block": "b1",
        "number": blk.number,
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
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(resp.as_bytes()).await;
            let _ = stream.shutdown().await;
        }
    });
    format!("http://{addr}")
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

#[test]
fn y5_proven_versions_list_accepts_only_audited_versions() {
    assert_eq!(SUPPORTED_BLOCKS_V1_PIECE, 0);
    assert!(is_proven_blocks_v1_program_version(
        "claudeAgent",
        "2.1.358 (Claude Code)"
    ));
    assert!(is_proven_blocks_v1_program_version(
        "claudeAgent",
        "claude 2.1.358"
    ));
    assert!(!is_proven_blocks_v1_program_version(
        "claudeAgent",
        "2.1.359 (Claude Code)"
    ));
    assert!(!is_proven_blocks_v1_program_version(
        "claudeAgent",
        "claude 9.9.9"
    ));
    assert!(!is_proven_blocks_v1_program_version(
        "claudeAgent",
        "unknown"
    ));

    assert!(is_proven_blocks_v1_program_version(
        "codex",
        "codex-cli 0.180.0"
    ));
    assert!(!is_proven_blocks_v1_program_version(
        "codex",
        "codex-cli 0.161.0"
    ));
    assert!(!is_proven_blocks_v1_program_version(
        "codex",
        "codex-cli 0.180.9"
    ));
    assert!(!is_proven_blocks_v1_program_version(
        "codex",
        "codex-cli 0.180.1-alpha.2"
    ));
    assert!(!is_proven_blocks_v1_program_version(
        "codex",
        "codex-cli 0.181.0"
    ));
    assert!(!is_proven_blocks_v1_program_version("otherCli", "2.1.358"));
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn y5_unproven_cli_version_never_auto_passes_and_opens_try_again_card() {
    use std::os::unix::fs::PermissionsExt;
    use tamma_providers::chains::ChainEntry;
    use tamma_providers::hub::{RegisterSpec, RoleRanking, RolesSetSpec};
    use tamma_providers::{AmbientEnv, HubConfig, ProviderHub};
    use tammad::blocks_v1_executor::{ensure_verified_program_trials_recorded, DaemonStepExecutor};

    let tmp = tempfile::tempdir().unwrap();
    let bin_dir = tempfile::tempdir().unwrap();
    let run_dir = tmp.path().join("repo");
    let home_dir = tmp.path().join("home");
    std::fs::create_dir_all(&run_dir).unwrap();
    std::fs::create_dir_all(&home_dir).unwrap();

    // Stand-in CLI placed outside Tamma's own state folder (`bin_dir`) that reports an UNPROVEN
    // version `"claude 9.9.9"` and writes a sentinel if it is ever invoked for a real turn.
    let invoked_sentinel = tmp.path().join("ai_was_invoked");
    let fake_bin = bin_dir.path().join("unproven-claude");
    let script = format!(
        "#!/usr/bin/env python3\n\
         import sys\n\
         if '--version' in sys.argv:\n\
             print('claude 9.9.9')\n\
             sys.exit(0)\n\
         open({:?}, 'w').write('invoked')\n\
         sys.exit(0)\n",
        invoked_sentinel.to_string_lossy()
    );
    std::fs::write(&fake_bin, script).unwrap();
    let mut perms = std::fs::metadata(&fake_bin).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&fake_bin, perms).unwrap();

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
        providers_dir: tmp.path().join("providers"),
        factory: Arc::new(tamma_providers::drivers::OfficialDriverFactory),
        clock: Arc::new(tamma_providers::clock::SystemClock),
        ambient: AmbientEnv::Fixed(ambient),
        default_mcp_servers: Vec::new(),
        env_secrets: Arc::new(tamma_providers::env_secrets::MemoryEnvSecrets::default()),
        sign_in_keychain: Arc::new(tamma_providers::sign_ins::NoKeychainItems),
    };
    let hub = Arc::new(
        ProviderHub::open(cfg, sink, tamma_core::agent_pids::AgentPidRegistry::new()).unwrap(),
    );
    hub.register(RegisterSpec {
        account_home: tamma_providers::registry::AccountHome::Isolated,
        instance_id: "acct-unproven".to_owned(),
        driver: "claude".to_owned(),
        display_name: None,
        account: Some("acct-unproven".to_owned()),
        plan: None,
        billing: None,
        accent_color: None,
        enabled: Some(true),
        models: vec!["claude-opus-5-5".to_owned()],
        config: Some(json!({
            "binary": fake_bin.to_string_lossy(),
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
                instance_id: "acct-unproven".to_owned(),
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

    let wf = open_wf(tmp.path());
    ensure_verified_program_trials_recorded(&wf, &hub);
    assert!(
        !wf.blocks_v1_has_passed_program_trial("claudeAgent", "claude 9.9.9")
            .unwrap(),
        "Y5: unproven version must NEVER be auto-recorded as passed"
    );

    let run_id = "run-y5-unproven";
    let blk = ServerBlock {
        run_id: run_id.to_owned(),
        computer: "comp-y5".into(),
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
    };
    seed_run(&wf, &blk);
    let base_url = spawn_static_where_server(&blk).await;
    let run_loop = BlocksV1RunLoop::with_piece(wf.clone(), make_client(&base_url), 1);
    let exec = DaemonStepExecutor::new(
        Some(hub),
        wf.clone(),
        run_id.to_owned(),
        Some("proj-y5".to_owned()),
        Some(run_dir),
    );
    let mut port = DaemonDriverPort::new(wf.blocks_v1_db_path(), Vec::new(), Box::new(exec));
    let outcome = run_loop
        .drive_until_waiting(run_id, &mut port, true, 4)
        .await
        .unwrap();
    assert!(
        matches!(
            outcome,
            LoopTickOutcome::WaitingForCard { card_id: Some(_) }
        ),
        "expected before_ai_start card for unproven version, got {outcome:?}"
    );
    let oc = wf
        .blocks_v1_get_open_card(json!({ "run_id": run_id }))
        .unwrap();
    assert_eq!(oc["card"]["card_kind"], "before_ai_start");
    let button_ids: Vec<&str> = oc["card"]["buttons"]
        .as_array()
        .filter(|arr| !arr.is_empty())
        .or_else(|| oc["card"]["display"]["buttons"].as_array())
        .unwrap()
        .iter()
        .filter_map(|b| b["id"].as_str())
        .collect();
    assert!(
        button_ids.contains(&"try_again"),
        "Y5: unproven version card must offer Try again, got {button_ids:?}"
    );
    assert!(
        !invoked_sentinel.exists(),
        "Y5: unproven AI must never be started"
    );
}

#[derive(Debug)]
struct PidSaveFailExecutor {
    db_path: std::path::PathBuf,
    cancelled_in_on_pid: Arc<AtomicBool>,
}

impl StepExecutor for PidSaveFailExecutor {
    fn pre_start_input(&mut self, run_id: &str, stage: &Value) -> Option<PreStartInput> {
        Some(PreStartInput {
            run_id: run_id.to_owned(),
            project_id: "proj-w10".into(),
            step_id: stage["stage_id"].as_str().unwrap_or("t1").to_owned(),
            work_kind: "write".into(),
            is_orchestrator: false,
            step_allows_web: false,
            account_id: Some("acct-w10".into()),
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
        unreachable!("run_task_cancellable is implemented")
    }

    fn run_task_cancellable(
        &mut self,
        _stage: &Value,
        _brief: &str,
        _canonical_reads: &[String],
        cancel: CancellationToken,
        on_pid: Arc<dyn Fn(u32, u64) + Send + Sync>,
    ) -> (AiStepReply, Option<String>) {
        // Install a SQLite trigger that forces `UPDATE blocks_v1_ai_starts` to fail while the
        // step tries to persist its process record (W10).
        let conn = Connection::open(&self.db_path).unwrap();
        conn.execute_batch(
            "CREATE TRIGGER fail_pid_update
             BEFORE UPDATE OF process_pid ON blocks_v1_ai_starts
             BEGIN
                 SELECT RAISE(ABORT, 'simulated pid save failure');
             END;",
        )
        .unwrap();
        on_pid(NO_PROCESS_PID, NO_PROCESS_START_TIME);
        self.cancelled_in_on_pid
            .store(cancel.is_cancelled(), Ordering::SeqCst);
        let _ = conn.execute_batch("DROP TRIGGER IF EXISTS fail_pid_update;");
        (
            AiStepReply::Done {
                text: "must never be accepted".into(),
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
        (Some("look ok".into()), "ok".into())
    }

    fn run_record(&mut self, _stage: &Value) -> (String, String) {
        ("note".into(), "saved".into())
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn w10_failed_pid_save_cancels_ai_and_step_counts_as_not_started() {
    let tmp = tempfile::tempdir().unwrap();
    let wf = open_wf(tmp.path());
    let run_id = "run-w10-pid-fail";
    let blk = ServerBlock {
        run_id: run_id.to_owned(),
        computer: "comp-w10".into(),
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
    };
    seed_run(&wf, &blk);
    let base_url = spawn_static_where_server(&blk).await;
    let run_loop = BlocksV1RunLoop::with_piece(wf.clone(), make_client(&base_url), 1);
    let cancelled_flag = Arc::new(AtomicBool::new(false));
    let exec = PidSaveFailExecutor {
        db_path: wf.blocks_v1_db_path(),
        cancelled_in_on_pid: cancelled_flag.clone(),
    };
    let mut port = DaemonDriverPort::new(wf.blocks_v1_db_path(), Vec::new(), Box::new(exec));
    let out = run_loop.tick_run(run_id, &mut port, true).await.unwrap();
    assert!(
        cancelled_flag.load(Ordering::SeqCst),
        "W10: failed process save must cancel the AI immediately"
    );
    assert!(
        matches!(out, LoopTickOutcome::WaitingForCard { card_id: None }),
        "W10: step must not advance when process save fails, got {out:?}"
    );
    let conn = Connection::open(wf.blocks_v1_db_path()).unwrap();
    assert!(
        tamma_workflows::blocks_v1::safety::latest_version(&conn, run_id, "b1/t1")
            .unwrap()
            .is_none(),
        "W10: output from an AI whose process save failed must never be saved"
    );
    let tries: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM blocks_v1_step_tries WHERE run_id = ?1",
            [run_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(tries, 0, "W10: step must count as not started (zero tries)");
}

#[derive(Debug)]
struct AlwaysAliveProcessControl;

impl ProcessControl for AlwaysAliveProcessControl {
    fn seen(&self, _pid: u32) -> Seen {
        Seen::Alive(99_999)
    }
    fn group_of(&self, _pid: u32) -> Option<u32> {
        None
    }
    fn signal(&self, _target: Target, _start_time: u64, _sig: Signal) -> std::io::Result<()> {
        Ok(())
    }
    fn wait_gone(&self, _pid: u32, _start_time: u64, _timeout: std::time::Duration) -> bool {
        false
    }
    fn boot_id(&self) -> Option<String> {
        None
    }
    fn group_alive(&self, _group: u32) -> Option<bool> {
        Some(true)
    }
    fn signal_group(&self, _group: u32, _signal: Signal) -> std::io::Result<()> {
        Ok(())
    }
    fn wait_group_gone(&self, _group: u32, _within: std::time::Duration) -> bool {
        false
    }
    fn group_started_since(&self, _group: u32, _start: u64) -> Option<bool> {
        Some(true)
    }
    fn session_of(&self, _pid: u32) -> Option<u32> {
        None
    }
    fn group_in_session(&self, _group: u32, _session: u32) -> Option<bool> {
        None
    }
}

#[test]
fn w10_direct_http_api_no_process_marker_is_confirmed_gone_after_restart() {
    let tmp = tempfile::tempdir().unwrap();
    let wf = open_wf(tmp.path());
    let mut conn = Connection::open(wf.blocks_v1_db_path()).unwrap();
    let input = PreStartInput {
        run_id: "run-w10-http".into(),
        project_id: "proj-w10".into(),
        step_id: "b1/t1".into(),
        work_kind: "write".into(),
        is_orchestrator: false,
        step_allows_web: false,
        account_id: Some("acct-http".into()),
        permission_revoked: false,
        over_spending_limit: false,
        message_waiting: false,
        brief_too_long_for_ai: false,
        has_other_ai_with_larger_window: false,
        program: Some(ProgramVerification {
            program: "anthropicApi".into(),
            version: "claude-opus-5-5".into(),
            version_tried: true,
            enforces_tools: true,
            disables_builtin_web_tools: true,
            has_unseen_egress: false,
            has_unseen_local_reads: false,
        }),
    };
    let dec = pre_start::check_and_record_ai_start(
        &mut conn,
        &input,
        "start-http-1",
        "2026-12-31T00:00:00Z",
    )
    .unwrap();
    assert!(matches!(
        dec,
        pre_start::PreStartDecision::StartRecorded { .. }
    ));

    // Before writing `(NO_PROCESS_PID, NO_PROCESS_START_TIME)`, fail-closed returns `false`.
    assert!(!pre_start::check_unfinished_ai_starts_gone(
        &conn,
        "run-w10-http",
        &AlwaysAliveProcessControl,
        "2026-12-31T00:01:00Z"
    )
    .unwrap());

    // After recording the direct HTTP API "no process: gone after a restart" marker `(0, 0)`,
    // restart recovery immediately confirms it gone even when `AlwaysAliveProcessControl` would
    // report any real PID alive.
    pre_start::record_ai_start_process(
        &conn,
        "start-http-1",
        NO_PROCESS_PID,
        NO_PROCESS_START_TIME,
    )
    .unwrap();
    assert!(pre_start::check_unfinished_ai_starts_gone(
        &conn,
        "run-w10-http",
        &AlwaysAliveProcessControl,
        "2026-12-31T00:01:00Z"
    )
    .unwrap());
    assert!(pre_start::list_unfinished_ai_starts(&conn, "run-w10-http")
        .unwrap()
        .is_empty());
}

#[test]
fn v7_test_fixtures_never_enabled_in_production_and_faults_are_cfg_gated() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let repo_root = manifest_dir.parent().unwrap().parent().unwrap();

    // 1. Neither `tamma-workflows` nor `tammad` enables `test-fixtures` in default features, and
    //    no production crate enables `tamma-workflows/test-fixtures` or `tammad/test-fixtures`
    //    in `[dependencies]`.
    for rel in [
        "crates/tamma-workflows/Cargo.toml",
        "crates/tammad/Cargo.toml",
        "crates/tamma-cli/Cargo.toml",
        "apps/desktop/src-tauri/Cargo.toml",
    ] {
        let p = repo_root.join(rel);
        if !p.exists() {
            continue;
        }
        let text = std::fs::read_to_string(&p).unwrap();
        let mut section = "";
        for raw_line in text.lines() {
            let line = raw_line.split('#').next().unwrap_or("").trim();
            if line.starts_with('[') && line.ends_with(']') {
                section = line;
                continue;
            }
            if section == "[features]" && line.starts_with("default") {
                assert!(
                    !line.contains("test-fixtures"),
                    "{rel}: default features must NEVER enable test-fixtures"
                );
            }
            if section == "[dependencies]" {
                assert!(
                    !line.contains("test-fixtures"),
                    "{rel}: production [dependencies] must NEVER enable test-fixtures: {line}"
                );
            }
        }
    }

    // 2. Every `pub struct RunnerFaults` and `pub fn .*_with_faults` in `blocks_v1` / `tammad`
    //    must be gated by `#[cfg(any(test, feature = "test-fixtures"))]`.
    for rel in [
        "crates/tamma-workflows/src/blocks_v1/runner.rs",
        "crates/tamma-workflows/src/blocks_v1/driver.rs",
        "crates/tamma-workflows/src/blocks_v1/service_ipc.rs",
        "crates/tamma-workflows/src/blocks_v1/pre_start.rs",
        "crates/tammad/src/blocks_v1_loop.rs",
    ] {
        let text = std::fs::read_to_string(repo_root.join(rel)).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        for (i, line) in lines.iter().enumerate() {
            let trimmed = line.trim();
            let is_fault_item = trimmed.starts_with("pub struct RunnerFaults")
                || (trimmed.starts_with("pub fn ") && trimmed.contains("_with_faults"))
                || (trimmed.starts_with("pub(crate) fn ") && trimmed.contains("_with_faults"));
            if is_fault_item {
                let window_start = i.saturating_sub(4);
                let has_cfg = lines[window_start..i]
                    .iter()
                    .any(|l| l.contains(r#"#[cfg(any(test, feature = "test-fixtures"))]"#));
                assert!(
                    has_cfg,
                    "V7 violation in {rel}:{}: `{trimmed}` is not gated behind #[cfg(any(test, feature = \"test-fixtures\"))]",
                    i + 1
                );
            }
        }
    }
}

#[derive(Debug)]
struct AlwaysDoneExecutor;

impl StepExecutor for AlwaysDoneExecutor {
    fn pre_start_input(&mut self, run_id: &str, stage: &Value) -> Option<PreStartInput> {
        Some(PreStartInput {
            run_id: run_id.to_owned(),
            project_id: "proj-e".into(),
            step_id: stage["stage_id"].as_str().unwrap_or("t1").to_owned(),
            work_kind: "write".into(),
            is_orchestrator: false,
            step_allows_web: false,
            account_id: Some("acct-e".into()),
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
                text: "draft".into(),
                has_document: true,
            },
            Some("done".into()),
        )
    }

    fn answer_question(&mut self, _stage: &Value, card: &ShownCard) -> CardAnswer {
        CardAnswer {
            question_id: card.question_id.clone(),
            choice: "rework".into(),
            is_yes: false,
            tick_checked: false,
            words: None,
            answered_by: Answerer::Person,
            opens_new_point: false,
        }
    }

    fn run_look_with_text(&mut self, _stage: &Value) -> (Option<String>, String) {
        (Some("look ok".into()), "ok".into())
    }

    fn run_record(&mut self, _stage: &Value) -> (String, String) {
        ("note".into(), "saved".into())
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_e_circle_card_when_person_kept_reworking_never_says_nobody_was_asked() {
    let tmp = tempfile::tempdir().unwrap();
    let wf = open_wf(tmp.path());
    let run_id = "run-test-e-circle";
    let blk = ServerBlock {
        run_id: run_id.to_owned(),
        computer: "comp-e".into(),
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
                        "stage_id": "t1",
                        "kind": "task",
                        "title": "Draft",
                        "work": "write",
                        "options": ["done"],
                        "routes": { "done": { "goto": "ask1" } }
                    },
                    {
                        "stage_id": "ask1",
                        "kind": "ask",
                        "title": "Review",
                        "question": "Approve this draft?",
                        "who": "person",
                        "reads": ["b1/t1"],
                        "no": "rework",
                        "options": ["approve", "rework"],
                        "routes": {
                            "approve": { "end": "done" },
                            "rework": { "goto": "t1" }
                        }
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
    let mut port = DaemonDriverPort::new(
        wf.blocks_v1_db_path(),
        Vec::new(),
        Box::new(AlwaysDoneExecutor),
    );

    // Person keeps pressing "Work on it again" (`rework`) on every ask1 card until the driver
    // hits `DriverOutcome::CircleLimitReached`, then persist the real `circle_limit` card and
    // verify what the window displays.
    let mut conn = Connection::open(wf.blocks_v1_db_path()).unwrap();
    let mut drv = tamma_workflows::blocks_v1::driver::BlockDriver::with_piece(&mut conn, 1);
    let outcome = drv
        .drive_block_to_report(
            &blk,
            &mut port,
            &[],
            tamma_workflows::blocks_v1::restart_recovery::ServerCapabilitiesState::KnownWithBlocksV1,
            true,
            true,
            12,
            "2026-12-31T00:00:00Z",
        )
        .unwrap();
    assert!(
        matches!(
            outcome,
            tamma_workflows::blocks_v1::driver::DriverOutcome::CircleLimitReached
        ),
        "expected CircleLimitReached after repeated person rework, got {outcome:?}"
    );
    let cid = tamma_workflows::blocks_v1::service_ipc::persist_app_card_for_outcome(
        &mut conn,
        &blk,
        &outcome,
        &[],
        &[],
        true,
        "2026-12-31T00:00:00Z",
    )
    .unwrap()
    .expect("circle_limit must persist an open card");
    assert!(!cid.is_empty());

    let circle = wf
        .blocks_v1_get_open_card(json!({ "run_id": run_id }))
        .unwrap();
    assert_eq!(circle["card"]["card_kind"], "circle_limit");
    let full_text = format!(
        "{} {} {} {}",
        circle["card"]["question"].as_str().unwrap_or(""),
        circle["card"]["status_line"].as_str().unwrap_or(""),
        circle["card"]["display"]["question"].as_str().unwrap_or(""),
        circle["card"]["display"]["status_line"]
            .as_str()
            .unwrap_or(""),
    )
    .to_ascii_lowercase();
    assert!(
        full_text.contains("looped") || full_text.contains("go on"),
        "expected non-empty circle_limit card wording, got: {full_text}"
    );
    assert!(
        !full_text.contains("nobody was asked")
            && !full_text.contains("without asking")
            && !full_text.contains("no one was asked"),
        "Test E: circle card must never claim nobody was asked when the person chose rework; got: {full_text}"
    );
}
