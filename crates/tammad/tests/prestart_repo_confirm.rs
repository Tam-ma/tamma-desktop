//! End-to-end daemon tests for pre-start repository confirmation (`repo_confirm`) and
//! "Work only on this computer" (per-run and remembered per-project):
//!
//! 1. Pre-v0.1.84 bound account + `brain.run.start`: asks BEFORE calling `POST /v1/workflows/start`
//!    (count 0 while open and after "no"; non-Desktop caller refused; Desktop confirm starts run).
//! 2. No remote: not asked.
//! 3. Two remotes (`origin` + `upstream`): resolves `origin` push URL; "Work only on this
//!    computer" (one-run only vs remembered + undo).
//! 4. Fork as push address (`remote.origin.pushurl`): asks about the fork push URL, and a
//!    changed push address mid-run is refused with zero HTTP requests.
//! 5. Local workflows (`coding`, `debug`, `issue`): pre-v0.1.84 bound account pauses on
//!    `repo_confirm` before any AI turn starts.
#![allow(clippy::disallowed_types)]
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use common::*;
use serde_json::{json, Value};
use tamma_brain_client::mock::MockBrain;
use tamma_connectors::testing::FakeProviders;
use tammad::Client;

const GH_TOKEN: &str = "fake-gh-token-prestart-1111";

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
        .env_remove("GIT_WORK_TREE")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn init_repo(dir: &Path, origin_url: Option<&str>) {
    std::fs::create_dir_all(dir).unwrap();
    git(dir, &["init", "-q", "-b", "main"]);
    git(dir, &["config", "user.name", "Test"]);
    git(dir, &["config", "user.email", "test@example.invalid"]);
    std::fs::write(dir.join("README.md"), "hello\n").unwrap();
    git(dir, &["add", "README.md"]);
    git(dir, &["commit", "-q", "-m", "init"]);
    if let Some(url) = origin_url {
        git(dir, &["remote", "add", "origin", url]);
    }
}

async fn call(c: &mut Client, method: &str, params: Value) -> Value {
    c.call(method, params)
        .await
        .unwrap_or_else(|e| panic!("{method} failed: {e}"))
}

