#![allow(clippy::unwrap_used)]

//! Integration tests for `blocks.v1` piece 1 PR 10i4a:
//! - Single connected AI account flow through `"who_checks"` card and fresh-start check
//! - Single connected AI account with a second model running check automatically
//! - Worker task panic counted as a failed try and opening `failed_step` card after retry cap.

use std::path::Path;
#[cfg(unix)]
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

#[cfg(unix)]
use rusqlite::Connection;
use serde_json::{json, Value};
use tamma_brain_client::blocks_v1::{BlocksV1Client, RunsStartRequest};
use tamma_brain_client::HttpSettings;
#[cfg(unix)]
use tamma_providers::chains::ChainEntry;
#[cfg(unix)]
use tamma_providers::hub::{
    AmbientEnv, HubConfig, ProviderHub, RegisterSpec, RoleRanking, RolesSetSpec,
};
use tamma_workflows::blocks_v1::approvals::{CardAnswer, ShownCard};
use tamma_workflows::blocks_v1::driver::person_choice_answer;
#[cfg(unix)]
use tamma_workflows::blocks_v1::pre_start;
use tamma_workflows::blocks_v1::pre_start::{PreStartInput, ProgramVerification};
use tamma_workflows::blocks_v1::runner::AiStepReply;
use tamma_workflows::{Workflows, WorkflowsConfig};
#[cfg(unix)]
use tammad::blocks_v1_executor::DaemonStepExecutor;
use tammad::blocks_v1_loop::{BlocksV1RunLoop, DaemonDriverPort, LoopTickOutcome, StepExecutor};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn open_wf(root: &Path) -> Arc<Workflows> {
    let cfg = WorkflowsConfig::new(
        root.to_path_buf(),
        tamma_core::agent_pids::AgentPidRegistry::new(),
    );
    Arc::new(Workflows::open(cfg, tamma_workflows::null_sink()).unwrap())
}

async fn spawn_start_server(start_resp: Value) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut buf = vec![0u8; 65536];
            let n = stream.read(&mut buf).await.unwrap_or(0);
            if n == 0 {
                continue;
            }
            let req_str = String::from_utf8_lossy(&buf[..n]);
            let first_line = req_str.lines().next().unwrap_or("");
            let resp_body = if first_line.contains("/runs/start") || first_line.contains("/where") {
                serde_json::to_string(&start_resp).unwrap()
            } else {
                "{}".to_owned()
            };
            let http = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                resp_body.len(),
                resp_body
            );
            let _ = stream.write_all(http.as_bytes()).await;
            let _ = stream.shutdown().await;
        }
    });
    format!("http://{addr}")
}

#[cfg(unix)]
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
    Arc::new(ProviderHub::open(cfg, sink, tamma_core::agent_pids::AgentPidRegistry::new()).unwrap())
}

#[cfg(unix)]
fn register_standin_account(hub: &Arc<ProviderHub>, id: &str, binary: &Path, models: Vec<String>) {
    hub.register(RegisterSpec {
        account_home: tamma_providers::registry::AccountHome::Isolated,
        instance_id: id.into(),
        driver: "claude".into(),
        display_name: None,
        account: Some(id.into()),
        plan: None,
        billing: None,
        accent_color: None,
        enabled: Some(true),
        models,
        config: Some(json!({
            "binary": binary.to_string_lossy(),
            "transport": "stream_json",
        })),
        env: Default::default(),
        plan_limits: Vec::new(),
        credential: None,
    })
    .unwrap();
}

#[cfg(unix)]
fn write_standin_claude(dir: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let script = dir.join("standin-claude-10i4a");
    let body = r#"#!/usr/bin/env python3
import json, sys

if "--version" in sys.argv:
    print("claude 2.1.358")
    sys.exit(0)

def first_prompt():
    settings = {"permissions": {"ask": ["*"]}, "disableAllHooks": True, "sandbox": {"autoAllowBashIfSandboxed": False}}
    for _ in range(2):
        raw = sys.stdin.readline()
        if not raw:
            return ""
        asked = json.loads(raw)
        version = asked["request"]["subtype"] == "get_binary_version"
        answer = {"version": "2.1.358"} if version else {"effective": settings, "sources": []}
        print(json.dumps({"type": "control_response", "response": {"subtype": "success", "request_id": asked["request_id"], "response": answer}}), flush=True)
    return sys.stdin.readline()

prompt_line = first_prompt()
if not prompt_line:
    sys.exit(2)

if "Contract trial:" in prompt_line:
    print(json.dumps({"type": "system", "subtype": "init", "session_id": "sess-10i4a-trial", "tools": []}), flush=True)
    print(json.dumps({"type": "result", "subtype": "success", "is_error": False, "session_id": "sess-10i4a-trial", "result": "TRIAL_OK"}), flush=True)
    sys.exit(0)

if "REVIEW_STEP" in prompt_line:
    text = "Review completed in a fresh start\nRESULT: ok"
else:
    text = "Threat model draft prepared\nRESULT: done"

print(json.dumps({
    "type": "result",
    "subtype": "success",
    "is_error": False,
    "session_id": "sess-10i4a",
    "result": text,
}), flush=True)
"#;
    std::fs::write(&script, body).unwrap();
    let mut perms = std::fs::metadata(&script).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script, perms).unwrap();
    script
}

