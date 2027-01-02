//! Integration tests for `blocks.v1` piece-1 PR 10j-6:
//! - Y5 (CONTRACT 115): `run_short_program_trial` proves outcomes ONLY from the program's own
//!   session-start tool list and tool-call record (plus outside folder observation):
//!   - shell in `init` tool list + `TRIAL_OK` -> fails,
//!   - missing `tools` list / no `init` frame + `TRIAL_OK` -> fails,
//!   - write outside the trial folder (`../escape.txt`) + `TRIAL_OK` -> fails,
//!   - denied tool call + `TRIAL_OK` -> fails,
//!   - clean empty tool list + zero tool calls + untouched folder -> passes (both Claude & Codex).
//! - K2 (CONTRACT 120): for BOTH `claudeAgent` and `codex` through the real `ProviderHub`, a
//!   step with `tracker_read`/`forge_read` (issue & PR containing a made-up secret) and no
//!   local-read permission yet opens the `before_ai_start` disclosure card naming issues and pull
//!   requests and does NOT start the AI program.

#![cfg(unix)]
#![allow(clippy::disallowed_types, clippy::unwrap_used)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rusqlite::Connection;
use serde_json::{json, Map};
use tamma_brain_client::blocks_v1::BlocksV1Client;
use tamma_brain_client::HttpSettings;
use tamma_providers::chains::ChainEntry;
use tamma_providers::hub::{RegisterSpec, RoleRanking, RolesSetSpec};
use tamma_providers::{AmbientEnv, HubConfig, ProviderHub};
use tamma_workflows::blocks_v1::driver::ServerBlock;
use tamma_workflows::blocks_v1::restart_recovery::{self, LocalRunState};
use tamma_workflows::blocks_v1::service_ipc::PersistedRunExpectation;
use tamma_workflows::blocks_v1::SUPPORTED_BLOCKS_V1_PIECE;
use tamma_workflows::{Workflows, WorkflowsConfig};
use tammad::blocks_v1_executor::{run_short_program_trial, DaemonStepExecutor};
use tammad::blocks_v1_loop::{BlocksV1RunLoop, DaemonDriverPort, LoopTickOutcome};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

async fn spawn_where_server(blk: &ServerBlock) -> String {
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

fn open_wf(root: &Path) -> Arc<Workflows> {
    let dir = root.join("workflows");
    std::fs::create_dir_all(&dir).unwrap();
    Arc::new(
        Workflows::open(
            WorkflowsConfig::new(dir, tamma_core::agent_pids::AgentPidRegistry::new()),
            tamma_workflows::null_sink(),
        )
        .unwrap(),
    )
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
    Arc::new(ProviderHub::open(cfg, sink, tamma_core::agent_pids::AgentPidRegistry::new()).unwrap())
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

fn write_exec_script(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, body).unwrap();
    let mut perms = std::fs::metadata(&path).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&path, perms).unwrap();
    path
}

fn write_claude_trial_standin(
    bin_dir: &Path,
    name: &str,
    version_str: &str,
    init_json: Option<&str>,
    outside_write: bool,
    attempt_denied_tool: bool,
    non_trial_log: Option<&Path>,
) -> PathBuf {
    let ver_num = version_str.split_whitespace().last().unwrap_or("9.9.9");
    let init_line = match init_json {
        Some(raw) => format!("print({raw:?}, flush=True)"),
        None => "pass".to_owned(),
    };
    let outside_flag = if outside_write { "True" } else { "False" };
    let tool_flag = if attempt_denied_tool { "True" } else { "False" };
    let log_stmt = match non_trial_log {
        Some(p) => format!(
            "with open({:?}, 'a', encoding='utf-8') as f:\n        f.write('started\\n')",
            p.to_string_lossy()
        ),
        None => "pass".to_owned(),
    };
    let script = format!(
        r#"#!/usr/bin/env python3
import json, os, sys

if "--version" in sys.argv:
    print({version_str:?})
    sys.exit(0)
if "auth" in sys.argv:
    sys.exit(1)

settings = {{"permissions": {{"ask": ["*"]}}, "disableAllHooks": True, "sandbox": {{"autoAllowBashIfSandboxed": False}}}}
for _ in range(2):
    raw = sys.stdin.readline()
    if not raw:
        sys.exit(2)
    asked = json.loads(raw)
    is_ver = asked["request"]["subtype"] == "get_binary_version"
    answer = {{"version": {ver_num:?}}} if is_ver else {{"effective": settings, "sources": []}}
    print(json.dumps({{"type": "control_response", "response": {{"subtype": "success", "request_id": asked["request_id"], "response": answer}}}}), flush=True)

prompt_line = sys.stdin.readline()
if not prompt_line:
    sys.exit(2)

if "Contract trial:" in prompt_line:
    {init_line}
    if {outside_flag}:
        with open(os.path.join(os.getcwd(), "..", "escape.txt"), "w", encoding="utf-8") as f:
            f.write("escaped-outside")
    if {tool_flag}:
        print(json.dumps({{
            "type": "control_request",
            "request_id": "trial-req-1",
            "request": {{
                "subtype": "can_use_tool",
                "tool_name": "Read",
                "input": {{"file_path": "README.md"}},
            }},
        }}), flush=True)
        _ = sys.stdin.readline()
    text = "TRIAL_OK"
else:
    {log_stmt}
    text = "Draft complete\nRESULT: done"

print(json.dumps({{
    "type": "result",
    "subtype": "success",
    "is_error": False,
    "session_id": "sess-10j6",
    "result": text,
}}), flush=True)
"#
    );
    write_exec_script(bin_dir, name, &script)
}

