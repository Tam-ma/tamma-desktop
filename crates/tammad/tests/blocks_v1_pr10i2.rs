#![allow(clippy::unwrap_used)]

//! Integration tests for `blocks.v1` tool request validation, canonical path containment,
//! shared pre-start review-reads resolution, and failure/save-error handling.

use std::path::Path;
#[cfg(unix)]
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

#[cfg(unix)]
use rusqlite::Connection;
use serde_json::{json, Value};
use tamma_brain_client::blocks_v1::{BlocksV1Client, RunsStartRequest};
use tamma_brain_client::HttpSettings;
use tamma_providers::approvals::ReadPolicy;
#[cfg(unix)]
use tamma_providers::chains::ChainEntry;
use tamma_providers::driver::{ApprovalDecision, ApprovalHandler, ApprovalRequest};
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
use tammad::blocks_v1_executor::{
    parse_strict_argv, BlocksV1StepApprovalHandler, DaemonStepExecutor, ResolvedBlocksV1Tools,
};
use tammad::blocks_v1_loop::{BlocksV1RunLoop, DaemonDriverPort, LoopTickOutcome, StepExecutor};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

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

fn open_wf(root: &Path) -> Arc<Workflows> {
    let cfg = WorkflowsConfig::new(
        root.to_path_buf(),
        tamma_core::agent_pids::AgentPidRegistry::new(),
    );
    Arc::new(Workflows::open(cfg, tamma_workflows::null_sink()).unwrap())
}

fn make_req(tool_name: &str, input: Value) -> ApprovalRequest {
    ApprovalRequest {
        request_id: "req-1".into(),
        tool_name: tool_name.into(),
        input,
        tool_use_id: None,
        suggestions: None,
        tool_set: None,
    }
}