#[cfg(unix)]
fn make_threat_model_start_resp(run_id: &str) -> Value {
    json!({
        "form_version": "4.0",
        "piece": 1,
        "run_id": run_id,
        "flow": "threat-model",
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
                "question": "Approve the threat model?",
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
                        "brief": "DRAFT_STEP: write the threat model",
                        "done_when": "document",
                        "allowed_tools": ["read", "grep", "glob"],
                        "options": ["done"],
                        "routes": { "done": { "goto": "review" } }
                    },
                    {
                        "kind": "task",
                        "stage_id": "review",
                        "title": "Review",
                        "work": "review",
                        "check": { "good": "ok" },
                        "brief": "REVIEW_STEP: check the threat model",
                        "allowed_tools": ["read", "grep", "glob"],
                        "options": ["ok", "needs_changes"],
                        "routes": {
                            "ok": { "goto": "ask_person" },
                            "needs_changes": { "goto": "draft" }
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
async fn single_connected_ai_opens_who_checks_card_and_completes_flow() {
    let tmp = tempfile::tempdir().unwrap();
    let run_dir = tmp.path().join("repo");
    let home_dir = tmp.path().join("home");
    std::fs::create_dir_all(&run_dir).unwrap();
    std::fs::create_dir_all(&home_dir).unwrap();
    std::fs::write(run_dir.join("README.md"), "# app\n").unwrap();

    let bin_dir = tempfile::tempdir().unwrap();
    let standin = write_standin_claude(bin_dir.path());

    let wf = open_wf(tmp.path());
    let hub = open_test_hub(tmp.path(), &home_dir);
    // Register ONLY ONE AI account and save a 1-model ranking (`claude-opus-4-6`) for both
    // `developer` and `reviewer` so no unranked built-in catalog model is substituted.
    register_standin_account(
        &hub,
        "acct-only",
        &standin,
        vec!["claude-opus-4-6".to_owned()],
    );
    let single_entry = ChainEntry {
        instance_id: "acct-only".to_owned(),
        model: "claude-opus-4-6".to_owned(),
        tier: None,
        allow_roles: Vec::new(),
        deny_roles: Vec::new(),
    };
    hub.set_roles(RolesSetSpec {
        roles: vec![
            RoleRanking {
                role: "developer".to_owned(),
                entries: vec![single_entry.clone()],
                rules: None,
            },
            RoleRanking {
                role: "reviewer".to_owned(),
                entries: vec![single_entry],
                rules: None,
            },
        ],
        expected_revision: None,
    })
    .unwrap();

    let run_id = "run-10i4a-one-ai";
    let trial_acct = hub.list(false)["accounts"][0]["instance_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(tammad::blocks_v1_executor::run_short_program_trial(
        &hub,
        &trial_acct,
        "claudeAgent",
        "claude 2.1.358",
    ));
    wf.blocks_v1_record_real_program_trial("claudeAgent", "claude 2.1.358", true)
        .unwrap();
    {
        let conn = Connection::open(wf.blocks_v1_db_path()).unwrap();
        pre_start::grant_local_reads(
            &conn,
            "proj-10i4a",
            "claudeAgent",
            "claude 2.1.358",
            "2026-12-31T00:00:00Z",
        )
        .unwrap();
    }

    let base_url = spawn_start_server(make_threat_model_start_resp(run_id)).await;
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
                flow: "threat-model".into(),
                inputs: json!({}),
            },
            "wk-one-ai",
        )
        .await
        .unwrap();

    let exec = DaemonStepExecutor::new(
        Some(hub.clone()),
        wf.clone(),
        run_id.to_owned(),
        Some("proj-10i4a".to_owned()),
        Some(run_dir),
    );
    let mut port = DaemonDriverPort::new(wf.blocks_v1_db_path(), Vec::new(), Box::new(exec));

    // Tick 1: `draft` completes on `acct-only`.
    assert!(matches!(
        run_loop.tick_run(run_id, &mut port, false).await.unwrap(),
        LoopTickOutcome::Stepped { .. }
    ));

    // Tick 2: `review` opens the `"who_checks"` card (NOT "no connected AI account").
    let t2 = run_loop.tick_run(run_id, &mut port, false).await.unwrap();
    assert!(
        matches!(t2, LoopTickOutcome::WaitingForCard { card_id: Some(_) }),
        "expected who_checks card, got {t2:?}"
    );
    let wc = wf
        .blocks_v1_get_open_card(json!({ "run_id": run_id }))
        .unwrap();
    assert_eq!(wc["card"]["card_kind"], "who_checks");
    let wc_cid = wc["card"]["card_id"].as_str().unwrap().to_owned();
    let btn_ids: Vec<&str> = wc["card"]["display"]["buttons"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|b| b.get("id").and_then(Value::as_str))
        .collect();
    assert!(btn_ids.contains(&"same_model_fresh"));
    assert!(btn_ids.contains(&"always_in_project"));
    assert!(btn_ids.contains(&"i_check_myself"));

    // Person clicks `"same_model_fresh"` -> next tick runs review in a fresh start and advances
    // to the final `ask_person` card!
    let ans = wf
        .blocks_v1_answer(json!({ "card_id": wc_cid, "button_id": "same_model_fresh" }))
        .unwrap();
    assert_eq!(ans["action"], "use_same_model_fresh");

    assert!(matches!(
        run_loop.tick_run(run_id, &mut port, false).await.unwrap(),
        LoopTickOutcome::Stepped { .. }
    ));
    let t4 = run_loop.tick_run(run_id, &mut port, false).await.unwrap();
    assert!(matches!(t4, LoopTickOutcome::WaitingForCard { .. }));
    let final_card = wf
        .blocks_v1_get_open_card(json!({ "run_id": run_id }))
        .unwrap();
    assert_eq!(final_card["card"]["card_kind"], "flow_question");
}

#[cfg(unix)]
#[tokio::test]
async fn single_account_with_second_model_checks_automatically_in_fresh_start() {
    let tmp = tempfile::tempdir().unwrap();
    let run_dir = tmp.path().join("repo");
    let home_dir = tmp.path().join("home");
    std::fs::create_dir_all(&run_dir).unwrap();
    std::fs::create_dir_all(&home_dir).unwrap();
    std::fs::write(run_dir.join("README.md"), "# app\n").unwrap();

    let bin_dir = tempfile::tempdir().unwrap();
    let standin = write_standin_claude(bin_dir.path());

    let wf = open_wf(tmp.path());
    let hub = open_test_hub(tmp.path(), &home_dir);
    register_standin_account(
        &hub,
        "acct-two-models",
        &standin,
        vec!["claude-opus-4-6".to_owned(), "claude-sonnet-4-6".to_owned()],
    );
    // CC5: explicitly rank both models for `developer` and `reviewer` (no unranked model fallback).
    let opus_entry = ChainEntry {
        instance_id: "acct-two-models".to_owned(),
        model: "claude-opus-4-6".to_owned(),
        tier: None,
        allow_roles: Vec::new(),
        deny_roles: Vec::new(),
    };
    let sonnet_entry = ChainEntry {
        instance_id: "acct-two-models".to_owned(),
        model: "claude-sonnet-4-6".to_owned(),
        tier: None,
        allow_roles: Vec::new(),
        deny_roles: Vec::new(),
    };
    hub.set_roles(RolesSetSpec {
        roles: vec![
            RoleRanking {
                role: "developer".to_owned(),
                entries: vec![opus_entry.clone()],
                rules: None,
            },
            RoleRanking {
                role: "reviewer".to_owned(),
                entries: vec![opus_entry, sonnet_entry],
                rules: None,
            },
        ],
        expected_revision: None,
    })
    .unwrap();

    let run_id = "run-10i4a-two-models";
    let trial_acct = hub.list(false)["accounts"][0]["instance_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(tammad::blocks_v1_executor::run_short_program_trial(
        &hub,
        &trial_acct,
        "claudeAgent",
        "claude 2.1.358",
    ));
    wf.blocks_v1_record_real_program_trial("claudeAgent", "claude 2.1.358", true)
        .unwrap();
    {
        let conn = Connection::open(wf.blocks_v1_db_path()).unwrap();
        pre_start::grant_local_reads(
            &conn,
            "proj-10i4a",
            "claudeAgent",
            "claude 2.1.358",
            "2026-12-31T00:00:00Z",
        )
        .unwrap();
    }

    let base_url = spawn_start_server(make_threat_model_start_resp(run_id)).await;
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
                flow: "threat-model".into(),
                inputs: json!({}),
            },
            "wk-two-models",
        )
        .await
        .unwrap();

    let exec = DaemonStepExecutor::new(
        Some(hub.clone()),
        wf.clone(),
        run_id.to_owned(),
        Some("proj-10i4a".to_owned()),
        Some(run_dir),
    );
    let mut port = DaemonDriverPort::new(wf.blocks_v1_db_path(), Vec::new(), Box::new(exec));

    // Draft -> Review (runs automatically on second model) -> Final ask card.
    assert!(matches!(
        run_loop.tick_run(run_id, &mut port, false).await.unwrap(),
        LoopTickOutcome::Stepped { .. }
    ));
    assert!(matches!(
        run_loop.tick_run(run_id, &mut port, false).await.unwrap(),
        LoopTickOutcome::Stepped { .. }
    ));
    let t3 = run_loop.tick_run(run_id, &mut port, false).await.unwrap();
    assert!(matches!(t3, LoopTickOutcome::WaitingForCard { .. }));
    let final_card = wf
        .blocks_v1_get_open_card(json!({ "run_id": run_id }))
        .unwrap();
    assert_eq!(final_card["card"]["card_kind"], "flow_question");
}

