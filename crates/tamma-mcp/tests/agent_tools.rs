//! Agent-messaging MCP surface: what an agent can reach through `tamma mcp`.
//!
//! Complements `stdio.rs` (protocol round trips, scrubbing, gating) with the write-tool
//! contract: client-supplied identity fields are refused before the daemon is contacted,
//! argument boundaries match the daemon contract, the wait deadline is extended, daemon
//! errors keep their stable code and retry hint, and the credential is never echoed.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::VecDeque;

use serde_json::{json, Value};
use tamma_mcp::{ControlPlane, McpServer, ToolPolicy};

/// A real-shaped credential so the shared redactor recognises it.
const TOKEN: &str = "tamma_agent_0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

#[derive(Debug, Default)]
struct Plane {
    calls: Vec<(String, Value)>,
    timeouts: Vec<u64>,
    replies: VecDeque<Result<Value, String>>,
}

impl ControlPlane for Plane {
    fn call_with_timeout(
        &mut self,
        method: &str,
        params: Value,
        timeout: u64,
    ) -> Result<Value, String> {
        self.calls.push((method.to_owned(), params));
        self.timeouts.push(timeout);
        self.replies
            .pop_front()
            .unwrap_or_else(|| Ok(json!({"ok": true})))
    }
    fn call(&mut self, method: &str, params: Value) -> Result<Value, String> {
        self.call_with_timeout(method, params, 30_000)
    }
}

fn run(server: &mut McpServer<Plane>, requests: &[Value]) -> Vec<Value> {
    let mut input = String::new();
    for r in requests {
        input.push_str(&r.to_string());
        input.push('\n');
    }
    let mut out = Vec::new();
    server.serve(input.as_bytes(), &mut out).unwrap();
    String::from_utf8(out)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn init_requests() -> Vec<Value> {
    vec![
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "tamma-test", "version": "test"}}}),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
    ]
}

fn call_request(id: i64, name: &str, arguments: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": "tools/call",
        "params": {"name": name, "arguments": arguments}})
}