#[test]
fn tool_validator_argv_command_and_repo_scope_rules() {
    let tmp = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("README.md"), "# readme\n").unwrap();
    std::fs::write(tmp.path().join(".env"), "API_KEY=secret\n").unwrap();
    let outside_file = outside.path().join("other.txt");
    std::fs::write(&outside_file, "outside\n").unwrap();

    // Strict argv parser rejects shell metacharacters, backgrounding, and wildcards.
    assert!(parse_strict_argv("git status --short").is_some());
    assert!(parse_strict_argv("gh issue list --search \"open bug\"").is_some());
    assert!(parse_strict_argv("git status & id").is_none());
    assert!(parse_strict_argv("git status && id").is_none());
    assert!(parse_strict_argv("git status ; id").is_none());
    assert!(parse_strict_argv("git status | cat").is_none());
    assert!(parse_strict_argv("git status $(id)").is_none());
    assert!(parse_strict_argv("git status `id`").is_none());
    assert!(parse_strict_argv("git status\nid").is_none());
    assert!(parse_strict_argv("git status > out.txt").is_none());
    assert!(parse_strict_argv("git diff *").is_none());

    let tools = vec![
        "read".to_owned(),
        "grep".to_owned(),
        "glob".to_owned(),
        "git_read".to_owned(),
        "tracker_read".to_owned(),
        "forge_read".to_owned(),
    ];
    let resolved = ResolvedBlocksV1Tools::from_stage_tools(&tools, true).unwrap();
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
        vec!["private-token-998877".to_owned()],
        policy,
    );

    // Allowed scoped read-only git and gh commands pass.
    assert!(handler
        .decide(&make_req("Bash", json!({"command": "git status --short"})))
        .is_allow());
    assert!(handler
        .decide(&make_req(
            "Bash",
            json!({"command": "git diff --stat README.md"})
        ))
        .is_allow());
    assert!(handler
        .decide(&make_req(
            "Bash",
            json!({"command": "git log -n 5 --oneline"})
        ))
        .is_allow());
    assert!(handler
        .decide(&make_req(
            "Bash",
            json!({"command": "git show --stat HEAD:README.md"})
        ))
        .is_allow());
    assert!(handler
        .decide(&make_req(
            "Bash",
            json!({"command": "gh pr list --repo Tam-ma/tamma-desktop --limit 5 --state open --json number,title"})
        ))
        .is_allow());
    assert!(handler
        .decide(&make_req(
            "Bash",
            json!({"command": "gh pr list --repo Tam-ma/tamma-desktop --limit 5"})
        ))
        .is_allow());
    assert!(handler
        .decide(&make_req(
            "Bash",
            json!({"command": "gh issue list --repo Tam-ma/tamma-desktop --label bug --search \"open bug\""})
        ))
        .is_allow());
    assert!(handler
        .decide(&make_req(
            "Bash",
            json!({"command": "gh issue view --repo Tam-ma/tamma-desktop 42"})
        ))
        .is_allow());
    // AA4: omitting `--repo` must be refused.
    assert!(!handler
        .decide(&make_req("Bash", json!({"command": "gh issue view 42"})))
        .is_allow());

    // Disallowed chaining, flags, repo overrides, private search values, and path escapes fail.
    assert!(!handler
        .decide(&make_req(
            "Bash",
            json!({"command": "git status & echo hi"})
        ))
        .is_allow());
    assert!(!handler
        .decide(&make_req(
            "Bash",
            json!({"command": "git -c core.pager=cat status"})
        ))
        .is_allow());
    assert!(!handler
        .decide(&make_req(
            "Bash",
            json!({"command": "git diff --no-index README.md .env"})
        ))
        .is_allow());
    assert!(!handler
        .decide(&make_req(
            "Bash",
            json!({"command": format!("git diff {} README.md", outside_file.display())})
        ))
        .is_allow());
    assert!(!handler
        .decide(&make_req("Bash", json!({"command": "git show HEAD:.env"})))
        .is_allow());
    assert!(!handler
        .decide(&make_req(
            "Bash",
            json!({"command": "gh pr list --repo other/repo"})
        ))
        .is_allow());
    assert!(!handler
        .decide(&make_req(
            "Bash",
            json!({"command": "gh pr list --hostname example.com"})
        ))
        .is_allow());
    assert!(!handler
        .decide(&make_req("Bash", json!({"command": "gh pr list --jq ."})))
        .is_allow());
    assert!(!handler
        .decide(&make_req(
            "Bash",
            json!({"command": "gh issue list --search \"private-token-998877\""})
        ))
        .is_allow());
    assert!(!handler
        .decide(&make_req(
            "Bash",
            json!({"command": "gh pr view https://github.com/other/repo/pull/1"})
        ))
        .is_allow());
    assert!(!handler
        .decide(&make_req("Bash", json!({"command": "gh pr merge 12"})))
        .is_allow());
}

