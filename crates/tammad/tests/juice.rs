//! The Juice connector through a running daemon and the fake Juice: the person signs in from
//! Tamma Desktop and the sign-in is stored and reused; a design goes create → wait → download
//! and lands where the design step reads it; the designer role can call the tools and another
//! role cannot; every action is held at its level. No real Juice, no account, no credits.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::io::{Read, Write};
use std::sync::Arc;
use std::time::Duration;

use common::*;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tamma_connectors::testing::juice::page;
use tamma_connectors::testing::FakeProviders;
use tamma_connectors::vault::{MemoryVault, SecretVault};
use tammad::{Client, RunningDaemon};

/// A well-formed key that exists only in the fake.
const KEY: &str = "ms_live_fake_key_for_tests_0001";

struct Fx {
    home: Home,
    fake: Arc<FakeProviders>,
    /// Stands in for the OS credential store, and outlives a daemon restart as it does.
    store: Arc<MemoryVault>,
}

impl Fx {
    fn new() -> Fx {
        let fake = Arc::new(FakeProviders::new());
        fake.juice().add_api_key(KEY);
        Fx {
            home: Home::new(),
            fake,
            store: Arc::new(MemoryVault::new()),
        }
    }

    async fn start(&self) -> RunningDaemon {
        let mut config = self.home.config();
        config.connectors.transport = self.fake.clone();
        config.connectors.juice_vault = Some(self.store.clone() as Arc<dyn SecretVault>);
        config.schedule_tick = None;
        tammad::start(config).await.unwrap()
    }

    /// Inserts a live agent thread with `role` in `project` and returns its token.
    fn agent(&self, thread: &str, role: &str, project: &str) -> String {
        let token = format!(
            "tamma_agent_{}",
            hex::encode(Sha256::digest(thread.as_bytes()))
        );
        let db = rusqlite::Connection::open(self.home.dir.path().join("threads/threads.sqlite"))
            .unwrap();
        let now = tamma_core::now_rfc3339();
        db.execute(
            "INSERT INTO threads (
                thread_id, parent_thread_id, root_thread_id, root_workflow_id, project_id, kind,
                role_id, title, task, options, workspace_mode, workspace_state, work_state,
                autonomy_level, depth, generation, cancel_fenced, requires_approval, one_shot,
                turns, tokens, created_at, updated_at
            ) VALUES (?1, NULL, ?1, NULL, ?2, 'interactive', ?3, 'Design work', 'Do work',
                      '{}', 'scratch', 'ready', 'working', 75, 0, 1, 0, 0, 0, 0, 0, ?4, ?4)",
            rusqlite::params![thread, project, role, now],
        )
        .unwrap();
        db.execute(
            "INSERT INTO agent_tokens (token_hash, thread_id, attempt_id, project_id, hop, expires_at)
             VALUES (?1, ?2, ?3, ?4, 0, unixepoch() + 3600)",
            rusqlite::params![
                hex::encode(Sha256::digest(token.as_bytes())),
                thread,
                format!("att-{thread}"),
                project
            ],
        )
        .unwrap();
        token
    }
}

async fn call(c: &mut Client, method: &str, params: Value) -> Value {
    c.call(method, params)
        .await
        .unwrap_or_else(|e| panic!("{method} failed: rpc code {:?}", e.rpc().map(|r| r.code)))
}

async fn call_err(c: &mut Client, method: &str, params: Value) -> tammad::ipc::rpc::RpcError {
    c.call(method, params)
        .await
        .unwrap_err()
        .rpc()
        .cloned()
        .unwrap_or_else(|| panic!("{method}: not an RPC error"))
}

/// Plays the browser following the redirect back to the app.
fn visit(redirect: &str) {
    // `http://127.0.0.1:<port>/callback?<query>`
    let rest = redirect.strip_prefix("http://127.0.0.1:").unwrap();
    let (port, path) = rest.split_once('/').unwrap();
    let mut stream =
        std::net::TcpStream::connect(("127.0.0.1", port.parse::<u16>().unwrap())).unwrap();
    let target = format!("/{path}");
    write!(stream, "GET {target} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").unwrap();
    let mut reply = String::new();
    let _ = stream.read_to_string(&mut reply);
}

