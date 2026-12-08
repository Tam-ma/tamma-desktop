//! MCP stdio JSON-RPC round trips: a fake control plane on every OS, and a live in-process
//! `tammad` on Unix.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::VecDeque;

use serde_json::{json, Value};
use tamma_mcp::{ControlPlane, McpServer, ToolPolicy};

#[derive(Debug, Default)]
struct FakePlane {
    calls: Vec<(String, Value)>,
    replies: VecDeque<Result<Value, String>>,
}

impl ControlPlane for FakePlane {
    fn call(&mut self, method: &str, params: Value) -> Result<Value, String> {
        self.calls.push((method.to_owned(), params));
        self.replies
            .pop_front()
            .unwrap_or_else(|| Ok(json!({"ok": true})))
    }
}

fn run(server: &mut McpServer<FakePlane>, requests: &[Value]) -> Vec<Value> {
    let mut input = String::new();
    for r in requests {
        input.push_str(&r.to_string());
        input.push('\n');
    }
    input.push_str("{not json\n\n");
    let mut out = Vec::new();
    server.serve(input.as_bytes(), &mut out).unwrap();
    String::from_utf8(out)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn text_of(result: &Value) -> String {
    result["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[test]
fn full_jsonrpc_round_trip_with_scrubbing_and_gating() {
    let credential_field = ["api", "key"].join("_");
    let mut reply = json!({"threads": [{"thread_id": "t1", "title": "ship it"}]});
    reply["threads"][0][&credential_field] = json!("do-not-leak");
    let plane = FakePlane {
        replies: VecDeque::from([Ok(reply), Err("thread `t9` not found".into())]),
        ..FakePlane::default()
    };
    let policy = ToolPolicy::from_allowlist("tamma_thread_list,tamma_thread_read").unwrap();
    let mut server = McpServer::new(plane, policy);
    let responses = run(
        &mut server,
        &[
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
                "protocolVersion": "2025-03-26", "capabilities": {},
                "clientInfo": {"name": "claude-code", "version": "test"}}}),
            json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
            json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {
                "name": "tamma_thread_list", "arguments": {"project_id": "p1", "limit": 5}}}),
            json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {
                "name": "tamma_thread_read", "arguments": {"thread_id": "t9"}}}),
            json!({"jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": {
                "name": "tamma_provider_status", "arguments": {}}}),
            json!({"jsonrpc": "2.0", "id": 6, "method": "tools/call", "params": {
                "name": "tamma_thread_read", "arguments": {"thread_id": "t1", "sql": "drop"}}}),
            json!({"jsonrpc": "2.0", "id": 7, "method": "ping"}),
            json!({"jsonrpc": "2.0", "id": 8, "method": "resources/list"}),
            json!([{"jsonrpc": "2.0", "id": 9, "method": "ping"}]),
        ],
    );
    assert!(server.initialized());
    // 9 responses (the notification gets none) + the parse error.
    assert_eq!(responses.len(), 10, "{responses:#?}");

    let init = &responses[0];
    assert_eq!(init["id"], 1);
    assert_eq!(init["result"]["protocolVersion"], "2025-03-26");
    assert_eq!(init["result"]["serverInfo"]["name"], "tamma");
    assert!(init["result"]["capabilities"]["tools"].is_object());

    let tools = responses[1]["result"]["tools"].as_array().unwrap();
    let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(names, vec!["tamma_thread_list", "tamma_thread_read"]);
    assert!(tools
        .iter()
        .all(|t| t["annotations"]["readOnlyHint"] == true));
    assert_eq!(tools[1]["inputSchema"]["required"], json!(["thread_id"]));

    let listed = &responses[2];
    assert_eq!(listed["result"]["isError"], false);
    let text = text_of(listed);
    assert!(text.contains("ship it"));
    assert!(
        !text.contains("do-not-leak"),
        "credential fields never leave Tamma"
    );

    assert_eq!(responses[3]["result"]["isError"], true);
    assert!(text_of(&responses[3]).contains("not found"));

    assert_eq!(responses[4]["error"]["code"], -32602, "disabled tool");
    assert_eq!(responses[5]["result"]["isError"], true, "unknown argument");
    assert_eq!(responses[6]["result"], json!({}));
    assert_eq!(responses[7]["error"]["code"], -32601);
    assert_eq!(responses[8]["error"]["code"], -32600, "no batches");
    assert_eq!(responses[9]["error"]["code"], -32700);

    // Only validated, allowlisted calls reached the daemon.
    let plane_calls = &server_calls(server);
    assert_eq!(
        plane_calls,
        &vec![
            (
                "thread.list".to_owned(),
                json!({"project_id": "p1", "limit": 5})
            ),
            ("thread.get".to_owned(), json!({"thread_id": "t9"})),
        ]
    );
}

fn server_calls(server: McpServer<FakePlane>) -> Vec<(String, Value)> {
    // Drive one more call to read back the recorded plane state without exposing internals.
    let mut s = server;
    let r = s
        .handle(json!({"jsonrpc": "2.0", "id": 99, "method": "ping"}))
        .unwrap();
    assert_eq!(r["result"], json!({}));
    into_plane(s).calls
}