#[test]
fn tool_validator_canonical_path_and_protected_file_rules() {
    let run_dir = tempfile::tempdir().unwrap();
    let outside_dir = tempfile::tempdir().unwrap();

    std::fs::create_dir_all(run_dir.path().join("src")).unwrap();
    std::fs::write(run_dir.path().join("src/lib.rs"), "pub fn ok() {}\n").unwrap();
    std::fs::write(run_dir.path().join(".env"), "SECRET=1\n").unwrap();
    std::fs::write(run_dir.path().join("cert.pem"), "PEM\n").unwrap();
    let outside_file = outside_dir.path().join("outside.txt");
    std::fs::write(&outside_file, "outside\n").unwrap();

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&outside_file, run_dir.path().join("escape_link.txt")).unwrap();
        std::os::unix::fs::symlink(
            outside_dir.path().join("does_not_exist.txt"),
            run_dir.path().join("broken_link.txt"),
        )
        .unwrap();
    }

    let edit_tools = vec![
        "read".to_owned(),
        "grep".to_owned(),
        "glob".to_owned(),
        "edit".to_owned(),
    ];
    let resolved = ResolvedBlocksV1Tools::from_stage_tools(&edit_tools, false).unwrap();
    let policy = ReadPolicy {
        workflow_step: true,
        sandbox_read_only: false,
        worktree_edits: true,
        ..Default::default()
    };
    let handler = BlocksV1StepApprovalHandler::with_scope(
        resolved,
        Some(run_dir.path().to_path_buf()),
        None,
        Vec::new(),
        policy,
    );

    // In-folder files pass.
    assert!(handler
        .decide(&make_req(
            "Read",
            json!({"file_path": run_dir.path().join("src/lib.rs")})
        ))
        .is_allow());
    assert!(handler
        .decide(&make_req(
            "Write",
            json!({"file_path": run_dir.path().join("src/new_file.rs")})
        ))
        .is_allow());
    assert!(handler
        .decide(&make_req(
            "apply_patch",
            json!({"patch": "*** Begin Patch\n*** Update File: src/lib.rs\n*** End Patch"})
        ))
        .is_allow());
    assert!(handler
        .decide(&make_req(
            "Grep",
            json!({"path": run_dir.path().join("src"), "pattern": "pub fn"})
        ))
        .is_allow());
    assert!(handler
        .decide(&make_req(
            "Glob",
            json!({"path": run_dir.path().join("src"), "pattern": "*.rs"})
        ))
        .is_allow());

    // Outside paths, missing read targets, symlinks escaping run folder, and protected files fail.
    assert!(!handler
        .decide(&make_req("Read", json!({"file_path": outside_file})))
        .is_allow());
    assert!(!handler
        .decide(&make_req(
            "Read",
            json!({"file_path": run_dir.path().join("missing.rs")})
        ))
        .is_allow());
    assert!(!handler
        .decide(&make_req("Write", json!({"file_path": outside_file})))
        .is_allow());
    assert!(!handler
        .decide(&make_req(
            "Write",
            json!({"file_path": run_dir.path().join("../escape.txt")})
        ))
        .is_allow());
    assert!(!handler
        .decide(&make_req(
            "apply_patch",
            json!({"patch": "*** Begin Patch\n*** Add File: ../escape.txt\n*** End Patch"})
        ))
        .is_allow());
    assert!(!handler
        .decide(&make_req(
            "Read",
            json!({"file_path": run_dir.path().join(".env")})
        ))
        .is_allow());
    assert!(!handler
        .decide(&make_req(
            "Read",
            json!({"file_path": run_dir.path().join("cert.pem")})
        ))
        .is_allow());
    assert!(!handler
        .decide(&make_req(
            "Grep",
            json!({"path": run_dir.path(), "glob": ".env", "pattern": "x"})
        ))
        .is_allow());
    match handler.decide(&make_req(
        "Grep",
        json!({"path": run_dir.path(), "pattern": ".env"}),
    )) {
        ApprovalDecision::AllowOnceWithUpdatedInput { updated_input } => {
            let glob = updated_input["glob"].as_str().unwrap_or("");
            assert!(
                glob.starts_with("!{") && glob.contains("**/.[eE][nN][vV]"),
                "expected secret negation glob on Grep updatedInput, got {glob:?}"
            );
        }
        other => panic!("expected AllowOnceWithUpdatedInput for Grep search text, got {other:?}"),
    }
    assert!(!handler
        .decide(&make_req(
            "Glob",
            json!({"path": run_dir.path(), "pattern": "*.pem"})
        ))
        .is_allow());
    assert!(!handler
        .decide(&make_req(
            "Grep",
            json!({"path": outside_dir.path(), "pattern": "x"})
        ))
        .is_allow());

    #[cfg(unix)]
    {
        assert!(!handler
            .decide(&make_req(
                "Read",
                json!({"file_path": run_dir.path().join("escape_link.txt")})
            ))
            .is_allow());
        assert!(!handler
            .decide(&make_req(
                "Write",
                json!({"file_path": run_dir.path().join("escape_link.txt")})
            ))
            .is_allow());
        assert!(!handler
            .decide(&make_req(
                "Read",
                json!({"file_path": run_dir.path().join("broken_link.txt")})
            ))
            .is_allow());
    }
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

