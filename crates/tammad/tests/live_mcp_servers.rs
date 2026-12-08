//! Live e2e: two or more real provider CLIs call the same MCP server the person
//! added to Tamma, through Tamma's own `tamma` server, on a real `tammad`.
//!
//! It spends real usage, so it runs only when asked. Without these variables it prints why and
//! passes:
//! - `TAMMA_E2E_MCP=1`
//! - `TAMMA_E2E_TAMMAD=<path to tammad>`, the build under test, with the `tamma` CLI next to it
//!   (or `TAMMA_CLI_BIN`): it serves the harness's `tamma` MCP server
//!
//! Optional:
//! - `TAMMA_E2E_PROVIDERS` (default `claude,codex`; `opencode` also works)
//! - per provider `<P>` (`CLAUDE`, `CODEX`, `OPENCODE`): `TAMMA_E2E_<P>_BIN` (default the driver
//!   name on `PATH`), `TAMMA_E2E_<P>_HOME` (the signed-in account folder; default `~/.claude`,
//!   `~/.codex`; OpenCode has none) and `TAMMA_E2E_<P>_MODEL` (default `haiku`, `gpt-6-luna`,
//!   `opencode-go/claude-haiku-5-5`)
//!
//! The added server is the stdio stub, started by this test binary, with a secret variable typed
//! in Settings. Each provider's turn is asked to call its `echo` tool with a word of its own;
//! the test checks Tamma recorded the call and the harness's reply carries the word, and that
//! neither the secret nor the server's command reached the harness's launch.
#![allow(clippy::disallowed_types)]
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tamma_core::{StateRoot, UserSessionAuth};
use tamma_providers::mcp_client::stub_server;
use tammad::Client;

const SECRET: &str = "live-mcp-secret-5f1e2d3c4b";

#[test]
fn stub_mcp_server_entry() {
    stub_server::serve_if_asked();
}

fn var(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

fn expand(p: &str) -> PathBuf {
    match p.strip_prefix("~/") {
        Some(rest) => PathBuf::from(var("HOME").unwrap_or_default()).join(rest),
        None => PathBuf::from(p),
    }
}

fn which(bin: &str) -> Option<PathBuf> {
    if bin.contains('/') {
        return Some(PathBuf::from(bin)).filter(|p| p.exists());
    }
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|d| d.join(bin))
        .find(|p| p.exists())
}