fn into_plane(server: McpServer<FakePlane>) -> FakePlane {
    server.into_plane()
}

#[test]
fn unknown_protocol_version_negotiates_latest() {
    let mut server = McpServer::new(FakePlane::default(), ToolPolicy::read_only());
    let r = server
        .handle(json!({"jsonrpc": "2.0", "id": "a", "method": "initialize",
            "params": {"protocolVersion": "1999-01-01"}}))
        .unwrap();
    assert_eq!(
        r["result"]["protocolVersion"],
        tamma_mcp::SUPPORTED_PROTOCOL_VERSIONS[0]
    );
    let tools = server
        .handle(json!({"jsonrpc": "2.0", "id": "b", "method": "tools/list"}))
        .unwrap();
    // The 7 read tools, and the 3 that reach the person's added MCP servers (a call to one is
    // decided by the calling turn's approvals in the daemon, not by this policy).
    assert_eq!(tools["result"]["tools"].as_array().unwrap().len(), 10);
}

#[cfg(unix)]
mod live {
    use super::*;
    use tamma_core::StateRoot;
    use tamma_mcp::DaemonControlPlane;

    #[test]
    fn bridges_to_a_running_daemon_and_reports_when_absent() {
        let dir = tempfile::Builder::new().prefix("tm").tempdir().unwrap();
        let root = StateRoot::open(dir.path()).unwrap();

        // No daemon yet: a clean, tool-level error (never a bootstrap).
        let mut server = McpServer::new(
            DaemonControlPlane::new(root.clone()).unwrap(),
            ToolPolicy::read_only(),
        );
        let r = server
            .handle(json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": {"name": "tamma_provider_status"}}))
            .unwrap();
        assert_eq!(r["result"]["isError"], true);
        assert!(r["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("not running"));
        assert!(tammad::lock::read_pid_info(&root).is_none());

        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
        let daemon_root = root.clone();
        let daemon = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async move {
                let d = tammad::start(tammad::DaemonConfig::new(daemon_root))
                    .await
                    .unwrap();
                ready_tx.send(()).unwrap();
                let _ = stop_rx.await;
                d.shutdown_token().cancel();
                d.wait().await;
            });
        });
        ready_rx
            .recv_timeout(std::time::Duration::from_secs(20))
            .unwrap();

        let providers = server
            .handle(json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": {"name": "tamma_provider_status", "arguments": {}}}))
            .unwrap();
        assert_eq!(providers["result"]["isError"], false, "{providers}");
        let workflows = server
            .handle(json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": {"name": "tamma_workflow_status", "arguments": {"limit": 3}}}))
            .unwrap();
        assert_eq!(workflows["result"]["isError"], false, "{workflows}");
        let missing = server
            .handle(json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call",
                "params": {"name": "tamma_workflow_status",
                           "arguments": {"workflow_id": "wf-does-not-exist"}}}))
            .unwrap();
        assert_eq!(missing["result"]["isError"], true, "{missing}");

        stop_tx.send(()).unwrap();
        daemon.join().unwrap();
    }
}

#[test]
fn oversized_request_is_rejected_and_the_stream_continues() {
    let mut input = vec![b'x'; 1024 * 1024 + 10];
    input.extend_from_slice(b"\n{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n");
    let mut server = McpServer::new(FakePlane::default(), ToolPolicy::read_only());
    let mut out = Vec::new();
    server.serve(&input[..], &mut out).unwrap();
    let lines: Vec<Value> = String::from_utf8(out)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines[0]["error"]["code"], -32600);
    assert_eq!(lines[1]["result"], json!({}));
}

#[test]
fn agent_tools_require_both_the_credential_and_policy() {
    for (policy, token, enabled) in [
        (ToolPolicy::agent(), Some("fixture"), true),
        (ToolPolicy::agent(), None, false),
        (ToolPolicy::read_only(), Some("fixture"), false),
    ] {
        let mut server =
            McpServer::with_token(FakePlane::default(), policy, token.map(str::to_owned));
        let frames = run(
            &mut server,
            &[
                json!({"jsonrpc":"2.0","id":1,"method":"initialize"}),
                json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
                json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"tamma_thread_send","arguments":{"thread_id":"target","text":"hello"}}}),
            ],
        );
        let tools = frames[1]["result"]["tools"].as_array().unwrap();
        for (name, read_only) in [("tamma_thread_send", false), ("tamma_thread_wait", true)] {
            let tool = tools.iter().find(|tool| tool["name"] == name);
            assert_eq!(tool.is_some(), enabled);
            if let Some(tool) = tool {
                assert_eq!(tool["annotations"]["readOnlyHint"], read_only);
            }
        }
        assert!(!json!(frames).to_string().contains("fixture"));
        let plane = server.into_plane();
        if enabled {
            assert_eq!(plane.calls[0].1["agent_token"], "fixture");
        } else {
            assert!(plane.calls.is_empty());
        }
    }
}