#[cfg(unix)]
fn write_standin_claude_with_failed_first_review(dir: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let state_file = dir.join("review_calls.count");
    let script = dir.join("standin-claude-10i2");
    let body = format!(
        r#"#!/usr/bin/env python3
import json, os, sys

if "--version" in sys.argv:
    print("claude 2.1.358")
    sys.exit(0)

state_file = {state_file:?}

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
    print(json.dumps({{"type": "system", "subtype": "init", "session_id": "sess-10i2-trial", "tools": []}}), flush=True)
    print(json.dumps({{"type": "result", "subtype": "success", "is_error": False, "session_id": "sess-10i2-trial", "result": "TRIAL_OK"}}), flush=True)
    sys.exit(0)

if "REVIEW_STEP" in prompt_line:
    count = 0
    if os.path.exists(state_file):
        with open(state_file, "r") as f:
            count = int(f.read().strip() or "0")
    count += 1
    with open(state_file, "w") as f:
        f.write(str(count))
    if count == 1:
        text = "First review attempt hit a transient issue\nRESULT: failed"
    else:
        text = "Independent review passed on retry\nRESULT: ok"
else:
    text = "Draft document prepared for review\nRESULT: done"

print(json.dumps({{
    "type": "result",
    "subtype": "success",
    "is_error": False,
    "session_id": "sess-10i2",
    "result": text,
}}), flush=True)
"#,
        state_file = state_file.to_string_lossy()
    );
    std::fs::write(&script, body).unwrap();
    let mut perms = std::fs::metadata(&script).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script, perms).unwrap();
    script
}