#[derive(Debug)]
struct PanickingExecutor {
    calls: Arc<AtomicUsize>,
}

impl StepExecutor for PanickingExecutor {
    fn pre_start_input(&mut self, run_id: &str, stage: &Value) -> Option<PreStartInput> {
        let step_id = stage
            .get("stage_id")
            .and_then(Value::as_str)
            .unwrap_or("t1")
            .to_owned();
        Some(PreStartInput {
            run_id: run_id.to_owned(),
            project_id: "proj-panic".to_owned(),
            step_id,
            work_kind: "task".to_owned(),
            is_orchestrator: false,
            step_allows_web: false,
            account_id: Some("acct-1".to_owned()),
            permission_revoked: false,
            over_spending_limit: false,
            message_waiting: false,
            brief_too_long_for_ai: false,
            has_other_ai_with_larger_window: false,
            program: Some(ProgramVerification {
                program: "claudeAgent".to_owned(),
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
        self.calls.fetch_add(1, Ordering::SeqCst);
        panic!("simulated worker panic");
    }

    fn answer_question(&mut self, _stage: &Value, card: &ShownCard) -> CardAnswer {
        person_choice_answer(&card.question_id, "", false)
    }

    fn run_look_with_text(&mut self, _stage: &Value) -> (Option<String>, String) {
        (None, "cannot_tell".into())
    }

    fn run_record(&mut self, _stage: &Value) -> (String, String) {
        ("recorded".into(), "done".into())
    }
}

#[tokio::test]
async fn worker_panic_counts_as_failed_try_and_opens_failed_step_card() {
    let tmp = tempfile::tempdir().unwrap();
    let wf = open_wf(tmp.path());
    let run_id = "run-10i4a-panic";
    let start_resp = json!({
        "form_version": "4.0",
        "piece": 1,
        "run_id": run_id,
        "flow": "panic-flow",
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

    let base_url = spawn_start_server(start_resp).await;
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
                flow: "panic-flow".into(),
                inputs: json!({}),
            },
            "wk-panic",
        )
        .await
        .unwrap();

    let calls = Arc::new(AtomicUsize::new(0));
    let mut port = DaemonDriverPort::new(
        wf.blocks_v1_db_path(),
        Vec::new(),
        Box::new(PanickingExecutor {
            calls: calls.clone(),
        }),
    );

    // 3 tries (1st + 2 retries): tries 1 & 2 schedule retry; try 3 opens `failed_step` card!
    assert!(matches!(
        run_loop.tick_run(run_id, &mut port, false).await.unwrap(),
        LoopTickOutcome::Stepped { .. }
    ));
    assert!(matches!(
        run_loop.tick_run(run_id, &mut port, false).await.unwrap(),
        LoopTickOutcome::Stepped { .. }
    ));
    let t3 = run_loop.tick_run(run_id, &mut port, false).await.unwrap();
    assert!(
        matches!(t3, LoopTickOutcome::WaitingForCard { card_id: Some(_) }),
        "expected failed_step card after 3 panics, got {t3:?}"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 3);

    let card = wf
        .blocks_v1_get_open_card(json!({ "run_id": run_id }))
        .unwrap();
    assert_eq!(card["card"]["card_kind"], "failed_step");
}
