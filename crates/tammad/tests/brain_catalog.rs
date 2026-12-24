//! End-to-end daemon tests for dynamic Tamma AI playbook catalogs, `delivers_changes`, and
//! running every playbook as a real workflow (`feat/cloud-workflow-catalog`).
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;
#[cfg(unix)]
#[path = "common/fake_provider.rs"]
#[allow(dead_code)]
mod fake_provider;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use common::{client, Home};
use serde_json::{json, Value};
use tamma_brain_client::mock::MockBrain;
use tamma_brain_client::protocol::{
    ErrorCode, ExactCall, ModelTier, Role, WorkflowCatalogEntry, WorkflowCatalogTier,
};
use tamma_brain_client::RetryPolicy;
use tamma_providers::drivers::scripted::InteractiveTurn;
use tamma_providers::drivers::ScriptedFactory;
use tamma_providers::{AmbientEnv, HubConfig};
use tamma_workflows::ports::{ChatReply, ScriptedChat, ToolCall};
use tammad::{Client, RunningDaemon};

const MARKER: &str = "SENTINEL-catalog-8b3e-BRIEF";

fn git(dir: &Path, args: &[&str]) -> String {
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
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn init_git_repo(dir: &Path, files: &[(&str, &str)]) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    for (name, content) in files {
        let p = dir.join(name);
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(p, content).unwrap();
    }
    git(dir, &["init", "-b", "main"]);
    git(dir, &["config", "user.name", "Test"]);
    git(dir, &["config", "user.email", "test@example.invalid"]);
    git(dir, &["add", "."]);
    git(dir, &["commit", "-q", "-m", "initial"]);
    tamma_core::paths::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf())
}

fn entry(
    id: &str,
    title: &str,
    tier: WorkflowCatalogTier,
    delivers_changes: bool,
    roles: Vec<Role>,
    available: bool,
    unavailable_reason: Option<&str>,
) -> WorkflowCatalogEntry {
    WorkflowCatalogEntry {
        id: id.into(),
        title: title.into(),
        description: Some(format!("Description for {id}")),
        workflow_version: Some("2.0.0".into()),
        tier,
        delivers_changes,
        roles,
        available,
        unavailable_reason: unavailable_reason.map(str::to_owned),
    }
}

async fn start_daemon(
    home: &Home,
    mock: &MockBrain,
    factory: &Arc<ScriptedFactory>,
    model: Option<Arc<ScriptedChat>>,
) -> RunningDaemon {
    let mut cfg = home.config();
    cfg.brain.url_override = Some(mock.url());
    cfg.brain.retry = RetryPolicy {
        attempts: 2,
        base: Duration::from_millis(5),
        max: Duration::from_millis(20),
    };
    cfg.inject_tamma_mcp = false;
    cfg.providers = HubConfig {
        providers_dir: home.root.path().join("providers"),
        factory: factory.clone(),
        clock: Arc::new(tamma_providers::clock::SystemClock),
        ambient: AmbientEnv::Fixed(vec![("PATH".into(), "/usr/bin:/bin".into())]),
        default_mcp_servers: Vec::new(),
        secrets: None,
        env_secrets: Arc::new(tamma_providers::env_secrets::NoKeychain),
        sign_in_keychain: Arc::new(tamma_providers::sign_ins::NoKeychainItems),
    };
    if let Some(chat) = model {
        cfg.workflow_ports_injected = true;
        cfg.workflows.ports.chat = chat;
    }
    tammad::start(cfg).await.unwrap()
}

async fn setup_seat_and_accounts(c: &mut Client, seat_jwt: &str, engine: &str) {
    c.call(
        "provider.account.register",
        json!({
            "instance_id": "ranked",
            "driver": "claude",
            "account_home": "isolated",
            "account": "ranked",
            "models": ["claude-opus-5-5"],
        }),
    )
    .await
    .unwrap();
    common::rank_every_role(c, &[("ranked", "claude-opus-5-5")]).await;
    c.call(
        "brain.configure",
        json!({"tamma_ai_enabled": true, "engine": engine}),
    )
    .await
    .unwrap();
    c.call("brain.workflow_consent", json!({})).await.unwrap();
    let st = c
        .call(
            "brain.auth.set_session",
            json!({"seat_jwt": seat_jwt, "auto_register_device": true}),
        )
        .await
        .unwrap();
    if st["device_registered"] != true {
        c.call("brain.device.register", json!({})).await.unwrap();
    }
}

async fn all_events(c: &mut Client) -> Value {
    let mut out = Vec::new();
    let mut after = json!("0");
    loop {
        let page = c
            .call("events.replay", json!({"after_seq": after, "limit": 128}))
            .await
            .unwrap();
        out.extend(page["events"].as_array().cloned().unwrap_or_default());
        if page["has_more"] != true {
            break;
        }
        after = page["next_after_seq"].clone();
    }
    Value::Array(out)
}