fn tool_text(result: &Value) -> String {
    result["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn tool_names(server: &mut McpServer<Plane>) -> Vec<String> {
    let frames = run(
        server,
        &[json!({"jsonrpc": "2.0", "id": 99, "method": "tools/list"})],
    );
    frames[0]["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn write_tools_are_absent_without_a_credential_in_the_environment() {
    // `McpServer::new` reads TAMMA_AGENT_CONFIG / TAMMA_AGENT_TOKEN from the environment;
    // neither is set here, so even the agent profile narrows to read-only tools.
    let mut server = McpServer::new(Plane::default(), ToolPolicy::agent());
    let names = tool_names(&mut server);
    assert!(names.contains(&"tamma_thread_messages".to_owned()));
    assert!(
        !names.contains(&"tamma_thread_send".to_owned()),
        "no credential, no write tools: {names:?}"
    );
    assert!(!names.contains(&"tamma_thread_wait".to_owned()));
    let write = server.handle(call_request(
        1,
        "tamma_thread_send",
        json!({"thread_id": "t", "text": "hi"}),
    ));
    assert_eq!(write.unwrap()["error"]["code"], -32602);
    assert!(server.into_plane().calls.is_empty());
}

#[test]
fn client_supplied_identity_fields_are_refused_before_the_daemon_is_contacted() {
    let mut server = McpServer::with_token(
        Plane::default(),
        ToolPolicy::agent(),
        Some(TOKEN.to_owned()),
    );
    let mut requests = init_requests();
    for args in [
        json!({"thread_id": "t1", "text": "hi", "sender_thread_id": "th-9"}),
        json!({"thread_id": "t1", "text": "hi", "sender_kind": "agent"}),
        json!({"thread_id": "t1", "text": "hi", "sender_attempt_id": "att-1"}),
        json!({"thread_id": "t1", "text": "hi", "agent_token": TOKEN}),
        json!({"thread_id": "t1", "text": "hi", "hop": 3}),
    ] {
        requests.push(call_request(
            requests.len() as i64,
            "tamma_thread_send",
            args,
        ));
    }
    let responses = run(&mut server, &requests);
    for response in &responses[1..] {
        assert_eq!(response["result"]["isError"], true, "{response}");
        assert!(
            tool_text(response).starts_with("unknown argument `"),
            "arguments are allowlisted: {}",
            tool_text(response)
        );
    }
    let plane = server.into_plane();
    assert!(plane.calls.is_empty(), "no spoofed call reached the daemon");
}

#[test]
fn argument_boundaries_match_the_daemon_contract() {
    let mut server = McpServer::with_token(
        Plane::default(),
        ToolPolicy::agent(),
        Some(TOKEN.to_owned()),
    );
    let oversized = "x".repeat(32 * 1024 + 1);
    let mut requests = init_requests();
    let push = |requests: &mut Vec<Value>, id: i64, name: &str, args: Value| {
        requests.push(call_request(id, name, args));
    };
    // Exactly 32 KiB of text is forwarded verbatim.
    push(
        &mut requests,
        3,
        "tamma_thread_send",
        json!({
        "thread_id": "t1", "text": "x".repeat(32 * 1024), "mode": "auto"}),
    );
    // One byte over, restart mode, and out-of-range wait timeouts and page limits are tool
    // errors that never reach the daemon.
    push(
        &mut requests,
        4,
        "tamma_thread_send",
        json!({
        "thread_id": "t1", "text": oversized}),
    );
    push(
        &mut requests,
        5,
        "tamma_thread_send",
        json!({
        "thread_id": "t1", "text": "hi", "mode": "restart"}),
    );
    push(
        &mut requests,
        6,
        "tamma_thread_wait",
        json!({
        "thread_id": "t1", "timeout_ms": 999}),
    );
    push(
        &mut requests,
        7,
        "tamma_thread_wait",
        json!({
        "thread_id": "t1", "timeout_ms": 600_001}),
    );
    push(
        &mut requests,
        8,
        "tamma_thread_messages",
        json!({
        "thread_id": "t1", "limit": 0}),
    );
    push(
        &mut requests,
        9,
        "tamma_thread_messages",
        json!({
        "thread_id": "t1", "limit": 101}),
    );
    // The exact bounds are accepted and forwarded, with the wait deadline extended by 10 s.
    push(
        &mut requests,
        10,
        "tamma_thread_wait",
        json!({
        "thread_id": "t1", "timeout_ms": 1000}),
    );
    push(
        &mut requests,
        11,
        "tamma_thread_wait",
        json!({
        "thread_id": "t1", "timeout_ms": 600_000}),
    );
    push(
        &mut requests,
        12,
        "tamma_thread_messages",
        json!({
        "thread_id": "t1", "limit": 100}),
    );

    let responses = run(&mut server, &requests);
    for id in [4, 5, 6, 7, 8, 9] {
        let response = &responses[(id - 2) as usize];
        assert_eq!(response["result"]["isError"], true, "id {id}: {response}");
        assert!(
            tool_text(response).contains("invalid value"),
            "id {id}: {}",
            tool_text(response)
        );
    }
    for id in [3, 10, 11, 12] {
        let response = &responses[(id - 2) as usize];
        assert_eq!(response["result"]["isError"], false, "id {id}: {response}");
    }
    let plane = server.into_plane();
    let methods: Vec<&str> = plane.calls.iter().map(|(m, _)| m.as_str()).collect();
    assert_eq!(
        methods,
        vec![
            "thread.send",
            "thread.wait",
            "thread.wait",
            "thread.messages"
        ]
    );
    assert_eq!(plane.calls[0].1["text"].as_str().unwrap().len(), 32 * 1024);
    assert_eq!(plane.calls[0].1["agent_token"], TOKEN);
    assert_eq!(plane.calls[1].1["timeout_ms"], 1000);
    assert_eq!(plane.calls[2].1["timeout_ms"], 600_000);
    assert_eq!(plane.timeouts[1], 11_000, "deadline is timeout + 10 s");
    assert_eq!(plane.timeouts[2], 610_000);
}

#[test]
fn daemon_errors_keep_their_stable_code_and_retry_hint() {
    // A rate limit must reach the agent as the JSON the daemon forwards, so it can react
    // instead of parsing a human sentence.
    let rate_limited = tamma_mcp::rpc_error_text(
        "agent send rate exceeded",
        Some(&json!({"code": "AGENT_RATE_LIMITED", "retry_after_ms": 1500})),
    );
    let plain = tamma_mcp::rpc_error_text(
        "invalid or expired agent token",
        Some(&json!({
        "code": "AGENT_TOKEN_INVALID", "internal": "secret-ish"})),
    );
    let plane = Plane {
        replies: VecDeque::from([
            Err(rate_limited),
            Err(plain),
            Ok(json!({"note": TOKEN, "ok": true})),
        ]),
        ..Plane::default()
    };
    let mut server = McpServer::with_token(plane, ToolPolicy::agent(), Some(TOKEN.to_owned()));
    let mut requests = init_requests();
    requests.push(call_request(
        3,
        "tamma_thread_send",
        json!({"thread_id": "t1", "text": "hi"}),
    ));
    requests.push(call_request(
        4,
        "tamma_thread_send",
        json!({"thread_id": "t1", "text": "hi"}),
    ));
    requests.push(call_request(
        5,
        "tamma_thread_list",
        json!({"project_id": "p"}),
    ));
    let responses = run(&mut server, &requests);

    let first: Value = serde_json::from_str(&tool_text(&responses[1])).unwrap();
    assert_eq!(
        first,
        json!({"error": {"code": "AGENT_RATE_LIMITED",
                         "message": "agent send rate exceeded",
                         "retry_after_ms": 1500}}),
        "the agent must see the code and the retry hint"
    );
    assert_eq!(responses[1]["result"]["isError"], true);

    let second: Value = serde_json::from_str(&tool_text(&responses[2])).unwrap();
    assert_eq!(second["error"]["code"], "AGENT_TOKEN_INVALID");
    assert!(
        second["error"].get("retry_after_ms").is_none(),
        "only message-relevant data is forwarded: {second}"
    );
    assert!(
        !second.to_string().contains("internal"),
        "internal diagnostics never cross the boundary: {second}"
    );

    // Success payloads are scrubbed even when the daemon echoes the credential back.
    let third = tool_text(&responses[3]);
    assert!(
        third.contains("[REDACTED]"),
        "the token was echoed back: {third}"
    );
    assert!(!third.contains(TOKEN));

    // And no frame ever carried the credential.
    assert!(!serde_json::to_string(&responses).unwrap().contains(TOKEN));
}

#[test]
fn builtin_tools_route_to_the_project_gate_with_the_agent_credential() {
    // Without a credential the built-in tools are not offered at all.
    let mut bare = McpServer::new(Plane::default(), ToolPolicy::agent());
    let names = tool_names(&mut bare);
    for t in [
        "tamma_issue_read",
        "tamma_watch_list",
        "tamma_wake_schedule",
        "tamma_providers_limits",
        "tamma_providers_models",
    ] {
        assert!(!names.contains(&t.to_owned()), "{t} needs a credential");
    }

    let mut server = McpServer::with_token(
        Plane::default(),
        ToolPolicy::agent(),
        Some(TOKEN.to_owned()),
    );
    let mut requests = init_requests();
    requests.push(call_request(
        2,
        "tamma_issue_read",
        json!({"issue": "#123"}),
    ));
    requests.push(call_request(
        3,
        "tamma_issue_update",
        json!({"issue": "#123", "labels_add": "bug, ui", "comment": "x".repeat(20_000)}),
    ));
    requests.push(call_request(
        4,
        "tamma_watch_alert",
        json!({"labels": "security", "interval_minutes": 15}),
    ));
    requests.push(call_request(
        5,
        "tamma_wake_schedule",
        json!({"in_minutes": 30}),
    ));
    requests.push(call_request(6, "tamma_watch_list", json!({})));
    requests.push(call_request(
        7,
        "tamma_watch_cancel",
        json!({"watch_id": "w1"}),
    ));
    // Out-of-range intervals and a spoofed project never reach the daemon.
    requests.push(call_request(
        8,
        "tamma_watch_alert",
        json!({"interval_minutes": 1}),
    ));
    requests.push(call_request(
        9,
        "tamma_issue_read",
        json!({"issue": "#1", "project_id": "other"}),
    ));
    requests.push(call_request(
        10,
        "tamma_watch_file",
        json!({"path_glob": "src/**/*.rs", "label": "Rust sources"}),
    ));
    requests.push(call_request(11, "tamma_providers_limits", json!({})));
    let responses = run(&mut server, &requests);
    assert_eq!(responses[7]["result"]["isError"], true);
    assert_eq!(responses[8]["result"]["isError"], true);
    let plane = server.into_plane();
    let methods: Vec<&str> = plane.calls.iter().map(|(m, _)| m.as_str()).collect();
    assert_eq!(
        methods,
        vec![
            "orc.tool.issue.read",
            "orc.tool.issue.update",
            "orc.tool.watch.alert",
            "orc.tool.wake.schedule",
            "orc.tool.watch.list",
            "orc.tool.watch.cancel",
            "orc.tool.watch.file",
            "orc.tool.providers.limits",
        ]
    );
    for (_, params) in &plane.calls {
        assert_eq!(
            params["agent_token"], TOKEN,
            "every call carries the credential"
        );
        assert!(params.get("project_id").is_none());
    }
    assert_eq!(plane.calls[1].1["labels_add"], "bug, ui");
    assert_eq!(plane.calls[6].1["path_glob"], "src/**/*.rs");
    assert_eq!(plane.calls[6].1["label"], "Rust sources");
}

#[test]
fn provider_models_validates_filters_and_uses_the_agent_token() {
    let mut server = McpServer::with_token(
        Plane::default(),
        ToolPolicy::agent(),
        Some(TOKEN.to_owned()),
    );
    let frames = run(
        &mut server,
        &[json!({"jsonrpc": "2.0", "id": 99, "method": "tools/list"})],
    );
    let tool = frames[0]["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "tamma_providers_models")
        .unwrap();
    assert_eq!(tool["annotations"]["readOnlyHint"], true);
    assert_eq!(tool["inputSchema"]["required"], json!([]));
    assert_eq!(
        tool["inputSchema"]["properties"]["refresh"]["type"],
        "boolean"
    );

    let mut requests = init_requests();
    requests.push(call_request(2, "tamma_providers_models", json!({})));
    requests.push(call_request(
        3,
        "tamma_providers_models",
        json!({
            "account_id": "kimi-work", "provider": "kimi-code", "refresh": false,
        }),
    ));
    requests.push(call_request(
        4,
        "tamma_providers_models",
        json!({"refresh": "false"}),
    ));
    requests.push(call_request(
        5,
        "tamma_providers_models",
        json!({"project_id": "other"}),
    ));
    let responses = run(&mut server, &requests);
    assert_eq!(responses[3]["result"]["isError"], true);
    assert_eq!(responses[4]["result"]["isError"], true);
    assert!(!responses.iter().any(|r| r.to_string().contains(TOKEN)));
    let plane = server.into_plane();
    assert_eq!(
        plane.calls,
        vec![
            (
                "orc.tool.providers.models".into(),
                json!({"agent_token": TOKEN})
            ),
            (
                "orc.tool.providers.models".into(),
                json!({
                    "agent_token": TOKEN, "account_id": "kimi-work", "provider": "kimi-code", "refresh": false,
                })
            ),
        ]
    );
    assert!(plane.timeouts[0] > plane.timeouts[1]);
    assert_eq!(plane.timeouts[1], 30_000);
}

/// L-1: a commit or push waits long enough for the project's hooks (10 minutes each) instead
/// of the usual 30 seconds.
#[test]
fn git_tools_wait_long_enough_for_hooks() {
    let mut server = McpServer::with_token(
        Plane::default(),
        ToolPolicy::agent(),
        Some(TOKEN.to_owned()),
    );
    let mut requests = init_requests();
    requests.push(call_request(2, "tamma_git_commit", json!({"message": "m"})));
    requests.push(call_request(3, "tamma_git_push", json!({})));
    requests.push(call_request(4, "tamma_providers_limits", json!({})));
    run(&mut server, &requests);
    let timeouts = server.into_plane().timeouts;
    assert_eq!(
        timeouts[..2],
        [
            tamma_mcp::GIT_TOOL_TIMEOUT_MS,
            tamma_mcp::GIT_TOOL_TIMEOUT_MS
        ]
    );
    const { assert!(tamma_mcp::GIT_TOOL_TIMEOUT_MS >= 2 * 600_000) };
    assert_eq!(timeouts[2], 30_000);
}

#[test]
fn read_tools_inject_agent_token_when_present_and_new_history_and_ask_tools_validate() {
    // Without a token, read_only keeps tamma_thread_messages/read/list without injecting a token,
    // while agent-only history and ask tools are absent.
    let mut ro = McpServer::with_token(Plane::default(), ToolPolicy::agent(), None);
    let ro_names = tool_names(&mut ro);
    for t in [
        "tamma_thread_messages",
        "tamma_thread_read",
        "tamma_thread_list",
    ] {
        assert!(ro_names.contains(&t.to_owned()), "read-only keeps {t}");
    }
    for t in [
        "tamma_chat_history",
        "tamma_thread_history",
        "tamma_ask_orchestrator",
        "tamma_ask_orchestrator_reply",
    ] {
        assert!(!ro_names.contains(&t.to_owned()), "{t} needs a credential");
    }
    let _ = run(
        &mut ro,
        &[
            call_request(2, "tamma_thread_messages", json!({"thread_id": "t1"})),
            call_request(3, "tamma_thread_read", json!({"thread_id": "t1"})),
            call_request(4, "tamma_thread_list", json!({})),
        ],
    );
    let ro_plane = ro.into_plane();
    assert_eq!(ro_plane.calls.len(), 3);
    for (_, params) in &ro_plane.calls {
        assert!(
            params.get("agent_token").is_none(),
            "no token present -> none injected: {params}"
        );
    }

    // With a token, thread read tools automatically inject agent_token, and new history + ask
    // tools route with validation and expected timeouts.
    let mut server = McpServer::with_token(
        Plane::default(),
        ToolPolicy::agent(),
        Some(TOKEN.to_owned()),
    )
    .with_turn_id(Some("turn-live-1".into()));
    let mut requests = init_requests();
    requests.push(call_request(
        2,
        "tamma_thread_messages",
        json!({"thread_id": "t1", "limit": 10}),
    ));
    requests.push(call_request(
        3,
        "tamma_thread_read",
        json!({"thread_id": "t1"}),
    ));
    requests.push(call_request(4, "tamma_thread_list", json!({})));
    requests.push(call_request(
        5,
        "tamma_chat_history",
        json!({"before_seq": 42, "limit": 25}),
    ));
    requests.push(call_request(
        6,
        "tamma_thread_history",
        json!({"predecessor": true, "limit": 20}),
    ));
    requests.push(call_request(
        7,
        "tamma_ask_orchestrator",
        json!({
            "question": "Should we use Postgres or SQLite?",
            "context": "Found both drivers in Cargo.toml",
            "options": ["Use SQLite", {"label": "Postgres", "text": "Use Postgres", "recommended": true}],
            "needs_user_intent": false
        }),
    ));
    requests.push(call_request(
        8,
        "tamma_ask_orchestrator_reply",
        json!({"request_id": "ask-1", "timeout_ms": 15_000}),
    ));
    // Invalid calls rejected before reaching daemon:
    requests.push(call_request(
        9,
        "tamma_chat_history",
        json!({"project_id": "other"}),
    ));
    requests.push(call_request(
        10,
        "tamma_chat_history",
        json!({"limit": 101}),
    ));
    requests.push(call_request(
        11,
        "tamma_ask_orchestrator",
        json!({"question": "hi", "options": [{"unknown_key": true}]}),
    ));

    let responses = run(&mut server, &requests);
    for (offset, response) in responses[1..=7].iter().enumerate() {
        let idx = offset + 1;
        assert_eq!(
            response["result"]["isError"], false,
            "idx {idx}: {response}"
        );
    }
    for (offset, response) in responses[8..=10].iter().enumerate() {
        let idx = offset + 8;
        assert_eq!(response["result"]["isError"], true, "idx {idx}: {response}");
    }

    let plane = server.into_plane();
    let methods: Vec<&str> = plane.calls.iter().map(|(m, _)| m.as_str()).collect();
    assert_eq!(
        methods,
        vec![
            "thread.messages",
            "thread.get",
            "thread.list",
            "orc.tool.chat.history",
            "orc.tool.thread.history",
            "orc.tool.orc.ask",
            "orc.tool.orc.ask.reply",
        ]
    );
    for (m, params) in &plane.calls {
        assert!(
            params["agent_token"].as_str() == Some(TOKEN),
            "{m} must carry expected agent_token"
        );
    }
    assert_eq!(plane.calls[5].1["turn_id"], "turn-live-1");
    assert_eq!(plane.calls[6].1["turn_id"], "turn-live-1");
    assert_eq!(
        plane.timeouts[5], 120_000,
        "ask orchestrator gets 120s timeout"
    );
    assert_eq!(
        plane.timeouts[6], 25_000,
        "ask reply extends timeout_ms by 10s"
    );
}

#[test]
fn agent_session_without_token_blocks_thread_reads_and_turn_auth_unlocks_ask_only() {
    let turn_secret = format!("tamma_turn_{}", "0123456789abcdef".repeat(4));
    let mut server = McpServer::with_token(Plane::default(), ToolPolicy::agent(), None)
        .with_agent_session(true)
        .with_turn_auth(Some("turn-stage-1".into()), Some(turn_secret.clone()));

    let names = tool_names(&mut server);
    assert!(
        names.contains(&"tamma_ask_orchestrator".to_owned()),
        "stage turn auth unlocks tamma_ask_orchestrator"
    );
    assert!(
        names.contains(&"tamma_ask_orchestrator_reply".to_owned()),
        "stage turn auth unlocks tamma_ask_orchestrator_reply"
    );
    for forbidden in [
        "tamma_thread_messages",
        "tamma_thread_read",
        "tamma_thread_list",
        "tamma_thread_send",
        "tamma_git_commit",
    ] {
        assert!(
            !names.contains(&forbidden.to_owned()),
            "agent session without agent_token must not expose {forbidden}"
        );
    }

    let mut requests = init_requests();
    requests.push(call_request(
        2,
        "tamma_thread_messages",
        json!({"thread_id": "t1"}),
    ));
    requests.push(call_request(
        3,
        "tamma_ask_orchestrator",
        json!({"question": "Can we proceed?"}),
    ));
    requests.push(call_request(
        4,
        "tamma_ask_orchestrator_reply",
        json!({"request_id": "ask-stage-1", "timeout_ms": 5000}),
    ));
    let responses = run(&mut server, &requests);
    assert_eq!(
        responses[1]["error"]["code"], -32602,
        "tokenless thread read must be disabled in agent session"
    );
    assert_eq!(responses[2]["result"]["isError"], false);
    assert_eq!(responses[3]["result"]["isError"], false);

    let plane = server.into_plane();
    assert_eq!(plane.calls.len(), 2);
    assert_eq!(plane.calls[0].0, "orc.tool.orc.ask");
    assert_eq!(plane.calls[0].1["turn_id"], "turn-stage-1");
    assert!(
        plane.calls[0].1["turn_token"].as_str() == Some(turn_secret.as_str()),
        "stage turn ask must forward turn_token"
    );
    assert!(
        plane.calls[0].1.get("agent_token").is_none(),
        "stage turn without agent_token must not inject null agent_token"
    );
    assert_eq!(plane.calls[1].0, "orc.tool.orc.ask.reply");
    assert_eq!(plane.calls[1].1["turn_id"], "turn-stage-1");
    assert!(
        plane.calls[1].1["turn_token"].as_str() == Some(turn_secret.as_str()),
        "stage turn reply must forward turn_token"
    );
}

/// True end-to-end stage test: runs a live in-process `tammad` daemon and a real workflow stage
/// turn, loads the stage's generated `0600` `TAMMA_AGENT_CONFIG` file into the real `McpServer`
/// and `DaemonControlPlane`, and invokes `tamma_ask_orchestrator` / `tamma_ask_orchestrator_reply`
/// over MCP JSON-RPC with benign options proving asks follow the built-in levels: at dial 10 the
/// ask escalates to the person (below `orc.ask`'s level-15 floor and the findings stage's
/// built-in level 35); once the dial reaches 35 the same kind of ask auto-answers. A saved
/// per-action level is not a lever (built-in levels only); `agent_channel.rs` covers the floor
/// on its own.
#[cfg(unix)]
#[test]
fn live_stage_turn_drives_mcp_server_from_agent_config_with_built_in_levels() {
    use std::path::Path;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;
    use tamma_core::{StateRoot, UserSessionAuth};
    use tamma_mcp::DaemonControlPlane;
    use tamma_providers::driver::{
        Capabilities, DriverContext, DriverFactory, HealthReport, HealthStatus, Protocol,
        ProviderDriver, ProviderError, TokenUsage, TurnOutcome, TurnRequest,
    };
    use tamma_providers::registry::ProviderInstance;

    let findings_fixture: Value = serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../packages/document-contracts/fixtures/findings/valid/ranked-with-evidence.json"
    )))
    .unwrap();
    let findings_output = findings_fixture["input"].to_string();
    let mut review_fixture: Value = serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../packages/document-contracts/fixtures/review/valid/request-changes.json"
    )))
    .unwrap();
    review_fixture["input"]["verdict"] = json!("approve");
    review_fixture["input"]["issues"] = json!([]);
    let review_output = review_fixture["input"].to_string();
    let ambiguity_fixture: Value = serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../packages/document-contracts/fixtures/ambiguity-assessment/valid/below-threshold.json"
    )))
    .unwrap();
    let ambiguity_output = ambiguity_fixture["input"].to_string();

    #[derive(Debug)]
    struct McpStageDriver {
        state_root: StateRoot,
        findings_output: String,
        review_output: String,
        ambiguity_output: String,
        task_tx: std::sync::mpsc::Sender<String>,
        answer_rx: Arc<Mutex<Option<std::sync::mpsc::Receiver<()>>>>,
        raise_dial_tx: std::sync::mpsc::Sender<()>,
        raise_dial_rx: Arc<Mutex<Option<std::sync::mpsc::Receiver<()>>>>,
        observed_human: Arc<Mutex<Option<Value>>>,
        observed_auto: Arc<Mutex<Option<Value>>>,
        ran: std::sync::atomic::AtomicBool,
    }

    impl ProviderDriver for McpStageDriver {
        fn capabilities(&self, _ctx: &DriverContext) -> Capabilities {
            let mut caps = Capabilities::none(Protocol::Scripted);
            caps.structured_turns = true;
            caps.streaming = true;
            caps.handoff_injection = true;
            caps.enforces_tool_allowlist = true;
            caps.enforces_max_turns = true;
            caps
        }
        fn health(&self, _ctx: &DriverContext) -> HealthReport {
            HealthReport {
                status: HealthStatus::Healthy,
                version: Some("mcp-stage-1".into()),
                detail: "mcp-stage-driver".into(),
            }
        }
        fn run_turn(
            &self,
            _ctx: &DriverContext,
            req: &TurnRequest,
        ) -> Result<TurnOutcome, ProviderError> {
            if self.ran.swap(true, std::sync::atomic::Ordering::SeqCst) {
                let output = if req.input.contains("verdict") {
                    self.review_output.clone()
                } else {
                    self.ambiguity_output.clone()
                };
                return Ok(TurnOutcome {
                    output,
                    native_thread_id: Some("native-mcp-next".into()),
                    usage: TokenUsage::default(),
                    reported_cost_micros: None,
                    reported_cost_is_incremental: false,
                    headers: Vec::new(),
                    usage_id: Some(format!("usage-{}", req.attempt_id)),
                    model: None,
                    launched_model: None,
                    aux_models: Vec::new(),
                    model_usage: Vec::new(),
                    usage_reported: None,
                    usage_from_session_log: false,
                    session_report: None,
                    single_request: false,
                    tool_activity: false,
                });
            }

            let tamma_srv = req
                .mcp_servers
                .iter()
                .find(|s| s.name == "tamma")
                .expect("tamma MCP server injected into stage turn");
            assert!(
                !tamma_srv.env.contains_key("TAMMA_TURN_TOKEN"),
                "TAMMA_TURN_TOKEN must not remain in server env"
            );
            assert!(
                !tamma_srv.env.contains_key("TAMMA_TURN_ID"),
                "TAMMA_TURN_ID must not remain in server env"
            );
            let cfg_path = tamma_srv
                .env
                .get("TAMMA_AGENT_CONFIG")
                .expect("TAMMA_AGENT_CONFIG must be set on stage MCP spec");

            // Boot the real McpServer directly from the generated TAMMA_AGENT_CONFIG file.
            let plane = DaemonControlPlane::new(self.state_root.clone()).unwrap();
            let mut server =
                McpServer::from_agent_config_file(plane, ToolPolicy::agent(), Path::new(cfg_path))
                    .unwrap();

            let init = server
                .handle(json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "method": "initialize",
                    "params": {"protocolVersion": "2025-03-26"}
                }))
                .unwrap();
            assert!(init["result"]["capabilities"]["tools"].is_object());

            let listed = server
                .handle(json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}))
                .unwrap();
            let names: Vec<&str> = listed["result"]["tools"]
                .as_array()
                .unwrap()
                .iter()
                .map(|t| t["name"].as_str().unwrap())
                .collect();
            assert!(names.contains(&"tamma_ask_orchestrator"));
            assert!(names.contains(&"tamma_ask_orchestrator_reply"));
            assert!(
                !names.contains(&"tamma_thread_messages"),
                "stage turn without agent_token must not expose thread history tools"
            );

            // 1. At dial 10 (below 15 and 35), benign read-only options still escalate to needs_you.
            let ask_resp = server
                .handle(call_request(
                    3,
                    "tamma_ask_orchestrator",
                    json!({
                        "request_id": "mcp-stage-ask-1",
                        "question": "Should we include the optional summary notes?",
                        "options": ["Use the default notes", "Skip optional summary"],
                    }),
                ))
                .unwrap();
            assert_eq!(ask_resp["result"]["isError"], false, "{ask_resp}");
            let ask_body: Value =
                serde_json::from_str(ask_resp["result"]["content"][0]["text"].as_str().unwrap())
                    .unwrap();
            assert_eq!(ask_body["state"], "needs_you", "{ask_body}");
            assert_eq!(ask_body["reason_code"], "exceeds_dial", "{ask_body}");
            let task_id = ask_body["task_id"].as_str().unwrap().to_owned();
            let _ = self.task_tx.send(task_id);

            // Wait for Desktop to resolve the escalated task, then call tamma_ask_orchestrator_reply.
            self.answer_rx
                .lock()
                .unwrap()
                .take()
                .unwrap()
                .recv_timeout(Duration::from_secs(10))
                .expect("desktop resolved escalated task");
            let reply_resp = server
                .handle(call_request(
                    4,
                    "tamma_ask_orchestrator_reply",
                    json!({
                        "request_id": "mcp-stage-ask-1",
                        "timeout_ms": 5000,
                    }),
                ))
                .unwrap();
            assert_eq!(reply_resp["result"]["isError"], false, "{reply_resp}");
            let reply_body: Value =
                serde_json::from_str(reply_resp["result"]["content"][0]["text"].as_str().unwrap())
                    .unwrap();
            *self.observed_human.lock().unwrap() = Some(reply_body);

            // 2. Signal Desktop to raise the dial to 35, then confirm benign options auto-answer.
            let _ = self.raise_dial_tx.send(());
            self.raise_dial_rx
                .lock()
                .unwrap()
                .take()
                .unwrap()
                .recv_timeout(Duration::from_secs(10))
                .expect("desktop raised the dial to 35");
            let auto_resp = server
                .handle(call_request(
                    5,
                    "tamma_ask_orchestrator",
                    json!({
                        "request_id": "mcp-stage-ask-2",
                        "question": "Keep default section ordering?",
                        "options": ["Use the default notes", "Skip optional summary"],
                    }),
                ))
                .unwrap();
            assert_eq!(auto_resp["result"]["isError"], false, "{auto_resp}");
            let auto_body: Value =
                serde_json::from_str(auto_resp["result"]["content"][0]["text"].as_str().unwrap())
                    .unwrap();
            *self.observed_auto.lock().unwrap() = Some(auto_body);

            Ok(TurnOutcome {
                output: self.findings_output.clone(),
                native_thread_id: Some("native-mcp-stage-1".into()),
                usage: TokenUsage::default(),
                reported_cost_micros: None,
                reported_cost_is_incremental: false,
                headers: Vec::new(),
                usage_id: Some(format!("usage-{}", req.attempt_id)),
                model: None,
                launched_model: None,
                aux_models: Vec::new(),
                model_usage: Vec::new(),
                usage_reported: None,
                usage_from_session_log: false,
                session_report: None,
                single_request: false,
                tool_activity: false,
            })
        }
    }

    #[derive(Debug)]
    struct McpStageFactory(Arc<McpStageDriver>);
    impl DriverFactory for McpStageFactory {
        fn driver(&self, _instance: &ProviderInstance) -> Arc<dyn ProviderDriver> {
            self.0.clone()
        }
    }

    let dir = tempfile::Builder::new().prefix("tmmcp").tempdir().unwrap();
    let root = StateRoot::open(dir.path()).unwrap();
    // With no downloaded prompt store, the roles need prompts to run stages.
    tamma_workflows::role_prompts::testing::seed_system_prompts(root.path()).unwrap();
    let (task_tx, task_rx) = std::sync::mpsc::channel();
    let (answer_tx, answer_rx) = std::sync::mpsc::channel();
    let (raise_dial_tx, raise_dial_ready_rx) = std::sync::mpsc::channel();
    let (raise_dial_done_tx, raise_dial_rx) = std::sync::mpsc::channel();
    let observed_human: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));
    let observed_auto: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));

    let driver = Arc::new(McpStageDriver {
        state_root: root.clone(),
        findings_output,
        review_output,
        ambiguity_output,
        task_tx,
        answer_rx: Arc::new(Mutex::new(Some(answer_rx))),
        raise_dial_tx,
        raise_dial_rx: Arc::new(Mutex::new(Some(raise_dial_rx))),
        observed_human: observed_human.clone(),
        observed_auto: observed_auto.clone(),
        ran: std::sync::atomic::AtomicBool::new(false),
    });

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();

    rt.block_on(async move {
        let mut cfg = tammad::DaemonConfig::new(root.clone());
        cfg.providers.factory = Arc::new(McpStageFactory(driver));
        cfg.providers.default_mcp_servers = vec![tammad::tamma_mcp_spec(
            Path::new("/usr/bin/true"),
            &cfg.state_root,
        )];
        cfg.inject_tamma_mcp = false;
        cfg.schedule_tick = None;

        let daemon = tammad::start(cfg).await.unwrap();
        let ep = daemon.endpoint().to_path_buf();
        let secret = daemon.user_session_secret().to_owned();

        let mut desktop = tammad::client::Client::connect_with_user_session(
            &ep,
            "desktop-mcp-e2e",
            UserSessionAuth::Capability {
                secret: secret.clone(),
            },
        )
        .await
        .unwrap();

        // Finish the automation tutorial so stored dial & document overrides apply.
        desktop
            .call(
                "governance.tutorial.complete",
                json!({
                    "version": 1,
                    "level": 10,
                    "ticks": [
                        {"screen": 2, "statement": "ai-mistakes/1", "at": "2026-12-01T10:00:00.000Z"},
                        {"screen": 5, "statement": "default-75/1", "at": "2026-12-01T10:02:00.000Z"},
                        {"screen": 12, "statement": "turn-on/1", "at": "2026-12-01T10:05:00.000Z"},
                    ],
                }),
            )
            .await
            .unwrap();

        // Register account and role rankings.
        desktop
            .call(
                "provider.account.register",
                json!({
                    "instance_id": "mcp-stage-acct",
                    "driver": "codex",
                    "models": ["stage-model"],
                    "account_home": "isolated",
                }),
            )
            .await
            .unwrap();
        desktop
            .call(
                "provider.roles.set",
                json!({
                    "roles": [
                        {"role": "orchestrator", "entries": [{"instance_id": "mcp-stage-acct", "model": "stage-model"}]},
                        {"role": "architect", "entries": [{"instance_id": "mcp-stage-acct", "model": "stage-model"}]},
                        {"role": "reviewer", "entries": [{"instance_id": "mcp-stage-acct", "model": "stage-model"}]},
                        {"role": "developer", "entries": [{"instance_id": "mcp-stage-acct", "model": "stage-model"}]},
                        {"role": "product_owner", "entries": [{"instance_id": "mcp-stage-acct", "model": "stage-model"}]},
                        {"role": "researcher", "entries": [{"instance_id": "mcp-stage-acct", "model": "stage-model"}]},
                    ],
                    "expected_revision": 0,
                }),
            )
            .await
            .unwrap();

        // Built-in levels only: accepting findings is level 35 and `orc.ask` has a level-15
        // floor, so at dial 10 the ask escalates and at dial 35 a benign ask auto-answers.
        desktop
            .call("governance.dial.set", json!({"value": 10}))
            .await
            .unwrap();

        let wf_task = tokio::spawn(async move {
            let mut starter = tammad::client::Client::connect_with_user_session(
                &ep,
                "desktop-mcp-starter",
                UserSessionAuth::Capability { secret },
            )
            .await
            .unwrap();
            starter
                .call(
                    "workflow.start",
                    json!({
                        "definition_id": "adl.plan",
                        "project_id": "proj-mcp-e2e",
                        "issue_id": "ISS-MCP-E2E",
                    }),
                )
                .await
                .unwrap()
        });

        let task_id =
            tokio::task::spawn_blocking(move || task_rx.recv_timeout(Duration::from_secs(10)))
                .await
                .unwrap()
                .expect("MCP stage turn escalated task at dial 10");

        let resolved = desktop
            .call(
                "task.respond",
                json!({
                    "task_id": task_id,
                    "expected_revision": 1,
                    "command_id": "cmd-mcp-stage-1",
                    "response": "accept",
                    "choice": "option_2",
                }),
            )
            .await
            .unwrap();
        assert_eq!(resolved["task"]["state"], "resolved");
        let _ = answer_tx.send(());

        tokio::task::spawn_blocking(move || raise_dial_ready_rx.recv_timeout(Duration::from_secs(10)))
            .await
            .unwrap()
            .expect("MCP stage turn ready for the dial to be raised");
        desktop
            .call("governance.dial.set", json!({"value": 35}))
            .await
            .unwrap();
        let _ = raise_dial_done_tx.send(());

        let started = wf_task.await.unwrap();
        assert!(matches!(
            started["status"].as_str(),
            Some("waiting" | "completed")
        ));

        let human = observed_human
            .lock()
            .unwrap()
            .clone()
            .expect("MCP server received human answer");
        assert_eq!(human["state"], "answered");
        assert_eq!(human["answer"]["writer"], "user");
        assert_eq!(human["answer"]["choice"], "option_2");
        assert_eq!(human["answer"]["reply"], "Go with: Skip optional summary.");

        let auto = observed_auto
            .lock()
            .unwrap()
            .clone()
            .expect("MCP server received auto answer at dial 35");
        assert_eq!(auto["state"], "answered");
        assert_eq!(auto["answer"]["writer"], "template");
        assert_eq!(auto["answer"]["reply"], "Go with: Use the default notes.");

        daemon.shutdown().await;
    });
}