async fn settled(c: &mut Client) -> Value {
    for _ in 0..500 {
        let status = call(c, "connector.juice.status", json!({})).await;
        if status["sign_in"] != "waiting" {
            return status;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the sign-in never settled");
}

#[tokio::test]
async fn the_person_signs_in_from_desktop_and_the_sign_in_is_stored_and_reused() {
    let fx = Fx::new();
    let daemon = fx.start().await;
    let mut desktop = client(&daemon).await;

    let before = call(&mut desktop, "connector.juice.status", json!({})).await;
    assert_eq!(
        (&before["connected"], &before["store_available"]),
        (&json!(false), &json!(true))
    );

    // Browser sign-in: Desktop opens the address; the redirect comes back to the daemon.
    let started = call(&mut desktop, "connector.juice.sign_in.start", json!({})).await;
    let url = started["authorize_url"].as_str().unwrap().to_owned();
    assert!(url.starts_with("https://auth.tryjuice.ai/authorize?"));
    let redirect = fx.fake.juice().approve(&url);
    tokio::task::spawn_blocking(move || visit(&redirect))
        .await
        .unwrap();
    let status = settled(&mut desktop).await;
    assert_eq!(
        (&status["connected"], &status["method"]),
        (&json!(true), &json!("oauth"))
    );
    assert_eq!(
        fx.store.generations("juice"),
        [1],
        "kept in the credential store's Juice slot"
    );

    let balance = call(
        &mut desktop,
        "orc.tool.juice.get_account",
        json!({"project_id": "proj-a"}),
    )
    .await;
    assert_eq!(balance["outcome"], "ok", "{balance}");
    assert_eq!(balance["result"]["credits"], 100);
    daemon.shutdown().await;

    // A restarted daemon finds the sign-in and renews the access token it had.
    fx.fake.juice().expire_access_tokens();
    let daemon = fx.start().await;
    let mut desktop = client(&daemon).await;
    let status = call(&mut desktop, "connector.juice.status", json!({})).await;
    assert_eq!(
        (&status["connected"], &status["method"]),
        (&json!(true), &json!("oauth"))
    );
    let balance = call(
        &mut desktop,
        "orc.tool.juice.get_account",
        json!({"project_id": "proj-a"}),
    )
    .await;
    assert_eq!(balance["outcome"], "ok", "{balance}");

    // An API key replaces it; signing out removes it.
    let status = call(&mut desktop, "connector.juice.key.set", json!({"key": KEY})).await;
    assert_eq!(status["method"], "api_key");
    assert!(!status.to_string().contains(KEY));
    let refused = call_err(
        &mut desktop,
        "connector.juice.key.set",
        json!({"key": "ms_live_not_a_known_key_02"}),
    )
    .await;
    assert_eq!(
        refused.data.as_ref().unwrap()["code"],
        "CONNECTOR.JUICE.SIGN_IN"
    );
    assert_eq!(refused.data.as_ref().unwrap()["reason"], "key_refused");
    assert!(!format!("{refused:?}").contains("ms_live_not_a_known_key_02"));
    let out = call(&mut desktop, "connector.juice.sign_out", json!({})).await;
    assert_eq!(out["connected"], false);
    assert!(fx.store.generations("juice").is_empty());
    let gone = call(
        &mut desktop,
        "orc.tool.juice.get_account",
        json!({"project_id": "proj-a"}),
    )
    .await;
    assert_eq!(
        (&gone["status"], &gone["outcome"]),
        (&json!("needs_you"), &json!("not_signed_in"))
    );

    // Nothing the daemon wrote holds the key or a token.
    daemon.shutdown().await;
    let mut pending = vec![fx.home.dir.path().to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(&dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
            } else if let Ok(bytes) = std::fs::read(&path) {
                let text = String::from_utf8_lossy(&bytes);
                assert!(!text.contains(KEY), "{} holds the key", path.display());
                assert!(
                    !text.contains("fake-access-"),
                    "{} holds a token",
                    path.display()
                );
                assert!(
                    !text.contains("fake-refresh-"),
                    "{} holds a token",
                    path.display()
                );
            }
        }
    }
}

#[tokio::test]
async fn only_the_person_at_desktop_manages_the_sign_in() {
    let fx = Fx::new();
    let daemon = fx.start().await;
    // A local client that is not Tamma Desktop (a script, the CLI, an agent's MCP server).
    let mut other = Client::connect_and_hello(daemon.endpoint(), "not-desktop")
        .await
        .unwrap();
    for (method, params) in [
        ("connector.juice.status", json!({})),
        ("connector.juice.sign_in.start", json!({})),
        ("connector.juice.sign_in.cancel", json!({})),
        ("connector.juice.key.set", json!({"key": KEY})),
        ("connector.juice.sign_out", json!({})),
    ] {
        let error = call_err(&mut other, method, params).await;
        assert_eq!(
            error.data.as_ref().unwrap()["code"],
            "GOVERNANCE.USER_SESSION_REQUIRED",
            "{method}"
        );
    }
    assert!(fx.store.generations("juice").is_empty());
    assert!(
        fx.fake.juice().requests().is_empty(),
        "nothing reached Juice"
    );
    // Nor can it use the tools as the person, with or without `confirmed`.
    let error = call_err(
        &mut other,
        "orc.tool.juice.get_account",
        json!({"project_id": "proj-a"}),
    )
    .await;
    assert!(error.message.contains("Tamma Desktop"), "{}", error.message);
    let error = call_err(
        &mut other,
        "orc.tool.juice.delete_generation",
        json!({"project_id": "proj-a", "id": "gen_0001", "confirmed": true}),
    )
    .await;
    assert_eq!(
        error.data.as_ref().unwrap()["code"],
        "GOVERNANCE.USER_SESSION_REQUIRED"
    );
    daemon.shutdown().await;
}

#[tokio::test]
async fn the_designer_makes_a_design_and_another_role_cannot() {
    let fx = Fx::new();
    let daemon = fx.start().await;
    let mut desktop = client(&daemon).await;
    call(&mut desktop, "connector.juice.key.set", json!({"key": KEY})).await;
    // Agents call through their own MCP server: a plain local client carrying their token.
    let mut mcp = Client::connect_and_hello(daemon.endpoint(), "agent-mcp")
        .await
        .unwrap();
    let designer = fx.agent("th-designer", "ux-designer", "proj-a");
    let reviewer = fx.agent("th-reviewer", "reviewer", "proj-a");
    let implementer = fx.agent("th-implementer", "implementer", "proj-a");

    // Making a design spends credits, so the designer's request asks the person, who
    // confirms it at Desktop. Then wait → download, as the designer.
    let held = call(
        &mut mcp,
        "orc.tool.juice.create_generation",
        json!({"agent_token": designer, "prompt": "A settings screen"}),
    )
    .await;
    assert_eq!(held["outcome"], "approval_needed", "{held}");
    assert_eq!(fx.fake.juice().count("create_generation"), 0);
    let made = call(
        &mut desktop,
        "orc.tool.juice.create_generation",
        json!({"project_id": "proj-a", "prompt": "A settings screen", "confirmed": true}),
    )
    .await;
    assert_eq!(made["outcome"], "ok", "{made}");
    assert_eq!(made["action_id"], "design.generation.create");
    let id = made["result"]["id"].as_str().unwrap().to_owned();
    let done = call(
        &mut mcp,
        "orc.tool.juice.wait_for_generation",
        json!({"agent_token": designer, "id": id}),
    )
    .await;
    assert_eq!(done["result"]["status"], "completed", "{done}");
    let saved = call(
        &mut mcp,
        "orc.tool.juice.get_generation_download_url",
        json!({"agent_token": designer, "id": id}),
    )
    .await;
    assert_eq!(saved["outcome"], "ok", "{saved}");
    let path = fx
        .home
        .dir
        .path()
        .join("workflows/designs/proj-a")
        .join(format!("{id}.html"));
    let reported = std::path::PathBuf::from(saved["result"]["path"].as_str().unwrap());
    assert_eq!(
        reported.canonicalize().unwrap(),
        path.canonicalize().unwrap()
    );
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        page("A settings screen")
    );
    let inline = call(
        &mut mcp,
        "orc.tool.juice.get_generation_html",
        json!({"agent_token": designer, "id": id}),
    )
    .await;
    let html = inline["result"]["html"].as_str().unwrap();
    assert!(
        html.starts_with(&format!("<tamma-juice-design id=\"{id}\"")),
        "{html}"
    );
    assert!(html.contains(&page("A settings screen")));
    assert_eq!(inline["result"]["untrusted"], true);
    // The agent is bound to its own project whatever it claims.
    let claimed = call(
        &mut mcp,
        "orc.tool.juice.get_account",
        json!({"agent_token": designer, "project_id": "proj-b"}),
    )
    .await
    .to_string();
    assert!(!fx.home.dir.path().join("workflows/designs/proj-b").exists());
    assert!(claimed.contains("\"outcome\":\"ok\""));

    // Other roles are refused on every tool, and nothing of theirs reaches Juice.
    let before = fx.fake.juice().calls().len();
    for token in [&reviewer, &implementer] {
        for op in [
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
        ] {
            let mut args = match op {
                "get_account" | "list_models" | "list_generations" => json!({}),
                "create_generation" => json!({"prompt": "A page"}),
                _ => json!({"id": id}),
            };
            args["agent_token"] = json!(token);
            let out = call(&mut mcp, &format!("orc.tool.juice.{op}"), args).await;
            assert_eq!(
                (&out["status"], &out["outcome"]),
                (&json!("denied"), &json!("role_not_allowed")),
                "{op}: {out}"
            );
        }
    }
    assert_eq!(fx.fake.juice().calls().len(), before);
    assert_eq!(
        fx.fake.juice().credits(),
        99,
        "only the one design the person confirmed was paid for"
    );

    // A forged token is no caller at all.
    let error = call_err(
        &mut mcp,
        "orc.tool.juice.get_account",
        json!({"agent_token": "tamma_agent_forged"}),
    )
    .await;
    assert!(
        error.message.contains("invalid or expired"),
        "{}",
        error.message
    );
    // Nor is a turn credential that no running turn holds.
    let error = call_err(
        &mut mcp,
        "orc.tool.juice.get_account",
        json!({"turn_id": "turn-made-up", "turn_token": format!("tamma_turn_{}", "0".repeat(64))}),
    )
    .await;
    assert!(
        error.message.contains("only a running turn can use Juice"),
        "{}",
        error.message
    );
    assert_eq!(fx.fake.juice().calls().len(), before);
    daemon.shutdown().await;
}

