//! The repository check never lets a path or file name out: canary names planted in a project
//! are absent from store events, the workflow outbox and every other file under the state
//! root (task titles and summaries live there), Brain request bodies, IPC answers and the
//! agent-facing workflow status tool.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::time::{Duration, Instant};

use common::*;
use serde_json::{json, Value};
use tamma_brain_client::mock::MockBrain;

const CANARIES: &[&str] = &["CANARY_HYG_7Q", "canary_dir_7Q"];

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

/// A repository with a tracked secret, an untracked secret and a new folder of build output,
/// all named with canaries.
fn planted_repo(dir: &std::path::Path) -> std::path::PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    git(dir, &["init", "-q", "-b", "main"]);
    git(dir, &["config", "user.name", "Test"]);
    git(dir, &["config", "user.email", "test@example.com"]);
    git(dir, &["config", "commit.gpgsign", "false"]);
    git(dir, &["config", "core.excludesFile", "/dev/null"]);
    std::fs::write(dir.join("README.md"), "hello\n").unwrap();
    std::fs::write(dir.join("CANARY_HYG_7Q.env"), "x").unwrap();
    git(dir, &["add", "."]);
    git(dir, &["commit", "-q", "-m", "init"]);
    std::fs::write(dir.join("CANARY_HYG_7Q.pem"), "x").unwrap();
    std::fs::create_dir_all(dir.join("canary_dir_7Q/node_modules/m")).unwrap();
    std::fs::write(dir.join("canary_dir_7Q/node_modules/m/i.js"), "x").unwrap();
    std::fs::write(dir.join("canary_dir_7Q/CANARY_HYG_7Q.key"), "x").unwrap();
    dir.to_path_buf()
}

fn files_containing(dir: &std::path::Path, needle: &[u8]) -> Vec<String> {
    let mut hits = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&d) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if std::fs::read(&path)
                .is_ok_and(|b| b.windows(needle.len()).any(|w| w == needle))
            {
                hits.push(path.display().to_string());
            }
        }
    }
    hits
}

fn assert_clean(what: &str, text: &str) {
    for c in CANARIES {
        assert!(!text.contains(c), "{what} leaks {c}: {text}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_repository_check_never_lets_a_file_name_out() {
    let mock = MockBrain::start("h.e30.s", "SENTINEL-hygiene")
        .await
        .unwrap();
    let home = Home::new();
    let elsewhere = tempfile::Builder::new().prefix("hy").tempdir().unwrap();
    let repo = planted_repo(&elsewhere.path().join("shop"));
    let mut cfg = home.config();
    cfg.brain.url_override = Some(mock.url());
    let d = tammad::start(cfg).await.unwrap();
    let mut c = client(&d).await;
    // Tamma AI on, so anything that would go to Brain does.
    c.call("brain.configure", json!({"tamma_ai_enabled": true}))
        .await
        .unwrap();
    c.call("brain.workflow_consent", json!({})).await.unwrap();
    c.call(
        "brain.auth.set_session",
        json!({"seat_jwt": "h.e30.s", "auto_register_device": true}),
    )
    .await
    .unwrap();

    // project-added: the daemon starts the check by itself.
    let added = c.call("project.add", json!({"path": repo})).await.unwrap();
    let project = added["project_id"].as_str().unwrap().to_owned();
    let deadline = Instant::now() + Duration::from_secs(20);
    let status = loop {
        let st = c
            .call("repo.hygiene.status", json!({"project_id": project}))
            .await
            .unwrap();
        if st["state"] == "done" {
            break st;
        }
        assert!(Instant::now() < deadline, "check never finished: {st}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert_eq!(status["outcome"], "secret-tracked-rotate", "{status}");
    assert_eq!(status["counts"]["secret"], 3);
    assert_eq!(status["counts"]["generated"], 1);
    assert_eq!(status["tracked_secret"], 1);

    // project-opened right after is skipped; chat-request runs again.
    let opened = c
        .call(
            "repo.hygiene.run",
            json!({"project_id": project, "trigger": "project-opened"}),
        )
        .await
        .unwrap();
    assert_eq!(opened["skipped"], true);
    let asked = c
        .call(
            "repo.hygiene.run",
            json!({"project_id": project, "trigger": "chat-request", "wait": true}),
        )
        .await
        .unwrap();
    assert_eq!(asked["skipped"], false);
    let run = asked["workflow_id"].as_str().unwrap().to_owned();

    let mut answers: Vec<(&str, Value)> =
        vec![("status", status), ("opened", opened), ("asked", asked)];
    for (name, method, params) in [
        (
            "workflow.status",
            "workflow.status",
            json!({"workflow_id": run}),
        ),
        ("workflow.list", "workflow.list", json!({})),
        ("task.inbox", "task.inbox", json!({})),
        ("orc.status", "orc.status", json!({"project_id": project})),
    ] {
        answers.push((name, c.call(method, params).await.unwrap()));
    }
    // The agent-facing `tamma_workflow_status` tool routes to these same methods.
    for (name, answer) in &answers {
        assert_clean(name, &answer.to_string());
    }

    let mut events = String::new();
    let mut after = json!("0");
    loop {
        let page = c
            .call("events.replay", json!({"after_seq": after, "limit": 128}))
            .await
            .unwrap();
        events.push_str(&page["events"].to_string());
        if page["has_more"] != true {
            break;
        }
        after = page["next_after_seq"].clone();
    }
    assert!(events.contains("REPO.HYGIENE.RECORDED"), "no hygiene event");
    assert_clean("store events", &events);

    for body in mock.request_bodies() {
        assert_clean("Brain request", &body.to_string());
    }
    d.shutdown().await;

    // Outbox, tasks, logs and every other file the daemon keeps.
    for c in CANARIES {
        let hits = files_containing(home.dir.path(), c.as_bytes());
        assert!(hits.is_empty(), "{c} found in {hits:?}");
    }
}
