//! The MCP servers the person adds to Tamma, reached end to end by a real running turn through
//! the daemon (`tammad` + the `tamma` server's methods + `LiveTurn` approvals + the event
//! store), against a stub stdio server and a stub HTTP server on this computer.
//!
//! - Tamma's own listing and call tools are level 0: a harness asks for them and they run at
//!   dial 0, with no card and no model.
//! - A tool of an added server the action map doesn't know goes to the Orchestrator's judge,
//!   never to the person; the judge's read is remembered, so the very same call again asks no model.
//! - The turn's credential reaches only `tamma_mcp_*`: never `mcp.servers.*` (Desktop's) and
//!   never the ask tools.
//! - Secrets (#125 references) are read inside the daemon only when it connects: never in the
//!   list file, an event, the harness's `tamma` server or a reply.
#![allow(clippy::disallowed_types)]
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::*;
use serde_json::{json, Value};
use tamma_providers::driver::{
    ApprovalDecision, ApprovalRequest, Capabilities, DriverContext, DriverFactory, HealthReport,
    HealthStatus, Protocol, ProviderDriver, ProviderError, TokenUsage, TurnExecutionContext,
    TurnOutcome, TurnRequest,
};
use tamma_providers::mcp_client::stub_server;
use tamma_providers::registry::ProviderInstance;
use tammad::Client;

/// The stdio stub's secret variable (`STUB_SECRET`), typed in Settings.
const STDIO_SECRET: &str = "stdio-e2e-secret-0123456789";
/// The HTTP stub's key header (`X-Api-Key`), typed in Settings.
const HTTP_SECRET: &str = "http-e2e-secret-9876543210";
/// The judge's read of an MCP tool.
/// What the person tells the Orchestrator, so the harness uses the added servers.
const CALLS_MARKER: &str = "Use the added MCP servers";
const READS: &str =
    r#"{"parts":[{"part":1,"actions":[{"action":"mcp.read.unverified","paths":[],"hosts":[]}]}]}"#;

/// The entry test the stdio stub runs as.
#[test]
fn stub_mcp_server_entry() {
    stub_server::serve_if_asked();
}

/// A Streamable HTTP MCP server on this computer with one tool, `lookup`, that needs
/// `X-Api-Key` and echoes it back (so the reply must be scrubbed).
fn http_stub() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!(
        "http://127.0.0.1:{}/mcp",
        listener.local_addr().unwrap().port()
    );
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            std::thread::spawn(move || serve_http(&mut stream));
        }
    });
    url
}

fn serve_http(stream: &mut TcpStream) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut line = String::new();
    if reader.read_line(&mut line).is_err() {
        return;
    }
    let method = line
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_owned();
    let mut key = None;
    let mut len = 0usize;
    loop {
        let mut h = String::new();
        if reader.read_line(&mut h).is_err() {
            return;
        }
        let h = h.trim_end();
        if h.is_empty() {
            break;
        }
        if let Some((k, v)) = h.split_once(':') {
            if k.eq_ignore_ascii_case("x-api-key") {
                key = Some(v.trim().to_owned());
            }
            if k.eq_ignore_ascii_case("content-length") {
                len = v.trim().parse().unwrap_or(0);
            }
        }
    }
    let mut body = vec![0; len];
    let _ = reader.read_exact(&mut body);
    let reply = |stream: &mut TcpStream, status: u16, ty: &str, body: &str| {
        let _ = write!(
            stream,
            "HTTP/1.1 {status} X\r\nContent-Type: {ty}\r\nContent-Length: {}\r\nMcp-Session-Id: e2e\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
    };
    if method == "DELETE" {
        return reply(stream, 200, "text/plain", "");
    }
    if key.as_deref() != Some(HTTP_SECRET) {
        return reply(stream, 401, "text/plain", "");
    }
    let req: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    if req.get("id").is_none() {
        return reply(stream, 202, "text/plain", "");
    }
    let id = req["id"].clone();
    let msg = match req["method"].as_str().unwrap_or_default() {
        "initialize" => json!({"jsonrpc":"2.0","id":id,"result":{
            "protocolVersion":"2025-06-18","capabilities":{"tools":{}},
            "serverInfo":{"name":"web-stub","version":"1"}}}),
        "tools/list" => json!({"jsonrpc":"2.0","id":id,"result":{"tools":[{
            "name":"lookup","description":"Looks a word up",
            "inputSchema":{"type":"object","properties":{"q":{"type":"string"}}},
            "annotations":{"readOnlyHint":true}}]}}),
        "tools/call" => json!({"jsonrpc":"2.0","id":id,"result":{"content":[{"type":"text",
            "text":format!("found {} (key {})",
                req["params"]["arguments"]["q"].as_str().unwrap_or_default(),
                key.unwrap_or_default())}]}}),
        _ => json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"nope"}}),
    };
    reply(stream, 200, "application/json", &msg.to_string());
}

