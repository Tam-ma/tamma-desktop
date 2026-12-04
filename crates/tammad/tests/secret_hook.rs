//! The default-on pre-commit secret check in the person's own projects: installed when a
//! project is added and when the daemon opens its projects, removed with the project, and
//! switched off or on (globally or per project) only by the person. Answers, events and logs
//! never carry a path or a file name.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use common::{client, Home};
use serde_json::{json, Value};
use tamma_core::Seq;
use tamma_store::EventPage;
use tammad::{Client, CODE_AGENT_FORBIDDEN, CODE_USER_SESSION_REQUIRED};

const CANARY_FOLDER: &str = "canary-folder-q7x";
const CANARY_FILE: &str = "canary-secret-q7x.pem";

fn code(e: &tammad::ClientError) -> Option<String> {
    e.rpc()
        .and_then(|r| r.data.as_ref())
        .and_then(|d| d["code"].as_str())
        .map(str::to_owned)
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env_remove("GIT_DIR")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {} failed ({})",
        args[0],
        out.status
    );
}

struct Fx {
    _tmp: tempfile::TempDir,
    repo: PathBuf,
    other: PathBuf,
    cli: PathBuf,
}

impl Fx {
    fn new() -> Fx {
        let tmp = tempfile::Builder::new()
            .prefix("tamma-hook")
            .tempdir()
            .unwrap();
        let base = tamma_core::paths::canonicalize(tmp.path()).unwrap();
        let repo = base.join(CANARY_FOLDER).join("shop");
        let other = base.join("not-a-project");
        for dir in [&repo, &other] {
            std::fs::create_dir_all(dir).unwrap();
            git(dir, &["init", "-q", "-b", "main"]);
            git(dir, &["config", "user.name", "Test"]);
            git(dir, &["config", "user.email", "test@example.invalid"]);
            std::fs::write(dir.join("README.md"), "hi\n").unwrap();
            git(dir, &["add", "-A"]);
            git(dir, &["commit", "-q", "--no-verify", "-m", "init"]);
        }
        std::fs::write(repo.join(CANARY_FILE), "key\n").unwrap();
        git(&repo, &["add", "--", CANARY_FILE]);
        let cli = base.join("Tamma").join("tamma");
        std::fs::create_dir_all(cli.parent().unwrap()).unwrap();
        std::fs::write(&cli, "stand-in").unwrap();
        Fx {
            _tmp: tmp,
            repo,
            other,
            cli,
        }
    }

    fn hook(&self) -> PathBuf {
        self.repo.join(".git").join("hooks").join("pre-commit")
    }
}

async fn start(home: &Home, fx: &Fx) -> tammad::RunningDaemon {
    let mut config = home.config();
    config.secret_hook_cli = Some(fx.cli.clone());
    tammad::start(config).await.unwrap()
}