#[tokio::test]
async fn each_action_is_held_at_its_level_and_only_the_person_confirms() {
    let fx = Fx::new();
    let daemon = fx.start().await;
    let mut desktop = client(&daemon).await;
    call(&mut desktop, "connector.juice.key.set", json!({"key": KEY})).await;
    let mut mcp = Client::connect_and_hello(daemon.endpoint(), "agent-mcp")
        .await
        .unwrap();
    let designer = fx.agent("th-designer", "ux-designer", "proj-a");
    let juice = fx.fake.juice();
    let as_designer = |mut args: Value| {
        args["agent_token"] = json!(designer);
        args
    };

    // The default level (75): reads run; creating, sharing and deleting ask.
    let held = call(
        &mut mcp,
        "orc.tool.juice.create_generation",
        as_designer(json!({"prompt": "A page"})),
    )
    .await;
    assert_eq!(
        (&held["status"], &held["outcome"]),
        (&json!("needs_you"), &json!("approval_needed")),
        "{held}"
    );
    assert_eq!(held["action_id"], "design.generation.create");
    assert_eq!(juice.count("create_generation"), 0);
    let made = call(
        &mut desktop,
        "orc.tool.juice.create_generation",
        json!({"project_id": "proj-a", "prompt": "A page", "confirmed": true}),
    )
    .await;
    assert_eq!(made["outcome"], "ok", "{made}");
    let id = made["result"]["id"].as_str().unwrap().to_owned();
    call(
        &mut mcp,
        "orc.tool.juice.wait_for_generation",
        as_designer(json!({"id": id})),
    )
    .await;
    for (op, action) in [
        ("share_generation", "design.generation.share"),
        ("delete_generation", "design.generation.delete"),
    ] {
        let held = call(
            &mut mcp,
            &format!("orc.tool.juice.{op}"),
            as_designer(json!({"id": id})),
        )
        .await;
        assert_eq!(
            (&held["status"], &held["outcome"]),
            (&json!("needs_you"), &json!("approval_needed")),
            "{op}: {held}"
        );
        assert_eq!(held["action_id"], action);
        assert_eq!(juice.count(op), 0);
    }

    // Creating asks even at 100; below 40, cancelling asks; below 3, even reading.
    for (dial, op, args, runs) in [
        (
            100,
            "create_generation",
            json!({"prompt": "Another page"}),
            false,
        ),
        (39, "cancel_generation", json!({"id": id}), false),
        (40, "cancel_generation", json!({"id": id}), true),
        (2, "get_generation", json!({"id": id}), false),
        (3, "get_generation", json!({"id": id}), true),
        (94, "share_generation", json!({"id": id}), false),
        (95, "share_generation", json!({"id": id}), true),
        (59, "unshare_generation", json!({"id": id}), false),
        (60, "unshare_generation", json!({"id": id}), true),
        (100, "delete_generation", json!({"id": id}), false),
    ] {
        call(&mut desktop, "governance.dial.set", json!({"value": dial})).await;
        let before = juice.count(op);
        let out = call(&mut mcp, &format!("orc.tool.juice.{op}"), as_designer(args)).await;
        if runs {
            assert_eq!(out["outcome"], "ok", "{op} at {dial}: {out}");
            assert_eq!(juice.count(op), before + 1, "{op} at {dial}");
        } else {
            assert_eq!(out["outcome"], "approval_needed", "{op} at {dial}: {out}");
            assert_eq!(juice.count(op), before, "{op} at {dial}");
        }
    }

    // An agent cannot confirm its own call; the person at Desktop can.
    let error = call_err(
        &mut mcp,
        "orc.tool.juice.delete_generation",
        as_designer(json!({"id": id, "confirmed": true})),
    )
    .await;
    assert_eq!(
        error.data.as_ref().unwrap()["code"],
        "GOVERNANCE.USER_SESSION_REQUIRED"
    );
    assert_eq!(juice.count("delete_generation"), 0);
    let deleted = call(
        &mut desktop,
        "orc.tool.juice.delete_generation",
        json!({"project_id": "proj-a", "id": id, "confirmed": true}),
    )
    .await;
    assert_eq!(deleted["outcome"], "ok", "{deleted}");
    assert_eq!(juice.status(&id).as_deref(), Some("deleted"));
    daemon.shutdown().await;
}