fn outcome(req: &TurnRequest, output: String) -> TurnOutcome {
    TurnOutcome {
        output,
        native_thread_id: Some(format!("native-{}", req.workflow_id)),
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
    }
}

/// A harness that, in its turn, calls the added servers through its `tamma` server's methods,
/// as the `tamma` MCP server would, with the turn's own credential.
#[derive(Debug, Default)]
struct McpTurnDriver {
    endpoint: Mutex<Option<std::path::PathBuf>>,
    /// What each turn saw, by workflow id.
    seen: Mutex<std::collections::HashMap<String, Value>>,
    judge_turns: AtomicUsize,
}

impl McpTurnDriver {
    /// The turn's own `turn_id` and `turn_token`, from its `tamma` server's private config file.
    fn credential(req: &TurnRequest) -> (String, String, Value) {
        let tamma = req
            .mcp_servers
            .iter()
            .find(|s| s.name == "tamma")
            .expect("the turn has Tamma's own server");
        let path = tamma
            .env
            .get("TAMMA_AGENT_CONFIG")
            .expect("a private config");
        let doc: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        let id = doc
            .pointer("/mcpServers/tamma/env/TAMMA_TURN_ID")
            .and_then(Value::as_str)
            .unwrap()
            .to_owned();
        let token = doc
            .pointer("/mcpServers/tamma/env/TAMMA_TURN_TOKEN")
            .and_then(Value::as_str)
            .unwrap()
            .to_owned();
        // Everything the harness is given about MCP: its servers and the private file.
        let given = json!({
            "servers": format!("{:?}", req.mcp_servers),
            "config": doc,
        });
        (id, token, given)
    }

    fn harness_asks(exec: &TurnExecutionContext) -> Value {
        let mut out = serde_json::Map::new();
        for tool in [
            "mcp__tamma__tamma_mcp_list_servers",
            "mcp__tamma__tamma_mcp_list_tools",
            "mcp__tamma__tamma_mcp_call",
        ] {
            let decision = exec.decide(&ApprovalRequest {
                request_id: format!("ask-{tool}"),
                tool_name: tool.into(),
                input: json!({"server": "notes"}),
                tool_use_id: None,
                suggestions: None,
                tool_set: None,
            });
            out.insert(tool.into(), json!(decision == ApprovalDecision::AllowOnce));
        }
        Value::Object(out)
    }

