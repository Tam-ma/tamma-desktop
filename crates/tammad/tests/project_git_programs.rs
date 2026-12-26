//! `project.git_programs.answer`: whether a project's own Git settings may start programs is
//! said only by the person, through Tamma Desktop's session. A plain local client, an agent
//! process, an unattended data folder and a paired phone can neither read nor answer it.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{client, Home};
use serde_json::{json, Value};
use tamma_core::{CommandId, StateRoot};
use tammad::{Client, CODE_AGENT_FORBIDDEN, CODE_USER_SESSION_REQUIRED};

const METHODS: [&str; 2] = ["project.git_programs.get", "project.git_programs.answer"];

fn code(e: &tammad::ClientError) -> Option<String> {
    let data = e.rpc().and_then(|r| r.data.as_ref());
    data.and_then(|d| d["code"].as_str()).map(str::to_owned)
}

/// A repository whose settings name a program, in a folder that isn't hidden.
fn repository() -> (tempfile::TempDir, std::path::PathBuf) {
    let tmp = tempfile::Builder::new()
        .prefix("tamma-test")
        .tempdir()
        .unwrap();
    let dir = tamma_core::paths::canonicalize(tmp.path())
        .unwrap()
        .join("shop");
    std::fs::create_dir_all(&dir).unwrap();
    let git = tamma_git::Git::system().unwrap();
    for args in [&["init", "-q"][..], &["config", "filter.own.clean", "cat"]] {
        git.cmd(&dir).args(args.to_vec()).run().unwrap();
    }
    (tmp, dir)
}

/// Where the answers are kept is one setting per process, and each service sets it when it
/// starts. In this process one service runs at a time, as on a person's computer.
static ONE_SERVICE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn plain(daemon: &tammad::RunningDaemon) -> Client {
    Client::connect_and_hello(daemon.endpoint(), "kit")
        .await
        .unwrap()
}

async fn refused(c: &mut Client, project: &str, fingerprint: &str, want: &str) {
    let params = json!({"project_id": project, "fingerprint": fingerprint, "use": true});
    for method in METHODS {
        let err = c.call(method, params.clone()).await.unwrap_err();
        assert_eq!(code(&err).as_deref(), Some(want), "{method}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_desktop_answers_for_the_programs_of_a_project() {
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
    assert_eq!(shown["programs"][0]["setting"], "filter.own.clean");
    let fingerprint = shown["fingerprint"].as_str().unwrap().to_owned();

    // Whatever the level says.
    desktop
        .call("governance.dial.set", json!({"value": 100}))
        .await
        .unwrap();
    let mut kit = plain(&daemon).await;
    refused(&mut kit, &project, &fingerprint, CODE_USER_SESSION_REQUIRED).await;
    let forged = json!({
        "command_id": CommandId::generate().to_string(),
        "events": [{"type": "PROJECT.GIT.PROGRAMS_ANSWERED",
            "payload": {"project_id": project, "use": true}, "tags": []}],
    });
    let err = kit.call("command.submit", forged).await.unwrap_err();
    assert_eq!(code(&err).as_deref(), Some(CODE_USER_SESSION_REQUIRED));
    let agent = daemon.agent_pids().register(std::process::id());
    refused(&mut desktop, &project, &fingerprint, CODE_AGENT_FORBIDDEN).await;
    drop(agent);
    for method in METHODS {
        assert!(tamma_saqr::allowlist::check_live(method).is_err());
        assert!(tamma_saqr::allowlist::check_offline(method).is_err());
    }
    let still = desktop.call(METHODS[0], get.clone()).await.unwrap();
    assert_eq!(still["state"], "asked");

    let answer =
        |uses: Value| json!({"project_id": project, "fingerprint": fingerprint, "use": uses});
    assert!(desktop
        .call(METHODS[1], answer(json!("yes")))
        .await
        .is_err());
    let used = desktop.call(METHODS[1], answer(json!(true))).await.unwrap();
    assert_eq!(used["state"], "used");
    daemon.shutdown().await;

    // Kept over a restart.
    let daemon = home.start().await;
    let mut desktop = client(&daemon).await;
    let used = desktop.call(METHODS[0], get).await.unwrap();
    assert_eq!(used["state"], "used");
    daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_client_of_an_unattended_folder_answers_nothing() {
    let _one = ONE_SERVICE.lock().await;
    let tmp = tempfile::Builder::new().prefix("ua").tempdir().unwrap();
    let state = tamma_core::unattended::init(Some(&tmp.path().join("h"))).unwrap();
    let daemon = tammad::start(tammad::DaemonConfig::new(StateRoot::open(&state).unwrap()))
        .await
        .unwrap();
    let mut kit = plain(&daemon).await;
    let (_keep, dir) = repository();
    let added = kit.call("project.add", json!({"path": dir})).await.unwrap();
    let project = added["project_id"].as_str().unwrap();
    refused(&mut kit, project, "x", CODE_USER_SESSION_REQUIRED).await;
    daemon.shutdown().await;
}