const JUICE_TOOLS: [&str; 13] = [
    "get_account",
    "list_models",
    "list_generations",
    "get_generation",
    "wait_for_generation",
    "get_generation_html",
    "get_generation_download_url",
    "get_generation_share",
    "create_generation",
    "cancel_generation",
    "share_generation",
    "unshare_generation",
    "delete_generation",
];

fn juice_args(op: &str) -> Value {
    match op {
        "get_account" | "list_models" | "list_generations" => json!({}),
        "create_generation" => json!({"prompt": "A settings screen", "count": 2}),
        _ => json!({"id": "gen_1"}),
    }
}

#[test]
fn juice_tools_reach_the_daemon_with_the_callers_own_credential_and_wait_long_enough() {
    let turn_secret = format!("tamma_turn_{}", "0123456789abcdef".repeat(4));
    // No credential at all: the tools are not offered and cannot be called.
    let mut bare = McpServer::with_token(Plane::default(), ToolPolicy::agent(), None);
    let names = tool_names(&mut bare);
    let mut requests = init_requests();
    for (i, op) in JUICE_TOOLS.iter().enumerate() {
        let name = format!("tamma_juice_{op}");
        assert!(!names.contains(&name), "{name} needs a credential");
        requests.push(call_request(2 + i as i64, &name, juice_args(op)));
    }
    for response in &run(&mut bare, &requests)[1..] {
        assert_eq!(response["error"]["code"], -32602);
    }
    assert!(bare.into_plane().calls.is_empty());

    // A workflow step has only its turn's credential; an agent thread has its token.
    let step = McpServer::with_token(Plane::default(), ToolPolicy::agent(), None)
        .with_agent_session(true)
        .with_turn_auth(Some("turn-design-1".into()), Some(turn_secret.clone()));
    let agent = McpServer::with_token(
        Plane::default(),
        ToolPolicy::agent(),
        Some(TOKEN.to_owned()),
    );
    for (mut server, by_token) in [(step, false), (agent, true)] {
        let names = tool_names(&mut server);
        let mut requests = init_requests();
        for (i, op) in JUICE_TOOLS.iter().enumerate() {
            let name = format!("tamma_juice_{op}");
            assert!(names.contains(&name), "{name} is offered");
            requests.push(call_request(2 + i as i64, &name, juice_args(op)));
        }
        let responses = run(&mut server, &requests);
        for response in &responses[1..] {
            assert_eq!(response["result"]["isError"], false, "{response}");
            let text = response["result"]["content"][0]["text"].as_str().unwrap();
            assert!(!text.contains(TOKEN) && !text.contains(&turn_secret));
        }
        let plane = server.into_plane();
        assert_eq!(plane.calls.len(), JUICE_TOOLS.len());
        for (i, op) in JUICE_TOOLS.iter().enumerate() {
            let (method, params) = &plane.calls[i];
            assert_eq!(method, &format!("orc.tool.juice.{op}"));
            if by_token {
                assert_eq!(params["agent_token"], TOKEN);
                assert!(params.get("turn_token").is_none());
            } else {
                assert!(params.get("agent_token").is_none());
                assert_eq!(params["turn_id"], "turn-design-1");
                assert_eq!(params["turn_token"], turn_secret.as_str());
            }
            let expected = if *op == "wait_for_generation" {
                200_000
            } else {
                135_000
            };
            assert_eq!(plane.timeouts[i], expected, "{op}");
        }
        assert_eq!(plane.calls[8].1["prompt"], "A settings screen");
        assert_eq!(plane.calls[8].1["count"], 2);
    }

    // The arguments are a closed list with bounds, and identity never comes from the caller.
    let mut server = McpServer::with_token(
        Plane::default(),
        ToolPolicy::agent(),
        Some(TOKEN.to_owned()),
    );
    let mut requests = init_requests();
    for (i, (op, args)) in [
        ("create_generation", json!({})),
        ("create_generation", json!({"prompt": "x", "count": 5})),
        ("create_generation", json!({"prompt": "x", "count": 0})),
        (
            "create_generation",
            json!({"prompt": "x", "wait": "completed"}),
        ),
        ("list_generations", json!({"limit": 101})),
        ("get_generation", json!({})),
        (
            "get_generation",
            json!({"id": "gen_1", "project_id": "other"}),
        ),
        (
            "delete_generation",
            json!({"id": "gen_1", "confirmed": true}),
        ),
        ("get_account", json!({"agent_token": "x"})),
    ]
    .into_iter()
    .enumerate()
    {
        requests.push(call_request(
            2 + i as i64,
            &format!("tamma_juice_{op}"),
            args,
        ));
    }
    for response in &run(&mut server, &requests)[1..] {
        assert_eq!(response["result"]["isError"], true, "{response}");
    }
    assert!(server.into_plane().calls.is_empty());
}