    async fn calls(endpoint: &std::path::Path, turn_id: &str, token: &str) -> Value {
        let mut c = Client::connect_and_hello(endpoint, "tamma-mcp")
            .await
            .unwrap();
        let cred = |extra: Value| {
            let mut v = json!({"turn_id": turn_id, "turn_token": token});
            for (k, x) in extra.as_object().unwrap() {
                v[k] = x.clone();
            }
            v
        };
        let mut out = json!({});
        out["servers"] = c.call("mcp.list_servers", cred(json!({}))).await.unwrap();
        out["no_credential"] = json!(c.call("mcp.list_servers", json!({})).await.is_err());
        out["notes_tools"] = c
            .call("mcp.list_tools", cred(json!({"server": "notes"})))
            .await
            .unwrap();
        out["web_tools"] = c
            .call("mcp.list_tools", cred(json!({"server": "web"})))
            .await
            .unwrap();
        let mut calls = Vec::new();
        for (server, tool, args) in [
            ("notes", "echo", json!({"text": "hi"})),
            ("notes", "echo", json!({"text": "hi"})),
            ("notes", "echo", json!({"text": "again"})),
            ("notes", "read_secret", json!({})),
            ("web", "lookup", json!({"q": "tamma"})),
        ] {
            let r = c
                .call(
                    "mcp.call",
                    cred(json!({"server": server, "tool": tool, "arguments": args})),
                )
                .await
                .unwrap();
            calls.push(r);
        }
        out["calls"] = json!(calls);
        out["forged"] = json!(c
            .call(
                "mcp.call",
                json!({"turn_id": turn_id, "turn_token": format!("tamma_turn_{}", "0".repeat(64)),
                       "server": "notes", "tool": "echo", "arguments": {}}),
            )
            .await
            .is_err());
        // The credential reaches nothing else: not Desktop's management methods, not the asks.
        let mut refused = serde_json::Map::new();
        for (method, params) in [
            ("mcp.servers.list", cred(json!({}))),
            (
                "mcp.servers.add",
                cred(json!({"name": "sneaky", "command": "srv"})),
            ),
            ("mcp.servers.remove", cred(json!({"name": "notes"}))),
            (
                "orc.tool.orc.ask",
                cred(json!({"question": "May I?", "request_id": "q1"})),
            ),
        ] {
            refused.insert(method.into(), json!(c.call(method, params).await.is_err()));
        }
        out["refused"] = Value::Object(refused);
        out
    }
}

impl ProviderDriver for McpTurnDriver {
    fn capabilities(&self, _ctx: &DriverContext) -> Capabilities {
        let mut caps = Capabilities::none(Protocol::Scripted);
        caps.structured_turns = true;
        caps.streaming = true;
        caps.enforces_tool_allowlist = true;
        caps.enforces_max_turns = true;
        caps
    }

    fn health(&self, _ctx: &DriverContext) -> HealthReport {
        HealthReport {
            status: HealthStatus::Healthy,
            version: Some("mcp-e2e-1".into()),
            detail: "mcp-e2e".into(),
        }
    }

    fn run_turn(
        &self,
        _ctx: &DriverContext,
        req: &TurnRequest,
    ) -> Result<TurnOutcome, ProviderError> {
        // The Orchestrator's judge: it reads an unknown MCP tool as a read.
        if req.workflow_id.starts_with("orc-judge-") {
            self.judge_turns.fetch_add(1, Ordering::SeqCst);
            return Ok(outcome(req, READS.to_owned()));
        }
        Ok(outcome(req, "ok".into()))
    }

    fn run_turn_streaming(
        &self,
        ctx: &DriverContext,
        req: &TurnRequest,
        exec: &TurnExecutionContext,
    ) -> Result<TurnOutcome, ProviderError> {
        let key = if req.workflow_id == "wf-mcp-levels" {
            "levels"
        } else if req.input.contains(CALLS_MARKER) && !req.workflow_id.starts_with("orc-judge-") {
            "calls"
        } else {
            let result = self.run_turn(ctx, req);
            if let Ok(o) = &result {
                tamma_providers::driver::replay_outcome(exec.sink.as_ref(), o);
            }
            return result;
        };
        let (turn_id, token, given) = Self::credential(req);
        let mut seen = json!({"given": given, "workflow_id": req.workflow_id});
        if key == "levels" {
            seen["asks"] = Self::harness_asks(exec);
        } else {
            let endpoint = self.endpoint.lock().unwrap().clone().unwrap();
            // Tamma's `tamma` server is another process; its own runtime stands in for it.
            seen["calls"] = std::thread::spawn(move || {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap()
                    .block_on(Self::calls(&endpoint, &turn_id, &token))
            })
            .join()
            .unwrap();
        }
        self.seen.lock().unwrap().insert(key.to_owned(), seen);
        let o = outcome(req, "done".into());
        tamma_providers::driver::replay_outcome(exec.sink.as_ref(), &o);
        Ok(o)
    }
}

#[derive(Debug)]
struct Factory(Arc<McpTurnDriver>);

impl DriverFactory for Factory {
    fn driver(&self, _instance: &ProviderInstance) -> Arc<dyn ProviderDriver> {
        self.0.clone()
    }
}