fn random_hex(n: usize) -> String {
    let mut bytes = vec![0u8; n];
    std::fs::File::open("/dev/urandom")
        .unwrap()
        .read_exact(&mut bytes)
        .unwrap();
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// A provider program that copies its argv and environment names (and any value that holds the
/// secret) to a log, then runs the real CLI.
fn spy(dir: &Path, name: &str, real: &Path) -> (PathBuf, PathBuf) {
    let log = dir.join(format!("{name}.launch.log"));
    let program = dir.join(name);
    std::fs::write(
        &program,
        format!(
            "#!/bin/sh\n{{ printf '%s\\n' \"$@\"; env; }} >> '{}'\nexec '{}' \"$@\"\n",
            log.display(),
            real.display()
        ),
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    (program, log)
}

struct Daemon {
    tammad: PathBuf,
    home: PathBuf,
    child: Child,
    secret: String,
}

impl Daemon {
    fn start(tammad: &Path, home: &Path) -> Daemon {
        let secret = random_hex(24);
        StateRoot::open(home).unwrap();
        tamma_workflows::tutorial::testing::seed_finished(&home.join("workflows")).unwrap();
        let log = std::fs::File::create(home.with_extension("daemon.log")).unwrap();
        let mut child = Command::new(tammad)
            .args(["run", "--user-session-stdin", "--home"])
            .arg(home)
            .env_remove("TAMMA_HOME")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(log)
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        writeln!(stdin, "{secret}").unwrap();
        drop(stdin);
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let status: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(status["status"], "ready", "{status}");
        Daemon {
            tammad: tammad.to_owned(),
            home: home.to_owned(),
            child,
            secret,
        }
    }

    async fn client(&self) -> Client {
        let endpoint = StateRoot::open(&self.home).unwrap().socket_path();
        Client::connect_with_user_session(
            &endpoint,
            "tamma-desktop",
            UserSessionAuth::Capability {
                secret: self.secret.clone(),
            },
        )
        .await
        .unwrap()
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = Command::new(&self.tammad)
            .args(["stop", "--home"])
            .arg(&self.home)
            .status();
        for _ in 0..100 {
            if self.child.try_wait().ok().flatten().is_some() {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let _ = self.child.kill();
    }
}

async fn call(c: &mut Client, method: &str, params: Value) -> Value {
    c.call(method, params)
        .await
        .unwrap_or_else(|e| panic!("{method}: {e:?}"))
}

async fn tool_calls(c: &mut Client) -> Vec<Value> {
    let page = call(
        c,
        "events.replay",
        json!({"types": ["MCP.TOOL.CALLED"], "after_seq": "0", "limit": 512}),
    )
    .await;
    page["events"].as_array().cloned().unwrap_or_default()
}

/// Runs one turn on `instance` and answers its approvals as the person would: Tamma's MCP tools
/// and the added server's tools are allowed once, anything else is denied. Returns everything the turn streamed.
async fn run(c: &mut Client, instance: &str, model: &str, word: &str) -> String {
    let roles: Vec<Value> = tamma_providers::roles::WORK_ROLES
        .iter()
        .map(|w| json!({"role": w.id, "entries": [{"instance_id": instance, "model": model}]}))
        .collect();
    call(c, "provider.roles.set", json!({"roles": roles})).await;
    let started = call(
        c,
        "provider.turn.start",
        json!({
            "workflow_id": format!("live-mcp-{instance}"),
            "project_id": "live-mcp",
            "role": "developer",
            "input": format!(
                "Use the `tamma` MCP server's tools. First call tamma_mcp_list_tools for the \
                 server named \"notes\". Then call tamma_mcp_call with server \"notes\", tool \
                 \"echo\" and arguments {{\"text\": \"{word}\"}}. Reply with exactly what the \
                 echo tool returned. Use no other tools."
            ),
            "approval_timeout_ms": 120000,
        }),
    )
    .await;
    let turn = started["turn_id"].as_str().unwrap().to_owned();
    let mut seq: u64 = 0;
    let mut streamed = String::new();
    let deadline = Instant::now() + Duration::from_secs(300);
    loop {
        let page = call(
            c,
            "provider.turn.events",
            json!({"turn_id": turn, "after_seq": seq, "wait_ms": 2000}),
        )
        .await;
        for e in page["events"].as_array().into_iter().flatten() {
            seq = seq.max(e["seq"].as_u64().unwrap_or(seq));
            streamed.push_str(&e.to_string());
            streamed.push('\n');
            let ev = if e["event"].is_object() {
                &e["event"]
            } else {
                e
            };
            if ev["type"] == "approval_requested" {
                let tool = ev["tool_name"].as_str().unwrap_or_default();
                // Tamma's own tools, and the added server's tools when the judge passes one to the person.
                let ours = tool.contains("tamma_mcp_") || tool.starts_with("mcp__notes__");
                let mut answer = json!({"turn_id": turn, "request_id": ev["request_id"],
                                        "decision": if ours { "allow_once" } else { "deny" }});
                if !ours {
                    answer["reason"] = json!("this test only needs Tamma's MCP tools");
                }
                let _ = c.call("provider.turn.approval.respond", answer).await;
            }
        }
        let list = call(c, "provider.turn.list", json!({})).await;
        let done = list["turns"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|t| t["turn_id"] == turn.as_str() && !t["finished_at_ms"].is_null());
        if done {
            return streamed;
        }
        assert!(
            Instant::now() < deadline,
            "{instance}: the turn did not finish in 5 minutes\n{streamed}"
        );
    }
}

/// One provider CLI and the account it runs as.
struct Provider {
    driver: String,
    bin: PathBuf,
    home: Option<PathBuf>,
    model: String,
}

/// The providers to run, from `TAMMA_E2E_PROVIDERS` (default `claude,codex`).
fn providers() -> Vec<Provider> {
    let list = var("TAMMA_E2E_PROVIDERS").unwrap_or_else(|| "claude,codex".into());
    list.split(',')
        .map(str::trim)
        .filter(|d| !d.is_empty())
        .map(|driver| {
            let prefix = driver.to_ascii_uppercase();
            let (home, model) = match driver {
                "claude" => (Some("~/.claude"), "haiku"),
                "codex" => (Some("~/.codex"), "gpt-6-luna"),
                "opencode" => (None, "opencode-go/claude-haiku-5-5"),
                other => {
                    panic!("TAMMA_E2E_PROVIDERS: {other} is not one of claude, codex, opencode")
                }
            };
            let bin = var(&format!("TAMMA_E2E_{prefix}_BIN")).unwrap_or_else(|| driver.into());
            Provider {
                driver: driver.to_owned(),
                bin: which(&bin).unwrap_or_else(|| panic!("{bin} does not run")),
                home: home.map(|h| {
                    expand(&var(&format!("TAMMA_E2E_{prefix}_HOME")).unwrap_or_else(|| h.into()))
                }),
                model: var(&format!("TAMMA_E2E_{prefix}_MODEL")).unwrap_or_else(|| model.into()),
            }
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_providers_call_the_same_added_server_through_tamma() {
    if var("TAMMA_E2E_MCP").as_deref() != Some("1") {
        println!("live_mcp_servers: skipped (set TAMMA_E2E_MCP=1 and TAMMA_E2E_TAMMAD)");
        return;
    }
    let tammad = PathBuf::from(var("TAMMA_E2E_TAMMAD").expect("TAMMA_E2E_TAMMAD"));
    let providers = providers();
    assert!(providers.len() >= 2, "set at least two TAMMA_E2E_PROVIDERS");

    let dir = std::env::temp_dir().join(format!("tamma-live-mcp-{}", random_hex(4)));
    std::fs::create_dir_all(&dir).unwrap();
    let daemon = Daemon::start(&tammad, &dir.join("tamma"));
    let mut c = daemon.client().await;
    call(&mut c, "governance.dial.set", json!({"value": 100})).await;
    let mut logs = Vec::new();
    for p in &providers {
        let id = format!("live-{}", p.driver);
        let (program, log) = spy(&dir, &p.driver, &p.bin);
        let mut account = json!({"instance_id": id, "driver": p.driver, "models": [p.model],
                                 "config": {"binary": program}});
        if let Some(home) = &p.home {
            account["account_home"] = json!({"custom": home});
        }
        call(&mut c, "provider.account.register", account).await;
        logs.push((id, log));
    }

    let launch = stub_server::launch("stub_mcp_server_entry", &[]);
    call(
        &mut c,
        "mcp.servers.add",
        json!({"name": "notes", "kind": "stdio", "command": launch.command, "args": launch.args,
               "env": {stub_server::STUB_ENV: "1",
                       "STUB_SECRET": {"value": SECRET, "secret": true}}}),
    )
    .await;

    let mut report = Vec::new();
    for (p, (id, log)) in providers.iter().zip(&logs) {
        let word = format!("tamma-{}", random_hex(4));
        let before = tool_calls(&mut c).await.len();
        let streamed = run(&mut c, id, &p.model, &word).await;
        let calls = tool_calls(&mut c).await;
        let echoed = calls[before..]
            .iter()
            .any(|e| e["payload"]["tool"] == "echo" && e["payload"]["outcome"] == "ok");
        let launched = std::fs::read_to_string(log).unwrap_or_default();
        assert!(!launched.is_empty(), "{id}: the provider program never ran");
        assert!(
            !launched.contains(SECRET),
            "{id}: the secret reached the harness"
        );
        assert!(
            !launched.contains(&launch.command),
            "{id}: the server's command reached the harness"
        );
        assert!(
            !streamed.contains(SECRET),
            "{id}: the secret reached the turn"
        );
        assert!(echoed, "{id}: no echo call through Tamma\n{streamed}");
        assert!(
            streamed.contains(&word),
            "{id}: the reply lacks the echoed word\n{streamed}"
        );
        report.push(format!(
            "{id} ({}): echo through tamma ok, {} MCP call(s) recorded",
            p.model,
            calls.len() - before
        ));
    }
    println!("{}", report.join("\n"));
    drop(c);
    drop(daemon);
    if std::env::var_os("TAMMA_E2E_KEEP").is_none() {
        let _ = std::fs::remove_dir_all(&dir);
    }
}