#[tokio::test]
async fn each_juice_failure_reaches_the_caller_as_its_own_outcome() {
    let fx = Fx::new();
    let daemon = fx.start().await;
    let mut desktop = client(&daemon).await;
    let mut mcp = Client::connect_and_hello(daemon.endpoint(), "agent-mcp")
        .await
        .unwrap();
    let designer = fx.agent("th-designer", "ux-designer", "proj-a");
    let juice = fx.fake.juice();
    // Spending credits always asks, so each create here is one the person confirmed.
    let create = json!({"project_id": "proj-a", "prompt": "A page", "confirmed": true});

    // Not signed in.
    let out = call(
        &mut desktop,
        "orc.tool.juice.create_generation",
        create.clone(),
    )
    .await;
    assert_eq!(
        (&out["status"], &out["outcome"]),
        (&json!("needs_you"), &json!("not_signed_in")),
        "{out}"
    );
    assert_eq!(out["needs_person"], true);
    call(&mut desktop, "connector.juice.key.set", json!({"key": KEY})).await;

    // Out of credits.
    juice.set_credits(0);
    let out = call(
        &mut desktop,
        "orc.tool.juice.create_generation",
        create.clone(),
    )
    .await;
    assert_eq!(
        (&out["status"], &out["outcome"]),
        (&json!("needs_you"), &json!("out_of_credits")),
        "{out}"
    );
    assert_eq!(
        out["detail"]["billing_url"],
        "https://tryjuice.ai/platform/dashboard/billing"
    );
    juice.set_credits(10);

    // A refused prompt.
    let refused = json!({"project_id": "proj-a", "prompt": "A forbidden page", "confirmed": true});
    let out = call(&mut desktop, "orc.tool.juice.create_generation", refused).await;
    assert_eq!(
        (&out["status"], &out["outcome"]),
        (&json!("failed"), &json!("prompt_refused")),
        "{out}"
    );

    // Too many jobs, then a wait that runs out.
    juice.set_max_active(1).set_checks_to_finish(3);
    let first = call(
        &mut desktop,
        "orc.tool.juice.create_generation",
        create.clone(),
    )
    .await;
    let id = first["result"]["id"].as_str().unwrap().to_owned();
    let out = call(
        &mut desktop,
        "orc.tool.juice.create_generation",
        create.clone(),
    )
    .await;
    assert_eq!(
        (&out["status"], &out["outcome"]),
        (&json!("failed"), &json!("too_many_jobs")),
        "{out}"
    );
    assert_eq!(out["retry_later"], true);
    let out = call(
        &mut mcp,
        "orc.tool.juice.wait_for_generation",
        json!({"agent_token": designer, "id": id}),
    )
    .await;
    assert_eq!(
        (&out["status"], &out["outcome"]),
        (&json!("failed"), &json!("timeout")),
        "{out}"
    );

    // Access turned off, then Juice unreachable.
    juice.set_access_disabled(true);
    let out = call(
        &mut mcp,
        "orc.tool.juice.get_account",
        json!({"agent_token": designer}),
    )
    .await;
    assert_eq!(
        (&out["status"], &out["outcome"]),
        (&json!("needs_you"), &json!("access_disabled")),
        "{out}"
    );
    juice.set_access_disabled(false).set_offline(true);
    let out = call(
        &mut mcp,
        "orc.tool.juice.get_account",
        json!({"agent_token": designer}),
    )
    .await;
    assert_eq!(
        (&out["status"], &out["outcome"]),
        (&json!("failed"), &json!("unavailable")),
        "{out}"
    );

    // A malformed call is an error, not an outcome.
    let error = call_err(
        &mut mcp,
        "orc.tool.juice.create_generation",
        json!({"agent_token": designer}),
    )
    .await;
    assert_eq!(error.code, -32602, "{}", error.message);
    daemon.shutdown().await;
}