#[cfg(unix)]
fn make_real_text_flow_start_response(run_id: &str) -> Value {
    // Mirrors the real text flow structure: `draft` -> `review` check with OMITTED `reads` -> `ask`.
    json!({
        "form_version": "4.0",
        "piece": 1,
        "run_id": run_id,
        "flow": "text-flow-10i2",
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
                "question": "Approve the reviewed draft?",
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
                        "brief": "DRAFT_STEP: write the document",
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
                        "brief": "REVIEW_STEP: check the draft",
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
async fn real_text_flow_omitted_reads_review_and_failed_reply_end_to_end() {
    let tmp = tempfile::tempdir().unwrap();
    let run_dir = tmp.path().join("repo");
    let home_dir = tmp.path().join("home");
    std::fs::create_dir_all(&run_dir).unwrap();
    std::fs::create_dir_all(&home_dir).unwrap();
    std::fs::write(run_dir.join("README.md"), "# project\n").unwrap();

    let bin_dir = tempfile::tempdir().unwrap();
    let standin = write_standin_claude_with_failed_first_review(bin_dir.path());

    let wf = open_wf(tmp.path());
    let hub = open_test_hub(tmp.path(), &home_dir);
    register_standin_account(&hub, "acct-author", &standin, "claude-opus-4-6");
    register_standin_account(&hub, "acct-reviewer", &standin, "claude-sonnet-4-6");
    let entries = vec![
        ChainEntry {
            instance_id: "acct-author".to_owned(),
            model: "claude-opus-4-6".to_owned(),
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

    let run_id = "run-10i2-e2e";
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
            "proj-10i2",
            "claudeAgent",
            "claude 2.1.358",
            "2026-12-31T00:00:00Z",
        )
        .unwrap();
    }

    let base_url = spawn_start_server(make_real_text_flow_start_response(run_id)).await;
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

    let start_out = run_loop
        .start_run(
            &RunsStartRequest {
                run_id: run_id.to_owned(),
                computer: "cmp-10i2".into(),
                flow: "text-flow-10i2".into(),
                inputs: json!({}),
            },
            "wk-10i2",
        )
        .await
        .unwrap();
    assert!(matches!(start_out, LoopTickOutcome::BlockReady { .. }));

    let exec = DaemonStepExecutor::new(
        Some(hub.clone()),
        wf.clone(),
        run_id.to_owned(),
        Some("proj-10i2".to_owned()),
        Some(run_dir),
    );
    let mut port = DaemonDriverPort::new(wf.blocks_v1_db_path(), Vec::new(), Box::new(exec));

    // Tick 1: `draft` runs on `acct-author`.
    let t1 = run_loop.tick_run(run_id, &mut port, false).await.unwrap();
    assert!(matches!(t1, LoopTickOutcome::Stepped { .. }), "got {t1:?}");

    // Tick 2: `review` (check with OMITTED `reads`) excludes `acct-author` at pre-start, selects
    // `acct-reviewer`, and receives `RESULT: failed` -> counted as try 1 (retry scheduled), NOT
    // rolled back with an unhandled missing-route error.
    let t2 = run_loop.tick_run(run_id, &mut port, false).await.unwrap();
    assert!(matches!(t2, LoopTickOutcome::Stepped { .. }), "got {t2:?}");

    // Tick 3: `review` retries on `acct-reviewer` and returns `RESULT: ok`, advancing to `ask_person`.
    let t3 = run_loop.tick_run(run_id, &mut port, false).await.unwrap();
    assert!(matches!(t3, LoopTickOutcome::Stepped { .. }), "got {t3:?}");

    // Tick 4: `ask_person` opens the flow question card.
    let t4 = run_loop.tick_run(run_id, &mut port, false).await.unwrap();
    assert!(
        matches!(t4, LoopTickOutcome::WaitingForCard { .. }),
        "got {t4:?}"
    );
    let open = wf
        .blocks_v1_get_open_card(json!({ "run_id": run_id }))
        .unwrap();
    assert_eq!(open["card"]["card_kind"], "flow_question");

    // Verify author and reviewer accounts recorded in `blocks_v1_ai_starts` are distinct!
    let conn = Connection::open(wf.blocks_v1_db_path()).unwrap();
    let draft_author: String = conn
        .query_row(
            "SELECT account_id FROM blocks_v1_ai_starts WHERE run_id = ?1 AND step_id = 'b1/draft' LIMIT 1",
            [run_id],
            |r| r.get(0),
        )
        .unwrap();
    let review_accounts: Vec<String> = conn
        .prepare("SELECT account_id FROM blocks_v1_ai_starts WHERE run_id = ?1 AND step_id = 'b1/review'")
        .unwrap()
        .query_map([run_id], |r| r.get(0))
        .unwrap()
        .map(|r| r.unwrap())
        .collect();
    assert_eq!(draft_author, "acct-author");
    assert_eq!(review_accounts.len(), 2);
    assert!(review_accounts.iter().all(|a| a == "acct-reviewer"));
}

#[derive(Debug)]
struct ScriptedExecutor {
    calls: Arc<AtomicUsize>,
    replies: Mutex<Vec<(AiStepReply, Option<String>)>>,
}

impl StepExecutor for ScriptedExecutor {
    fn pre_start_input(&mut self, run_id: &str, stage: &Value) -> Option<PreStartInput> {
        let step_id = stage
            .get("stage_id")
            .and_then(Value::as_str)
            .unwrap_or("s1")
            .to_owned();
        Some(PreStartInput {
            run_id: run_id.to_owned(),
            project_id: "proj-10i2".to_owned(),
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
                version: "2.1.0".to_owned(),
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
        let mut q = self.replies.lock().unwrap();
        if q.is_empty() {
            (
                AiStepReply::Failed {
                    maybe_text: Some("no scripted reply left".to_owned()),
                },
                None,
            )
        } else {
            q.remove(0)
        }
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
async fn reply_normalization_and_save_error_opens_card_without_restarting() {
    // 1. `parse_ai_reply` classifies `failed`, `blocked`, `cannot`, and rejects `not_allowed`.
    let opts = vec!["done".to_owned(), "not_allowed".to_owned()];
    let (r_na, o_na) = DaemonStepExecutor::parse_ai_reply("nope\nRESULT: not_allowed", &opts, &[]);
    assert!(matches!(r_na, AiStepReply::Unusable { .. }));
    assert!(o_na.is_none());

    let (r_fail, _) =
        DaemonStepExecutor::parse_ai_reply("could not finish\nRESULT: failed", &opts, &[]);
    assert!(matches!(
        r_fail,
        AiStepReply::Failed {
            maybe_text: Some(_)
        }
    ));

    let (r_cannot, _) =
        DaemonStepExecutor::parse_ai_reply("missing context\nRESULT: cannot", &opts, &[]);
    assert!(matches!(
        r_cannot,
        AiStepReply::Failed {
            maybe_text: Some(_)
        }
    ));

    let (r_blocked, _) =
        DaemonStepExecutor::parse_ai_reply("waiting on input\nRESULT: blocked", &opts, &[]);
    assert!(matches!(r_blocked, AiStepReply::Blocked { .. }));

    // 2. Save error during commit (e.g. an un-cleanable NUL byte in the AI reply) opens a
    // `failed_step` card immediately, and 3 subsequent sweeps wait on that card with 0 new starts.
    let tmp = tempfile::tempdir().unwrap();
    let wf = open_wf(tmp.path());
    let run_id = "run-10i2-save-err";
    let start_resp = json!({
        "form_version": "4.0",
        "piece": 1,
        "run_id": run_id,
        "flow": "save-err-flow",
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
                "stages": [
                    {
                        "kind": "task",
                        "stage_id": "t1",
                        "title": "Task 1",
                        "work": "write",
                        "brief": "Produce text",
                        "options": ["done"],
                        "routes": { "done": { "end": "done" } }
                    }
                ]
            },
            "options": ["done", "stopped"],
            "routes": {
                "done": { "end": "done" },
                "stopped": { "end": "stopped" }
            }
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
    let start_out = run_loop
        .start_run(
            &RunsStartRequest {
                run_id: run_id.to_owned(),
                computer: "cmp-10i2".into(),
                flow: "save-err-flow".into(),
                inputs: json!({}),
            },
            "wk-save-err",
        )
        .await
        .unwrap();
    assert!(matches!(start_out, LoopTickOutcome::BlockReady { .. }));
    let calls = Arc::new(AtomicUsize::new(0));
    let exec = ScriptedExecutor {
        calls: calls.clone(),
        replies: Mutex::new(vec![(
            AiStepReply::Done {
                text: "result with un-cleanable \0 byte".to_owned(),
                has_document: true,
            },
            Some("done".to_owned()),
        )]),
    };
    let mut port = DaemonDriverPort::new(wf.blocks_v1_db_path(), Vec::new(), Box::new(exec));

    let out1 = run_loop.tick_run(run_id, &mut port, false).await.unwrap();
    assert!(
        matches!(out1, LoopTickOutcome::WaitingForCard { card_id: Some(_) }),
        "save error must open a card instead of looping, got {out1:?}"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let card1 = wf
        .blocks_v1_get_open_card(json!({ "run_id": run_id }))
        .unwrap();
    let card1_id = card1["card"]["card_id"].as_str().unwrap().to_owned();
    assert_eq!(card1["card"]["card_kind"], "failed_step");

    // 3 subsequent sweeps stay on the exact same open card and NEVER start the AI again.
    for _ in 0..3 {
        let out_n = run_loop.tick_run(run_id, &mut port, false).await.unwrap();
        assert!(matches!(out_n, LoopTickOutcome::WaitingForCard { .. }));
        let card_n = wf
            .blocks_v1_get_open_card(json!({ "run_id": run_id }))
            .unwrap();
        assert_eq!(card_n["card"]["card_id"], card1_id);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }
}