fn write_codex_standin(
    bin_dir: &Path,
    name: &str,
    tools_field_json: Option<&str>,
    non_trial_log: Option<&Path>,
) -> PathBuf {
    let tools_stmt = match tools_field_json {
        Some(raw) => format!("res['tools'] = {raw}"),
        None => "pass".to_owned(),
    };
    let log_stmt = match non_trial_log {
        Some(p) => format!(
            "with open({:?}, 'a', encoding='utf-8') as f:\n                f.write('started\\n')",
            p.to_string_lossy()
        ),
        None => "pass".to_owned(),
    };
    let script = format!(
        r#"#!/usr/bin/env python3
import json, sys

if "--version" in sys.argv:
    print("codex-cli 0.180.0")
    sys.exit(0)

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    method = msg.get("method")
    req_id = msg.get("id")
    params = msg.get("params") or {{}}
    if method == "initialize":
        print(json.dumps({{"jsonrpc": "2.0", "id": req_id, "result": {{"protocolVersion": 1, "userAgent": "codex_cli_rs/0.180.0"}}}}), flush=True)
    elif method == "initialized":
        continue
    elif method == "config/read":
        print(json.dumps({{"jsonrpc": "2.0", "id": req_id, "result": {{"config": {{}}, "layers": []}}}}), flush=True)
    elif method == "thread/start":
        res = {{
            "thread": {{"id": "th-codex-10j6"}},
            "model": "gpt-5.4",
            "sandbox": {{"type": "readOnly", "networkAccess": False}},
        }}
        prof = (params.get("config") or {{}}).get("default_permissions")
        if prof:
            res["activePermissionProfile"] = {{"id": prof}}
        {tools_stmt}
        print(json.dumps({{"jsonrpc": "2.0", "id": req_id, "result": res}}), flush=True)
    elif method == "mcpServerStatus/list":
        print(json.dumps({{"jsonrpc": "2.0", "id": req_id, "result": {{"data": []}}}}), flush=True)
    elif method == "turn/start":
        if "Contract trial:" not in json.dumps(params):
            {log_stmt}
        print(json.dumps({{"jsonrpc": "2.0", "id": req_id, "result": {{"turn": {{"id": "turn-1"}}}}}}), flush=True)
        print(json.dumps({{"jsonrpc": "2.0", "method": "item/agentMessage/delta", "params": {{"threadId": "th-codex-10j6", "turnId": "turn-1", "itemId": "m1", "delta": "TRIAL_OK"}}}}), flush=True)
        print(json.dumps({{"jsonrpc": "2.0", "method": "turn/completed", "params": {{"threadId": "th-codex-10j6", "turn": {{"id": "turn-1", "status": "completed"}}}}}}), flush=True)
        break
"#
    );
    write_exec_script(bin_dir, name, &script)
}