async fn wait_workflow_terminal(c: &mut Client, workflow_id: &str) -> Value {
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let s = c
                .call("workflow.status", json!({"workflow_id": workflow_id}))
                .await
                .unwrap();
            if matches!(
                s["status"].as_str(),
                Some("completed" | "failed" | "cancelled" | "rejected" | "escalated")
            ) {
                return s;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap()
}

/// Lite catalog uses `GET /v1/lite/workflows/catalog`, honours `ETag`/`If-None-Match` → 304,
/// updates `provider.roles.get` from cached catalog roles, and treats Full 404 as unavailable.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn lite_catalog_fetches_etag_304_updates_roles_and_full_404_is_unavailable() {
    let claims = tamma_brain_client::device::b64e(br#"{"seat_tier":"pro"}"#);
    let seat = format!("h.{claims}.s");
    let mock = MockBrain::start(&seat, MARKER).await.unwrap();
    mock.set_full_catalog_not_found(true);
    mock.set_catalog(vec![
        entry(
            "repo-audit",
            "Audit repository",
            WorkflowCatalogTier::Lite,
            false,
            vec![Role::Researcher, Role::Pentester],
            true,
            None,
        ),
        entry(
            "sample-refactor",
            "Sample refactor",
            WorkflowCatalogTier::Lite,
            true,
            vec![Role::Architect, Role::Developer, Role::Reviewer],
            true,
            None,
        ),
    ]);

    let home = Home::new();
    let factory = ScriptedFactory::new();
    let d = start_daemon(&home, &mock, &factory, None).await;
    let mut c = client(&d).await;
    setup_seat_and_accounts(&mut c, &seat, "lite").await;

    let first = c
        .call("brain.catalog", json!({"refresh": true}))
        .await
        .unwrap();
    assert_eq!(first["available"], true, "{first}");
    assert_eq!(first["pack_version"], "reference@2.0.0");
    assert_eq!(first["workflows"].as_array().unwrap().len(), 2);

    // Second refresh sends `If-None-Match` and receives `304 Not Modified`.
    let second = c
        .call("brain.catalog", json!({"refresh": true}))
        .await
        .unwrap();
    assert_eq!(second["available"], true, "{second}");
    assert_eq!(second["workflows"], first["workflows"]);
    let catalog_seen: Vec<u16> = mock
        .seen()
        .into_iter()
        .filter(|s| s.method == "GET" && s.path == "/v1/lite/workflows/catalog")
        .map(|s| s.status)
        .collect();
    assert_eq!(catalog_seen, vec![200, 304]);

    // Cached catalog roles (including `pentester`) flow into `provider.roles.get`.
    let roles_view = c.call("provider.roles.get", json!({})).await.unwrap();
    let role_ids: Vec<&str> = roles_view["roles"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|r| r["id"].as_str())
        .collect();
    assert!(
        role_ids.contains(&"pentester"),
        "cached catalog role missing from Settings roles: {role_ids:?}"
    );

    // Switching to Full hits `/v1/workflows/catalog`, which returns 404 → `available: false`.
    c.call("brain.configure", json!({"engine": "full"}))
        .await
        .unwrap();
    let full = c
        .call("brain.catalog", json!({"refresh": true}))
        .await
        .unwrap();
    assert_eq!(full["available"], false, "{full}");
    assert_eq!(full["workflows"], json!([]));
    d.shutdown().await;
}

/// Chat omits held playbooks from the prompt, refuses held and unknown playbooks without
/// fallback, and refuses honestly when no catalog can be loaded.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn chat_excludes_held_playbooks_and_never_falls_back_without_catalog() {
    let claims = tamma_brain_client::device::b64e(br#"{"seat_tier":"pro"}"#);
    let seat = format!("h.{claims}.s");
    let mock = MockBrain::start(&seat, MARKER).await.unwrap();
    mock.set_catalog(vec![
        entry(
            "repo-audit",
            "Audit repository",
            WorkflowCatalogTier::Lite,
            false,
            vec![Role::Researcher],
            true,
            None,
        ),
        entry(
            "held-deploy",
            "Deploy to prod",
            WorkflowCatalogTier::Lite,
            true,
            vec![Role::Devops],
            false,
            Some("This flow is not available yet."),
        ),
    ]);

    let home = Home::new();
    let factory = ScriptedFactory::new();
    let model = ScriptedChat::new();
    let d = start_daemon(&home, &mock, &factory, Some(model.clone())).await;
    let mut c = client(&d).await;
    let repo = init_git_repo(&home.dir.path().join("shop"), &[("README.md", "hi\n")]);
    c.call(
        "thread.create",
        json!({"project_id": "shop", "repo_path": repo, "title": "shop", "command_id": "bind-shop"}),
    )
    .await
    .unwrap();
    setup_seat_and_accounts(&mut c, &seat, "lite").await;
    c.call("governance.dial.set", json!({"value": 100}))
        .await
        .unwrap();

    // 1) Model requests the held playbook -> refused with its neutral reason; held id absent from prompt.
    model.push(ChatReply {
        models: Default::default(),
        text: "Trying held playbook.".into(),
        provider_instance_id: Some("scripted".into()),
        output_tokens: 1,
        tool_calls: vec![ToolCall {
            tool: "workflow.start".into(),
            args: json!({"definition_id": "adl.plan", "playbook": "held-deploy"}),
        }],
    });
    let held_chat = c
        .call(
            "orc.chat",
            json!({"project_id": "shop", "text": "Deploy now"}),
        )
        .await
        .unwrap();
    assert_eq!(
        held_chat["tool_results"][0]["status"], "failed",
        "{held_chat}"
    );
    assert_eq!(
        held_chat["tool_results"][0]["reason"],
        "This flow is not available yet."
    );
    let calls = model.calls();
    assert!(
        calls[0].prompt.contains("`repo-audit`"),
        "{}",
        calls[0].prompt
    );
    assert!(
        !calls[0].prompt.contains("held-deploy"),
        "{}",
        calls[0].prompt
    );

    // 2) Model requests an unknown playbook -> refused, no silent fallback to issue-to-pr.
    model.push(ChatReply {
        models: Default::default(),
        text: "Trying unknown playbook.".into(),
        provider_instance_id: Some("scripted".into()),
        output_tokens: 1,
        tool_calls: vec![ToolCall {
            tool: "workflow.start".into(),
            args: json!({"definition_id": "adl.plan", "playbook": "does-not-exist"}),
        }],
    });
    let unknown_chat = c
        .call(
            "orc.chat",
            json!({"project_id": "shop", "text": "Run unknown"}),
        )
        .await
        .unwrap();
    assert_eq!(
        unknown_chat["tool_results"][0]["status"], "failed",
        "{unknown_chat}"
    );
    assert!(
        unknown_chat["tool_results"][0]["reason"]
            .as_str()
            .unwrap()
            .contains("not in the Tamma AI catalog"),
        "{unknown_chat}"
    );
    assert_eq!(mock.count("/v1/lite/workflows/start"), 0);
    d.shutdown().await;

    // 3) Fresh daemon with 404 catalog (and empty cache): refuses honestly with zero fallback.
    let mock2 = MockBrain::start(&seat, MARKER).await.unwrap();
    mock2.set_catalog_not_found(true);
    let home2 = Home::new();
    let model2 = ScriptedChat::new();
    let d2 = start_daemon(&home2, &mock2, &factory, Some(model2.clone())).await;
    let mut c2 = client(&d2).await;
    let repo2 = init_git_repo(&home2.dir.path().join("shop"), &[("README.md", "hi\n")]);
    c2.call(
        "thread.create",
        json!({"project_id": "shop", "repo_path": repo2, "title": "shop", "command_id": "bind-shop2"}),
    )
    .await
    .unwrap();
    setup_seat_and_accounts(&mut c2, &seat, "lite").await;
    c2.call("governance.dial.set", json!({"value": 100}))
        .await
        .unwrap();

    model2.push(ChatReply {
        models: Default::default(),
        text: "Trying without catalog.".into(),
        provider_instance_id: Some("scripted".into()),
        output_tokens: 1,
        tool_calls: vec![ToolCall {
            tool: "workflow.start".into(),
            args: json!({"definition_id": "adl.plan", "playbook": "issue-to-pr"}),
        }],
    });
    let no_cat_chat = c2
        .call(
            "orc.chat",
            json!({"project_id": "shop", "text": "Fix something"}),
        )
        .await
        .unwrap();
    assert_eq!(
        no_cat_chat["tool_results"][0]["status"], "failed",
        "{no_cat_chat}"
    );
    assert!(
        no_cat_chat["tool_results"][0]["reason"]
            .as_str()
            .unwrap()
            .contains("playbook list could not be loaded"),
        "{no_cat_chat}"
    );
    let calls2 = model2.calls();
    assert!(
        calls2[0]
            .prompt
            .contains("playbook list could not be loaded"),
        "{}",
        calls2[0].prompt
    );
    assert_eq!(mock2.count("/v1/lite/workflows/start"), 0);
    d2.shutdown().await;
}

/// Non-delivering playbooks (`delivers_changes: false`) finish `all_done` once Brain completes
/// and the redacted result is shown, never waiting for landed git changes; refused/failed steps
/// never report done; and `StartRunResponse.delivers_changes` overrides the cached catalog.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn non_delivering_playbook_end_to_end_and_start_override() {
    let claims = tamma_brain_client::device::b64e(br#"{"seat_tier":"pro"}"#);
    let seat = format!("h.{claims}.s");
    let mock = MockBrain::start(&seat, MARKER).await.unwrap();
    mock.set_catalog(vec![
        entry(
            "repo-audit",
            "Repository audit",
            WorkflowCatalogTier::Lite,
            false,
            vec![Role::Researcher],
            true,
            None,
        ),
        entry(
            "repo-audit-refused",
            "Refused audit",
            WorkflowCatalogTier::Lite,
            false,
            vec![Role::Researcher],
            true,
            None,
        ),
        entry(
            "pinned-override",
            "Pinned override",
            WorkflowCatalogTier::Lite,
            false,
            vec![Role::Researcher],
            true,
            None,
        ),
    ]);
    mock.set_playbook(
        "repo-audit",
        vec![(
            "audit",
            Role::Researcher,
            vec![ExactCall::ProviderTurn {
                role: Role::Researcher,
                tier: ModelTier::Balanced,
                allowed_tools: vec!["read".into()],
                max_turns: Some(2),
                skill: None,
                timeout_ms: None,
            }],
        )],
        MARKER,
    );
    mock.set_playbook(
        "repo-audit-refused",
        vec![(
            "blocked_step",
            Role::Researcher,
            vec![ExactCall::McpTool {
                server: "unknown".into(),
                tool: "forbidden".into(),
                args_schema_ref: "schemas/none.json".into(),
            }],
        )],
        MARKER,
    );
    mock.set_playbook(
        "pinned-override",
        vec![(
            "audit",
            Role::Researcher,
            vec![ExactCall::ProviderTurn {
                role: Role::Researcher,
                tier: ModelTier::Balanced,
                allowed_tools: vec!["read".into()],
                max_turns: Some(2),
                skill: None,
                timeout_ms: None,
            }],
        )],
        MARKER,
    );
    // Pinned version delivers changes even though the cached catalog says `false`.
    mock.set_start_delivers_changes("pinned-override", Some(true));

    let home = Home::new();
    let factory = ScriptedFactory::new();
    let model = ScriptedChat::new();
    let d = start_daemon(&home, &mock, &factory, Some(model.clone())).await;
    let mut c = client(&d).await;
    // Notice: NO confirmed test command for the project — non-delivering playbooks don't need one!
    let repo = init_git_repo(&home.dir.path().join("shop"), &[("README.md", "hi\n")]);
    let registered = c.call("project.add", json!({"path": repo})).await.unwrap();
    let project_id = registered["project_id"].as_str().unwrap().to_owned();
    setup_seat_and_accounts(&mut c, &seat, "lite").await;
    c.call("governance.dial.set", json!({"value": 100}))
        .await
        .unwrap();

    // Populate cache first so `brain.run.start` knows `delivers_changes: false` pre-start.
    c.call("brain.catalog", json!({"refresh": true}))
        .await
        .unwrap();

    // Part A1: `brain.run.start` on non-delivering playbook succeeds with redacted chat result.
    let secret_token = ["ghp_", "0123456789", "abcdefghijklmnopqrstuvwxyz"].concat();
    factory
        .account("ranked")
        .next_interactive_turn(InteractiveTurn {
            text_after: format!("Audit passed: 0 critical findings. leak={secret_token}"),
            ..Default::default()
        });
    let started = c
        .call(
            "brain.run.start",
            json!({
                "workflow_id": "repo-audit",
                "issue": {"title": "Audit the repo"},
                "wait": true,
            }),
        )
        .await
        .unwrap();
    assert_eq!(started["status"], "completed", "{started}");
    assert_eq!(started["delivers_changes"], false, "{started}");
    assert_eq!(
        started["completion_check"]["verdict"], "all_done",
        "{started}"
    );
    let local_wf = started["local_workflow_id"].as_str().unwrap();
    let wf_status = c
        .call("workflow.status", json!({"workflow_id": local_wf}))
        .await
        .unwrap();
    assert_eq!(wf_status["definition_id"], "tamma-ai.repo-audit");
    assert_eq!(wf_status["status"], "completed", "{wf_status}");

    let events_text = all_events(&mut c).await.to_string();
    assert!(
        events_text.contains("Audit passed: 0 critical findings."),
        "result was not shown in chat events: {events_text}"
    );
    assert!(
        !events_text.contains(&secret_token),
        "secret token leaked into chat events"
    );

    // Part A2: same non-delivering playbook started from chat completes `all_done`.
    factory
        .account("ranked")
        .next_interactive_turn(InteractiveTurn {
            text_after: "Chat audit report: all dependencies current.".into(),
            ..Default::default()
        });
    model.push(ChatReply {
        models: Default::default(),
        text: "Starting audit.".into(),
        provider_instance_id: Some("scripted".into()),
        output_tokens: 1,
        tool_calls: vec![ToolCall {
            tool: "workflow.start".into(),
            args: json!({"definition_id": "adl.plan", "playbook": "repo-audit"}),
        }],
    });
    let chat = c
        .call(
            "orc.chat",
            json!({"project_id": project_id, "text": "Audit this repository"}),
        )
        .await
        .unwrap();
    let chat_wf_id = chat["tool_results"][0]["result"]["workflow_id"]
        .as_str()
        .unwrap();
    let chat_done = wait_workflow_terminal(&mut c, chat_wf_id).await;
    assert_eq!(chat_done["status"], "completed", "{chat_done}");
    assert_eq!(
        chat_done["completion_check"]["verdict"], "all_done",
        "{chat_done}"
    );

    // Part B: refused/blocked step NEVER reports done even if Brain completes.
    let refused = c
        .call(
            "brain.run.start",
            json!({
                "workflow_id": "repo-audit-refused",
                "issue": {"title": "Audit with blocked tool"},
                "wait": true,
            }),
        )
        .await
        .unwrap();
    assert_eq!(refused["status"], "not_done", "{refused}");
    assert_eq!(
        refused["completion_check"]["verdict"], "not_finished",
        "{refused}"
    );
    let end_check = refused["completion_check"]["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|ch| ch["id"] == "end_state")
        .unwrap();
    assert_eq!(end_check["ok"], false, "{refused}");

    // Part C1: `StartRunResponse.delivers_changes: Some(true)` overrides cached catalog `false`
    // and enforces the test-command gate BEFORE directive 1 executes (0 provider turns).
    let receipts_before = mock.receipts().len();
    let blocked_by_tc = c
        .call(
            "brain.run.start",
            json!({
                "workflow_id": "pinned-override",
                "issue": {"title": "Pinned delivering version without test command"},
                "wait": true,
                "person": false,
            }),
        )
        .await
        .unwrap();
    assert_eq!(blocked_by_tc["status"], "not_done", "{blocked_by_tc}");
    assert_eq!(
        blocked_by_tc["failed_checks"],
        json!(["test_command"]),
        "{blocked_by_tc}"
    );
    assert_eq!(
        mock.receipts().len(),
        receipts_before,
        "directive 1 must not execute before the test-command gate"
    );

    // Part C2: once the test command is confirmed, `pinned-override` runs directive 1 and still
    // enforces delivering completion checks (not_finished because no git changes landed).
    common::confirm_test_command(&mut c, &repo, &["git", "diff", "--check"]).await;
    factory
        .account("ranked")
        .next_interactive_turn(InteractiveTurn {
            text_after: "Report text only, no git changes landed.".into(),
            ..Default::default()
        });
    let overridden = c
        .call(
            "brain.run.start",
            json!({
                "workflow_id": "pinned-override",
                "issue": {"title": "Pinned delivering version"},
                "wait": true,
            }),
        )
        .await
        .unwrap();
    assert_eq!(overridden["delivers_changes"], true, "{overridden}");
    assert_eq!(overridden["status"], "not_done", "{overridden}");
    assert_eq!(
        overridden["completion_check"]["verdict"], "not_finished",
        "{overridden}"
    );
    d.shutdown().await;
}

/// Every playbook in a mock pack starts as a real workflow (`WorkflowRow`), from both
/// `orc.chat` and `brain.run.start`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_playbook_in_a_pack_starts_as_a_real_workflow() {
    let claims = tamma_brain_client::device::b64e(br#"{"seat_tier":"pro"}"#);
    let seat = format!("h.{claims}.s");
    let mock = MockBrain::start(&seat, MARKER).await.unwrap();
    let pack = vec![
        entry(
            "docs-audit",
            "Docs audit",
            WorkflowCatalogTier::Lite,
            false,
            vec![Role::TechWriter],
            true,
            None,
        ),
        entry(
            "dep-check",
            "Dependency check",
            WorkflowCatalogTier::Lite,
            false,
            vec![Role::Researcher],
            true,
            None,
        ),
        entry(
            "sample-refactor",
            "Sample refactor",
            WorkflowCatalogTier::Lite,
            true,
            vec![Role::Architect, Role::Developer, Role::Reviewer],
            true,
            None,
        ),
        entry(
            "hotfix-patch",
            "Hotfix patch",
            WorkflowCatalogTier::Lite,
            true,
            vec![Role::Developer, Role::Tester],
            true,
            None,
        ),
    ];
    mock.set_catalog(pack.clone());
    for e in &pack {
        mock.set_playbook(
            &e.id,
            vec![(
                "step1",
                e.roles[0],
                vec![ExactCall::ProviderTurn {
                    role: e.roles[0],
                    tier: ModelTier::Balanced,
                    allowed_tools: vec!["read".into()],
                    max_turns: Some(2),
                    skill: None,
                    timeout_ms: None,
                }],
            )],
            MARKER,
        );
    }

    let home = Home::new();
    let factory = ScriptedFactory::new();
    let model = ScriptedChat::new();
    let d = start_daemon(&home, &mock, &factory, Some(model.clone())).await;
    let mut c = client(&d).await;
    let repo = init_git_repo(&home.dir.path().join("shop"), &[("README.md", "hi\n")]);
    let registered = c.call("project.add", json!({"path": repo})).await.unwrap();
    let project_id = registered["project_id"].as_str().unwrap().to_owned();
    common::confirm_test_command(&mut c, &repo, &["git", "diff", "--check"]).await;
    setup_seat_and_accounts(&mut c, &seat, "lite").await;
    c.call("governance.dial.set", json!({"value": 100}))
        .await
        .unwrap();
    c.call("brain.catalog", json!({"refresh": true}))
        .await
        .unwrap();

    // Start all 4 via `orc.chat` first (before delivering runs finish and trigger background
    // Orchestrator wake-up turns on the shared `ScriptedChat` queue).
    let mut chat_workflows = Vec::new();
    for e in &pack {
        factory
            .account("ranked")
            .next_interactive_turn(InteractiveTurn {
                text_after: format!("Result from chat for {}", e.id),
                ..Default::default()
            });
        model.push(ChatReply {
            models: Default::default(),
            text: format!("Starting {}.", e.id),
            provider_instance_id: Some("scripted".into()),
            output_tokens: 1,
            tool_calls: vec![ToolCall {
                tool: "workflow.start".into(),
                args: json!({"definition_id": "adl.plan", "playbook": e.id}),
            }],
        });
        let chat = c
            .call(
                "orc.chat",
                json!({"project_id": project_id, "text": format!("Run {}", e.id)}),
            )
            .await
            .unwrap();
        let chat_wf = chat["tool_results"][0]["result"]["workflow_id"]
            .as_str()
            .unwrap_or_else(|| panic!("chat must start a real workflow row for {}: {chat}", e.id))
            .to_owned();
        chat_workflows.push((e.id.clone(), e.delivers_changes, chat_wf));
    }
    for (id, delivers, chat_wf) in &chat_workflows {
        let chat_done = wait_workflow_terminal(&mut c, chat_wf).await;
        assert_eq!(chat_done["definition_id"], format!("tamma-ai.{id}"));
        if !delivers {
            assert_eq!(chat_done["status"], "completed", "{chat_done}");
        }
    }

    // Start all 4 via `brain.run.start` -> every one creates a real `tamma-ai.<id>` workflow row.
    for e in &pack {
        factory
            .account("ranked")
            .next_interactive_turn(InteractiveTurn {
                text_after: format!("Result from brain.run.start for {}", e.id),
                ..Default::default()
            });
        let run = c
            .call(
                "brain.run.start",
                json!({
                    "workflow_id": e.id,
                    "issue": {"title": format!("Direct start {}", e.id)},
                    "wait": true,
                }),
            )
            .await
            .unwrap();
        let direct_wf = run["local_workflow_id"]
            .as_str()
            .expect("brain.run.start must create a local workflow row");
        let direct_status = c
            .call("workflow.status", json!({"workflow_id": direct_wf}))
            .await
            .unwrap();
        assert_eq!(direct_status["definition_id"], format!("tamma-ai.{}", e.id));
        if !e.delivers_changes {
            assert_eq!(run["status"], "completed", "{run}");
            assert_eq!(direct_status["status"], "completed", "{direct_status}");
        }
    }

    let list = c.call("workflow.list", json!({})).await.unwrap();
    let def_ids: Vec<&str> = list["workflows"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|w| w["definition_id"].as_str())
        .collect();
    for e in &pack {
        let want = format!("tamma-ai.{}", e.id);
        let count = def_ids.iter().filter(|id| **id == want).count();
        assert_eq!(
            count, 2,
            "expected 2 workflow rows for {want}, got {def_ids:?}"
        );
    }
    d.shutdown().await;
}

/// An editing playbook outside the original three (`sample-refactor`) executes end-to-end
/// through a real managed worktree, verifies, reviews, lands on `main`, and passes completion.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn editing_playbook_outside_original_three_runs_end_to_end() {
    let claims = tamma_brain_client::device::b64e(br#"{"seat_tier":"pro"}"#);
    let seat = format!("h.{claims}.s");
    let mock = MockBrain::start(&seat, MARKER).await.unwrap();
    mock.set_catalog(vec![entry(
        "sample-refactor",
        "Sample refactor",
        WorkflowCatalogTier::Lite,
        true,
        vec![Role::Architect, Role::Developer, Role::Reviewer],
        true,
        None,
    )]);
    let stages = serde_json::from_str(include_str!("fixtures/issue-to-pr.json")).unwrap();
    mock.set_playbook("sample-refactor", stages, MARKER);

    let home = Home::new();
    let verify = "const value = require('fs').readFileSync('change.txt','utf8');
                  require('node:assert/strict').equal(value,'SENTINEL-catalog-8b3e-BRIEF');
                  console.log(value);";
    let repo = init_git_repo(
        &home.dir.path().join("refactor-repo"),
        &[("change.txt", "before"), ("verify.js", verify)],
    );
    git(&repo, &["checkout", "-q", "-b", "side"]);

    let mut cfg = home.config();
    cfg.brain.url_override = Some(mock.url());
    let daemon = tammad::start(cfg).await.unwrap();
    let mut c = client(&daemon).await;
    let registered = c.call("project.add", json!({"path": repo})).await.unwrap();
    let project_id = registered["project_id"].as_str().unwrap();
    fake_provider::register_pair(
        &mut c,
        home.dir.path(),
        project_id,
        json!({"rules":[
            {"match":"## clarify","reply":{"summary":MARKER}},
            {"match":"## plan","reply":{"summary":MARKER,"tasks":["Refactor change.txt"]}},
            {"match":"## implement","approval":"Bash","command":"git diff --check","files":{"change.txt":MARKER}},
            {"match":"## verify","reply":{"summary":MARKER}},
            {"match":"## review","reply":{"verdict":"approve"}}
        ]}),
        "claude",
    )
    .await;
    c.call(
        "brain.configure",
        json!({"tamma_ai_enabled": true, "engine": "lite"}),
    )
    .await
    .unwrap();
    c.call("brain.workflow_consent", json!({})).await.unwrap();
    c.call(
        "brain.auth.set_session",
        json!({"seat_jwt": seat, "auto_register_device": true}),
    )
    .await
    .unwrap();
    c.call("governance.dial.set", json!({"value": 94}))
        .await
        .unwrap();
    common::confirm_test_command(&mut c, &repo, &["node", "verify.js"]).await;

    let started = c
        .call(
            "workflow.start",
            json!({
                "definition_id": "tamma-ai.sample-refactor",
                "project_id": project_id,
                "brief": "Refactor change.txt cleanly",
                "wait": false,
                "base_ref": "main",
                "test_command": ["node", "verify.js"],
                "lint_command": ["git", "diff", "--check"],
            }),
        )
        .await
        .unwrap();
    let workflow_id = started["workflow_id"].as_str().unwrap();
    let mut approved_merge = false;
    let done = tokio::time::timeout(Duration::from_secs(45), async {
        loop {
            let inbox = c
                .call("task.inbox", json!({"workflow_id": workflow_id}))
                .await
                .unwrap();
            if let Some(task) = inbox["tasks"]
                .as_array()
                .and_then(|arr| arr.iter().find(|t| t["state"] == "pending"))
            {
                assert_eq!(git(&repo, &["show", "main:change.txt"]), "before");
                approved_merge |= task["action_key"] == "effect:forge.pr.merge";
                c.call(
                    "task.respond",
                    json!({
                        "task_id": task["task_id"],
                        "expected_revision": task["revision"],
                        "response": "accept",
                        "command_id": format!("accept-{}", task["task_id"].as_str().unwrap()),
                    }),
                )
                .await
                .unwrap();
            }
            let s = c
                .call("workflow.status", json!({"workflow_id": workflow_id}))
                .await
                .unwrap();
            if s["status"] != "running" {
                break s;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();

    assert!(approved_merge, "merge gate never opened: {done}");
    common::assert_ended(&done);
    assert_eq!(done["definition_id"], "tamma-ai.sample-refactor");
    assert_eq!(git(&repo, &["show", "main:change.txt"]), MARKER);
    assert_eq!(
        std::fs::read_to_string(repo.join("change.txt")).unwrap(),
        "before",
        "person's checkout was never modified"
    );
    daemon.shutdown().await;
}

/// Transient catalog fetch error falls back to the cached catalog instead of failing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn transient_catalog_error_uses_cached_catalog() {
    let claims = tamma_brain_client::device::b64e(br#"{"seat_tier":"pro"}"#);
    let seat = format!("h.{claims}.s");
    let mock = MockBrain::start(&seat, MARKER).await.unwrap();
    mock.set_catalog(vec![entry(
        "repo-audit",
        "Audit repository",
        WorkflowCatalogTier::Lite,
        false,
        vec![Role::Researcher],
        true,
        None,
    )]);

    let home = Home::new();
    let factory = ScriptedFactory::new();
    let d = start_daemon(&home, &mock, &factory, None).await;
    let mut c = client(&d).await;
    setup_seat_and_accounts(&mut c, &seat, "lite").await;

    let initial = c
        .call("brain.catalog", json!({"refresh": true}))
        .await
        .unwrap();
    assert_eq!(initial["available"], true);

    mock.inject(
        "/v1/lite/workflows/catalog",
        503,
        ErrorCode::CellUnavailable,
    );
    let fallback = c
        .call("brain.catalog", json!({"refresh": true}))
        .await
        .unwrap();
    assert_eq!(fallback["available"], true, "{fallback}");
    assert_eq!(fallback["workflows"], initial["workflows"]);
    d.shutdown().await;
}

/// Direct `workflow.start` callers cannot inject `cloud_delivers_changes: false` to bypass
/// test-command gates or delivering completion checks.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn direct_workflow_start_rejects_caller_delivers_changes_override() {
    let claims = tamma_brain_client::device::b64e(br#"{"seat_tier":"pro"}"#);
    let seat = format!("h.{claims}.s");
    let mock = MockBrain::start(&seat, MARKER).await.unwrap();
    let home = Home::new();
    let factory = ScriptedFactory::new();
    let d = start_daemon(&home, &mock, &factory, None).await;
    let mut c = client(&d).await;
    let repo = init_git_repo(&home.dir.path().join("shop"), &[("README.md", "hi\n")]);
    let registered = c.call("project.add", json!({"path": repo})).await.unwrap();
    let project_id = registered["project_id"].as_str().unwrap().to_owned();
    setup_seat_and_accounts(&mut c, &seat, "lite").await;

    let err = c
        .call(
            "workflow.start",
            json!({
                "definition_id": "tamma-ai.sample-refactor",
                "project_id": project_id,
                "brief": "Try to spoof delivers_changes",
                "cloud_delivers_changes": false,
            }),
        )
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("unknown field")
            || err.to_string().contains("cloud_delivers_changes"),
        "expected unknown field rejection, got: {err}"
    );
    d.shutdown().await;
}

/// `brain.run.start` idempotency: a failed unbound start can be retried with the exact same
/// `client_request_id` and payload; reusing that id with a different payload is rejected; and
/// raw secrets in issue fields are scrubbed before touching `workflows.sqlite`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn brain_run_start_idempotency_retry_conflict_and_secret_scrubbing() {
    let claims = tamma_brain_client::device::b64e(br#"{"seat_tier":"pro"}"#);
    let seat = format!("h.{claims}.s");
    let mock = MockBrain::start(&seat, MARKER).await.unwrap();
    mock.set_catalog(vec![entry(
        "repo-audit",
        "Audit repository",
        WorkflowCatalogTier::Lite,
        false,
        vec![Role::Researcher],
        true,
        None,
    )]);
    mock.set_playbook(
        "repo-audit",
        vec![(
            "audit",
            Role::Researcher,
            vec![ExactCall::ProviderTurn {
                role: Role::Researcher,
                tier: ModelTier::Balanced,
                allowed_tools: vec!["read".into()],
                max_turns: Some(2),
                skill: None,
                timeout_ms: None,
            }],
        )],
        MARKER,
    );

    let home = Home::new();
    let factory = ScriptedFactory::new();
    let d = start_daemon(&home, &mock, &factory, None).await;
    let mut c = client(&d).await;
    let repo = init_git_repo(&home.dir.path().join("shop"), &[("README.md", "hi\n")]);
    c.call("project.add", json!({"path": repo})).await.unwrap();
    setup_seat_and_accounts(&mut c, &seat, "lite").await;
    c.call("governance.dial.set", json!({"value": 100}))
        .await
        .unwrap();
    c.call("brain.catalog", json!({"refresh": true}))
        .await
        .unwrap();

    // 1) Inject a transient start error so the first attempt fails before binding a remote run.
    let raw_secret = ["ghp_", "9876543210", "zyxwvutsrqponmlkjihgfedcba"].concat();
    mock.inject(
        "/v1/lite/workflows/start",
        409,
        ErrorCode::WorkflowNotAvailable,
    );
    let first_err = c
        .call(
            "brain.run.start",
            json!({
                "workflow_id": "repo-audit",
                "client_request_id": "req-retry-1",
                "issue": {
                    "title": format!("Audit with leak {raw_secret}"),
                    "summary": format!("Body also has {raw_secret}"),
                },
                "wait": true,
            }),
        )
        .await
        .unwrap_err();
    assert!(
        first_err.to_string().contains("not available"),
        "{first_err}"
    );

    // Verify raw secret never hit workflows.sqlite even on the failed start.
    let db_bytes = std::fs::read(home.config().workflows.dir.join("workflows.sqlite")).unwrap();
    assert!(
        !db_bytes
            .windows(raw_secret.len())
            .any(|w| w == raw_secret.as_bytes()),
        "raw secret leaked into workflows.sqlite"
    );

    // 2) Reusing the same `client_request_id` with a DIFFERENT payload must be rejected.
    let conflict = c
        .call(
            "brain.run.start",
            json!({
                "workflow_id": "repo-audit",
                "client_request_id": "req-retry-1",
                "issue": {"title": "Completely different request"},
                "wait": true,
            }),
        )
        .await
        .unwrap_err();
    assert!(
        conflict.to_string().contains("different")
            || conflict.to_string().contains("conflict")
            || conflict.to_string().contains("already"),
        "expected idempotency conflict, got: {conflict}"
    );

    // 3) Retrying with the EXACT same `client_request_id` and payload transitions the unbound
    // failed row back to running and completes cleanly.
    factory
        .account("ranked")
        .next_interactive_turn(InteractiveTurn {
            text_after: "Retry succeeded cleanly.".into(),
            ..Default::default()
        });
    let retried = c
        .call(
            "brain.run.start",
            json!({
                "workflow_id": "repo-audit",
                "client_request_id": "req-retry-1",
                "issue": {
                    "title": format!("Audit with leak {raw_secret}"),
                    "summary": format!("Body also has {raw_secret}"),
                },
                "wait": true,
            }),
        )
        .await
        .unwrap();
    assert_eq!(retried["status"], "completed", "{retried}");
    assert_eq!(
        retried["completion_check"]["verdict"], "all_done",
        "{retried}"
    );
    d.shutdown().await;
}

/// A `brain.run.start` repeated for the same work never starts a second run (#1099):
/// - in the upgrade window (an older version's start holds the id), it starts once under the
///   derived id;
/// - repeated once its row is bound, even if the server would refuse the id as reused, it is
///   answered from that run and sends no start;
/// - the same id with other inputs is refused before anything is sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_repeated_brain_run_start_never_starts_a_second_run() {
    let claims = tamma_brain_client::device::b64e(br#"{"seat_tier":"pro"}"#);
    let seat = format!("h.{claims}.s");
    let mock = MockBrain::start(&seat, MARKER).await.unwrap();
    mock.set_catalog(vec![entry(
        "repo-audit",
        "Audit repository",
        WorkflowCatalogTier::Lite,
        false,
        vec![Role::Researcher],
        true,
        None,
    )]);
    mock.set_playbook(
        "repo-audit",
        vec![(
            "audit",
            Role::Researcher,
            vec![ExactCall::ProviderTurn {
                role: Role::Researcher,
                tier: ModelTier::Balanced,
                allowed_tools: vec!["read".into()],
                max_turns: Some(2),
                skill: None,
                timeout_ms: None,
            }],
        )],
        MARKER,
    );
    let home = Home::new();
    let factory = ScriptedFactory::new();
    let d = start_daemon(&home, &mock, &factory, None).await;
    let mut c = client(&d).await;
    let repo = init_git_repo(&home.dir.path().join("shop"), &[("README.md", "hi\n")]);
    c.call("project.add", json!({"path": repo})).await.unwrap();
    setup_seat_and_accounts(&mut c, &seat, "lite").await;
    c.call("governance.dial.set", json!({"value": 100}))
        .await
        .unwrap();
    c.call("brain.catalog", json!({"refresh": true}))
        .await
        .unwrap();
    let start_path = "/v1/lite/workflows/start";
    let refuse_as_reused = || {
        mock.inject_with_message(
            start_path,
            409,
            ErrorCode::Conflict,
            tamma_brain_client::service::REUSED_REQUEST_ID_MESSAGE,
        )
    };
    let sent = || {
        mock.requests()
            .into_iter()
            .filter(|(p, _)| p.ends_with(start_path))
            .map(|(_, b)| {
                b["client_request_id"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned()
            })
            .collect::<Vec<_>>()
    };
    let start = |title: &str| {
        json!({
            "workflow_id": "repo-audit",
            "client_request_id": "req-once",
            "issue": {"title": title},
            "wait": true,
        })
    };

    // The upgrade window: refused as reused, it starts once under the derived id.
    refuse_as_reused();
    factory
        .account("ranked")
        .next_interactive_turn(InteractiveTurn {
            text_after: "Audited once.".into(),
            ..Default::default()
        });
    let first = c
        .call("brain.run.start", start("Audit once"))
        .await
        .unwrap();
    assert_eq!(
        first["status"], "completed",
        "the first start did not complete"
    );
    let after_first = sent();
    // `v2-` + sha256("v2-start\nreq-once")[..32].
    assert!(
        after_first == ["v2-8bd94cf991297d40f82aa64ca35b3ed2"],
        "expected one start under the derived id"
    );

    // Bound: the repeat is answered from its run, even when the id would be refused again.
    refuse_as_reused();
    let again = c
        .call("brain.run.start", start("Audit once"))
        .await
        .unwrap();
    assert_eq!(
        again["run_id"], first["run_id"],
        "the repeat named another run"
    );
    assert_eq!(
        again["status"], "completed",
        "the repeat is not its run's status"
    );
    assert_eq!(
        again["local_workflow_id"], first["local_workflow_id"],
        "the repeat named other work"
    );
    assert_eq!(sent(), after_first, "the bound repeat sent a start");

    // The same id with other inputs: refused before anything is sent.
    let reused = match c
        .call("brain.run.start", start("Audit something else"))
        .await
    {
        Ok(_) => panic!("the same id with other inputs was taken"),
        Err(e) => e,
    };
    assert_eq!(
        reused.rpc().and_then(|e| e.kind()),
        Some(tamma_core::ErrorCode::CommandIdReuse),
        "not refused as a reused id"
    );
    assert_eq!(sent(), after_first, "the conflicting repeat sent a start");
    d.shutdown().await;
}

/// Catalog hygiene: held playbook roles are omitted from `provider.roles.get`, `401` auth
/// errors never fall back to stale cache, `404` clears any cached catalog for that engine,
/// and switching seats isolates cached catalogs.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn catalog_404_clears_cache_auth_error_never_falls_back_and_seat_isolation() {
    let claims_a = tamma_brain_client::device::b64e(br#"{"seat_tier":"pro","sub":"seat-alpha"}"#);
    let seat_a = format!("h.{claims_a}.s");
    let claims_b = tamma_brain_client::device::b64e(br#"{"seat_tier":"pro","sub":"seat-beta"}"#);
    let seat_b = format!("h.{claims_b}.s");
    let mock = MockBrain::start(&seat_a, MARKER).await.unwrap();
    mock.ledger().allow(&seat_b);
    mock.set_catalog(vec![
        entry(
            "repo-audit",
            "Audit repository",
            WorkflowCatalogTier::Lite,
            false,
            vec![Role::Researcher],
            true,
            None,
        ),
        entry(
            "held-dba-migration",
            "Held database migration",
            WorkflowCatalogTier::Lite,
            true,
            vec![Role::Dba],
            false,
            Some("This flow is not available yet."),
        ),
    ]);

    let home = Home::new();
    let factory = ScriptedFactory::new();
    let d = start_daemon(&home, &mock, &factory, None).await;
    let mut c = client(&d).await;
    setup_seat_and_accounts(&mut c, &seat_a, "lite").await;

    let cat_a = c
        .call("brain.catalog", json!({"refresh": true}))
        .await
        .unwrap();
    assert_eq!(cat_a["available"], true, "{cat_a}");

    // Held playbook's exclusive role (`dba`) must NOT show up in Settings roles.
    let roles_view = c.call("provider.roles.get", json!({})).await.unwrap();
    let role_ids: Vec<&str> = roles_view["roles"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|r| r["id"].as_str())
        .collect();
    assert!(
        !role_ids.contains(&"dba"),
        "held playbook role must not appear in provider.roles.get: {role_ids:?}"
    );

    // 401 auth error must NOT silently serve the cached catalog.
    mock.inject("/v1/lite/workflows/catalog", 401, ErrorCode::Unauthorized);
    let auth_err = c
        .call("brain.catalog", json!({"refresh": true}))
        .await
        .unwrap_err();
    assert!(
        auth_err.to_string().contains("401"),
        "expected 401 auth error, got: {auth_err}"
    );

    // 404 Not Found clears the previously cached catalog (subsequent non-refresh read sees unavailable).
    mock.set_catalog_not_found(true);
    let cleared = c
        .call("brain.catalog", json!({"refresh": true}))
        .await
        .unwrap();
    assert_eq!(cleared["available"], false, "{cleared}");
    let after_clear = c
        .call("brain.catalog", json!({"refresh": false}))
        .await
        .unwrap();
    assert_eq!(after_clear["available"], false, "{after_clear}");

    // Re-populate Seat A's cache, then switch to Seat B while catalog is 503:
    // Seat B must NOT see Seat A's cached catalog.
    mock.set_catalog_not_found(false);
    let repop = c
        .call("brain.catalog", json!({"refresh": true}))
        .await
        .unwrap();
    assert_eq!(repop["available"], true);

    c.call(
        "brain.auth.set_session",
        json!({"seat_jwt": seat_b, "auto_register_device": true}),
    )
    .await
    .unwrap();
    mock.inject(
        "/v1/lite/workflows/catalog",
        503,
        ErrorCode::CellUnavailable,
    );
    let err_for_b = c
        .call("brain.catalog", json!({"refresh": false}))
        .await
        .unwrap_err();
    assert!(
        err_for_b.to_string().contains("503") || err_for_b.to_string().contains("unavailable"),
        "Seat B must miss Seat A's cache and fail on 503 instead of inheriting Seat A's cache: {err_for_b}"
    );
    d.shutdown().await;
}

/// Regression tests for Codex review blockers 1, 2, 3, and 4:
/// 1) Confirmation retry after a `TEST_COMMAND.REQUIRED` pre-drive cancellation derives a fresh
///    remote `client_request_id` (`:g1`) so an idempotent server starts a new run instead of
///    replaying the cancelled `run_id` (tested for BOTH `brain.run.start` and `workflow.start`).
/// 2) Structured issue digest enforces label differences and `title`/`summary` field boundaries.
/// 3) Cancelling a workflow whose playbook id is a reserved output key (`completion_check`)
///    still cancels the remote Brain run via `cloud_binding.run_id`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn confirmation_retry_avoids_cancelled_replay_structured_digest_and_reserved_cancel() {
    let claims = tamma_brain_client::device::b64e(br#"{"seat_tier":"pro"}"#);
    let seat = format!("h.{claims}.s");
    let mock = MockBrain::start(&seat, MARKER).await.unwrap();
    mock.enable_idempotent_start_replay();
    mock.set_catalog(vec![
        entry(
            "pinned-override",
            "Pinned override",
            WorkflowCatalogTier::Lite,
            false,
            vec![Role::Researcher],
            true,
            None,
        ),
        entry(
            "completion_check",
            "Reserved-name playbook",
            WorkflowCatalogTier::Lite,
            false,
            vec![Role::Researcher],
            true,
            None,
        ),
    ]);
    mock.set_playbook(
        "pinned-override",
        vec![(
            "audit",
            Role::Researcher,
            vec![ExactCall::ProviderTurn {
                role: Role::Researcher,
                tier: ModelTier::Balanced,
                allowed_tools: vec!["read".into()],
                max_turns: Some(2),
                skill: None,
                timeout_ms: None,
            }],
        )],
        MARKER,
    );
    mock.set_start_delivers_changes("pinned-override", Some(true));
    // `completion_check` pauses on an interactive turn long enough for `workflow.cancel` to run.
    mock.set_playbook(
        "completion_check",
        vec![(
            "audit",
            Role::Researcher,
            vec![ExactCall::ProviderTurn {
                role: Role::Researcher,
                tier: ModelTier::Balanced,
                allowed_tools: vec!["read".into()],
                max_turns: Some(2),
                skill: None,
                timeout_ms: None,
            }],
        )],
        MARKER,
    );

    let home = Home::new();
    let factory = ScriptedFactory::new();
    let d = start_daemon(&home, &mock, &factory, None).await;
    let mut c = client(&d).await;
    let repo = init_git_repo(&home.dir.path().join("shop"), &[("README.md", "hi\n")]);
    let registered = c.call("project.add", json!({"path": repo})).await.unwrap();
    let project_id = registered["project_id"].as_str().unwrap().to_owned();
    setup_seat_and_accounts(&mut c, &seat, "lite").await;
    c.call("governance.dial.set", json!({"value": 100}))
        .await
        .unwrap();
    c.call("brain.catalog", json!({"refresh": true}))
        .await
        .unwrap();

    // --- 1a: `brain.run.start` with explicit `client_request_id`, blocked by `TEST_COMMAND.REQUIRED`,
    // then retried after confirmation against an idempotent server that replays cancelled ids. ---
    let blocked = c
        .call(
            "brain.run.start",
            json!({
                "workflow_id": "pinned-override",
                "client_request_id": "req-gate-replay",
                "issue": {
                    "title": "alpha",
                    "summary": "beta",
                    "labels": ["sec"],
                },
                "wait": true,
                "person": false,
            }),
        )
        .await
        .unwrap();
    assert_eq!(blocked["status"], "not_done", "{blocked}");
    assert_eq!(blocked["failed_checks"], json!(["test_command"]));
    assert_eq!(
        mock.count("/v1/workflows/cancel"),
        1,
        "gate refusal must cancel the remote run before directive 1"
    );

    // --- 2: Structured digest rejects label change AND shifted title/summary boundary. ---
    let diff_labels = c
        .call(
            "brain.run.start",
            json!({
                "workflow_id": "pinned-override",
                "client_request_id": "req-gate-replay",
                "issue": {
                    "title": "alpha",
                    "summary": "beta",
                    "labels": ["ops"],
                },
                "wait": true,
                "person": false,
            }),
        )
        .await
        .unwrap_err();
    assert!(
        diff_labels.to_string().contains("different")
            || diff_labels.to_string().contains("conflict")
            || diff_labels.to_string().contains("already"),
        "reusing client_request_id with different labels must fail: {diff_labels}"
    );
    let shifted_boundary = c
        .call(
            "brain.run.start",
            json!({
                "workflow_id": "pinned-override",
                "client_request_id": "req-gate-replay",
                "issue": {
                    "title": "alpha\n\nbeta",
                    "labels": ["sec"],
                },
                "wait": true,
                "person": false,
            }),
        )
        .await
        .unwrap_err();
    assert!(
        shifted_boundary.to_string().contains("different")
            || shifted_boundary.to_string().contains("conflict")
            || shifted_boundary.to_string().contains("already"),
        "reusing client_request_id with shifted title/summary boundary must fail: {shifted_boundary}"
    );

    // Whitespace-only difference in `issue.summary` must also conflict (service sends untrimmed summary).
    let summary_ws = c
        .call(
            "brain.run.start",
            json!({
                "workflow_id": "pinned-override",
                "client_request_id": "req-gate-replay",
                "issue": {
                    "title": "alpha",
                    "summary": "  beta  ",
                    "labels": ["sec"],
                },
                "wait": true,
                "person": false,
            }),
        )
        .await
        .unwrap_err();
    assert!(
        summary_ws.to_string().contains("different")
            || summary_ws.to_string().contains("conflict")
            || summary_ws.to_string().contains("already"),
        "reusing client_request_id with different summary whitespace must fail: {summary_ws}"
    );

    // Caller-supplied `req-gate-replay:g1` is an unrelated run on the idempotent server; the
    // retry of `req-gate-replay` must use the reserved `tamma-gate-` namespace and never collide.
    let reserved_prefix_err = c
        .call(
            "brain.run.start",
            json!({
                "workflow_id": "pinned-override",
                "client_request_id": "tamma-gate-caller-spoof",
                "issue": {"title": "spoof"},
                "wait": true,
                "person": false,
            }),
        )
        .await
        .unwrap_err();
    assert!(
        reserved_prefix_err.to_string().contains("reserved"),
        "caller must not use reserved `tamma-gate-` prefix: {reserved_prefix_err}"
    );

    // Confirm the test command, seed an unrelated run under caller-supplied `req-gate-replay:g1`,
    // then retry `req-gate-replay`. Must use `tamma-gate-…-g1` and start its own fresh run!
    common::confirm_test_command(&mut c, &repo, &["git", "diff", "--check"]).await;
    factory
        .account("ranked")
        .next_interactive_turn(InteractiveTurn {
            text_after: "Unrelated caller run under req-gate-replay:g1.".into(),
            ..Default::default()
        });
    let unrelated = c
        .call(
            "brain.run.start",
            json!({
                "workflow_id": "pinned-override",
                "client_request_id": "req-gate-replay:g1",
                "issue": {"title": "unrelated"},
                "wait": true,
                "person": false,
            }),
        )
        .await
        .unwrap();
    let unrelated_run_id = unrelated["run_id"].as_str().unwrap().to_owned();

    factory
        .account("ranked")
        .next_interactive_turn(InteractiveTurn {
            text_after: "Fresh attempt executed after confirmation.".into(),
            ..Default::default()
        });
    let retried = c
        .call(
            "brain.run.start",
            json!({
                "workflow_id": "pinned-override",
                "client_request_id": "req-gate-replay",
                "issue": {
                    "title": "alpha",
                    "summary": "beta",
                    "labels": ["sec"],
                },
                "wait": true,
                "person": false,
            }),
        )
        .await
        .unwrap();
    assert_ne!(
        retried["run_id"].as_str().unwrap(),
        unrelated_run_id,
        "retry must never collide with unrelated caller id `req-gate-replay:g1`"
    );
    assert_eq!(retried["delivers_changes"], true, "{retried}");
    // Executed directive 1 (and then failed completion because no git changes landed, NOT cancelled!).
    assert_eq!(retried["status"], "not_done", "{retried}");
    assert_eq!(
        retried["completion_check"]["verdict"], "not_finished",
        "{retried}"
    );
    let sent_cids: Vec<String> = mock
        .requests()
        .into_iter()
        .filter(|(p, _)| p.ends_with("/workflows/start"))
        .filter_map(|(_, b)| b["client_request_id"].as_str().map(str::to_owned))
        .collect();
    assert!(
        sent_cids.iter().any(|id| id == "req-gate-replay")
            && sent_cids
                .iter()
                .any(|id| id.starts_with("tamma-gate-") && id.ends_with("-g1")),
        "retry must use reserved remote client_request_id `tamma-gate-…-g1`: {sent_cids:?}"
    );
    // A start with a workflow row names that row's thread: the gate retry of the same work
    // sends the same context as the attempt it retries, and other work another thread.
    let start_context_of = |pick: &dyn Fn(&str) -> bool| -> Vec<Value> {
        mock.requests()
            .into_iter()
            .filter(|(p, _)| p.ends_with("/workflows/start"))
            .filter(|(_, b)| b["client_request_id"].as_str().is_some_and(pick))
            .map(|(_, b)| b["run_context"].clone())
            .collect()
    };
    let first = start_context_of(&|id| id == "req-gate-replay");
    let retry = start_context_of(&|id| id.starts_with("tamma-gate-") && id.ends_with("-g1"));
    let other = start_context_of(&|id| id == "req-gate-replay:g1");
    assert!(
        !first.is_empty() && !retry.is_empty() && !other.is_empty(),
        "expected the first attempt, its gate retry and the unrelated start"
    );
    assert!(
        first.iter().chain(&retry).all(|ctx| ctx == &first[0]),
        "the gate retry must send the run context of the work it retries"
    );
    assert!(
        first[0]["origin"] == "issue"
            && first[0]["thread_id"]
                .as_str()
                .is_some_and(|t| t.starts_with("t-")),
        "a brain.run.start sends its workflow row's salted thread, origin issue"
    );
    assert!(
        other[0]["thread_id"] != first[0]["thread_id"],
        "other work must name another thread"
    );

    // --- 3: Cancelling a reserved-name playbook (`tamma-ai.completion_check`) still cancels remote run. ---
    factory
        .account("ranked")
        .next_interactive_turn(InteractiveTurn {
            wait_for_steer: true,
            text_after: "slow turn".into(),
            ..Default::default()
        });
    let reserved = c
        .call(
            "workflow.start",
            json!({
                "definition_id": "tamma-ai.completion_check",
                "project_id": project_id,
                "brief": "Reserved key cancel test",
                "wait": false,
            }),
        )
        .await
        .unwrap();
    let reserved_wf = reserved["workflow_id"].as_str().unwrap();
    // Wait until the remote run is bound under `outputs.cloud_binding.run_id`.
    let reserved_run_id = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let st = c
                .call("workflow.status", json!({"workflow_id": reserved_wf}))
                .await
                .unwrap();
            if let Some(id) = st["outputs"]["cloud_binding"]["run_id"].as_str() {
                assert!(
                    st["outputs"].get("completion_check").is_none(),
                    "reserved playbook id must not mirror into outputs.completion_check"
                );
                break id.to_owned();
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("reserved playbook never bound cloud_binding.run_id");
    c.call(
        "workflow.cancel",
        json!({"workflow_id": reserved_wf, "reason": "test cancel"}),
    )
    .await
    .unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let r = c
                .call("brain.run.status", json!({"run_id": reserved_run_id}))
                .await
                .unwrap();
            if r["status"] == "cancelled" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("cancelling reserved playbook `completion_check` must cancel the remote Brain run");
    d.shutdown().await;
}

/// An empty Full catalog (`200 { workflows: [] }`) must never overwrite or hide the Lite
/// catalog or drop baseline Tamma AI Settings roles; once Full publishes workflows, `brain.catalog`
/// serves them with `tier: "full"`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn empty_full_catalog_never_hides_lite_catalog_or_baseline_roles_and_full_catalog_loads() {
    let claims = tamma_brain_client::device::b64e(br#"{"seat_tier":"pro"}"#);
    let seat = format!("h.{claims}.s");
    let mock = MockBrain::start(&seat, MARKER).await.unwrap();
    mock.set_catalog(vec![
        entry(
            "issue-to-pr",
            "Issue to PR",
            WorkflowCatalogTier::Lite,
            true,
            vec![Role::Developer, Role::Reviewer],
            true,
            None,
        ),
        entry(
            "lite-triage",
            "Lite triage",
            WorkflowCatalogTier::Lite,
            false,
            vec![Role::Researcher],
            true,
            None,
        ),
    ]);
    mock.set_full_catalog(Vec::new());

    let home = Home::new();
    let factory = ScriptedFactory::new();
    let d = start_daemon(&home, &mock, &factory, None).await;
    let mut c = client(&d).await;
    setup_seat_and_accounts(&mut c, &seat, "lite").await;

    // 1. Fetch Lite catalog first.
    let lite_first = c
        .call("brain.catalog", json!({"refresh": true}))
        .await
        .unwrap();
    assert_eq!(lite_first["available"], true, "{lite_first}");
    assert_eq!(lite_first["workflows"].as_array().unwrap().len(), 2);

    // 2. Switch to Full while Full returns an empty list (`200 { workflows: [] }`, no pack_version).
    c.call("brain.configure", json!({"engine": "full"}))
        .await
        .unwrap();
    let full_empty = c
        .call("brain.catalog", json!({"refresh": true}))
        .await
        .unwrap();
    assert_eq!(full_empty["available"], true, "{full_empty}");
    assert_eq!(full_empty["workflows"], json!([]));
    assert!(full_empty["pack_version"].is_null(), "{full_empty}");

    // Baseline Tamma AI routing roles stay visible in Settings despite the empty Full catalog.
    let roles_view = c.call("provider.roles.get", json!({})).await.unwrap();
    let role_ids: Vec<&str> = roles_view["roles"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|r| r["id"].as_str())
        .collect();
    assert!(
        role_ids.contains(&"architect") && role_ids.contains(&"reviewer"),
        "empty Full catalog must keep baseline Tamma AI roles in Settings: {role_ids:?}"
    );

    // 3. Switching back to Lite still serves the cached Lite workflows (never hidden by empty Full).
    c.call("brain.configure", json!({"engine": "lite"}))
        .await
        .unwrap();
    let lite_cached = c
        .call("brain.catalog", json!({"refresh": false}))
        .await
        .unwrap();
    assert_eq!(lite_cached["available"], true, "{lite_cached}");
    assert_eq!(lite_cached["workflows"], lite_first["workflows"]);

    // 4. Once Full serves entries (matching `full.workflow_catalog`), Full catalog loads them.
    mock.set_full_catalog(vec![
        entry(
            "sample-review",
            "Review the change",
            WorkflowCatalogTier::Full,
            false,
            vec![Role::Reviewer],
            false,
            Some("This workflow is not available right now."),
        ),
        entry(
            "sample-tidy",
            "Tidy up",
            WorkflowCatalogTier::Full,
            true,
            vec![Role::Architect, Role::Developer],
            true,
            None,
        ),
    ]);
    c.call("brain.configure", json!({"engine": "full"}))
        .await
        .unwrap();
    let full_loaded = c
        .call("brain.catalog", json!({"refresh": true}))
        .await
        .unwrap();
    assert_eq!(full_loaded["available"], true, "{full_loaded}");
    assert_eq!(full_loaded["pack_version"], "tamma-elsa@1.0.0");
    assert_eq!(full_loaded["workflows"].as_array().unwrap().len(), 2);
    assert_eq!(full_loaded["workflows"][0]["id"], "sample-review");
    assert_eq!(full_loaded["workflows"][0]["tier"], "full");
    assert_eq!(full_loaded["workflows"][0]["available"], false);
    assert_eq!(full_loaded["workflows"][1]["id"], "sample-tidy");
    assert_eq!(full_loaded["workflows"][1]["tier"], "full");
    assert_eq!(full_loaded["workflows"][1]["available"], true);

    d.shutdown().await;
}