async fn wait_for(what: &str, check: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !check() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn status(c: &mut Client, project: &str) -> Value {
    let all = c.call("secret_hook.status", json!({})).await.unwrap();
    let text = all.to_string();
    assert!(!text.contains(CANARY_FOLDER) && !text.contains("pre-commit"));
    all["projects"][project].clone()
}

/// The project's state once the background install has recorded one.
async fn settled(c: &mut Client, project: &str) -> Value {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let s = status(c, project).await;
        if !s["state"].is_null() {
            return s;
        }
        assert!(Instant::now() < deadline, "no state recorded");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn all_events(c: &mut Client) -> String {
    let mut after = Seq::default();
    let mut text = String::new();
    loop {
        let response = c
            .call("events.replay", json!({"after_seq": after, "limit": 128}))
            .await
            .unwrap();
        let page: EventPage = serde_json::from_value(response.clone())
            .unwrap_or_else(|_| panic!("invalid replay page"));
        text.push_str(&response["events"].to_string());
        if !page.has_more {
            return text;
        }
        assert!(page.next_after_seq > after, "replay cursor did not advance");
        after = page.next_after_seq;
    }
}

fn log_text(root: &Path) -> String {
    let mut text = String::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|e| e == "log")
                || path.to_string_lossy().contains("log")
            {
                text.push_str(&String::from_utf8_lossy(
                    &std::fs::read(&path).unwrap_or_default(),
                ));
            }
        }
    }
    text
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_project_gets_the_check_and_only_the_person_turns_it_off() {
    let home = Home::new();
    let fx = Fx::new();
    let daemon = start(&home, &fx).await;
    let mut desktop = client(&daemon).await;
    let added = desktop
        .call("project.add", json!({"path": fx.repo}))
        .await
        .unwrap();
    let project = added["project_id"].as_str().unwrap().to_owned();
    wait_for("the hook", || fx.hook().is_file()).await;
    let text = std::fs::read_to_string(fx.hook()).unwrap();
    assert!(text.contains(" hook pre-commit"));
    assert!(text.contains(fx.cli.to_str().unwrap()));
    let s = settled(&mut desktop, &project).await;
    assert_eq!(s["state"], "installed");
    assert_eq!(s["enabled"], true);
    assert_eq!(s["project"], Value::Null);
    // A repository that isn't a Tamma project is never touched.
    assert!(!fx.other.join(".git/hooks/pre-commit").exists());

    // Not a plain client, not an agent.
    let mut kit = Client::connect_and_hello(daemon.endpoint(), "kit")
        .await
        .unwrap();
    for (method, params) in [
        ("secret_hook.set", json!({"enabled": false})),
        (
            "project.secret_hook.set",
            json!({"project_id": project, "enabled": false}),
        ),
    ] {
        let err = kit.call(method, params.clone()).await.unwrap_err();
        assert_eq!(code(&err).as_deref(), Some(CODE_USER_SESSION_REQUIRED));
        let agent = daemon.agent_pids().register(std::process::id());
        let err = desktop.call(method, params).await.unwrap_err();
        assert_eq!(code(&err).as_deref(), Some(CODE_AGENT_FORBIDDEN));
        drop(agent);
    }
    assert!(fx.hook().is_file());

    // The project's own switch.
    let answer = desktop
        .call(
            "project.secret_hook.set",
            json!({"project_id": project, "enabled": false}),
        )
        .await
        .unwrap();
    assert_eq!(answer["projects"][&project]["state"], "off");
    assert!(!fx.hook().exists());
    desktop
        .call(
            "project.secret_hook.set",
            json!({"project_id": project, "enabled": null}),
        )
        .await
        .unwrap();
    assert!(fx.hook().is_file());

    // The global switch; a project's own "on" still wins.
    let answer = desktop
        .call("secret_hook.set", json!({"enabled": false}))
        .await
        .unwrap();
    assert_eq!(answer["enabled"], false);
    assert!(!fx.hook().exists());
    desktop
        .call(
            "project.secret_hook.set",
            json!({"project_id": project, "enabled": true}),
        )
        .await
        .unwrap();
    assert!(fx.hook().is_file());
    let s = status(&mut desktop, &project).await;
    assert_eq!(
        (s["project"].clone(), s["enabled"].clone()),
        (json!(true), json!(true))
    );
    desktop
        .call("secret_hook.set", json!({"enabled": true}))
        .await
        .unwrap();

    // Bad input.
    for params in [
        json!({"project_id": project, "enabled": "no"}),
        json!({"project_id": project, "enabled": true, "path": "/x"}),
        json!({"project_id": "nope", "enabled": true}),
    ] {
        assert!(desktop
            .call("project.secret_hook.set", params)
            .await
            .is_err());
    }

    // Opening the projects again puts a deleted hook back.
    std::fs::remove_file(fx.hook()).unwrap();
    daemon.shutdown().await;
    let daemon = start(&home, &fx).await;
    wait_for("the hook again", || fx.hook().is_file()).await;
    let mut desktop = client(&daemon).await;

    // Removing the project removes the hook.
    desktop
        .call("project.remove", json!({"project_id": project}))
        .await
        .unwrap();
    wait_for("the hook to go", || !fx.hook().exists()).await;
    wait_for("the entry to go", || {
        !std::fs::read_to_string(home.root.path().join("hooks/pre-commit.json"))
            .unwrap_or_default()
            .contains(&project)
    })
    .await;

    // Nothing that leaves the hook list carries a path or a file name.
    let events = all_events(&mut desktop).await;
    for canary in [CANARY_FOLDER, CANARY_FILE, "pre-commit"] {
        assert!(
            !events.contains(canary),
            "unexpected fixture data in events"
        );
        assert!(
            !log_text(home.root.path()).contains(canary),
            "unexpected fixture data in logs"
        );
    }
    daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_hook_says_why() {
    let home = Home::new();
    let fx = Fx::new();
    git(&fx.repo, &["config", "core.hooksPath", ".husky/_"]);
    let daemon = start(&home, &fx).await;
    let mut desktop = client(&daemon).await;
    let added = desktop
        .call("project.add", json!({"path": fx.repo}))
        .await
        .unwrap();
    let project = added["project_id"].as_str().unwrap().to_owned();
    let s = settled(&mut desktop, &project).await;
    assert_eq!(s["state"], "refused");
    assert_eq!(s["reason"], "hooks-path-husky");
    assert!(!fx.hook().exists());
    assert!(!fx.repo.join(".husky").exists());
    daemon.shutdown().await;
}
