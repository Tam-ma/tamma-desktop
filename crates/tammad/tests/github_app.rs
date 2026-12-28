//! The Tamma Desktop GitHub App through a real background service: connect with a typed
//! code, the project's repository id read with the user's GitHub sign-in (fake GitHub), the
//! repository bound and unbound as the project is added and removed, events acknowledged,
//! and only numbers ever reaching the gateway.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::*;
use serde_json::{json, Value};
use tamma_brain_client::mock::MockBrain;
use tamma_connectors::testing::FakeProviders;
use tammad::Client;

const PROJECT_FOLDER: &str = "confidential-alpha";

async fn call(c: &mut Client, method: &str, params: Value) -> Value {
    c.call(method, params)
        .await
        .unwrap_or_else(|e| panic!("{method} failed: {e:?}"))
}

fn git(dir: &std::path::Path, args: &[&str]) {
    let out = std::process::Command::new("git")
        .current_dir(dir)
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

async fn eventually<F, Fut>(what: &str, mut f: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    for _ in 0..300 {
        if f().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting for: {what}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn connect_bind_route_and_unbind_through_the_background_service() {
    // Throwaway credentials, made fresh for this run.
    let claims = tamma_brain_client::device::b64e(
        json!({"seat_tier": "team", "tid": "tenant-1", "sub": uuid::Uuid::new_v4().to_string()})
            .to_string()
            .as_bytes(),
    );
    let seat = ["h.", claims.as_str(), ".s"].concat();
    let gh_token = format!("test-{}", uuid::Uuid::new_v4().simple());
    let mock = MockBrain::start(&seat, "unused-marker").await.unwrap();
    let fake = Arc::new(FakeProviders::new());
    fake.add_token(&gh_token, "101", "alice");
    fake.gh_add_issue(
        "acme/app",
        7,
        "A private issue title",
        "Private body",
        &["bug"],
    );

    let home = Home::new();
    let mut cfg = home.config();
    cfg.connectors.transport = fake.clone();
    cfg.brain.url_override = None;
    cfg.schedule_tick = Some(Duration::from_secs(3600));
    let d = tammad::start(cfg).await.unwrap();
    let mut c = client(&d).await;

    // Before Tamma AI is on, connecting explains what to do and contacts nothing.
    let s = call(&mut c, "brain.github.status", json!({})).await;
    assert_eq!(s["connected"], false);
    let s = call(&mut c, "brain.github.connect.start", json!({})).await;
    assert_eq!(s["connect"]["status"], "failed");
    assert!(s["connect"]["message"]
        .as_str()
        .unwrap()
        .contains("Turn on Tamma AI"));
    assert_eq!(mock.request_count(), 0);

    call(
        &mut c,
        "brain.configure",
        json!({"brain_url": mock.url(), "tamma_ai_enabled": true}),
    )
    .await;
    call(&mut c, "brain.workflow_consent", json!({})).await;
    let st = call(
        &mut c,
        "brain.auth.set_session",
        json!({"seat_jwt": seat, "auto_register_device": true}),
    )
    .await;
    assert_eq!(st["device_registered"], true, "{st}");
    call(
        &mut c,
        "connector.account.bind",
        json!({"account_id": "gh", "kind": "github", "credential": {"secret": gh_token}, "scopes": ["repo"]}),
    )
    .await;
    call(
        &mut c,
        "connector.project_repo.confirm",
        json!({"project_id": "default", "host": "github.com", "repo": "acme/app"}),
    )
    .await;
    let repo_id = call(
        &mut c,
        "tracker.github.repo_id",
        json!({"project_id": "default", "repo": "acme/app"}),
    )
    .await["repo_id"]
        .as_u64()
        .unwrap();

    // A project whose origin is the GitHub repository.
    let folder = home.dir.path().join(PROJECT_FOLDER);
    std::fs::create_dir_all(&folder).unwrap();
    git(&folder, &["init", "-b", "main"]);
    git(
        &folder,
        &["remote", "add", "origin", "https://github.com/acme/app.git"],
    );
    let project = call(&mut c, "project.add", json!({"path": folder})).await;
    let project_id = project["project_id"].as_str().unwrap().to_owned();

    let waiting = call(&mut c, "brain.github.connect.start", json!({})).await;
    assert_eq!(waiting["connect"]["status"], "waiting");
    let stopped = call(&mut c, "brain.github.connect.cancel", json!({})).await;
    assert_eq!(stopped["cancelled"], true);
    let read = call(&mut c, "brain.github.connect.status", json!({})).await;
    assert_eq!(
        read["connect"]["connect_id"],
        waiting["connect"]["connect_id"]
    );
    assert_eq!(read["connect"]["status"], "cancelled");
    assert!(read["connect"]["install_url"].is_null());

    // Connect with the code GitHub's page shows.
    let ticket = mock.github_ticket(77, &[repo_id]);
    let s = call(&mut c, "brain.github.connect.code", json!({"code": ticket})).await;
    assert_eq!(s["connected"], true, "{s}");
    assert_eq!(s["installation_id"], 77);
    let sync = call(&mut c, "brain.github.sync", json!({})).await;
    assert_eq!(sync["installation_id"], 77);
    eventually("bound", || async {
        mock.github_bindings() == vec![(77, repo_id)]
    })
    .await;
    // The gateway records the binding first and this computer saves it after: wait for the
    // saved one too, which is what the status reads.
    let mut s = Value::Null;
    for _ in 0..300 {
        s = call(&mut c, "brain.github.status", json!({})).await;
        if s["repos"][0]["bound"] == true {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(s["repos"][0]["project_id"], project_id.as_str(), "{s}");
    assert_eq!(s["repos"][0]["repo"], "acme/app");
    assert_eq!(s["repos"][0]["bound"], true);

    // An event for the repository is taken and acknowledged.
    mock.github_push(json!({
        "delivery_id": "d-1", "installation_id": 77, "repo_id": repo_id, "event": "issues",
        "action": "opened", "number": 7, "received_at_ms": 1_700_000_000_000u64,
    }));
    eventually("event handled", || async { mock.github_queue_len() == 0 }).await;
    eventually("last event recorded", || async {
        mock.github_acks().len() >= 2
    })
    .await;

    // Removing the project unbinds its repository.
    call(&mut c, "project.remove", json!({"project_id": project_id})).await;
    eventually("unbound", || async { mock.github_bindings().is_empty() }).await;

    let s = call(&mut c, "brain.github.disconnect", json!({})).await;
    assert_eq!(s["connected"], false);

    // Only numbers reached the gateway: no folder, project or repository names, no tokens.
    for seen in mock.seen() {
        for word in [
            PROJECT_FOLDER,
            "acme",
            "app.git",
            project_id.as_str(),
            gh_token.as_str(),
        ] {
            assert!(!seen.path.contains(word), "{}", seen.path);
        }
    }
    for body in mock.request_bodies() {
        let text = body.to_string();
        for word in [
            PROJECT_FOLDER,
            "acme",
            project_id.as_str(),
            gh_token.as_str(),
        ] {
            assert!(!text.contains(word), "{text}");
        }
    }
    d.shutdown().await;
}
