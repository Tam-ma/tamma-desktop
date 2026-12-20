//! Check identity resolution in a daemon process with isolated Git settings.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]
mod common;
#[allow(dead_code)]
#[path = "../../tammad/tests/common/fake_provider.rs"]
mod fake_provider;

use common::{tamma_async, tamma_cmd, Home};
use serde_json::{json, Value};
use std::{
    io::{BufRead, BufReader},
    path::Path,
    process::{Child, Command, Stdio},
};
use tammad::Client;

const CODE: &str = "PROJECT.GIT_IDENTITY_MISSING";
const FIX: &str = r#"Set your name and email for git first: git config --global user.name "Your Name" and git config --global user.email you@example.com"#;

struct Daemon(Child);
impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[tokio::test]
async fn identity_is_checked_before_chat_workflow_and_cli_spend() {
    let home = Home::new();
    // Git for Windows can't read a config file by its `\\?\C:\…` spelling, which is how the
    // state root spells itself there; the person's project and config never live in it.
    let plain = tamma_core::paths::simplified(home.path()).to_path_buf();
    let repo = plain.join("project");
    let global = plain.join("gitconfig");
    std::fs::create_dir(&repo).unwrap();
    std::fs::write(&global, "").unwrap();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .current_dir(&repo)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", &global)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?} in {}: {}",
            repo.display(),
            String::from_utf8_lossy(&out.stderr)
        );
    };
    git(&["init", "-qb", "main"]);
    std::fs::write(
        repo.join("package.json"),
        r#"{"scripts":{"test":"node --test"}}"#,
    )
    .unwrap();
    git(&["add", "."]);
    git(&[
        "-c",
        "user.name=Setup",
        "-c",
        "user.email=setup@example.com",
        "-c",
        "commit.gpgsign=false",
        "commit",
        "-qm",
        "Baseline",
    ]);

    // Started the way Desktop starts it, so the test can save which accounts do the work.
    let secret = "identitytestsessionsecret0123456789abcdef";
    let mut daemon = Daemon(
        tamma_cmd(home.path(), &["daemon", "run", "--user-session-stdin"])
            .env("HOME", &plain)
            .env("XDG_CONFIG_HOME", &plain)
            .env("GIT_CONFIG_GLOBAL", &global)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    {
        use std::io::Write as _;
        let mut stdin = daemon.0.stdin.take().unwrap();
        stdin.write_all(secret.as_bytes()).unwrap();
    }
    let line = BufReader::new(daemon.0.stdout.take().unwrap())
        .lines()
        .next()
        .unwrap()
        .unwrap();
    let ready: Value = serde_json::from_str(&line).unwrap();
    let mut client = Client::connect_with_user_session(
        Path::new(ready["endpoint"].as_str().unwrap()),
        "identity-test",
        tamma_core::UserSessionAuth::Capability {
            secret: secret.to_owned(),
        },
    )
    .await
    .unwrap();
    let added = client
        .call("project.add", json!({"path":repo}))
        .await
        .unwrap();
    assert_eq!(added["git_identity_warning"], FIX);
    let project = &added["project_id"];
    fake_provider::register_pair(
        &mut client,
        home.path(),
        project.as_str().unwrap(),
        json!({"rules":[{"match":"You are Tamma.","reply":{"message":"Ready."}}]}),
        "claude",
    )
    .await;
    let chat = json!({"text":"Fix the tests.","project_id":project,"command_id":"chat-start"});
    let start =
        json!({"definition_id":"adl.issue-to-pr","project_id":project,"command_id":"start"});
    // A queued message is refused at Send the same way, before anything is stored (#976).
    let queued = json!({"text":"Fix the tests.","project_id":project,"command_id":"queue-start"});
    for (method, args) in [
        ("workflow.start", &start),
        ("orc.chat", &chat),
        ("orc.queue.enqueue", &queued),
    ] {
        let error = client.call(method, args.clone()).await.unwrap_err();
        let rpc = error.rpc().unwrap();
        assert_eq!(rpc.data.as_ref().unwrap()["code"], CODE);
        assert_eq!(rpc.message, FIX);
    }
    let out = tamma_async(
        home.path(),
        &[
            "run",
            "--definition",
            "adl.issue-to-pr",
            "--repo",
            repo.to_str().unwrap(),
        ],
    )
    .await;
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains(FIX));
    assert!(fake_provider::calls(home.path()).is_empty());
    let waiting = client
        .call("orc.queue.list", json!({"project_id": project}))
        .await
        .unwrap();
    assert_eq!(waiting["items"], json!([]), "{waiting}");

    git(&["config", "--global", "user.name", "Developer"]);
    assert!(client.call("workflow.start", start.clone()).await.is_err());
    git(&["config", "user.email", "developer@example.com"]);
    let added = client
        .call("project.add", json!({"path":repo}))
        .await
        .unwrap();
    assert!(added["git_identity_warning"].is_null());
    client.call("orc.chat", chat).await.unwrap();
    assert_eq!(fake_provider::calls(home.path()).len(), 1);
    // Dial 40 < doc.accept.plan (45) so adl.issue-to-pr pauses at plan acceptance.
    client
        .call("governance.dial.set", json!({"value": 40}))
        .await
        .unwrap();
    assert_eq!(
        client.call("workflow.start", start).await.unwrap()["status"],
        "waiting"
    );
    assert!(!fake_provider::calls(home.path()).is_empty());
}