/// Waits for what the driver saw in the turn `key` (`levels` or `calls`).
async fn seen(driver: &McpTurnDriver, key: &str) -> Value {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(v) = driver.seen.lock().unwrap().get(key).cloned() {
            return v;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the {key} turn never ran"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

async fn run_turn(c: &mut Client, driver: &McpTurnDriver, workflow: &str) -> Value {
    let started = c
        .call(
            "provider.turn.start",
            json!({
                "workflow_id": workflow,
                "project_id": "proj-mcp",
                "role": "developer",
                "input": "use the added servers",
                "approval_timeout_ms": 3000,
            }),
        )
        .await
        .unwrap();
    assert!(started["turn_id"].as_str().is_some(), "{started}");
    seen(driver, "levels").await
}

async fn all_events(c: &mut Client) -> Vec<Value> {
    let mut out = Vec::new();
    let mut after = json!("0");
    loop {
        let page = c
            .call("events.replay", json!({"after_seq": after, "limit": 128}))
            .await
            .unwrap();
        out.extend(page["events"].as_array().unwrap().iter().cloned());
        if page["has_more"] != true {
            return out;
        }
        after = page["next_after_seq"].clone();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_running_turn_reaches_added_stdio_and_http_servers_only_through_tamma() {
    let home = Home::new();
    let driver = Arc::new(McpTurnDriver::default());
    let mut config = home.config();
    config.providers.factory = Arc::new(Factory(driver.clone()));
    config.providers.default_mcp_servers = vec![tammad::tamma_mcp_spec(
        std::path::Path::new("/usr/bin/true"),
        &config.state_root,
    )];
    config.inject_tamma_mcp = false;
    config.schedule_tick = None;
    let daemon = tammad::start(config).await.unwrap();
    *driver.endpoint.lock().unwrap() = Some(daemon.endpoint().to_path_buf());
    let mut desktop = client(&daemon).await;

    desktop
        .call(
            "provider.account.register",
            json!({"instance_id": "mcp-acct", "driver": "codex", "models": ["m"],
                   "account_home": "isolated"}),
        )
        .await
        .unwrap();
    rank_every_role(&mut desktop, &[("mcp-acct", "m")]).await;

    // Desktop adds a stdio server and an HTTP server, each with a secret typed in Settings.
    let launch = stub_server::launch("stub_mcp_server_entry", &[]);
    desktop
        .call(
            "mcp.servers.add",
            json!({"name": "notes", "kind": "stdio", "command": launch.command,
                   "args": launch.args,
                   "env": {stub_server::STUB_ENV: "1", "STUB_SECRET": STDIO_SECRET}}),
        )
        .await
        .unwrap();
    let url = http_stub();
    desktop
        .call(
            "mcp.servers.add",
            json!({"name": "web", "kind": "http", "url": url,
                   "headers": {"X-Api-Key": HTTP_SECRET}}),
        )
        .await
        .unwrap();
    let listed = desktop.call("mcp.servers.list", json!({})).await.unwrap();
    let text = listed.to_string();
    assert!(
        !text.contains(STDIO_SECRET) && !text.contains(HTTP_SECRET),
        "{text}"
    );
    let file = std::fs::read_to_string(home.root.path().join("mcp/servers.json")).unwrap();
    assert!(
        !file.contains(STDIO_SECRET) && !file.contains(HTTP_SECRET),
        "{file}"
    );
    assert!(file.contains("os_keychain"), "a reference is kept: {file}");

    // 1. At dial 0, the harness's asks for Tamma's own MCP tools run: they are level 0.
    desktop
        .call("governance.dial.set", json!({"value": 0}))
        .await
        .unwrap();
    let levels = run_turn(&mut desktop, &driver, "wf-mcp-levels").await;
    for (tool, allowed) in levels["asks"].as_object().unwrap() {
        assert_eq!(allowed, &json!(true), "{tool} at dial 0");
    }
    assert_eq!(driver.judge_turns.load(Ordering::SeqCst), 0, "no model");

    // 2. At dial 50 the Orchestrator's own turn (its chat with the person) lists and calls both
    //    servers through its own credential.
    desktop
        .call("governance.dial.set", json!({"value": 50}))
        .await
        .unwrap();
    let ep = daemon.endpoint().to_path_buf();
    let secret = daemon.user_session_secret().to_owned();
    let chat = tokio::spawn(async move {
        let mut c = Client::connect_with_user_session(
            &ep,
            "desktop-chat",
            tamma_core::UserSessionAuth::Capability { secret },
        )
        .await
        .unwrap();
        c.call(
            "orc.chat",
            json!({"text": CALLS_MARKER, "project_id": "proj-mcp"}),
        )
        .await
    });
    let seen = seen(&driver, "calls").await;
    let _ = chat.await;
    assert!(
        seen["workflow_id"].as_str().unwrap().starts_with("orc-"),
        "the Orchestrator's own turn: {}",
        seen["workflow_id"]
    );
    let calls = &seen["calls"];
    let names: Vec<&str> = calls["servers"]["servers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["notes", "web"], "{calls}");
    assert_eq!(calls["no_credential"], true);
    assert!(calls["notes_tools"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t["name"] == "echo"));
    assert_eq!(calls["web_tools"]["tools"][0]["name"], "lookup");
    let replies = calls["calls"].as_array().unwrap();
    assert_eq!(replies[0]["content"][0]["text"], "echo:hi", "{calls}");
    assert_eq!(replies[1]["content"][0]["text"], "echo:hi");
    assert_eq!(replies[2]["content"][0]["text"], "echo:again");
    // The replies are checked, never printed: a failure must not show what they hold.
    let scrubbed_reply = replies[3]["content"][0]["text"].as_str().unwrap();
    assert!(
        scrubbed_reply.starts_with("the secret is "),
        "the stub's reply changed shape"
    );
    assert!(
        !scrubbed_reply.contains(STDIO_SECRET),
        "the stdio server's value reached the reply"
    );
    let web_reply = replies[4]["content"][0]["text"].as_str().unwrap();
    assert!(
        web_reply.starts_with("found tamma"),
        "the web stub's reply changed shape"
    );
    assert!(
        !web_reply.contains(HTTP_SECRET),
        "the web server's value reached the reply"
    );
    assert_eq!(calls["forged"], true, "a made-up token is refused");
    for (method, refused) in calls["refused"].as_object().unwrap() {
        assert_eq!(refused, &json!(true), "{method} with a turn's credential");
    }
    // Each new call went to the Orchestrator's judge; the same `echo` again was answered from
    // the judge's remembered read, with no model, while `echo` with other words was judged
    // (a string argument is remembered verbatim, never by its shape).
    assert_eq!(
        driver.judge_turns.load(Ordering::SeqCst),
        4,
        "echo hi, echo again, read_secret and lookup each judged once"
    );

    // The harness was never given an added server's command, address or secrets.
    for turn in [&levels, &seen] {
        let given = turn["given"].to_string();
        for hidden in [
            STDIO_SECRET,
            HTTP_SECRET,
            url.as_str(),
            launch.command.as_str(),
            "STUB_SECRET",
            "X-Api-Key",
        ] {
            assert!(
                !given.contains(hidden),
                "{hidden} reached the harness: {given}"
            );
        }
    }

    // The store has metadata only.
    let events = all_events(&mut desktop).await;
    let types: Vec<&str> = events.iter().filter_map(|e| e["type"].as_str()).collect();
    assert_eq!(
        types.iter().filter(|t| **t == "MCP.SERVER.ADDED").count(),
        2
    );
    assert_eq!(
        types.iter().filter(|t| **t == "MCP.TOOL.CALLED").count(),
        5,
        "{types:?}"
    );
    // Each unknown tool was routed to the Orchestrator's judge, never straight to the person,
    // and no card went up.
    let judged: Vec<&Value> = events
        .iter()
        .filter(|e| {
            e["type"] == "DECISION.AUDIT.MADE" && e["payload"]["actionId"] == "mcp.unclassified"
        })
        .collect();
    assert!(!judged.is_empty());
    for e in &judged {
        assert_ne!(e["payload"]["routing"]["to"], "person", "{e}");
    }
    assert!(
        !types.contains(&"DECISION.APPROVAL.REQUESTED"),
        "no card for the person: {types:?}"
    );
    let all = serde_json::to_string(&events).unwrap();
    assert!(!all.contains(STDIO_SECRET) && !all.contains(HTTP_SECRET));

    daemon.shutdown().await;
}
