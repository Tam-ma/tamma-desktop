//! #245: `project.jev_reasoning` is a normal project setting. Tamma Desktop's Settings turns
//! it on by project id, the daemon keeps it in its own runtime config, and the project's next
//! chat gets the `jev.decide` tool with no other parameter. A client without the Desktop
//! session (outside unattended setup) and any agent process are refused.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;
#[allow(dead_code)]
#[path = "common/fake_provider.rs"]
mod fake_provider;

use common::{client, Home};
use serde_json::{json, Value};
use tammad::{Client, CODE_AGENT_FORBIDDEN, CODE_USER_SESSION_REQUIRED};

fn git(dir: &std::path::Path, args: &[&str]) {
    let out = std::process::Command::new("git")
        .current_dir(dir)
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn repo(dir: &std::path::Path) -> std::path::PathBuf {
    let repo = dir.join("shop");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.name", "Test"]);
    git(&repo, &["config", "user.email", "test@example.invalid"]);
    git(&repo, &["config", "commit.gpgsign", "false"]);
    std::fs::write(repo.join("README.md"), "shop\n").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "--no-verify", "-m", "init"]);
    repo
}

fn code(e: &tammad::ClientError) -> Option<String> {
    e.rpc()
        .and_then(|r| r.data.as_ref())
        .and_then(|d| d["code"].as_str())
        .map(str::to_owned)
}

async fn enabled(c: &mut Client, project: &str) -> Value {
    c.call("project.jev_reasoning.get", json!({"project_id": project}))
        .await
        .unwrap()["enabled"]
        .clone()
}

/// The prompt of every Tamma turn whose user text is `needle`.
fn prompts_for(dir: &std::path::Path, needle: &str) -> Vec<String> {
    fake_provider::calls(dir)
        .iter()
        .filter_map(|t| t["prompt"].as_str().map(str::to_owned))
        .filter(|p| p.contains(&format!("User: {needle}")))
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn set_in_settings_the_daemon_and_the_next_chat_use_it() {
    let home = Home::new();
    let daemon = home.start().await;
    let mut desktop = client(&daemon).await;
    fake_provider::register_with_models(
        &mut desktop,
        home.dir.path(),
        json!({"rules": [{"match": "You are Tamma.", "reply": "Ready to help."}]}),
        "codex",
        &["model-global"],
        &["model-review"],
    )
    .await;
    desktop
        .call(
            "provider.routing.chain.set",
            json!({"chain": {"id": "desktop-orchestrator", "scope": {"role": "orchestrator"},
                "entries": [{"instance_id": "fixture", "model": "model-global"}]}}),
        )
        .await
        .unwrap();
    let repo = repo(home.dir.path());
    let project = desktop
        .call("project.add", json!({"path": repo}))
        .await
        .unwrap()["project_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        enabled(&mut desktop, &project).await,
        json!(false),
        "off by default"
    );

    // Off: the project's chat has no Jev tool.
    desktop
        .call(
            "orc.chat",
            json!({"project_id": project, "text": "before jev"}),
        )
        .await
        .unwrap();
    let before = prompts_for(home.dir.path(), "before jev");
    assert_eq!(before.len(), 1);
    assert!(!before[0].contains("jev.decide"), "{}", before[0]);

    // Settings turns it on by project id; the daemon reads it back.
    let set = desktop
        .call(
            "project.jev_reasoning.set",
            json!({"project_id": project, "enabled": true}),
        )
        .await
        .unwrap();
    assert_eq!(set["enabled"], true);
    assert_eq!(enabled(&mut desktop, &project).await, json!(true));

    // On: the next chat, with no Jev parameter in the request, lists `jev.decide`.
    desktop
        .call(
            "orc.chat",
            json!({"project_id": project, "text": "after jev"}),
        )
        .await
        .unwrap();
    let after = prompts_for(home.dir.path(), "after jev");
    assert_eq!(after.len(), 1);
    assert!(after[0].contains("- jev.decide:"), "{}", after[0]);

    // A plain local client (no Desktop session, not an unattended folder) is refused, and
    // nothing changes.
    let mut plain = Client::connect_and_hello(daemon.endpoint(), "kit")
        .await
        .unwrap();
    let err = plain
        .call(
            "project.jev_reasoning.set",
            json!({"project_id": project, "enabled": false}),
        )
        .await
        .unwrap_err();
    assert_eq!(code(&err).as_deref(), Some(CODE_USER_SESSION_REQUIRED));
    // Reading it is open.
    assert_eq!(enabled(&mut plain, &project).await, json!(true));
    // Nor can a client forge the event Desktop reads the switch again on.
    let err = plain
        .call(
            "command.submit",
            json!({
                "command_id": tamma_core::CommandId::generate().to_string(),
                "events": [{"type": "PROJECT.JEV_REASONING.CHANGED",
                    "payload": {"project_id": project, "projectId": project, "enabled": false},
                    "tags": []}],
            }),
        )
        .await
        .unwrap_err();
    assert_eq!(code(&err).as_deref(), Some(CODE_USER_SESSION_REQUIRED));

    // An agent process is refused even with the Desktop session.
    let agent = daemon.agent_pids().register(std::process::id());
    let err = desktop
        .call(
            "project.jev_reasoning.set",
            json!({"project_id": project, "enabled": false}),
        )
        .await
        .unwrap_err();
    assert_eq!(code(&err).as_deref(), Some(CODE_AGENT_FORBIDDEN));
    drop(agent);
    assert_eq!(enabled(&mut desktop, &project).await, json!(true));
    daemon.shutdown().await;
}
