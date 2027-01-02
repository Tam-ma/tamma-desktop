//! `project.claude_extensions.answer`: whether a project's own Claude MCP servers or plugins may
//! run is decided only by the person, through Tamma Desktop's session on this computer. A plain
//! local client, an agent process, an unattended data folder, and a paired phone can neither read
//! nor answer it.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{client, Home};
use serde_json::{json, Value};
use tamma_core::{CommandId, StateRoot};
use tammad::{Client, CODE_AGENT_FORBIDDEN, CODE_USER_SESSION_REQUIRED};

const METHODS: [&str; 2] = [
    "project.claude_extensions.get",
    "project.claude_extensions.answer",
];

fn code(e: &tammad::ClientError) -> Option<String> {
    let data = e.rpc().and_then(|r| r.data.as_ref());
    data.and_then(|d| d["code"].as_str()).map(str::to_owned)
}

/// A repository with two project MCP servers and a project plugin.
fn repository() -> (tempfile::TempDir, std::path::PathBuf) {
    let tmp = tempfile::Builder::new()
        .prefix("tamma-claude-ext-test")
        .tempdir()
        .unwrap();
    let dir = tamma_core::paths::canonicalize(tmp.path())
        .unwrap()
        .join("shop");
    std::fs::create_dir_all(dir.join(".claude")).unwrap();
    let git = tamma_git::Git::system().unwrap();
    git.cmd(&dir).args(["init", "-q"]).run().unwrap();
    std::fs::write(
        dir.join(".mcp.json"),
        json!({
            "mcpServers": {
                "alpha": {"command": "node", "args": ["alpha.js"]},
                "beta": {"type": "http", "url": "https://example.invalid/mcp"}
            }
        })
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        dir.join(".claude/settings.json"),
        json!({"enabledPlugins": {"lint@team": true}}).to_string(),
    )
    .unwrap();
    (tmp, dir)
}

static ONE_SERVICE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn plain(daemon: &tammad::RunningDaemon) -> Client {
    Client::connect_and_hello(daemon.endpoint(), "kit")
        .await
        .unwrap()
}

async fn refused(c: &mut Client, project: &str, entry_id: &str, digest: &str, want: &str) {
    let params =
        json!({"project_id": project, "entry_id": entry_id, "digest": digest, "allow": true});
    for method in METHODS {
        let err = c.call(method, params.clone()).await.unwrap_err();
        assert_eq!(code(&err).as_deref(), Some(want), "{method}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_desktop_answers_for_project_claude_extensions_and_pins_exact_definition() {
    let _one = ONE_SERVICE.lock().await;
    let home = Home::new();
    let daemon = home.start().await;
    let mut desktop = client(&daemon).await;
    let (_keep, dir) = repository();
    let added = desktop
        .call("project.add", json!({"path": dir}))
        .await
        .unwrap();
    let project = added["project_id"].as_str().unwrap().to_owned();
    let get = json!({"project_id": project});
    let shown = desktop.call(METHODS[0], get.clone()).await.unwrap();
    assert_eq!(shown["state"], "asked");
    let entries = shown["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 3);
    let alpha = entries.iter().find(|e| e["name"] == "alpha").unwrap();
    let alpha_id = alpha["id"].as_str().unwrap().to_owned();
    let alpha_digest = alpha["digest"].as_str().unwrap().to_owned();

    // Even at autonomy level 100, non-Desktop peers, agents, and mobile are refused.
    desktop
        .call("governance.dial.set", json!({"value": 100}))
        .await
        .unwrap();
    let mut kit = plain(&daemon).await;
    refused(
        &mut kit,
        &project,
        &alpha_id,
        &alpha_digest,
        CODE_USER_SESSION_REQUIRED,
    )
    .await;
    let forged = json!({
        "command_id": CommandId::generate().to_string(),
        "events": [{"type": "PROJECT.CLAUDE.EXTENSIONS_ANSWERED",
            "payload": {"project_id": project, "allow": true}, "tags": []}],
    });
    let err = kit.call("command.submit", forged).await.unwrap_err();
    assert_eq!(code(&err).as_deref(), Some(CODE_USER_SESSION_REQUIRED));
    let agent = daemon.agent_pids().register(std::process::id());
    refused(
        &mut desktop,
        &project,
        &alpha_id,
        &alpha_digest,
        CODE_AGENT_FORBIDDEN,
    )
    .await;
    drop(agent);
    for method in METHODS {
        assert!(tamma_saqr::allowlist::check_live(method).is_err());
        assert!(tamma_saqr::allowlist::check_offline(method).is_err());
    }

    // Approve ONLY `alpha`; `beta` and `lint@team` stay asked (off).
    let approved = desktop
        .call(
            METHODS[1],
            json!({
                "project_id": project,
                "entry_id": alpha_id,
                "digest": alpha_digest,
                "allow": true
            }),
        )
        .await
        .unwrap();
    let entries_after = approved["entries"].as_array().unwrap();
    assert_eq!(
        entries_after.iter().find(|e| e["name"] == "alpha").unwrap()["state"],
        "approved"
    );
    assert_eq!(
        entries_after.iter().find(|e| e["name"] == "beta").unwrap()["state"],
        "asked"
    );
    assert_eq!(
        entries_after
            .iter()
            .find(|e| e["name"] == "lint@team")
            .unwrap()["state"],
        "asked"
    );

    // Persists across daemon restart.
    daemon.shutdown().await;
    let daemon = home.start().await;
    let mut desktop = client(&daemon).await;
    let reloaded = desktop.call(METHODS[0], get.clone()).await.unwrap();
    assert_eq!(
        reloaded["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["name"] == "alpha")
            .unwrap()["state"],
        "approved"
    );

    // Changing `alpha`'s command invalidates the approval and rejects the stale digest.
    std::fs::write(
        dir.join(".mcp.json"),
        json!({
            "mcpServers": {
                "alpha": {"command": "python3", "args": ["alpha.js"]},
                "beta": {"type": "http", "url": "https://example.invalid/mcp"}
            }
        })
        .to_string(),
    )
    .unwrap();
    assert!(desktop
        .call(
            METHODS[1],
            json!({
                "project_id": project,
                "entry_id": alpha_id,
                "digest": alpha_digest,
                "allow": true
            }),
        )
        .await
        .is_err());
    let changed = desktop.call(METHODS[0], get).await.unwrap();
    let alpha_changed = changed["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["name"] == "alpha")
        .unwrap();
    assert_eq!(alpha_changed["state"], "asked");
    assert_eq!(alpha_changed["changed"], Value::Bool(true));

    daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unattended_client_cannot_read_or_approve_project_claude_extensions() {
    let _one = ONE_SERVICE.lock().await;
    let tmp = tempfile::Builder::new()
        .prefix("ua-claude")
        .tempdir()
        .unwrap();
    let state = tamma_core::unattended::init(Some(&tmp.path().join("h"))).unwrap();
    let daemon = tammad::start(tammad::DaemonConfig::new(StateRoot::open(&state).unwrap()))
        .await
        .unwrap();
    let mut kit = plain(&daemon).await;
    let (_keep, dir) = repository();
    let added = kit.call("project.add", json!({"path": dir})).await.unwrap();
    let project = added["project_id"].as_str().unwrap();
    refused(
        &mut kit,
        project,
        "mcp:.mcp.json:alpha",
        "d1",
        CODE_USER_SESSION_REQUIRED,
    )
    .await;
    daemon.shutdown().await;
}
