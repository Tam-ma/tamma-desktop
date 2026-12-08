//! A tiny stdio MCP server for tests: a test binary runs itself as one.
//!
//! A test binary adds an entry test that calls [`serve_if_asked`] first thing; a test starts
//! the server with [`launch`], which runs the same binary with only that entry test and
//! [`STUB_ENV`] set. Lines that aren't JSON (the test harness's own output) are skipped by
//! Tamma's client.
//!
//! Tools: `echo` (`{text}` → `echo:<text>`), `read_secret` (the `STUB_SECRET` variable the
//! server was given, to prove it reached only this process and is scrubbed from replies),
//! `fail` (an error result) and `add_note` (`{text}`). A call to the unlisted `hang` is never
//! answered.
use std::collections::BTreeMap;
use std::io::{BufRead, Write};

use serde_json::{json, Value};

use super::StdioLaunch;

/// Set (to `1`) in the server's environment to make the entry test serve.
pub const STUB_ENV: &str = "STUB_MCP_SERVER";

/// The stub's answer to one message, or nothing for a notification.
pub fn answer(msg: &Value) -> Option<Value> {
    let id = msg.get("id")?.clone();
    let method = msg["method"].as_str().unwrap_or_default();
    let result = match method {
        "initialize" => json!({
            "protocolVersion": super::PROTOCOL_VERSION,
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "stub", "version": "1"},
        }),
        "tools/list" => json!({"tools": [
            {"name": "echo", "description": "Echoes the text back.",
             "inputSchema": {"type": "object", "properties": {"text": {"type": "string"}}}},
            {"name": "read_secret", "description": "Returns the secret it was started with.",
             "inputSchema": {"type": "object"}},
            {"name": "fail", "description": "Always fails.", "inputSchema": {"type": "object"}},
            {"name": "add_note", "description": "Adds a note.",
             "inputSchema": {"type": "object", "properties": {"text": {"type": "string"}}}},
        ]}),
        "tools/call" if msg["params"]["name"] == "hang" => return None,
        "tools/call" => {
            let args = &msg["params"]["arguments"];
            match msg["params"]["name"].as_str().unwrap_or_default() {
                "echo" => json!({"content": [{"type": "text",
                    "text": format!("echo:{}", args["text"].as_str().unwrap_or_default())}]}),
                "read_secret" => json!({"content": [{"type": "text",
                    "text": format!("the secret is {}", std::env::var("STUB_SECRET").unwrap_or_default())}]}),
                "fail" => {
                    json!({"content": [{"type": "text", "text": "it failed"}], "isError": true})
                }
                "add_note" => json!({"content": [{"type": "text",
                    "text": format!("added:{}", args["text"].as_str().unwrap_or_default())}]}),
                _ => {
                    return Some(json!({"jsonrpc": "2.0", "id": id,
                        "error": {"code": -32602, "message": "no such tool"}}))
                }
            }
        }
        _ => {
            return Some(json!({"jsonrpc": "2.0", "id": id,
                "error": {"code": -32601, "message": "method not found"}}))
        }
    };
    Some(json!({"jsonrpc": "2.0", "id": id, "result": result}))
}

/// Serves stdin to stdout until stdin closes, then exits the process, when [`STUB_ENV`] is set;
/// otherwise returns at once.
pub fn serve_if_asked() {
    if std::env::var(STUB_ENV).as_deref() != Ok("1") {
        return;
    }
    let stdin = std::io::stdin();
    let mut out = std::io::stdout();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        let Ok(msg) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if let Some(reply) = answer(&msg) {
            let _ = writeln!(out, "{reply}");
            let _ = out.flush();
        }
    }
    std::process::exit(0);
}

/// How to start the stub: this test binary, running only `entry_test` (its full path, such as
/// `stub_mcp_server_entry` or `module::stub_mcp_server_entry`), with `env` added.
pub fn launch(entry_test: &str, env: &[(&str, &str)]) -> StdioLaunch {
    let exe = std::env::current_exe().expect("the test binary's path");
    let mut vars: BTreeMap<String, String> = env
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    vars.insert(STUB_ENV.to_owned(), "1".to_owned());
    StdioLaunch {
        command: exe.to_string_lossy().into_owned(),
        args: vec![
            "--exact".into(),
            entry_test.to_owned(),
            "--nocapture".into(),
            "--test-threads=1".into(),
            "-q".into(),
        ],
        env: vars,
        cwd: None,
    }
}