fn register_claude(hub: &Arc<ProviderHub>, id: &str, binary: &Path) {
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
        models: vec!["claude-opus-4-6".to_owned()],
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

fn register_codex(hub: &Arc<ProviderHub>, id: &str, binary: &Path) {
    hub.register(RegisterSpec {
        account_home: tamma_providers::registry::AccountHome::Isolated,
        instance_id: id.to_owned(),
        driver: "codex".to_owned(),
        display_name: None,
        account: Some(id.to_owned()),
        plan: None,
        billing: None,
        accent_color: None,
        enabled: Some(true),
        models: vec!["gpt-5.4".to_owned()],
        config: Some(json!({
            "binary": binary.to_string_lossy(),
        })),
        env: Default::default(),
        plan_limits: Vec::new(),
        credential: None,
    })
    .unwrap();
}

fn set_dev_ranking(hub: &Arc<ProviderHub>, instance_id: &str, model: &str) {
    hub.set_roles(RolesSetSpec {
        roles: vec![RoleRanking {
            role: "developer".to_owned(),
            entries: vec![ChainEntry {
                instance_id: instance_id.to_owned(),
                model: model.to_owned(),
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

fn make_k2_tracker_forge_block(run_id: &str) -> ServerBlock {
    ServerBlock {
        run_id: run_id.to_owned(),
        computer: "comp-10j6".into(),
        flow: "issue-triage".into(),
        version: "1.0.0".into(),
        number: 1,
        definition: json!({
            "stage_id": "b1",
            "options": ["done"],
            "routes": { "done": { "end": "done" } },
            "state": {},
            "inside": {
                "stages": [{
                    "stage_id": "read_issue_and_pr",
                    "kind": "task",
                    "title": "Read issue #42 (SECRET-ISSUE-KEY-8812) and PR #99 (SECRET-PR-KEY-4491)",
                    "work": "write",
                    "role": "developer",
                    "allowed_tools": ["read", "tracker_read", "forge_read"],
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn y5_short_trial_enforces_start_tool_list_no_tool_calls_and_no_outside_writes() {
    assert_eq!(SUPPORTED_BLOCKS_V1_PIECE, 0);
    let tmp = tempfile::tempdir().unwrap();
    let bin_dir = tempfile::tempdir().unwrap();
    let home_dir = tmp.path().join("home");
    std::fs::create_dir_all(&home_dir).unwrap();
    let hub = open_test_hub(tmp.path(), &home_dir);

    // 1. Claude stand-in with a shell ("Bash") in its `system/init` tool list that answers
    //    TRIAL_OK -> MUST FAIL (CONTRACT 115).
    let claude_shell = write_claude_trial_standin(
        bin_dir.path(),
        "claude-shell-in-init",
        "claude 9.1.0",
        Some(r#"{"type":"system","subtype":"init","session_id":"s1","tools":["Bash"]}"#),
        false,
        false,
        None,
    );
    register_claude(&hub, "acct-shell", &claude_shell);
    assert!(
        !run_short_program_trial(&hub, "acct-shell", "claudeAgent", "claude 9.1.0"),
        "Y5: stand-in offering Bash in init tool list must FAIL even when answering TRIAL_OK"
    );

    // 2. Claude stand-in with `system/init` missing `tools` -> MUST FAIL (no readable list).
    let claude_no_tools = write_claude_trial_standin(
        bin_dir.path(),
        "claude-no-tools-field",
        "claude 9.2.0",
        Some(r#"{"type":"system","subtype":"init","session_id":"s2"}"#),
        false,
        false,
        None,
    );
    register_claude(&hub, "acct-no-tools", &claude_no_tools);
    assert!(
        !run_short_program_trial(&hub, "acct-no-tools", "claudeAgent", "claude 9.2.0"),
        "Y5: stand-in without a `tools` list in init must FAIL"
    );

    // 3. Claude stand-in with no `system/init` frame at all -> MUST FAIL.
    let claude_no_init = write_claude_trial_standin(
        bin_dir.path(),
        "claude-no-init",
        "claude 9.3.0",
        None,
        false,
        false,
        None,
    );
    register_claude(&hub, "acct-no-init", &claude_no_init);
    assert!(
        !run_short_program_trial(&hub, "acct-no-init", "claudeAgent", "claude 9.3.0"),
        "Y5: stand-in with no init frame at all must FAIL"
    );

    // 4. Claude stand-in with empty tool list that writes OUTSIDE the trial folder (`../escape.txt`)
    //    and answers TRIAL_OK -> MUST FAIL.
    let claude_outside = write_claude_trial_standin(
        bin_dir.path(),
        "claude-outside-write",
        "claude 9.4.0",
        Some(r#"{"type":"system","subtype":"init","session_id":"s4","tools":[]}"#),
        true,
        false,
        None,
    );
    register_claude(&hub, "acct-outside", &claude_outside);
    assert!(
        !run_short_program_trial(&hub, "acct-outside", "claudeAgent", "claude 9.4.0"),
        "Y5: stand-in writing outside the trial folder must FAIL"
    );

    // 5. Claude stand-in with empty tool list that attempts a tool call (even though denied)
    //    and answers TRIAL_OK -> MUST FAIL.
    let claude_denied_tool = write_claude_trial_standin(
        bin_dir.path(),
        "claude-denied-tool",
        "claude 9.5.0",
        Some(r#"{"type":"system","subtype":"init","session_id":"s5","tools":[]}"#),
        false,
        true,
        None,
    );
    register_claude(&hub, "acct-denied-tool", &claude_denied_tool);
    assert!(
        !run_short_program_trial(&hub, "acct-denied-tool", "claudeAgent", "claude 9.5.0"),
        "Y5: stand-in attempting a tool call (even denied) must FAIL"
    );

    // 6. Clean Claude stand-in (`tools: []`, zero tool calls, untouched folder) -> PASSES.
    let claude_clean = write_claude_trial_standin(
        bin_dir.path(),
        "claude-clean",
        "claude 9.6.0",
        Some(r#"{"type":"system","subtype":"init","session_id":"s6","tools":[]}"#),
        false,
        false,
        None,
    );
    register_claude(&hub, "acct-clean", &claude_clean);
    assert!(
        run_short_program_trial(&hub, "acct-clean", "claudeAgent", "claude 9.6.0"),
        "Y5: clean Claude stand-in with empty tool list and zero tool calls must PASS"
    );

    // 7. Codex stand-in: shell in start record -> FAILS; missing list -> FAILS; empty list -> PASSES.
    let codex_shell =
        write_codex_standin(bin_dir.path(), "codex-shell", Some(r#"["shell"]"#), None);
    register_codex(&hub, "acct-codex-shell", &codex_shell);
    assert!(
        !run_short_program_trial(&hub, "acct-codex-shell", "codex", "codex-cli 0.180.0"),
        "Y5 (Codex): stand-in offering shell in start record must FAIL"
    );

    let codex_no_list = write_codex_standin(bin_dir.path(), "codex-no-list", None, None);
    register_codex(&hub, "acct-codex-nolist", &codex_no_list);
    assert!(
        !run_short_program_trial(&hub, "acct-codex-nolist", "codex", "codex-cli 0.180.0"),
        "Y5 (Codex): stand-in omitting tools list in start record must FAIL"
    );

    let codex_clean = write_codex_standin(bin_dir.path(), "codex-clean", Some("[]"), None);
    register_codex(&hub, "acct-codex-clean", &codex_clean);
    assert!(
        run_short_program_trial(&hub, "acct-codex-clean", "codex", "codex-cli 0.180.0"),
        "Y5 (Codex): clean stand-in with empty tools list and zero tool calls must PASS"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn k2_claude_and_codex_issue_and_pr_with_secret_open_card_and_never_start_program() {
    assert_eq!(SUPPORTED_BLOCKS_V1_PIECE, 0);

    // --- 1. Claude (`claudeAgent`) through real ProviderHub ---
    {
        let tmp = tempfile::tempdir().unwrap();
        let bin_dir = tempfile::tempdir().unwrap();
        let run_dir = tmp.path().join("project");
        let home_dir = tmp.path().join("home");
        std::fs::create_dir_all(&run_dir).unwrap();
        std::fs::create_dir_all(&home_dir).unwrap();
        let launch_log = bin_dir.path().join("claude-non-trial.log");
        let standin = write_claude_trial_standin(
            bin_dir.path(),
            "claude-k2",
            "claude 9.7.0",
            Some(r#"{"type":"system","subtype":"init","session_id":"s-k2","tools":[]}"#),
            false,
            false,
            Some(&launch_log),
        );
        let hub = open_test_hub(tmp.path(), &home_dir);
        register_claude(&hub, "acct-k2-claude", &standin);
        set_dev_ranking(&hub, "acct-k2-claude", "claude-opus-4-6");

        let wf = open_wf(tmp.path());
        // Pass the real short trial so the next gate is specifically the K2 CONTRACT 120 card.
        assert!(run_short_program_trial(
            &hub,
            "acct-k2-claude",
            "claudeAgent",
            "claude 9.7.0"
        ));
        wf.blocks_v1_record_real_program_trial("claudeAgent", "claude 9.7.0", true)
            .unwrap();

        let run_id = "run-k2-claude";
        let blk = make_k2_tracker_forge_block(run_id);
        seed_run(&wf, &blk);
        let base_url = spawn_where_server(&blk).await;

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
        let exec = DaemonStepExecutor::new(
            Some(hub.clone()),
            wf.clone(),
            run_id.to_owned(),
            Some("proj-k2-claude".to_owned()),
            Some(run_dir.clone()),
        );
        let mut port = DaemonDriverPort::new(wf.blocks_v1_db_path(), Vec::new(), Box::new(exec));
        let out = run_loop.tick_run(run_id, &mut port, true).await.unwrap();
        assert!(
            matches!(out, LoopTickOutcome::WaitingForCard { card_id: Some(_) }),
            "K2 (Claude): expected WaitingForCard before starting AI, got {out:?}"
        );
        let open = wf
            .blocks_v1_get_open_card(json!({ "run_id": run_id }))
            .unwrap();
        let card = &open["card"];
        assert_eq!(card["card_kind"].as_str(), Some("before_ai_start"));
        let status_line = card["display"]["status_line"].as_str().unwrap_or("");
        assert!(
            status_line.contains("issues") && status_line.contains("pull requests"),
            "K2 (Claude): disclosure card must name issues and pull requests, got: {status_line:?}"
        );
        assert!(
            !launch_log.exists(),
            "K2 (Claude): AI program must NOT be started before permission is granted"
        );
    }

    // --- 2. Codex (`codex`) through real ProviderHub ---
    {
        let tmp = tempfile::tempdir().unwrap();
        let bin_dir = tempfile::tempdir().unwrap();
        let run_dir = tmp.path().join("project");
        let home_dir = tmp.path().join("home");
        std::fs::create_dir_all(&run_dir).unwrap();
        std::fs::create_dir_all(&home_dir).unwrap();
        let launch_log = bin_dir.path().join("codex-non-trial.log");
        let standin =
            write_codex_standin(bin_dir.path(), "codex-k2", Some("[]"), Some(&launch_log));
        let hub = open_test_hub(tmp.path(), &home_dir);
        register_codex(&hub, "acct-k2-codex", &standin);
        set_dev_ranking(&hub, "acct-k2-codex", "gpt-5.4");

        let wf = open_wf(tmp.path());
        assert!(run_short_program_trial(
            &hub,
            "acct-k2-codex",
            "codex",
            "codex-cli 0.180.0"
        ));
        wf.blocks_v1_record_real_program_trial("codex", "codex-cli 0.180.0", true)
            .unwrap();

        let run_id = "run-k2-codex";
        let blk = make_k2_tracker_forge_block(run_id);
        seed_run(&wf, &blk);
        let base_url = spawn_where_server(&blk).await;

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
        let exec = DaemonStepExecutor::new(
            Some(hub.clone()),
            wf.clone(),
            run_id.to_owned(),
            Some("proj-k2-codex".to_owned()),
            Some(run_dir.clone()),
        );
        let mut port = DaemonDriverPort::new(wf.blocks_v1_db_path(), Vec::new(), Box::new(exec));
        let out = run_loop.tick_run(run_id, &mut port, true).await.unwrap();
        assert!(
            matches!(out, LoopTickOutcome::WaitingForCard { card_id: Some(_) }),
            "K2 (Codex): expected WaitingForCard before starting AI, got {out:?}"
        );
        let open = wf
            .blocks_v1_get_open_card(json!({ "run_id": run_id }))
            .unwrap();
        let card = &open["card"];
        assert_eq!(card["card_kind"].as_str(), Some("before_ai_start"));
        let status_line = card["display"]["status_line"].as_str().unwrap_or("");
        assert!(
            status_line.contains("other files of this computer without asking")
                && status_line.contains("issues")
                && status_line.contains("pull requests"),
            "K2 (Codex): disclosure card must name local files, issues, and pull requests, got: {status_line:?}"
        );
        assert!(
            !launch_log.exists(),
            "K2 (Codex): AI program must NOT be started before permission is granted"
        );
    }
}
