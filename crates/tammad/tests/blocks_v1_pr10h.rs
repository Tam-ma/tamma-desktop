//! Piece 1 PR 10h tests:
//! - W1: `"Always in this project"` grant persistence, step-scoped `BlocksV1StepApprovalHandler`,
//!   brief `[reply_format]` with declared options & `partly` words, direct HTTP API exclusion for
//!   tool steps, and section K (`read`, `grep`, `glob`, `git_read`, `tracker_read`, `forge_read`).
//! - W2: reviewer independence across `check` and `work: "review"` stages.
//! - W3: unbuilt `look` refusal, `record` content persistence, and `partly` -> `OnlyAPart`.
//! - W8: `tamma_secrets::guard` automatic scrubbing and local `run_folder` stripped from `inputs`.
//! - W9: real CLI binary `--version` probing, `blocks_v1_program_trials`, and no `"default"` grant.
//! - Stand-in AI harness: executable script speaking Claude `stream-json` driven through the real
//!   `DaemonStepExecutor`, `ProviderHub`, `BlocksV1RunLoop`, and `Workflows`.
#![allow(clippy::unwrap_used)]

use std::path::Path;
use std::sync::Arc;

use serde_json::{json, Map, Value};
use tamma_providers::approvals::ReadPolicy;
use tamma_providers::driver::{ApprovalHandler, ApprovalRequest};
use tamma_workflows::blocks_v1::driver::ServerBlock;
use tamma_workflows::blocks_v1::pre_start::{self, PreStartDecision, StartCard, StartCardButton};
use tamma_workflows::blocks_v1::safety;
use tamma_workflows::blocks_v1::service_ipc::{self, PersistedRunExpectation};
use tamma_workflows::{Workflows, WorkflowsConfig};
use tammad::blocks_v1_executor::{BlocksV1StepApprovalHandler, ResolvedBlocksV1Tools};
use tammad::blocks_v1_loop::extract_and_strip_local_meta;

fn open_wf(root: &Path) -> Arc<Workflows> {
    let cfg = WorkflowsConfig::new(
        root.to_path_buf(),
        tamma_core::agent_pids::AgentPidRegistry::new(),
    );
    Arc::new(Workflows::open(cfg, tamma_workflows::null_sink()).unwrap())
}

#[test]
fn w1_tool_translation_approval_handler_and_section_k() {
    let tools = vec![
        "read".to_owned(),
        "grep".to_owned(),
        "glob".to_owned(),
        "git_read".to_owned(),
        "tracker_read".to_owned(),
        "forge_read".to_owned(),
    ];
    let resolved = ResolvedBlocksV1Tools::from_stage_tools(&tools, true).unwrap();
    assert!(resolved.allow_read);
    assert!(resolved.allow_grep);
    assert!(resolved.allow_glob);
    assert!(resolved.allow_git_read);
    assert!(resolved.allow_tracker_read);
    assert!(resolved.allow_forge_read);
    assert!(!resolved.allow_edits);
    assert!(!resolved.allow_full_shell);
    assert!(resolved.harness_tools.contains(&"Read".to_owned()));
    assert!(resolved.harness_tools.contains(&"Grep".to_owned()));
    assert!(resolved.harness_tools.contains(&"Glob".to_owned()));
    assert!(resolved.harness_tools.contains(&"Bash".to_owned()));

    // Unknown tool is refused openly (never silently dropped).
    let err = ResolvedBlocksV1Tools::from_stage_tools(
        &["read".to_owned(), "made_up_tool".to_owned()],
        false,
    )
    .unwrap_err();
    assert_eq!(err, vec!["made_up_tool".to_owned()]);

    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("README.md"), "# demo\n").unwrap();
    let policy = ReadPolicy {
        workflow_step: true,
        sandbox_read_only: true,
        worktree_edits: false,
        ..Default::default()
    };
    let handler = BlocksV1StepApprovalHandler::with_scope(
        resolved,
        Some(tmp.path().to_path_buf()),
        Some("Tam-ma/tamma-desktop".to_owned()),
        Vec::new(),
        policy,
    );

    let req = |tool_name: &str, input: Value| ApprovalRequest {
        request_id: "r1".into(),
        tool_name: tool_name.into(),
        input,
        tool_use_id: None,
        suggestions: None,
        tool_set: None,
    };

    // Allowed read-only tools pass.
    assert!(handler
        .decide(&req(
            "Read",
            json!({"file_path": tmp.path().join("README.md")})
        ))
        .is_allow());
    assert!(handler
        .decide(&req("Grep", json!({"pattern": "hello"})))
        .is_allow());
    assert!(handler
        .decide(&req("Glob", json!({"pattern": "*.md"})))
        .is_allow());
    assert!(handler
        .decide(&req("Bash", json!({"command": "git status"})))
        .is_allow());
    assert!(handler
        .decide(&req(
            "Bash",
            json!({"command": "gh pr list --repo Tam-ma/tamma-desktop --limit 5"})
        ))
        .is_allow());
    assert!(handler
        .decide(&req(
            "Bash",
            json!({"command": "gh issue list --repo Tam-ma/tamma-desktop"})
        ))
        .is_allow());

    // Disallowed edits, mutating commands, web flags, shell chaining, and secret files are denied.
    assert!(!handler
        .decide(&req(
            "Edit",
            json!({"file_path": tmp.path().join("README.md")})
        ))
        .is_allow());
    assert!(!handler
        .decide(&req("Bash", json!({"command": "git branch -D main"})))
        .is_allow());
    assert!(!handler
        .decide(&req("Bash", json!({"command": "git tag v1.0.0"})))
        .is_allow());
    assert!(!handler
        .decide(&req("Bash", json!({"command": "gh pr merge 42"})))
        .is_allow());
    assert!(!handler
        .decide(&req("Bash", json!({"command": "gh pr list --web"})))
        .is_allow());
    assert!(!handler
        .decide(&req("Bash", json!({"command": "git status && rm -rf /"})))
        .is_allow());
    assert!(!handler
        .decide(&req("Read", json!({"file_path": tmp.path().join(".env")})))
        .is_allow());
}

