//! `project.git_init` ("Make this a Git repo"): only the person, through Tamma Desktop's
//! session, makes a project's folder a Git repository. A plain local client, an agent process,
//! a client of an unattended data folder and a paired phone (Saqr) are refused, and no client
//! can forge the events Desktop reads the repository from.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{client, Home};
use serde_json::{json, Value};
use tamma_core::{CommandId, StateRoot};
use tammad::{Client, CODE_AGENT_FORBIDDEN, CODE_USER_SESSION_REQUIRED};

fn code(e: &tammad::ClientError) -> Option<String> {
    e.rpc()
        .and_then(|r| r.data.as_ref())
        .and_then(|d| d["code"].as_str())
        .map(str::to_owned)
}

/// A visible plain folder (tempfile's default `.tmp…` name is a hidden folder).
fn plain_folder() -> (tempfile::TempDir, std::path::PathBuf) {
    let tmp = tempfile::Builder::new()
        .prefix("tamma-test")
        .tempdir()
        .unwrap();
    let dir = tamma_core::paths::canonicalize(tmp.path())
        .unwrap()
        .join("notes");
    std::fs::create_dir_all(&dir).unwrap();
    (tmp, dir)
}

async fn plain(daemon: &tammad::RunningDaemon) -> Client {
    Client::connect_and_hello(daemon.endpoint(), "kit")
        .await
        .unwrap()
}

async fn add(c: &mut Client, dir: &std::path::Path) -> String {
    let added = c.call("project.add", json!({"path": dir})).await.unwrap();
    assert_eq!(added["git"], false);
    added["project_id"].as_str().unwrap().to_owned()
}

fn forged(project: &str, ty: &str) -> Value {
    json!({
        "command_id": CommandId::generate().to_string(),
        "events": [{"type": ty,
            "payload": {"project_id": project, "projectId": project, "registered": true,
                "git": true, "action": "git.init"},
            "tags": [{"key": "projectId", "value": project}]}],
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_desktop_makes_a_project_a_git_repository() {
    let home = Home::new();
    let daemon = home.start().await;
    let mut desktop = client(&daemon).await;
    let (_keep, dir) = plain_folder();
    let project = add(&mut desktop, &dir).await;

    // A plain local client: refused, and it can't forge what Desktop reads either.
    let mut kit = plain(&daemon).await;
    let err = kit
        .call("project.git_init", json!({"project_id": project}))
        .await
        .unwrap_err();
    assert_eq!(code(&err).as_deref(), Some(CODE_USER_SESSION_REQUIRED));
    for ty in ["PROJECT.GIT.INITIALIZED", "PROJECT.REGISTRATION.RECORDED"] {
        let err = kit
            .call("command.submit", forged(&project, ty))
            .await
            .unwrap_err();
        assert_eq!(
            code(&err).as_deref(),
            Some(CODE_USER_SESSION_REQUIRED),
            "{ty}"
        );
    }
    // Reading whether it has Git is open.
    let status = kit
        .call("project.git_status", json!({"project_id": project}))
        .await
        .unwrap();
    assert_eq!(status["git"], false);

    // An agent process: refused even with the Desktop session.
    let agent = daemon.agent_pids().register(std::process::id());
    let err = desktop
        .call("project.git_init", json!({"project_id": project}))
        .await
        .unwrap_err();
    assert_eq!(code(&err).as_deref(), Some(CODE_AGENT_FORBIDDEN));
    drop(agent);
    assert!(!dir.join(".git").exists());

    // A paired phone has no such method, live or queued.
    assert!(tamma_saqr::allowlist::check_live("project.git_init").is_err());
    assert!(tamma_saqr::allowlist::check_offline("project.git_init").is_err());

    // The person, through Desktop: the folder becomes a repository.
    let made = desktop
        .call("project.git_init", json!({"project_id": project}))
        .await
        .unwrap();
    assert_eq!(made["git"], true);
    assert!(dir.join(".git").is_dir());
    let status = desktop
        .call("project.git_status", json!({"project_id": project}))
        .await
        .unwrap();
    assert_eq!(status["git"], true);
    daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_client_of_an_unattended_folder_is_refused() {
    let tmp = tempfile::Builder::new().prefix("ua").tempdir().unwrap();
    let state = tamma_core::unattended::init(Some(&tmp.path().join("h"))).unwrap();
    let daemon = tammad::start(tammad::DaemonConfig::new(StateRoot::open(&state).unwrap()))
        .await
        .unwrap();
    let mut kit = plain(&daemon).await;
    let (_keep, dir) = plain_folder();
    let project = add(&mut kit, &dir).await;
    let err = kit
        .call("project.git_init", json!({"project_id": project}))
        .await
        .unwrap_err();
    assert_eq!(code(&err).as_deref(), Some(CODE_USER_SESSION_REQUIRED));
    assert!(!dir.join(".git").exists());
    daemon.shutdown().await;
}