async fn setup_brain_ready(desktop: &mut Client) {
    call(
        desktop,
        "brain.configure",
        json!({"tamma_ai_enabled": true}),
    )
    .await;
    call(desktop, "brain.workflow_consent", json!({})).await;
    call(
        desktop,
        "brain.auth.set_session",
        json!({"seat_jwt": "h.e30.s", "auto_register_device": false}),
    )
    .await;
    call(
        desktop,
        "brain.device.register",
        json!({"label": "Test computer"}),
    )
    .await;
    call(
        desktop,
        "provider.account.register",
        json!({"instance_id": "work", "driver": "claude", "models": ["claude-opus-5-5"]}),
    )
    .await;
    rank_every_role(desktop, &[("work", "")]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn brain_run_start_asks_before_calling_server_and_zero_calls_on_open_or_reject() {
    let home = Home::new();
    let mock = MockBrain::start("h.e30.s", "test-only").await.unwrap();
    let fake = Arc::new(FakeProviders::new());
    fake.add_token(GH_TOKEN, "101", "alice");

    let repo = home.dir.path().join("repo-prestart");
    init_repo(&repo, Some("https://github.com/acme/app.git"));

    let mut cfg = home.config();
    cfg.brain.url_override = Some(mock.url());
    cfg.connectors.transport = fake.clone();
    cfg.schedule_tick = None;
    let daemon = tammad::start(cfg).await.unwrap();

    let mut desktop = client(&daemon).await;
    let mut non_desktop = Client::connect_and_hello(daemon.endpoint(), "cli")
        .await
        .unwrap();
    setup_brain_ready(&mut desktop).await;

    let proj = call(&mut desktop, "project.add", json!({"path": repo})).await;
    let project_id = proj["project_id"].as_str().unwrap().to_owned();
    // Pre-v0.1.84 bound account: bound to project, no project_confirmed_repos row.
    call(
        &mut desktop,
        "connector.account.bind",
        json!({
            "account_id": "gh-1",
            "kind": "github",
            "credential": {"secret": GH_TOKEN},
            "scopes": ["repo"],
            "bindings": [{"project_id": project_id, "purpose": "forge"}]
        }),
    )
    .await;
    confirm_test_command(&mut desktop, &repo, &["true"]).await;

    // 1. Start brain run: must pause on repo_confirm BEFORE calling POST /v1/workflows/start.
    let first = call(
        &mut desktop,
        "brain.run.start",
        json!({"workflow_id": "bugfix-fast", "issue": {"title": "Fix counter"}}),
    )
    .await;
    assert_eq!(first["status"], json!("awaiting_repo_confirm"));
    assert!(first["run_id"].is_null());
    assert_eq!(first["repo_confirm"]["repo"], json!("acme/app"));
    let task_id = first["repo_confirm"]["task_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        mock.count("/v1/workflows/start"),
        0,
        "POST /v1/workflows/start must NOT be called while repo_confirm card is open"
    );

    // 2. Non-Desktop caller cannot answer repo_confirm.
    let non_desktop_err = non_desktop
        .call(
            "task.respond",
            json!({
                "task_id": task_id,
                "expected_revision": 1,
                "command_id": "cmd-non-desktop",
                "response": "accept",
                "repo_choice": "confirm"
            }),
        )
        .await
        .unwrap_err();
    assert!(
        non_desktop_err.to_string().contains("Desktop")
            || non_desktop_err
                .to_string()
                .contains("USER_SESSION_REQUIRED"),
        "non-desktop must be refused: {non_desktop_err}"
    );
    assert_eq!(mock.count("/v1/workflows/start"), 0);

    // 3. Clicking "no" (reject) from Desktop leaves 0 calls on the server.
    call(
        &mut desktop,
        "task.respond",
        json!({
            "task_id": task_id,
            "expected_revision": 1,
            "command_id": "cmd-reject",
            "response": "reject"
        }),
    )
    .await;
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert_eq!(
        mock.count("/v1/workflows/start"),
        0,
        "POST /v1/workflows/start must NOT be called after rejecting repo_confirm"
    );

    // 4. Starting again and confirming from Desktop confirms the repo and starts the run.
    let second = call(
        &mut desktop,
        "brain.run.start",
        json!({"workflow_id": "bugfix-fast", "issue": {"title": "Fix counter"}}),
    )
    .await;
    assert_eq!(second["status"], json!("awaiting_repo_confirm"));
    let task_id_2 = second["repo_confirm"]["task_id"]
        .as_str()
        .unwrap()
        .to_owned();
    call(
        &mut desktop,
        "task.respond",
        json!({
            "task_id": task_id_2,
            "expected_revision": 1,
            "command_id": "cmd-confirm",
            "response": "accept",
            "repo_choice": "confirm"
        }),
    )
    .await;

    let confirmed = call(
        &mut desktop,
        "connector.project_repo.get",
        json!({"project_id": project_id}),
    )
    .await;
    assert_eq!(confirmed["confirmed"]["repo"], json!("acme/app"));

    // Deferred start should call /v1/workflows/start once.
    for _ in 0..40 {
        if mock.count("/v1/workflows/start") >= 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(mock.count("/v1/workflows/start"), 1);

    daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn project_without_remote_is_not_asked_before_start() {
    let home = Home::new();
    let mock = MockBrain::start("h.e30.s", "test-only").await.unwrap();
    let fake = Arc::new(FakeProviders::new());
    fake.add_token(GH_TOKEN, "101", "alice");

    let repo = home.dir.path().join("no-remote");
    init_repo(&repo, None);

    let mut cfg = home.config();
    cfg.brain.url_override = Some(mock.url());
    cfg.connectors.transport = fake.clone();
    cfg.schedule_tick = None;
    let daemon = tammad::start(cfg).await.unwrap();

    let mut desktop = client(&daemon).await;
    setup_brain_ready(&mut desktop).await;

    let proj = call(&mut desktop, "project.add", json!({"path": repo})).await;
    let project_id = proj["project_id"].as_str().unwrap().to_owned();
    call(
        &mut desktop,
        "connector.account.bind",
        json!({
            "account_id": "gh-1",
            "kind": "github",
            "credential": {"secret": GH_TOKEN},
            "scopes": ["repo"],
            "bindings": [{"project_id": project_id, "purpose": "forge"}]
        }),
    )
    .await;
    confirm_test_command(&mut desktop, &repo, &["true"]).await;

    let out = call(
        &mut desktop,
        "brain.run.start",
        json!({"workflow_id": "bugfix-fast", "issue": {"title": "Local only repo"}}),
    )
    .await;
    assert_ne!(out["status"], json!("awaiting_repo_confirm"));
    assert_eq!(mock.count("/v1/workflows/start"), 1);

    daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_remotes_and_local_only_one_run_vs_remembered_and_undo() {
    let home = Home::new();
    let mock = MockBrain::start("h.e30.s", "test-only").await.unwrap();
    let fake = Arc::new(FakeProviders::new());
    fake.add_token(GH_TOKEN, "101", "alice");

    let repo = home.dir.path().join("two-remotes");
    init_repo(&repo, Some("https://github.com/acme/app.git"));
    git(
        &repo,
        &[
            "remote",
            "add",
            "upstream",
            "https://github.com/vendor/upstream.git",
        ],
    );

    let mut cfg = home.config();
    cfg.brain.url_override = Some(mock.url());
    cfg.connectors.transport = fake.clone();
    cfg.schedule_tick = None;
    let daemon = tammad::start(cfg).await.unwrap();

    let mut desktop = client(&daemon).await;
    setup_brain_ready(&mut desktop).await;

    let proj = call(&mut desktop, "project.add", json!({"path": repo})).await;
    let project_id = proj["project_id"].as_str().unwrap().to_owned();
    call(
        &mut desktop,
        "connector.account.bind",
        json!({
            "account_id": "gh-1",
            "kind": "github",
            "credential": {"secret": GH_TOKEN},
            "scopes": ["repo"],
            "bindings": [{"project_id": project_id, "purpose": "forge"}]
        }),
    )
    .await;
    confirm_test_command(&mut desktop, &repo, &["true"]).await;

    // Two remotes: resolves `origin` (`acme/app`), ignores `upstream`.
    let first = call(
        &mut desktop,
        "brain.run.start",
        json!({"workflow_id": "bugfix-fast", "issue": {"title": "First run"}}),
    )
    .await;
    assert_eq!(first["status"], json!("awaiting_repo_confirm"));
    assert_eq!(first["repo_confirm"]["repo"], json!("acme/app"));
    let task_1 = first["repo_confirm"]["task_id"]
        .as_str()
        .unwrap()
        .to_owned();

    // "Work only on this computer" (this run only): does NOT persist project_local_only.
    call(
        &mut desktop,
        "task.respond",
        json!({
            "task_id": task_1,
            "expected_revision": 1,
            "command_id": "cmd-local-once",
            "response": "accept",
            "repo_choice": "local_only",
            "remember_local_only": false
        }),
    )
    .await;
    let listed = call(&mut desktop, "connector.project_local_only.list", json!({})).await;
    assert!(listed["projects"].as_array().unwrap().is_empty());

    // Second run asks again; this time remember_local_only = true persists it.
    let second = call(
        &mut desktop,
        "brain.run.start",
        json!({"workflow_id": "bugfix-fast", "issue": {"title": "Second run"}}),
    )
    .await;
    assert_eq!(second["status"], json!("awaiting_repo_confirm"));
    let task_2 = second["repo_confirm"]["task_id"]
        .as_str()
        .unwrap()
        .to_owned();
    call(
        &mut desktop,
        "task.respond",
        json!({
            "task_id": task_2,
            "expected_revision": 1,
            "command_id": "cmd-local-remember",
            "response": "accept",
            "repo_choice": "local_only",
            "remember_local_only": true
        }),
    )
    .await;
    let listed_after = call(&mut desktop, "connector.project_local_only.list", json!({})).await;
    assert_eq!(listed_after["projects"], json!([project_id]));

    // Third run does NOT ask because local-only is remembered.
    let third = call(
        &mut desktop,
        "brain.run.start",
        json!({"workflow_id": "bugfix-fast", "issue": {"title": "Third run"}}),
    )
    .await;
    assert_ne!(third["status"], json!("awaiting_repo_confirm"));

    // Undoing remembered local-only in Settings > Connectors makes the fourth run ask again.
    call(
        &mut desktop,
        "connector.project_local_only.set",
        json!({"project_id": project_id, "local_only": false}),
    )
    .await;
    let fourth = call(
        &mut desktop,
        "brain.run.start",
        json!({"workflow_id": "bugfix-fast", "issue": {"title": "Fourth run"}}),
    )
    .await;
    assert_eq!(fourth["status"], json!("awaiting_repo_confirm"));

    daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fork_pushurl_asks_fork_and_changed_address_mid_run_is_refused() {
    let home = Home::new();
    let mock = MockBrain::start("h.e30.s", "test-only").await.unwrap();
    let fake = Arc::new(FakeProviders::new());
    fake.add_token(GH_TOKEN, "101", "alice");

    let repo = home.dir.path().join("fork-repo");
    init_repo(&repo, Some("https://github.com/upstream/app.git"));
    git(
        &repo,
        &[
            "remote",
            "set-url",
            "--push",
            "origin",
            "https://github.com/fork-user/app.git",
        ],
    );

    let mut cfg = home.config();
    cfg.brain.url_override = Some(mock.url());
    cfg.connectors.transport = fake.clone();
    cfg.schedule_tick = None;
    let daemon = tammad::start(cfg).await.unwrap();

    let mut desktop = client(&daemon).await;
    setup_brain_ready(&mut desktop).await;

    let proj = call(&mut desktop, "project.add", json!({"path": repo})).await;
    let project_id = proj["project_id"].as_str().unwrap().to_owned();
    call(
        &mut desktop,
        "connector.account.bind",
        json!({
            "account_id": "gh-1",
            "kind": "github",
            "credential": {"secret": GH_TOKEN},
            "scopes": ["repo"],
            "bindings": [{"project_id": project_id, "purpose": "forge"}]
        }),
    )
    .await;
    confirm_test_command(&mut desktop, &repo, &["true"]).await;

    // Fork as pushurl: asks specifically about `fork-user/app`.
    let out = call(
        &mut desktop,
        "brain.run.start",
        json!({"workflow_id": "bugfix-fast", "issue": {"title": "Fork fix"}}),
    )
    .await;
    assert_eq!(out["status"], json!("awaiting_repo_confirm"));
    assert_eq!(out["repo_confirm"]["repo"], json!("fork-user/app"));
    let task_id = out["repo_confirm"]["task_id"].as_str().unwrap().to_owned();

    // Confirm fork-user/app.
    call(
        &mut desktop,
        "task.respond",
        json!({
            "task_id": task_id,
            "expected_revision": 1,
            "command_id": "cmd-fork-confirm",
            "response": "accept",
            "repo_choice": "confirm"
        }),
    )
    .await;

    // Changed push address mid-run: changing origin pushurl to `other/foreign` causes
    // forge write to fail closed with zero HTTP requests to `other/foreign`.
    git(
        &repo,
        &[
            "remote",
            "set-url",
            "--push",
            "origin",
            "https://github.com/other/foreign.git",
        ],
    );
    fake.requests();
    let req_before = fake.requests().len();
    let pr_err = desktop
        .call(
            "forge.pr.create",
            json!({
                "account_id": "gh-1",
                "project_id": project_id,
                "repo": "other/foreign",
                "head": "feat",
                "base": "main",
                "title": "PR",
                "confirmed": true
            }),
        )
        .await
        .unwrap_err();
    assert!(
        pr_err.to_string().contains("other/foreign")
            && pr_err.to_string().contains("Settings → Connectors"),
        "changed target must be refused with actionable message: {pr_err}"
    );
    assert_eq!(fake.requests().len(), req_before);

    // Next start also detects the changed pushurl and asks again.
    let after_change = call(
        &mut desktop,
        "brain.run.start",
        json!({"workflow_id": "bugfix-fast", "issue": {"title": "After change"}}),
    )
    .await;
    assert_eq!(after_change["status"], json!("awaiting_repo_confirm"));
    assert_eq!(after_change["repo_confirm"]["repo"], json!("other/foreign"));

    daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn local_issue_to_pr_and_cloud_coding_debug_ask_before_first_ai_turn() {
    let home = Home::new();
    let mock = MockBrain::start("h.e30.s", "test-only").await.unwrap();
    let fake = Arc::new(FakeProviders::new());
    fake.add_token(GH_TOKEN, "101", "alice");

    let repo = home.dir.path().join("local-wf-repo");
    init_repo(&repo, Some("https://github.com/acme/app.git"));

    let mut cfg = home.config();
    cfg.brain.url_override = Some(mock.url());
    cfg.connectors.transport = fake.clone();
    cfg.schedule_tick = None;
    let daemon = tammad::start(cfg).await.unwrap();

    let mut desktop = client(&daemon).await;
    setup_brain_ready(&mut desktop).await;

    let proj = call(&mut desktop, "project.add", json!({"path": repo})).await;
    let project_id = proj["project_id"].as_str().unwrap().to_owned();
    call(
        &mut desktop,
        "connector.account.bind",
        json!({
            "account_id": "gh-1",
            "kind": "github",
            "credential": {"secret": GH_TOKEN},
            "scopes": ["repo"],
            "bindings": [{"project_id": project_id, "purpose": "forge"}]
        }),
    )
    .await;
    confirm_test_command(&mut desktop, &repo, &["true"]).await;

    // Cloud coding / debug / issue runs all ask BEFORE POST /v1/workflows/start.
    for wf_id in ["coding", "debug", "bugfix-fast"] {
        let out = call(
            &mut desktop,
            "brain.run.start",
            json!({"workflow_id": wf_id, "issue": {"title": format!("Check {wf_id}")}}),
        )
        .await;
        assert_eq!(
            out["status"],
            json!("awaiting_repo_confirm"),
            "{wf_id} must ask before start"
        );
        assert_eq!(mock.count("/v1/workflows/start"), 0);
        // Reject so the next iteration opens cleanly.
        let tid = out["repo_confirm"]["task_id"].as_str().unwrap();
        call(
            &mut desktop,
            "task.respond",
            json!({
                "task_id": tid,
                "expected_revision": 1,
                "command_id": format!("cmd-reject-{wf_id}"),
                "response": "reject"
            }),
        )
        .await;
    }

    // Local `adl.issue-to-pr` pauses on `repo_confirm` at stage 0 before any AI turn starts.
    let started = call(
        &mut desktop,
        "workflow.start",
        json!({
            "definition_id": "adl.issue-to-pr",
            "project_id": project_id,
            "repo_path": repo,
            "issue_id": "ISSUE-42",
            "title": "Fix bug",
            "wait": false
        }),
    )
    .await;
    let workflow_id = started["workflow_id"].as_str().unwrap().to_owned();

    let mut found_repo_confirm = false;
    for _ in 0..40 {
        let tasks = call(&mut desktop, "task.inbox", json!({})).await;
        if let Some(arr) = tasks["tasks"]
            .as_array()
            .or_else(|| tasks["items"].as_array())
        {
            if arr.iter().any(|t| t["kind"] == json!("repo_confirm")) {
                found_repo_confirm = true;
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        found_repo_confirm,
        "adl.issue-to-pr must pause on repo_confirm before stage 0 runs"
    );

    // Zero provider turns were started while repo_confirm is pending.
    let mut status = Value::Null;
    for _ in 0..40 {
        status = call(
            &mut desktop,
            "workflow.status",
            json!({"workflow_id": workflow_id}),
        )
        .await;
        if status["status"] == json!("waiting") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(status["stage_index"], json!(0));
    assert_eq!(status["status"], json!("waiting"));

    daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn choose_another_mismatch_does_not_start_and_never_edits_git_config() {
    let home = Home::new();
    let mock = MockBrain::start("h.e30.s", "test-only").await.unwrap();
    let fake = Arc::new(FakeProviders::new());
    fake.add_token(GH_TOKEN, "101", "alice");

    let repo = home.dir.path().join("mismatch-repo");
    init_repo(&repo, Some("https://github.com/acme/app.git"));

    let mut cfg = home.config();
    cfg.brain.url_override = Some(mock.url());
    cfg.connectors.transport = fake.clone();
    cfg.schedule_tick = None;
    let daemon = tammad::start(cfg).await.unwrap();

    let mut desktop = client(&daemon).await;
    setup_brain_ready(&mut desktop).await;

    let proj = call(&mut desktop, "project.add", json!({"path": repo})).await;
    let project_id = proj["project_id"].as_str().unwrap().to_owned();
    call(
        &mut desktop,
        "connector.account.bind",
        json!({
            "account_id": "gh-1",
            "kind": "github",
            "credential": {"secret": GH_TOKEN},
            "scopes": ["repo"],
            "bindings": [{"project_id": project_id, "purpose": "forge"}]
        }),
    )
    .await;
    confirm_test_command(&mut desktop, &repo, &["true"]).await;

    let started = call(
        &mut desktop,
        "brain.run.start",
        json!({"workflow_id": "bugfix-fast", "issue": {"title": "Mismatch test"}}),
    )
    .await;
    assert_eq!(started["status"], json!("awaiting_repo_confirm"));
    let task_id = started["repo_confirm"]["task_id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Choose a repository that does not match origin's push address.
    let resp = call(
        &mut desktop,
        "task.respond",
        json!({
            "task_id": task_id,
            "expected_revision": 1,
            "command_id": "cmd-other-mismatch",
            "response": "accept",
            "repo_choice": "other",
            "repo": "other/different"
        }),
    )
    .await;
    assert_eq!(resp["resumed"], json!(false));
    let notice = resp["notice"].as_str().unwrap_or_default();
    assert!(
        notice.contains("acme/app") && notice.contains("other/different"),
        "mismatch notice must name both origin and chosen repo: {notice}"
    );

    // Wait past the 500ms deferred-waiter poll interval so any faulty start would have fired.
    tokio::time::sleep(Duration::from_millis(750)).await;
    assert_eq!(
        mock.count("/v1/workflows/start"),
        0,
        "POST /v1/workflows/start must NOT be called when chosen repo != origin"
    );

    // Git config must be completely untouched.
    let push_url = String::from_utf8(
        Command::new("git")
            .current_dir(&repo)
            .args(["remote", "get-url", "--push", "origin"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    assert_eq!(push_url.trim(), "https://github.com/acme/app.git");

    // Confirmed repo must remain unset.
    let confirmed = call(
        &mut desktop,
        "connector.project_repo.get",
        json!({"project_id": project_id}),
    )
    .await;
    assert!(confirmed["confirmed"].is_null());

    daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn confirm_after_restart_returns_honest_start_again_notice() {
    let home = Home::new();
    let mock = MockBrain::start("h.e30.s", "test-only").await.unwrap();
    let fake = Arc::new(FakeProviders::new());
    fake.add_token(GH_TOKEN, "101", "alice");

    let repo = home.dir.path().join("restart-confirm-repo");
    init_repo(&repo, Some("https://github.com/acme/app.git"));

    let mut cfg = home.config();
    cfg.brain.url_override = Some(mock.url());
    cfg.connectors.transport = fake.clone();
    cfg.schedule_tick = None;
    let daemon = tammad::start(cfg).await.unwrap();

    let mut desktop = client(&daemon).await;
    setup_brain_ready(&mut desktop).await;

    let proj = call(&mut desktop, "project.add", json!({"path": repo})).await;
    let project_id = proj["project_id"].as_str().unwrap().to_owned();
    call(
        &mut desktop,
        "connector.account.bind",
        json!({
            "account_id": "gh-1",
            "kind": "github",
            "credential": {"secret": GH_TOKEN},
            "scopes": ["repo"],
            "bindings": [{"project_id": project_id, "purpose": "forge"}]
        }),
    )
    .await;
    confirm_test_command(&mut desktop, &repo, &["true"]).await;

    let started = call(
        &mut desktop,
        "brain.run.start",
        json!({"workflow_id": "bugfix-fast", "issue": {"title": "Restart test"}}),
    )
    .await;
    assert_eq!(started["status"], json!("awaiting_repo_confirm"));
    let task_id = started["repo_confirm"]["task_id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Restart the daemon so no in-process deferred waiter exists anymore.
    daemon.shutdown().await;

    let mut cfg2 = home.config();
    cfg2.brain.url_override = Some(mock.url());
    cfg2.connectors.transport = fake.clone();
    cfg2.schedule_tick = None;
    let daemon2 = tammad::start(cfg2).await.unwrap();
    let mut desktop2 = client(&daemon2).await;

    let resp = call(
        &mut desktop2,
        "task.respond",
        json!({
            "task_id": task_id,
            "expected_revision": 1,
            "command_id": "cmd-confirm-after-restart",
            "response": "accept",
            "repo_choice": "confirm"
        }),
    )
    .await;
    assert_eq!(resp["resumed"], json!(false));
    assert_eq!(
        resp["notice"],
        json!("Repository confirmed. Please start the run again.")
    );
    assert_eq!(mock.count("/v1/workflows/start"), 0);

    daemon2.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn origin_change_while_card_pending_blocks_stale_start_and_opens_fresh_card() {
    let home = Home::new();
    let mock = MockBrain::start("h.e30.s", "test-only").await.unwrap();
    let fake = Arc::new(FakeProviders::new());
    fake.add_token(GH_TOKEN, "101", "alice");

    let repo = home.dir.path().join("origin-shift-repo");
    init_repo(&repo, Some("https://github.com/acme/app.git"));

    let mut cfg = home.config();
    cfg.brain.url_override = Some(mock.url());
    cfg.connectors.transport = fake.clone();
    cfg.schedule_tick = None;
    let daemon = tammad::start(cfg).await.unwrap();

    let mut desktop = client(&daemon).await;
    setup_brain_ready(&mut desktop).await;

    let proj = call(&mut desktop, "project.add", json!({"path": repo})).await;
    let project_id = proj["project_id"].as_str().unwrap().to_owned();
    call(
        &mut desktop,
        "connector.account.bind",
        json!({
            "account_id": "gh-1",
            "kind": "github",
            "credential": {"secret": GH_TOKEN},
            "scopes": ["repo"],
            "bindings": [{"project_id": project_id, "purpose": "forge"}]
        }),
    )
    .await;
    confirm_test_command(&mut desktop, &repo, &["true"]).await;

    let first = call(
        &mut desktop,
        "brain.run.start",
        json!({"workflow_id": "bugfix-fast", "issue": {"title": "Origin shift"}}),
    )
    .await;
    assert_eq!(first["status"], json!("awaiting_repo_confirm"));
    assert_eq!(first["repo_confirm"]["repo"], json!("acme/app"));
    let old_task_id = first["repo_confirm"]["task_id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Change origin while the card is pending.
    git(
        &repo,
        &[
            "remote",
            "set-url",
            "--push",
            "origin",
            "https://github.com/other/moved.git",
        ],
    );

    // Confirming the old card must NOT start the run against the moved origin.
    call(
        &mut desktop,
        "task.respond",
        json!({
            "task_id": old_task_id,
            "expected_revision": 1,
            "command_id": "cmd-stale-confirm",
            "response": "accept",
            "repo_choice": "confirm"
        }),
    )
    .await;

    tokio::time::sleep(Duration::from_millis(750)).await;
    assert_eq!(
        mock.count("/v1/workflows/start"),
        0,
        "confirming a card whose origin changed must NOT call POST /v1/workflows/start"
    );

    // Starting again must open a fresh card for `other/moved` (not reuse `acme/app`).
    let second = call(
        &mut desktop,
        "brain.run.start",
        json!({"workflow_id": "bugfix-fast", "issue": {"title": "After shift"}}),
    )
    .await;
    assert_eq!(second["status"], json!("awaiting_repo_confirm"));
    assert_eq!(second["repo_confirm"]["repo"], json!("other/moved"));
    assert_ne!(second["repo_confirm"]["task_id"], json!(old_task_id));

    daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn neither_repo_nor_test_command_confirmed_chains_both_cards_before_server_start() {
    let home = Home::new();
    let mock = MockBrain::start("h.e30.s", "test-only").await.unwrap();
    let fake = Arc::new(FakeProviders::new());
    fake.add_token(GH_TOKEN, "101", "alice");

    let repo = home.dir.path().join("both-unconfirmed");
    init_repo(&repo, Some("https://github.com/acme/app.git"));

    let mut cfg = home.config();
    cfg.brain.url_override = Some(mock.url());
    cfg.connectors.transport = fake.clone();
    cfg.schedule_tick = None;
    let daemon = tammad::start(cfg).await.unwrap();

    let mut desktop = client(&daemon).await;
    setup_brain_ready(&mut desktop).await;

    let proj = call(&mut desktop, "project.add", json!({"path": repo})).await;
    let project_id = proj["project_id"].as_str().unwrap().to_owned();
    call(
        &mut desktop,
        "connector.account.bind",
        json!({
            "account_id": "gh-1",
            "kind": "github",
            "credential": {"secret": GH_TOKEN},
            "scopes": ["repo"],
            "bindings": [{"project_id": project_id, "purpose": "forge"}]
        }),
    )
    .await;
    // Deliberately do NOT confirm the test command.

    // 1. Start pauses on repo_confirm with 0 server calls.
    let first = call(
        &mut desktop,
        "brain.run.start",
        json!({"workflow_id": "bugfix-fast", "issue": {"title": "Chain both cards"}}),
    )
    .await;
    assert_eq!(first["status"], json!("awaiting_repo_confirm"));
    assert_eq!(mock.count("/v1/workflows/start"), 0);
    let repo_task_id = first["repo_confirm"]["task_id"]
        .as_str()
        .unwrap()
        .to_owned();

    // 2. Confirm repo -> deferred waiter must open a test_command card, still 0 server calls.
    call(
        &mut desktop,
        "task.respond",
        json!({
            "task_id": repo_task_id,
            "expected_revision": 1,
            "command_id": "cmd-chain-repo",
            "response": "accept",
            "repo_choice": "confirm"
        }),
    )
    .await;

    let mut test_cmd_task_id = None;
    for _ in 0..40 {
        let inbox = call(&mut desktop, "task.inbox", json!({})).await;
        if let Some(arr) = inbox["tasks"]
            .as_array()
            .or_else(|| inbox["items"].as_array())
        {
            if let Some(tc) = arr.iter().find(|t| t["kind"] == json!("test_command")) {
                test_cmd_task_id = tc["task_id"].as_str().map(str::to_owned);
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let test_cmd_task_id = test_cmd_task_id
        .expect("a test_command card must open after confirming repo when test command is unset");
    assert_eq!(
        mock.count("/v1/workflows/start"),
        0,
        "POST /v1/workflows/start must NOT be called before the test command is confirmed"
    );

    // 3. Confirm test command -> now exactly 1 POST /v1/workflows/start call is sent.
    call(
        &mut desktop,
        "task.respond",
        json!({
            "task_id": test_cmd_task_id,
            "expected_revision": 1,
            "command_id": "cmd-chain-test-cmd",
            "response": "accept",
            "feedback": "true"
        }),
    )
    .await;

    for _ in 0..40 {
        if mock.count("/v1/workflows/start") >= 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(mock.count("/v1/workflows/start"), 1);

    daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn removing_origin_while_card_pending_refuses_stale_confirm_and_never_starts() {
    let home = Home::new();
    let mock = MockBrain::start("h.e30.s", "test-only").await.unwrap();
    let fake = Arc::new(FakeProviders::new());
    fake.add_token(GH_TOKEN, "101", "alice");

    let repo = home.dir.path().join("removed-origin");
    init_repo(&repo, Some("https://github.com/acme/app.git"));

    let mut cfg = home.config();
    cfg.brain.url_override = Some(mock.url());
    cfg.connectors.transport = fake.clone();
    cfg.schedule_tick = None;
    let daemon = tammad::start(cfg).await.unwrap();

    let mut desktop = client(&daemon).await;
    setup_brain_ready(&mut desktop).await;

    let proj = call(&mut desktop, "project.add", json!({"path": repo})).await;
    let project_id = proj["project_id"].as_str().unwrap().to_owned();
    call(
        &mut desktop,
        "connector.account.bind",
        json!({
            "account_id": "gh-1",
            "kind": "github",
            "credential": {"secret": GH_TOKEN},
            "scopes": ["repo"],
            "bindings": [{"project_id": project_id, "purpose": "forge"}]
        }),
    )
    .await;
    confirm_test_command(&mut desktop, &repo, &["true"]).await;

    let first = call(
        &mut desktop,
        "brain.run.start",
        json!({"workflow_id": "bugfix-fast", "issue": {"title": "Removed origin"}}),
    )
    .await;
    assert_eq!(first["status"], json!("awaiting_repo_confirm"));
    let task_id = first["repo_confirm"]["task_id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Remove origin while card is pending.
    git(&repo, &["remote", "remove", "origin"]);

    let resp = call(
        &mut desktop,
        "task.respond",
        json!({
            "task_id": task_id,
            "expected_revision": 1,
            "command_id": "cmd-removed-origin",
            "response": "accept",
            "repo_choice": "confirm"
        }),
    )
    .await;
    assert_eq!(resp["resumed"], json!(false));
    assert!(resp["notice"]
        .as_str()
        .unwrap_or_default()
        .contains("push address changed"));

    tokio::time::sleep(Duration::from_millis(750)).await;
    assert_eq!(mock.count("/v1/workflows/start"), 0);

    let confirmed = call(
        &mut desktop,
        "connector.project_repo.get",
        json!({"project_id": project_id}),
    )
    .await;
    assert!(confirmed["confirmed"].is_null());

    daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn withdrawing_consent_while_test_command_pending_blocks_deferred_start() {
    let home = Home::new();
    let mock = MockBrain::start("h.e30.s", "test-only").await.unwrap();
    let fake = Arc::new(FakeProviders::new());
    fake.add_token(GH_TOKEN, "101", "alice");

    let repo = home.dir.path().join("consent-withdrawn-during-tc");
    init_repo(&repo, Some("https://github.com/acme/app.git"));

    let mut cfg = home.config();
    cfg.brain.url_override = Some(mock.url());
    cfg.connectors.transport = fake.clone();
    cfg.schedule_tick = None;
    let daemon = tammad::start(cfg).await.unwrap();

    let mut desktop = client(&daemon).await;
    setup_brain_ready(&mut desktop).await;

    let proj = call(&mut desktop, "project.add", json!({"path": repo})).await;
    let project_id = proj["project_id"].as_str().unwrap().to_owned();
    call(
        &mut desktop,
        "connector.account.bind",
        json!({
            "account_id": "gh-1",
            "kind": "github",
            "credential": {"secret": GH_TOKEN},
            "scopes": ["repo"],
            "bindings": [{"project_id": project_id, "purpose": "forge"}]
        }),
    )
    .await;
    // Deliberately do NOT confirm test command yet.

    // 1. Start without wait -> opens repo_confirm card; 0 server calls.
    let started = call(
        &mut desktop,
        "brain.run.start",
        json!({"workflow_id": "bugfix-fast", "issue": {"title": "Withdrawn consent"}}),
    )
    .await;
    assert_eq!(started["status"], json!("awaiting_repo_confirm"));
    let repo_task_id = started["repo_confirm"]["task_id"]
        .as_str()
        .unwrap()
        .to_owned();

    // 2. Confirm repo -> chains into test_command card; still 0 server calls.
    call(
        &mut desktop,
        "task.respond",
        json!({
            "task_id": repo_task_id,
            "expected_revision": 1,
            "command_id": "cmd-withdraw-repo",
            "response": "accept",
            "repo_choice": "confirm"
        }),
    )
    .await;

    let mut test_cmd_task_id = None;
    for _ in 0..40 {
        let inbox = call(&mut desktop, "task.inbox", json!({})).await;
        if let Some(arr) = inbox["tasks"]
            .as_array()
            .or_else(|| inbox["items"].as_array())
        {
            if let Some(tc) = arr.iter().find(|t| t["kind"] == json!("test_command")) {
                test_cmd_task_id = tc["task_id"].as_str().map(str::to_owned);
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let test_cmd_task_id = test_cmd_task_id
        .expect("a test_command card must open after confirming repo when test command is unset");
    assert_eq!(mock.count("/v1/workflows/start"), 0);

    // 3. Withdraw repository consent while `origin` remains unchanged and test_command is open.
    call(
        &mut desktop,
        "connector.project_repo.remove",
        json!({"project_id": project_id}),
    )
    .await;

    // 4. Confirm test command -> deferred start must re-validate consent and refuse to start.
    call(
        &mut desktop,
        "task.respond",
        json!({
            "task_id": test_cmd_task_id,
            "expected_revision": 1,
            "command_id": "cmd-withdraw-tc",
            "response": "accept",
            "feedback": "true"
        }),
    )
    .await;

    tokio::time::sleep(Duration::from_millis(750)).await;
    assert_eq!(
        mock.count("/v1/workflows/start"),
        0,
        "POST /v1/workflows/start must NOT be called after repository consent is withdrawn"
    );

    daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stale_catalog_override_enforces_repo_confirm_before_directive_one() {
    use tamma_brain_client::protocol::{Role, WorkflowCatalogEntry, WorkflowCatalogTier};

    let home = Home::new();
    let mock = MockBrain::start("h.e30.s", "test-only").await.unwrap();
    mock.set_catalog(vec![WorkflowCatalogEntry {
        id: "pinned-override".into(),
        title: "Pinned override".into(),
        description: Some("Stale catalog says non-delivering".into()),
        workflow_version: Some("2.0.0".into()),
        tier: WorkflowCatalogTier::Lite,
        delivers_changes: false,
        roles: vec![Role::Developer],
        available: true,
        unavailable_reason: None,
    }]);
    mock.set_start_delivers_changes("pinned-override", Some(true));

    let fake = Arc::new(FakeProviders::new());
    fake.add_token(GH_TOKEN, "101", "alice");

    let repo = home.dir.path().join("stale-catalog-repo");
    init_repo(&repo, Some("https://github.com/acme/app.git"));

    let mut cfg = home.config();
    cfg.brain.url_override = Some(mock.url());
    cfg.connectors.transport = fake.clone();
    cfg.schedule_tick = None;
    let daemon = tammad::start(cfg).await.unwrap();

    let mut desktop = client(&daemon).await;
    setup_brain_ready(&mut desktop).await;

    let proj = call(&mut desktop, "project.add", json!({"path": repo})).await;
    let project_id = proj["project_id"].as_str().unwrap().to_owned();
    call(
        &mut desktop,
        "connector.account.bind",
        json!({
            "account_id": "gh-1",
            "kind": "github",
            "credential": {"secret": GH_TOKEN},
            "scopes": ["repo"],
            "bindings": [{"project_id": project_id, "purpose": "forge"}]
        }),
    )
    .await;
    // Test command is already confirmed, but repository is NOT confirmed.
    confirm_test_command(&mut desktop, &repo, &["true"]).await;

    // Populate the cached catalog with `delivers_changes: false`.
    let _ = call(&mut desktop, "brain.catalog", json!({"refresh": true})).await;

    let receipts_before = mock.receipts().len();
    let started = call(
        &mut desktop,
        "brain.run.start",
        json!({"workflow_id": "pinned-override", "issue": {"title": "Stale catalog check"}}),
    )
    .await;
    assert_eq!(
        started["status"],
        json!("awaiting_repo_confirm"),
        "stale catalog override must enforce repo_confirm before directive 1: {started}"
    );
    assert!(started["run_id"].is_null());
    assert_eq!(
        mock.receipts().len(),
        receipts_before,
        "no directive may execute before repository confirmation"
    );

    daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn declining_test_command_on_cloud_workflow_never_calls_server_start() {
    let home = Home::new();
    let mock = MockBrain::start("h.e30.s", "test-only").await.unwrap();
    let fake = Arc::new(FakeProviders::new());
    fake.add_token(GH_TOKEN, "101", "alice");

    let repo = home.dir.path().join("decline-tc-cloud-wf");
    init_repo(&repo, Some("https://github.com/acme/app.git"));

    let mut cfg = home.config();
    cfg.brain.url_override = Some(mock.url());
    cfg.connectors.transport = fake.clone();
    cfg.schedule_tick = None;
    let daemon = tammad::start(cfg).await.unwrap();

    let mut desktop = client(&daemon).await;
    setup_brain_ready(&mut desktop).await;

    let proj = call(&mut desktop, "project.add", json!({"path": repo})).await;
    let project_id = proj["project_id"].as_str().unwrap().to_owned();
    call(
        &mut desktop,
        "connector.account.bind",
        json!({
            "account_id": "gh-1",
            "kind": "github",
            "credential": {"secret": GH_TOKEN},
            "scopes": ["repo"],
            "bindings": [{"project_id": project_id, "purpose": "forge"}]
        }),
    )
    .await;
    call(
        &mut desktop,
        "connector.project_repo.confirm",
        json!({"project_id": project_id, "host": "github.com", "repo": "acme/app"}),
    )
    .await;
    // Deliberately do NOT confirm test command.

    let started = call(
        &mut desktop,
        "workflow.start",
        json!({
            "definition_id": "tamma-ai.issue-to-pr",
            "project_id": project_id,
            "brief": "Decline test command",
            "wait": false
        }),
    )
    .await;
    let wf_id = started["workflow_id"].as_str().unwrap().to_owned();

    let mut tc_task_id = None;
    for _ in 0..40 {
        let inbox = call(&mut desktop, "task.inbox", json!({})).await;
        if let Some(arr) = inbox["tasks"]
            .as_array()
            .or_else(|| inbox["items"].as_array())
        {
            if let Some(tc) = arr.iter().find(|t| t["kind"] == json!("test_command")) {
                tc_task_id = tc["task_id"].as_str().map(str::to_owned);
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let tc_task_id = tc_task_id.expect("test_command card must open before server start");
    assert_eq!(mock.count("/v1/workflows/start"), 0);

    // Even if the cached catalog flips `delivers_changes` to `false` while the card is pending,
    // declining the test command must still reject and never call `POST /v1/workflows/start`.
    {
        use tamma_brain_client::protocol::{Role, WorkflowCatalogEntry, WorkflowCatalogTier};
        mock.set_catalog(vec![WorkflowCatalogEntry {
            id: "issue-to-pr".into(),
            title: "Issue to PR".into(),
            description: Some("Flipped catalog entry".into()),
            workflow_version: Some("2.0.0".into()),
            tier: WorkflowCatalogTier::Lite,
            delivers_changes: false,
            roles: vec![Role::Developer],
            available: true,
            unavailable_reason: None,
        }]);
        let _ = call(&mut desktop, "brain.catalog", json!({"refresh": true})).await;
    }

    // Decline the test command card, then resume the workflow.
    call(
        &mut desktop,
        "task.respond",
        json!({
            "task_id": tc_task_id,
            "expected_revision": 1,
            "command_id": "cmd-decline-tc-cloud",
            "response": "reject"
        }),
    )
    .await;
    let _ = call(
        &mut desktop,
        "workflow.resume",
        json!({"workflow_id": wf_id, "wait": true}),
    )
    .await;

    let mut status = Value::Null;
    for _ in 0..40 {
        status = call(
            &mut desktop,
            "workflow.status",
            json!({"workflow_id": wf_id}),
        )
        .await;
        if status["status"] != json!("waiting") && status["status"] != json!("running") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(
        status["status"],
        json!("rejected"),
        "declining test_command on a delivering cloud workflow must reject: {status}"
    );
    assert_eq!(
        mock.count("/v1/workflows/start"),
        0,
        "POST /v1/workflows/start must NOT be called when test_command is declined"
    );

    daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn missing_or_unreadable_repo_folder_fails_closed_before_server_start() {
    let home = Home::new();
    let mock = MockBrain::start("h.e30.s", "test-only").await.unwrap();
    let fake = Arc::new(FakeProviders::new());
    fake.add_token(GH_TOKEN, "101", "alice");

    let repo = home.dir.path().join("vanished-repo");
    init_repo(&repo, Some("https://github.com/acme/app.git"));

    let mut cfg = home.config();
    cfg.brain.url_override = Some(mock.url());
    cfg.connectors.transport = fake.clone();
    cfg.schedule_tick = None;
    let daemon = tammad::start(cfg).await.unwrap();

    let mut desktop = client(&daemon).await;
    setup_brain_ready(&mut desktop).await;

    let proj = call(&mut desktop, "project.add", json!({"path": repo})).await;
    let project_id = proj["project_id"].as_str().unwrap().to_owned();
    call(
        &mut desktop,
        "connector.account.bind",
        json!({
            "account_id": "gh-1",
            "kind": "github",
            "credential": {"secret": GH_TOKEN},
            "scopes": ["repo"],
            "bindings": [{"project_id": project_id, "purpose": "forge"}]
        }),
    )
    .await;
    confirm_test_command(&mut desktop, &repo, &["true"]).await;

    // Remove the project folder so `git rev-parse --git-dir` fails with a lookup error
    // rather than "not a git repository".
    std::fs::remove_dir_all(&repo).unwrap();

    let err = desktop
        .call(
            "brain.run.start",
            json!({"workflow_id": "bugfix-fast", "issue": {"title": "Vanished repo"}}),
        )
        .await
        .expect_err("missing/unreadable repo folder must fail closed, not return NoTarget");
    assert!(
        !err.to_string().is_empty(),
        "must return an error when git lookup fails"
    );
    assert_eq!(
        mock.count("/v1/workflows/start"),
        0,
        "POST /v1/workflows/start must NOT be called when git repository lookup fails"
    );

    // Recreate the folder with a damaged `.git` entry: git reports "not a git repository",
    // but because `.git` exists this must still fail closed (not return NoTarget).
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    std::fs::write(repo.join(".git").join("HEAD"), "corrupt-head\n").unwrap();
    let err_damaged = desktop
        .call(
            "brain.run.start",
            json!({"workflow_id": "bugfix-fast", "issue": {"title": "Damaged .git"}}),
        )
        .await
        .expect_err("damaged .git must fail closed, not return NoTarget");
    assert!(
        !err_damaged.to_string().is_empty(),
        "must return an error when .git is damaged"
    );
    assert_eq!(
        mock.count("/v1/workflows/start"),
        0,
        "POST /v1/workflows/start must NOT be called when .git is damaged"
    );

    // Removing the damaged `.git` leaves a plain non-git directory -> NoTarget (not blocked
    // as a git lookup error, and not asked for repository confirmation).
    std::fs::remove_dir_all(repo.join(".git")).unwrap();
    let plain = call(
        &mut desktop,
        "brain.run.start",
        json!({"workflow_id": "bugfix-fast", "issue": {"title": "Plain non-git dir"}}),
    )
    .await;
    assert_ne!(
        plain["status"],
        json!("awaiting_repo_confirm"),
        "plain non-git folder should resolve as NoTarget: {plain}"
    );
    assert!(
        mock.count("/v1/workflows/start") >= 1,
        "plain non-git folder should proceed past repository gate"
    );

    daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn damaged_nested_git_fails_closed_while_worktree_and_plain_subfolder_work() {
    let home = Home::new();
    let mock = MockBrain::start("h.e30.s", "test-only").await.unwrap();
    let fake = Arc::new(FakeProviders::new());
    fake.add_token(GH_TOKEN, "101", "alice");

    // Healthy parent repo pointing at `parent/repo`.
    let parent = home.dir.path().join("parent-repo");
    init_repo(&parent, Some("https://github.com/parent/repo.git"));

    // Healthy git worktree (`.git` as a file) outside parent, with its own origin.
    let wt_base = home.dir.path().join("wt-base");
    init_repo(&wt_base, Some("https://github.com/acme/worktree-app.git"));
    let healthy_wt = home.dir.path().join("healthy-wt");
    git(
        &wt_base,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "wt-branch",
            healthy_wt.to_str().unwrap(),
        ],
    );
    assert!(
        healthy_wt.join(".git").is_file(),
        "worktree must have .git as a file"
    );

    // Case A & B: damaged nested `.git` dir and `.git` file must BOTH fail closed (never
    // resolve to `parent/repo`, even if `parent/repo` were confirmed, and 0 server starts).
    for (label, corrupt_as_file) in [("damaged-nested-dir", false), ("damaged-nested-file", true)] {
        let h = Home::new();
        let nested_path = parent.join(label);
        // Healthy nested repo when added via `project.add`, then its `.git` becomes damaged.
        init_repo(&nested_path, Some("https://github.com/nested/app.git"));

        let mut cfg = h.config();
        cfg.brain.url_override = Some(mock.url());
        cfg.connectors.transport = fake.clone();
        cfg.schedule_tick = None;
        let daemon = tammad::start(cfg).await.unwrap();
        let mut desktop = client(&daemon).await;
        setup_brain_ready(&mut desktop).await;

        let proj = call(&mut desktop, "project.add", json!({"path": &nested_path})).await;
        let project_id = proj["project_id"].as_str().unwrap().to_owned();
        call(
            &mut desktop,
            "connector.account.bind",
            json!({
                "account_id": "gh-1",
                "kind": "github",
                "credential": {"secret": GH_TOKEN},
                "scopes": ["repo"],
                "bindings": [{"project_id": project_id, "purpose": "forge"}]
            }),
        )
        .await;
        // Even if the parent repo is confirmed for this project, damaged nested `.git` must fail!
        call(
            &mut desktop,
            "connector.project_repo.confirm",
            json!({"project_id": project_id, "host": "github.com", "repo": "parent/repo"}),
        )
        .await;
        confirm_test_command(&mut desktop, &nested_path, &["true"]).await;

        // Damage the nested `.git` after registration.
        std::fs::remove_dir_all(nested_path.join(".git")).unwrap();
        if corrupt_as_file {
            std::fs::write(nested_path.join(".git"), "gitdir: /nonexistent/path\n").unwrap();
        } else {
            std::fs::create_dir_all(nested_path.join(".git")).unwrap();
            std::fs::write(nested_path.join(".git").join("HEAD"), "corrupt\n").unwrap();
        }

        let err = desktop
            .call(
                "brain.run.start",
                json!({"workflow_id": "bugfix-fast", "issue": {"title": label}}),
            )
            .await
            .unwrap_err();
        assert!(
            !err.to_string().is_empty(),
            "{label}: must fail closed rather than resolving to parent repo"
        );
        assert_eq!(
            mock.count("/v1/workflows/start"),
            0,
            "{label}: POST /v1/workflows/start must NOT be called"
        );
        daemon.shutdown().await;
    }

    // Case C: healthy worktree (`.git` file) resolves cleanly to `acme/worktree-app`.
    {
        let h = Home::new();
        let mut cfg = h.config();
        cfg.brain.url_override = Some(mock.url());
        cfg.connectors.transport = fake.clone();
        cfg.schedule_tick = None;
        let daemon = tammad::start(cfg).await.unwrap();
        let mut desktop = client(&daemon).await;
        setup_brain_ready(&mut desktop).await;

        let proj = call(&mut desktop, "project.add", json!({"path": &healthy_wt})).await;
        let project_id = proj["project_id"].as_str().unwrap().to_owned();
        call(
            &mut desktop,
            "connector.account.bind",
            json!({
                "account_id": "gh-1",
                "kind": "github",
                "credential": {"secret": GH_TOKEN},
                "scopes": ["repo"],
                "bindings": [{"project_id": project_id, "purpose": "forge"}]
            }),
        )
        .await;
        confirm_test_command(&mut desktop, &healthy_wt, &["true"]).await;

        let started = call(
            &mut desktop,
            "brain.run.start",
            json!({"workflow_id": "bugfix-fast", "issue": {"title": "Worktree check"}}),
        )
        .await;
        assert_eq!(started["status"], json!("awaiting_repo_confirm"));
        assert_eq!(started["repo_confirm"]["repo"], json!("acme/worktree-app"));
        daemon.shutdown().await;
    }

    // Case D: plain subfolder of a healthy parent repo (no `.git` of its own) keeps today's
    // behavior and resolves to `parent/repo`.
    {
        let h = Home::new();
        let plain_parent = home.dir.path().join("plain-parent");
        let sub = plain_parent.join("packages").join("app");
        std::fs::create_dir_all(&sub).unwrap();

        let mut cfg = h.config();
        cfg.brain.url_override = Some(mock.url());
        cfg.connectors.transport = fake.clone();
        cfg.schedule_tick = None;
        let daemon = tammad::start(cfg).await.unwrap();
        let mut desktop = client(&daemon).await;
        setup_brain_ready(&mut desktop).await;

        // Registered before the parent became a git repo (or via workspace_roots).
        let proj = call(&mut desktop, "project.add", json!({"path": &sub})).await;
        let project_id = proj["project_id"].as_str().unwrap().to_owned();
        init_repo(&plain_parent, Some("https://github.com/parent/repo.git"));
        call(
            &mut desktop,
            "connector.account.bind",
            json!({
                "account_id": "gh-1",
                "kind": "github",
                "credential": {"secret": GH_TOKEN},
                "scopes": ["repo"],
                "bindings": [{"project_id": project_id, "purpose": "forge"}]
            }),
        )
        .await;
        confirm_test_command(&mut desktop, &sub, &["true"]).await;

        let started = call(
            &mut desktop,
            "brain.run.start",
            json!({"workflow_id": "bugfix-fast", "issue": {"title": "Plain subfolder"}}),
        )
        .await;
        assert_eq!(started["status"], json!("awaiting_repo_confirm"));
        assert_eq!(started["repo_confirm"]["repo"], json!("parent/repo"));
        daemon.shutdown().await;
    }
}