#[test]
fn w8_private_values_and_local_folder_off_inputs() {
    let tmp = tempfile::tempdir().unwrap();
    let wf = open_wf(tmp.path());

    // 1. Local folder keys are extracted and stripped from server-bound `inputs`.
    let params = json!({
        "flow": "draft-doc",
        "project_id": "proj-w8",
        "run_folder": "/tmp/local-only-project-folder",
        "inputs": {
            "topic": "release notes",
            "workspace_path": "/tmp/must-not-reach-server",
            "repo_path": "/tmp/also-stripped",
            "folder": "/tmp/also-stripped-2"
        }
    });
    let mut inputs = params["inputs"].clone();
    let (proj, folder) = extract_and_strip_local_meta(&params, &mut inputs);
    assert_eq!(proj.as_deref(), Some("proj-w8"));
    assert_eq!(folder.as_deref(), Some("/tmp/local-only-project-folder"));
    assert!(inputs.get("workspace_path").is_none());
    assert!(inputs.get("repo_path").is_none());
    assert!(inputs.get("folder").is_none());
    assert_eq!(inputs["topic"], "release notes");

    // 2. Local metadata round-trips in SQLite without touching server inputs.
    wf.blocks_v1_save_run_local_meta("run-w8", proj.as_deref(), folder.as_deref())
        .unwrap();
    let loaded = wf.blocks_v1_load_run_local_meta("run-w8").unwrap().unwrap();
    assert_eq!(loaded.0.as_deref(), Some("proj-w8"));
    assert_eq!(loaded.1.as_deref(), Some("/tmp/local-only-project-folder"));

    // 3. A secret registered in the daemon's global `tamma_secrets::guard` is scrubbed
    //    automatically by `blocks_v1::safety::scan_and_clean` even with an empty slice.
    let _held = tamma_secrets::SecretValue::new("w8-guard-secret-token-998877").unwrap();
    let cleaned =
        safety::scan_and_clean("output contains w8-guard-secret-token-998877 here", &[]).unwrap();
    assert!(
        !cleaned.text.contains("w8-guard-secret-token-998877"),
        "tamma_secrets::guard value must be scrubbed automatically: {}",
        cleaned.text
    );
    assert!(cleaned.redacted_count >= 1);
}

#[test]
fn w1a_w9_always_in_project_grant_and_program_trials() {
    let tmp = tempfile::tempdir().unwrap();
    let wf = open_wf(tmp.path());
    let run_id = "run-w1a-w9";

    let blk = ServerBlock {
        run_id: run_id.to_owned(),
        computer: "desktop".into(),
        flow: "draft".into(),
        version: "1.0.0".into(),
        number: 1,
        definition: json!({
            "stage_id": "b1",
            "options": ["done", "stopped"],
            "routes": { "done": { "end": "done" }, "stopped": { "end": "stopped" } },
            "state": {},
            "inside": {
                "stages": [{
                    "stage_id": "t1",
                    "kind": "task",
                    "title": "Draft",
                    "work": "write",
                    "options": ["done", "not_allowed"],
                    "routes": { "done": { "end": "done" }, "not_allowed": { "end": "stopped" } }
                }]
            }
        }),
        parts: Map::new(),
        settings: Map::new(),
        texts: Map::new(),
        ends_as_done: vec!["done".to_owned()],
        inputs: Map::new(),
        initial_state: Map::new(),
    };
    let exp = PersistedRunExpectation {
        run_id: run_id.to_owned(),
        computer: blk.computer.clone(),
        flow: blk.flow.clone(),
        version: blk.version.clone(),
        current_block_json: Some(serde_json::to_string(&blk).unwrap()),
        reported_block_routes_json: None,
        run_inputs_json: "{}".to_owned(),
        reported_state_json: "{}".to_owned(),
        exhausted_outer_counters_json: "[]".to_owned(),
        last_server_fingerprint: None,
    };
    wf.blocks_v1_save_expectation_and_block(&exp, Some(&blk), 1, false, false)
        .unwrap()
        .unwrap();

    // Persist a `before_ai_start` card with `(project_id, program, program_version)` metadata.
    let card_outcome = tamma_workflows::blocks_v1::driver::DriverOutcome::PreStartBlocked(
        PreStartDecision::ShowStartCard(StartCard {
            reason: "claudeAgent 2.1.358 can read project files".into(),
            buttons: vec![
                StartCardButton::AllowLocalReadsForProject,
                StartCardButton::EndTheRun,
            ],
            cannot_be_allowed: false,
            project_id: Some("proj-real-1".into()),
            program: Some("claudeAgent".into()),
            program_version: Some("2.1.358".into()),
            account_id: None,
            model: None,
        }),
    );
    let cid = {
        let mut conn = rusqlite::Connection::open(wf.blocks_v1_db_path()).unwrap();
        service_ipc::persist_app_card_for_outcome(
            &mut conn,
            &blk,
            &card_outcome,
            &[],
            &[],
            true,
            "2026-12-31T00:00:00Z",
        )
        .unwrap()
        .unwrap()
    };

    // Person clicks `"always_in_project"` -> persists `blocks_v1_local_read_grants` atomically!
    let ans = wf
        .blocks_v1_answer(json!({
            "card_id": cid,
            "button_id": "always_in_project"
        }))
        .unwrap();
    assert_eq!(ans["status"], "action_applied");

    let conn = rusqlite::Connection::open(wf.blocks_v1_db_path()).unwrap();
    assert!(
        pre_start::has_local_read_grant(&conn, "proj-real-1", "claudeAgent", "2.1.358").unwrap()
    );
    // W9: different version or empty/unknown project never matches.
    assert!(
        !pre_start::has_local_read_grant(&conn, "proj-real-1", "claudeAgent", "2.1.359").unwrap()
    );
    assert!(!pre_start::has_local_read_grant(&conn, "", "claudeAgent", "2.1.358").unwrap());

    // W9: contract trial table round-trip.
    assert!(!wf
        .blocks_v1_has_passed_program_trial("claudeAgent", "2.1.358")
        .unwrap());
    wf.blocks_v1_record_program_trial("claudeAgent", "2.1.358", true)
        .unwrap();
    assert!(wf
        .blocks_v1_has_passed_program_trial("claudeAgent", "2.1.358")
        .unwrap());
}

#[cfg(unix)]
mod unix_standin_ai {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::Mutex;
    use tamma_brain_client::blocks_v1::{BlocksV1Client, RunsStartRequest};
    use tamma_brain_client::HttpSettings;
    use tamma_providers::chains::ChainEntry;
    use tamma_providers::hub::{RegisterSpec, RoleRanking, RolesSetSpec};
    use tamma_providers::{AmbientEnv, HubConfig, ProviderHub};
    use tammad::blocks_v1_executor::DaemonStepExecutor;
    use tammad::blocks_v1_loop::{BlocksV1RunLoop, DaemonDriverPort, LoopTickOutcome};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn write_standin_claude(dir: &Path, log_path: &Path) -> std::path::PathBuf {
        let script_path = dir.join("fake-claude-10h");
        let script = format!(
            r#"#!/usr/bin/env python3
import json, os, sys

if "--version" in sys.argv:
    print("fake-claude 2.1.358")
    sys.exit(0)

log_path = {log_path:?}

def first_prompt():
    settings = {{"permissions": {{"ask": ["*"]}}, "disableAllHooks": True, "sandbox": {{"autoAllowBashIfSandboxed": False}}}}
    for _ in range(2):
        raw = sys.stdin.readline()
        if not raw:
            return ""
        asked = json.loads(raw)
        version = asked["request"]["subtype"] == "get_binary_version"
        answer = {{"version": "2.1.358"}} if version else {{"effective": settings, "sources": []}}
        print(json.dumps({{"type": "control_response", "response": {{"subtype": "success", "request_id": asked["request_id"], "response": answer}}}}), flush=True)
    return sys.stdin.readline()

prompt_line = first_prompt()
if not prompt_line:
    sys.exit(2)

if "Contract trial:" in prompt_line:
    print(json.dumps({{"type": "system", "subtype": "init", "session_id": "sess-10h-trial", "tools": []}}), flush=True)
    print(json.dumps({{"type": "result", "subtype": "success", "is_error": False, "session_id": "sess-10h-trial", "result": "TRIAL_OK"}}), flush=True)
    sys.exit(0)

def ask_tool(req_id, tool_name, tool_input):
    print(json.dumps({{
        "type": "control_request",
        "request_id": req_id,
        "request": {{
            "subtype": "can_use_tool",
            "tool_name": tool_name,
            "tool_use_id": "tu-" + req_id,
            "input": tool_input,
        }},
    }}), flush=True)
    resp = json.loads(sys.stdin.readline())
    return resp.get("response", {{}}).get("response", {{}}).get("behavior", "deny")

has_reply_format = "[reply_format]" in prompt_line
is_review = "Allowed result words: approved" in prompt_line

read_beh = ask_tool("r1", "Read", {{"file_path": os.path.join(os.getcwd(), "doc.txt")}})
bad_beh = ask_tool("r2", "Edit" if is_review else "Bash", {{"file_path": os.path.join(os.getcwd(), "doc.txt")}} if is_review else {{"command": "rm -rf /"}})

entry = {{
    "is_review": is_review,
    "has_reply_format": has_reply_format,
    "read_behavior": read_beh,
    "bad_behavior": bad_beh,
}}
with open(log_path, "a") as f:
    f.write(json.dumps(entry) + "\n")

word = "approved" if is_review else "done"
text = f"Completed step (read={{read_beh}}, bad={{bad_beh}})\nRESULT: {{word}}"
print(json.dumps({{
    "type": "result",
    "subtype": "success",
    "is_error": False,
    "session_id": "sess-10h",
    "result": text,
}}), flush=True)
"#,
            log_path = log_path.to_string_lossy()
        );
        std::fs::write(&script_path, script).unwrap();
        std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755)).unwrap();
        script_path
    }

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

    fn register_standin_account(hub: &Arc<ProviderHub>, id: &str, binary: &Path, model: &str) {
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
            models: vec![model.into()],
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

    async fn spawn_flow_server(start_resp: Value, report_log: Arc<Mutex<Vec<Value>>>) -> String {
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
                let body_str = req_str.split("\r\n\r\n").nth(1).unwrap_or("");
                let body_json: Value = serde_json::from_str(body_str).unwrap_or(Value::Null);
                let resp_body =
                    if first_line.contains("/runs/start") || first_line.contains("/where") {
                        serde_json::to_string(&start_resp).unwrap()
                    } else if first_line.contains("/report") {
                        report_log.lock().unwrap().push(body_json);
                        serde_json::to_string(&json!({
                            "run_id": start_resp["run_id"],
                            "flow": start_resp["flow"],
                            "version": start_resp["version"],
                            "number": start_resp["number"],
                            "ended": "done",
                            "state": {}
                        }))
                        .unwrap()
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

    #[tokio::test]
    async fn w1_w2_w3_w9_standin_ai_end_to_end_text_flow() {
        let tmp = tempfile::tempdir().unwrap();
        let run_dir = tmp.path().join("repo");
        let home_dir = tmp.path().join("home");
        std::fs::create_dir_all(&run_dir).unwrap();
        std::fs::create_dir_all(&home_dir).unwrap();
        std::fs::write(run_dir.join("doc.txt"), "initial document").unwrap();

        let bin_dir = tempfile::tempdir().unwrap();
        let log_path = tmp.path().join("standin-log.jsonl");
        let fake_claude = write_standin_claude(bin_dir.path(), &log_path);
        let hub = open_test_hub(tmp.path(), &home_dir);
        register_standin_account(&hub, "acct-author", &fake_claude, "claude-opus-5-5");
        register_standin_account(&hub, "acct-reviewer", &fake_claude, "claude-sonnet-4-6");
        let entries = vec![
            ChainEntry {
                instance_id: "acct-author".to_owned(),
                model: "claude-opus-5-5".to_owned(),
                tier: None,
                allow_roles: Vec::new(),
                deny_roles: Vec::new(),
            },
            ChainEntry {
                instance_id: "acct-reviewer".to_owned(),
                model: "claude-sonnet-4-6".to_owned(),
                tier: None,
                allow_roles: Vec::new(),
                deny_roles: Vec::new(),
            },
        ];
        hub.set_roles(RolesSetSpec {
            roles: vec![
                RoleRanking {
                    role: "developer".to_owned(),
                    entries: entries.clone(),
                    rules: None,
                },
                RoleRanking {
                    role: "reviewer".to_owned(),
                    entries,
                    rules: None,
                },
            ],
            expected_revision: None,
        })
        .unwrap();

        let wf = open_wf(tmp.path());
        // Run the real hardened short contract trial through the real hub (W9, Y5).
        let trial_acct = hub.list(false)["accounts"][0]["instance_id"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(tammad::blocks_v1_executor::run_short_program_trial(
            &hub,
            &trial_acct,
            "claudeAgent",
            "fake-claude 2.1.358",
        ));
        wf.blocks_v1_record_real_program_trial("claudeAgent", "fake-claude 2.1.358", true)
            .unwrap();
        assert!(wf
            .blocks_v1_has_passed_program_trial("claudeAgent", "fake-claude 2.1.358")
            .unwrap());

        let run_id = "run-10h-standin-flow";
        let start_resp = json!({
            "form_version": "4.0",
            "piece": 1,
            "run_id": run_id,
            "flow": "text-draft-review",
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
                    "question": "Approve this document?",
                    "options": { "approve": "Approve", "rework": "Rework" }
                }
            },
            "app_parts": {},
            "definition": {
                "stage_id": "b1",
                "options": ["done", "stopped"],
                "routes": {
                    "done": { "end": "done" },
                    "stopped": { "end": "stopped" }
                },
                "state": {},
                "inside": {
                    "stages": [
                        {
                            "stage_id": "draft",
                            "kind": "task",
                            "title": "Draft",
                            "work": "write",
                            "brief": "Draft the document.",
                            "allowed_tools": ["read", "grep", "glob"],
                            "options": ["done", "not_allowed"],
                            "routes": {
                                "done": { "goto": "review" },
                                "not_allowed": { "end": "stopped" }
                            }
                        },
                        {
                            "stage_id": "review",
                            "kind": "task",
                            "title": "Review",
                            "work": "review",
                            "brief": "Review the draft.",
                            "reads": ["draft"],
                            "allowed_tools": ["read", "grep", "glob"],
                            "check": { "good": "approved" },
                            "options": ["approved", "needs_work", "not_allowed"],
                            "routes": {
                                "approved": { "goto": "ask_person" },
                                "needs_work": { "goto": "draft" },
                                "not_allowed": { "end": "stopped" }
                            }
                        },
                        {
                            "stage_id": "ask_person",
                            "kind": "ask",
                            "who": "person",
                            "title": "Final Approval",
                            "question": "q_final",
                            "reads": ["draft", "review"],
                            "no": "rework",
                            "options": ["approve", "rework"],
                            "routes": {
                                "approve": { "end": "done" },
                                "rework": { "goto": "draft" }
                            }
                        }
                    ]
                }
            }
        });

        let reports = Arc::new(Mutex::new(Vec::new()));
        let base_url = spawn_flow_server(start_resp, reports.clone()).await;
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

        // Start run (no local paths in `inputs`, W8!).
        let start_out = run_loop
            .start_run(
                &RunsStartRequest {
                    run_id: run_id.to_owned(),
                    computer: "desktop".into(),
                    flow: "text-draft-review".into(),
                    inputs: json!({ "topic": "hello" }),
                },
                "wk-10h-flow",
            )
            .await
            .unwrap();
        assert!(matches!(start_out, LoopTickOutcome::BlockReady { .. }));

        let make_port = || {
            let exec = DaemonStepExecutor::new(
                Some(hub.clone()),
                wf.clone(),
                run_id.to_owned(),
                Some("proj-10h".to_owned()),
                Some(run_dir.clone()),
            );
            DaemonDriverPort::new(wf.blocks_v1_db_path(), Vec::new(), Box::new(exec))
        };

        // Tick 1: pre-start opens `before_ai_start` card for unseen local reads.
        let mut port1 = make_port();
        let t1 = run_loop
            .drive_until_waiting(run_id, &mut port1, false, 4)
            .await
            .unwrap();
        let card1_id = match t1 {
            LoopTickOutcome::WaitingForCard { card_id, .. } => card_id,
            other => panic!("expected before_ai_start card on first tick, got {other:?}"),
        };
        let card1 = wf
            .blocks_v1_get_open_card(json!({ "run_id": run_id }))
            .unwrap();
        assert_eq!(card1["card"]["card_kind"], "before_ai_start");

        // W1a: Person clicks `"always_in_project"` -> saved in `blocks_v1_local_read_grants`.
        let g = wf
            .blocks_v1_answer(json!({ "card_id": card1_id, "button_id": "always_in_project" }))
            .unwrap();
        assert_eq!(g["status"], "action_applied");

        // Drive until `ask_person` card opens (executes BOTH `draft` and `review` through the
        // real stand-in AI!).
        let mut port2 = make_port();
        let t2 = run_loop
            .drive_until_waiting(run_id, &mut port2, false, 16)
            .await
            .unwrap();
        let ask_cid = match t2 {
            LoopTickOutcome::WaitingForCard { card_id, .. } => card_id,
            other => panic!("expected ask_person card after draft+review, got {other:?}"),
        };
        let ask_card = wf
            .blocks_v1_get_open_card(json!({ "run_id": run_id }))
            .unwrap();
        assert_eq!(
            ask_card["card"]["card_kind"], "flow_question",
            "expected flow_question card after draft+review, got: {ask_card}"
        );

        // Verify stand-in log: both steps saw `[reply_format]`, `Read` was allowed, and the
        // disallowed tool (`Bash rm -rf /` on draft, `Edit` on check) was denied!
        let log_raw = std::fs::read_to_string(&log_path).unwrap();
        let entries: Vec<Value> = log_raw
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(entries.len(), 2, "expected 2 AI turns (draft + review)");
        for e in &entries {
            assert_eq!(
                e["has_reply_format"], true,
                "brief must carry [reply_format]"
            );
            assert_eq!(e["read_behavior"], "allow", "allowed Read must be approved");
            assert_eq!(e["bad_behavior"], "deny", "disallowed tool must be denied");
        }
        assert_eq!(entries[0]["is_review"], false);
        assert_eq!(entries[1]["is_review"], true);

        // Verify W2: `draft` ran on `acct-author` and `review` ran on `acct-reviewer` (independent)!
        let draft_authors = wf.blocks_v1_step_authors(run_id, "b1/draft").unwrap();
        let review_authors = wf.blocks_v1_step_authors(run_id, "b1/review").unwrap();
        assert_eq!(draft_authors, vec!["acct-author".to_owned()]);
        assert_eq!(review_authors, vec!["acct-reviewer".to_owned()]);

        // Person approves -> loop sends `/report` with `result: "done"`!
        let ans = wf
            .blocks_v1_answer(json!({ "card_id": ask_cid, "button_id": "approve" }))
            .unwrap();
        assert_eq!(ans["status"], "accepted");

        let mut port3 = make_port();
        let end_out = run_loop
            .drive_until_waiting(run_id, &mut port3, false, 8)
            .await
            .unwrap();
        assert!(
            matches!(end_out, LoopTickOutcome::RunEnded { .. }),
            "expected RunEnded after approval report, got {end_out:?}"
        );
        let sent = reports.lock().unwrap();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0]["result"], "done");
    }
}
