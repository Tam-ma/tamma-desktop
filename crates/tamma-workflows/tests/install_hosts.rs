//! Tests for person-only package install host storage (`install_proxy_hosts`), scope handling
//! (`project` vs `computer`), privacy stripping, and the blocked-host computer-only approval card.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use serde_json::json;
use tamma_core::agent_pids::AgentPidRegistry;
use tamma_git::install_proxy::{BlockedInstallHost, BlockedReason};
use tamma_git::{CheckoutMode, CreateRequest, DepsHooks, Workspace, WorkspaceConfig};
use tamma_workflows::deps::{DepsGate, StepClass, GATE_BLOCKED, GATE_UNCONFINED};
use tamma_workflows::engine::WorkflowRow;
use tamma_workflows::install_hosts::{InstallHostScope, DEFAULT_INSTALL_HOST_SCOPE};
use tamma_workflows::tasks::{
    LOCAL_BLOCKED_HOSTS, LOCAL_DEFAULT_HOST_SCOPE, LOCAL_SUMMARY, LOCAL_UPSTREAM_PROXY_DETECTED,
};
use tamma_workflows::{Workflows, WorkflowsConfig};

fn open_workflows(dir: &std::path::Path) -> Workflows {
    let cfg = WorkflowsConfig::new(dir.join("workflows"), AgentPidRegistry::new());
    Workflows::open(cfg, tamma_workflows::events::null_sink()).unwrap()
}

#[test]
fn install_hosts_store_supports_project_and_computer_scopes_with_single_default_constant() {
    let tmp = tempfile::tempdir().unwrap();
    let wf = open_workflows(tmp.path());

    assert_eq!(DEFAULT_INSTALL_HOST_SCOPE, InstallHostScope::Project);

    // Omitting scope uses DEFAULT_INSTALL_HOST_SCOPE ("project"), so project_id is required.
    assert!(wf
        .governance_install_hosts_add(json!({"host": "npm.corp.internal:8443"}), "local-uid:1")
        .is_err());

    // Add a project-scoped private registry host.
    let added_proj = wf
        .governance_install_hosts_add(
            json!({
                "host": "npm.corp.internal:8443",
                "project_id": "proj-a",
            }),
            "local-uid:1",
        )
        .unwrap();
    let proj_entry_id = added_proj["entry_id"].as_str().unwrap().to_owned();
    assert_eq!(added_proj["scope"], "project");
    assert_eq!(added_proj["host"], "npm.corp.internal");
    assert_eq!(added_proj["port"], 8443);

    // Add a computer-wide host.
    let added_comp = wf
        .governance_install_hosts_add(
            json!({
                "host": "pypi.corp.internal",
                "scope": "computer",
            }),
            "local-uid:1",
        )
        .unwrap();
    assert_eq!(added_comp["scope"], "computer");
    assert_eq!(added_comp["host"], "pypi.corp.internal");
    assert_eq!(added_comp["port"], 443);

    // Project A sees both its project-scoped host AND the computer-wide host; both default to
    // allow_private = false so allowing a public site does not open RFC1918/LAN.
    let for_a = wf.install_hosts_for_project(Some("proj-a"));
    assert_eq!(for_a.len(), 2);
    assert!(for_a.iter().any(|h| {
        h.host == "npm.corp.internal" && h.port == Some(8443) && h.user_added && !h.allow_private
    }));
    assert!(for_a.iter().any(|h| {
        h.host == "pypi.corp.internal" && h.port == Some(443) && h.user_added && !h.allow_private
    }));

    // Explicitly upgrading an existing host with allow_private = true sets the flag.
    let upgraded = wf
        .governance_install_hosts_add(
            json!({
                "host": "npm.corp.internal:8443",
                "project_id": "proj-a",
                "allow_private": true,
            }),
            "local-uid:1",
        )
        .unwrap();
    assert_eq!(upgraded["allow_private"], true);
    let for_a_upgraded = wf.install_hosts_for_project(Some("proj-a"));
    assert!(for_a_upgraded
        .iter()
        .any(|h| h.host == "npm.corp.internal" && h.allow_private));
    assert!(for_a_upgraded
        .iter()
        .any(|h| h.host == "pypi.corp.internal" && !h.allow_private));

    // Project B sees ONLY the computer-wide host, never Project A's host.
    let for_b = wf.install_hosts_for_project(Some("proj-b"));
    assert_eq!(for_b.len(), 1);
    assert_eq!(for_b[0].host, "pypi.corp.internal");

    // Listing exposes default_scope and defaults, and revoking removes from active lookup.
    let listed = wf
        .governance_install_hosts_list(json!({"project_id": "proj-a"}))
        .unwrap();
    assert_eq!(listed["default_scope"], DEFAULT_INSTALL_HOST_SCOPE.as_str());
    assert_eq!(listed["hosts"].as_array().unwrap().len(), 2);

    wf.governance_install_hosts_remove(json!({"entry_id": proj_entry_id}), "local-uid:1")
        .unwrap();
    let for_a_after = wf.install_hosts_for_project(Some("proj-a"));
    assert_eq!(for_a_after.len(), 1);
    assert_eq!(for_a_after[0].host, "pypi.corp.internal");

    // Tamma's own service hosts and invalid wildcards/schemes are rejected.
    for bad in [
        "tamma.dev",
        "api.tamma.dev",
        "*.example.com",
        "https://npm.corp.internal",
        "npm.corp.internal:0",
    ] {
        assert!(
            wf.governance_install_hosts_add(
                json!({"host": bad, "scope": "computer"}),
                "local-uid:1",
            )
            .is_err(),
            "{bad} must be rejected"
        );
    }
}

#[test]
fn blocked_host_card_allows_selected_hosts_computer_only_and_strips_hosts_from_remote_inbox() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let git = tamma_git::Git::system().unwrap();
    for args in [
        &["init", "-b", "main"][..],
        &["config", "user.email", "test@example.invalid"],
        &["config", "user.name", "Test"],
    ] {
        git.cmd(&repo).args(args).run().unwrap();
    }
    std::fs::write(repo.join("package.json"), r#"{"name":"app"}"#).unwrap();
    std::fs::write(
        repo.join("package-lock.json"),
        r#"{"lockfileVersion":3,"packages":{"":{}}}"#,
    )
    .unwrap();
    git.cmd(&repo).args(["add", "-A"]).run().unwrap();
    git.cmd(&repo).args(["commit", "-m", "init"]).run().unwrap();

    let ws = Arc::new(Workspace::open(WorkspaceConfig::new(tmp.path().join("worktrees"))).unwrap());
    ws.set_deps_hooks(DepsHooks {
        install_sandbox: None,
        ..DepsHooks::default()
    });
    let rec = ws
        .create(&CreateRequest {
            repo_path: repo.clone(),
            workflow_id: "wf-blocked".into(),
            base_ref: "main".into(),
            mode: CheckoutMode::Branch,
            start_from_origin: false,
        })
        .unwrap();

    // Simulate a failed sandboxed install that was blocked from contacting four hosts:
    // 1. unapproved public site (can_allow = true -> allow_private = false)
    // 2. private/internal registry (can_allow = true -> allow_private = true)
    // 3. link-local/metadata address (can_allow = false)
    // 4. Tamma local port (can_allow = false)
    ws.mark_deps_awaiting_blocked_host_approval(
        &rec.worktree_id,
        vec![
            BlockedInstallHost {
                host: "packages.vendor.example".into(),
                port: 443,
                reason: BlockedReason::HostNotAllowed,
                requester: Some("npm/10.9.0".into()),
            },
            BlockedInstallHost {
                host: "npm.corp.internal".into(),
                port: 8443,
                reason: BlockedReason::PrivateAddress,
                requester: Some("npm/10.9.0".into()),
            },
            BlockedInstallHost {
                host: "169.254.169.254".into(),
                port: 80,
                reason: BlockedReason::UnallowableAddress,
                requester: Some("npm/10.9.0".into()),
            },
            BlockedInstallHost {
                host: "127.0.0.1".into(),
                port: 49111,
                reason: BlockedReason::TammaPort,
                requester: Some("npm/10.9.0".into()),
            },
        ],
        false,
    )
    .unwrap();

    let mut cfg = WorkflowsConfig::new(tmp.path().join("workflows"), AgentPidRegistry::new());
    cfg.ports.workspace = Some(Arc::clone(&ws));
    let wf = Workflows::open(cfg, tamma_workflows::events::null_sink()).unwrap();
    let started = wf
        .workflow_start(
            json!({
                "definition_id": "adl.plan",
                "issue_id": "ISS-BLOCKED",
                "project_id": "proj-blocked",
                "repo_path": repo.to_string_lossy(),
                "dry_run": true,
            }),
            "local-uid:1",
        )
        .unwrap();
    let wf_id = started["workflow_id"].as_str().unwrap().to_owned();
    let row = WorkflowRow {
        workflow_id: wf_id,
        definition_id: "adl.plan".into(),
        definition_version: 1,
        issue_id: "ISS-BLOCKED".into(),
        project_id: "proj-blocked".into(),
        correlation_id: "corr-blocked".into(),
        status: "running".into(),
        generation: 0,
        stage_index: 0,
        dry_run: false,
        params: json!({"repo_path": repo}),
        graph: Vec::new(),
        accepted: Default::default(),
        outputs: Default::default(),
        escalation: None,
        occurrence_id: None,
        created_at: String::new(),
        updated_at: String::new(),
    };

    let gate = wf
        .before_step_deps_check(&row, &rec.worktree_id, StepClass::TestOrRun)
        .unwrap();
    let DepsGate::Wait { task_id, .. } = gate else {
        panic!("expected Wait card for blocked hosts, got {gate:?}");
    };

    // 1. Local inbox carries local_blocked_hosts, local_summary naming the host, and default scope.
    let local_inbox = wf.task_inbox_local(json!({"state": "pending"})).unwrap();
    let task = local_inbox["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["task_id"] == task_id)
        .unwrap();
    assert_eq!(task["subject"]["kind"], GATE_BLOCKED);
    assert_eq!(task["subject"]["computer_only"], true);
    assert!(task["subject"][LOCAL_SUMMARY]
        .as_str()
        .unwrap()
        .contains("npm.corp.internal:8443"));
    let local_blocked = task["subject"][LOCAL_BLOCKED_HOSTS].as_array().unwrap();
    assert_eq!(local_blocked.len(), 4);
    assert_eq!(local_blocked[0]["can_allow"], true);
    assert_eq!(local_blocked[1]["can_allow"], true);
    assert_eq!(local_blocked[2]["can_allow"], false);
    assert_eq!(local_blocked[3]["can_allow"], false);
    assert_eq!(
        task["subject"][LOCAL_DEFAULT_HOST_SCOPE],
        DEFAULT_INSTALL_HOST_SCOPE.as_str()
    );

    // 2. Non-local inbox MUST strip every hostname and local-only field!
    let remote_inbox = wf.task_inbox(json!({"state": "pending"})).unwrap();
    let remote_task = remote_inbox["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["task_id"] == task_id)
        .unwrap();
    assert!(remote_task["subject"].get(LOCAL_SUMMARY).is_none());
    assert!(remote_task["subject"].get(LOCAL_BLOCKED_HOSTS).is_none());
    assert!(remote_task["subject"]
        .get(LOCAL_DEFAULT_HOST_SCOPE)
        .is_none());
    assert!(remote_task["subject"]
        .get(LOCAL_UPSTREAM_PROXY_DETECTED)
        .is_none());
    assert!(!remote_task["summary"]
        .as_str()
        .unwrap()
        .contains("npm.corp.internal"));

    // 3. Agents, paired phones, Lawh, and non-Desktop sessions CANNOT approve the blocked-host card.
    let accept_body = json!({
        "task_id": task_id,
        "expected_revision": 1,
        "command_id": "cmd-try-phone",
        "response": "accept",
        "allow_install_hosts": [{"host": "npm.corp.internal", "port": 8443}],
    });
    assert!(wf
        .task_respond_from(accept_body.clone(), "device:phone-1", true)
        .is_err());
    assert!(wf
        .task_respond_from(accept_body.clone(), "agent:claude", true)
        .is_err());
    assert!(wf
        .task_respond_from(accept_body.clone(), "local-uid:1", false)
        .is_err());

    // 4. Attempting to allow an UnallowableAddress, Tamma-port host, or unlisted host MUST fail.
    assert!(wf
        .task_respond_from(
            json!({
                "task_id": task_id,
                "expected_revision": 1,
                "command_id": "cmd-try-metadata",
                "response": "accept",
                "allow_install_hosts": [{"host": "169.254.169.254", "port": 80}],
            }),
            "local-uid:1",
            true,
        )
        .is_err());
    assert!(wf
        .task_respond_from(
            json!({
                "task_id": task_id,
                "expected_revision": 1,
                "command_id": "cmd-try-tamma-port",
                "response": "accept",
                "allow_install_hosts": [{"host": "127.0.0.1", "port": 49111}],
            }),
            "local-uid:1",
            true,
        )
        .is_err());
    assert!(wf
        .task_respond_from(
            json!({
                "task_id": task_id,
                "expected_revision": 1,
                "command_id": "cmd-try-unlisted",
                "response": "accept",
                "allow_install_hosts": [{"host": "sneaky.example", "port": 443}],
            }),
            "local-uid:1",
            true,
        )
        .is_err());

    // 5. Person on Desktop allows both packages.vendor.example (HostNotAllowed -> allow_private=false)
    // and npm.corp.internal:8443 (PrivateAddress -> allow_private=true).
    wf.task_respond_from(
        json!({
            "task_id": task_id,
            "expected_revision": 1,
            "command_id": "cmd-allow-desktop",
            "response": "accept",
            "allow_install_hosts": [
                {"host": "packages.vendor.example", "port": 443},
                {"host": "npm.corp.internal", "port": 8443},
            ],
        }),
        "local-uid:1",
        true,
    )
    .unwrap();

    let saved = wf.install_hosts_for_project(Some("proj-blocked"));
    assert_eq!(saved.len(), 2);
    let pub_host = saved
        .iter()
        .find(|h| h.host == "packages.vendor.example")
        .unwrap();
    assert_eq!(pub_host.port, Some(443));
    assert!(
        !pub_host.allow_private,
        "allowing a public site must NEVER set allow_private"
    );
    let priv_host = saved
        .iter()
        .find(|h| h.host == "npm.corp.internal")
        .unwrap();
    assert_eq!(priv_host.port, Some(8443));
    assert!(
        priv_host.allow_private,
        "allowing a site blocked for PrivateAddress must set allow_private"
    );
}

#[test]
fn choosing_run_without_protection_on_blocked_card_routes_to_existing_unconfined_card() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let git = tamma_git::Git::system().unwrap();
    for args in [
        &["init", "-b", "main"][..],
        &["config", "user.email", "test@example.invalid"],
        &["config", "user.name", "Test"],
    ] {
        git.cmd(&repo).args(args).run().unwrap();
    }
    std::fs::write(repo.join("package.json"), r#"{"name":"app"}"#).unwrap();
    std::fs::write(
        repo.join("package-lock.json"),
        r#"{"lockfileVersion":3,"packages":{"":{}}}"#,
    )
    .unwrap();
    git.cmd(&repo).args(["add", "-A"]).run().unwrap();
    git.cmd(&repo).args(["commit", "-m", "init"]).run().unwrap();

    let ws = Arc::new(Workspace::open(WorkspaceConfig::new(tmp.path().join("worktrees"))).unwrap());
    ws.set_deps_hooks(DepsHooks {
        install_sandbox: None,
        ..DepsHooks::default()
    });
    let rec = ws
        .create(&CreateRequest {
            repo_path: repo.clone(),
            workflow_id: "wf-unconf".into(),
            base_ref: "main".into(),
            mode: CheckoutMode::Branch,
            start_from_origin: false,
        })
        .unwrap();

    ws.mark_deps_awaiting_blocked_host_approval(
        &rec.worktree_id,
        vec![BlockedInstallHost {
            host: "npm.corp.internal".into(),
            port: 8443,
            reason: BlockedReason::HostNotAllowed,
            requester: Some("npm".into()),
        }],
        false,
    )
    .unwrap();

    let mut cfg = WorkflowsConfig::new(tmp.path().join("workflows"), AgentPidRegistry::new());
    cfg.ports.workspace = Some(Arc::clone(&ws));
    let wf = Workflows::open(cfg, tamma_workflows::events::null_sink()).unwrap();
    let started = wf
        .workflow_start(
            json!({
                "definition_id": "adl.plan",
                "issue_id": "ISS-UNCONF",
                "project_id": "proj-unconf",
                "repo_path": repo.to_string_lossy(),
                "dry_run": true,
            }),
            "local-uid:1",
        )
        .unwrap();
    let wf_id = started["workflow_id"].as_str().unwrap().to_owned();
    let row = WorkflowRow {
        workflow_id: wf_id,
        definition_id: "adl.plan".into(),
        definition_version: 1,
        issue_id: "ISS-UNCONF".into(),
        project_id: "proj-unconf".into(),
        correlation_id: "corr-unconf".into(),
        status: "running".into(),
        generation: 0,
        stage_index: 0,
        dry_run: false,
        params: json!({"repo_path": repo}),
        graph: Vec::new(),
        accepted: Default::default(),
        outputs: Default::default(),
        escalation: None,
        occurrence_id: None,
        created_at: String::new(),
        updated_at: String::new(),
    };

    // Step 1: blocked-host card opens.
    let DepsGate::Wait { task_id, .. } = wf
        .before_step_deps_check(&row, &rec.worktree_id, StepClass::TestOrRun)
        .unwrap()
    else {
        panic!("expected blocked-host Wait");
    };

    // Step 2: person clicks secondary "Run without protection" -> NEVER executes unconfined yet!
    wf.task_respond_from(
        json!({
            "task_id": task_id,
            "expected_revision": 1,
            "command_id": "cmd-offer-unconfined",
            "response": "accept",
            "run_unconfined": true,
        }),
        "local-uid:1",
        true,
    )
    .unwrap();

    // Step 3: resuming MUST open the existing unconfined card (`GATE_UNCONFINED`) with its
    // files-and-tokens warning and confirmation checkbox!
    let next = wf
        .before_step_deps_check(&row, &rec.worktree_id, StepClass::TestOrRun)
        .unwrap();
    let DepsGate::Wait {
        task_id: unconf_task_id,
        ..
    } = next
    else {
        panic!("expected Wait on existing unconfined card, got {next:?}");
    };
    assert_ne!(unconf_task_id, task_id);

    let inbox = wf.task_inbox_local(json!({"state": "pending"})).unwrap();
    let unconf_task = inbox["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["task_id"] == unconf_task_id)
        .unwrap();
    assert_eq!(unconf_task["subject"]["kind"], GATE_UNCONFINED);
    assert_eq!(unconf_task["subject"]["computer_only"], true);
    assert_eq!(unconf_task["subject"]["unconfined_fallback"], true);
    assert!(unconf_task["summary"]
        .as_str()
        .unwrap()
        .contains("files and tokens"));
}

#[test]
fn removing_site_in_settings_opens_a_fresh_blocked_host_card_if_blocked_again() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let git = tamma_git::Git::system().unwrap();
    for args in [
        &["init", "-b", "main"][..],
        &["config", "user.email", "test@example.invalid"],
        &["config", "user.name", "Test"],
    ] {
        git.cmd(&repo).args(args).run().unwrap();
    }
    std::fs::write(repo.join("package.json"), r#"{"name":"app"}"#).unwrap();
    std::fs::write(
        repo.join("package-lock.json"),
        r#"{"lockfileVersion":3,"packages":{"":{}}}"#,
    )
    .unwrap();
    git.cmd(&repo).args(["add", "-A"]).run().unwrap();
    git.cmd(&repo).args(["commit", "-m", "init"]).run().unwrap();

    let ws = Arc::new(Workspace::open(WorkspaceConfig::new(tmp.path().join("worktrees"))).unwrap());
    ws.set_deps_hooks(DepsHooks {
        install_sandbox: None,
        ..DepsHooks::default()
    });
    let rec = ws
        .create(&CreateRequest {
            repo_path: repo.clone(),
            workflow_id: "wf-revoke-reask".into(),
            base_ref: "main".into(),
            mode: CheckoutMode::Branch,
            start_from_origin: false,
        })
        .unwrap();

    let blocked = vec![BlockedInstallHost {
        host: "npm.corp.internal".into(),
        port: 8443,
        reason: BlockedReason::HostNotAllowed,
        requester: Some("npm".into()),
    }];
    ws.mark_deps_awaiting_blocked_host_approval(&rec.worktree_id, blocked.clone(), false)
        .unwrap();

    let mut cfg = WorkflowsConfig::new(tmp.path().join("workflows"), AgentPidRegistry::new());
    cfg.ports.workspace = Some(Arc::clone(&ws));
    let wf = Workflows::open(cfg, tamma_workflows::events::null_sink()).unwrap();
    let started = wf
        .workflow_start(
            json!({
                "definition_id": "adl.plan",
                "issue_id": "ISS-REVOKE",
                "project_id": "proj-revoke",
                "repo_path": repo.to_string_lossy(),
                "dry_run": true,
            }),
            "local-uid:1",
        )
        .unwrap();
    let row = WorkflowRow {
        workflow_id: started["workflow_id"].as_str().unwrap().to_owned(),
        definition_id: "adl.plan".into(),
        definition_version: 1,
        issue_id: "ISS-REVOKE".into(),
        project_id: "proj-revoke".into(),
        correlation_id: "corr-revoke".into(),
        status: "running".into(),
        generation: 0,
        stage_index: 0,
        dry_run: false,
        params: json!({"repo_path": repo}),
        graph: Vec::new(),
        accepted: Default::default(),
        outputs: Default::default(),
        escalation: None,
        occurrence_id: None,
        created_at: String::new(),
        updated_at: String::new(),
    };

    // 1. First blocked card opens and person allows npm.corp.internal:8443.
    let DepsGate::Wait {
        task_id: first_task,
        ..
    } = wf
        .before_step_deps_check(&row, &rec.worktree_id, StepClass::TestOrRun)
        .unwrap()
    else {
        panic!("expected first Wait");
    };
    wf.task_respond_from(
        json!({
            "task_id": first_task,
            "expected_revision": 1,
            "command_id": "cmd-allow-first",
            "response": "accept",
            "allow_install_hosts": [{"host": "npm.corp.internal", "port": 8443}],
        }),
        "local-uid:1",
        true,
    )
    .unwrap();

    // 2. Person later removes npm.corp.internal:8443 in Settings.
    let listed = wf
        .governance_install_hosts_list(json!({"project_id": "proj-revoke"}))
        .unwrap();
    let entry_id = listed["hosts"][0]["entry_id"].as_str().unwrap().to_owned();
    wf.governance_install_hosts_remove(json!({"entry_id": entry_id}), "local-uid:1")
        .unwrap();
    assert!(wf.install_hosts_for_project(Some("proj-revoke")).is_empty());

    // 3. Same install is blocked on npm.corp.internal:8443 again -> MUST open a fresh card!
    ws.mark_deps_awaiting_blocked_host_approval(&rec.worktree_id, blocked, false)
        .unwrap();
    let next = wf
        .before_step_deps_check(&row, &rec.worktree_id, StepClass::TestOrRun)
        .unwrap();
    let DepsGate::Wait {
        task_id: second_task,
        ..
    } = next
    else {
        panic!("expected a fresh Wait card after removing host in Settings, got {next:?}");
    };
    assert_ne!(second_task, first_task);
}

#[test]
fn removing_site_in_settings_while_card_is_waiting_closes_stale_card() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let git = tamma_git::Git::system().unwrap();
    for args in [
        &["init", "-b", "main"][..],
        &["config", "user.email", "test@example.invalid"],
        &["config", "user.name", "Test"],
    ] {
        git.cmd(&repo).args(args).run().unwrap();
    }
    std::fs::write(repo.join("package.json"), r#"{"name":"app"}"#).unwrap();
    std::fs::write(
        repo.join("package-lock.json"),
        r#"{"lockfileVersion":3,"packages":{"":{}}}"#,
    )
    .unwrap();
    git.cmd(&repo).args(["add", "-A"]).run().unwrap();
    git.cmd(&repo).args(["commit", "-m", "init"]).run().unwrap();

    let ws = Arc::new(Workspace::open(WorkspaceConfig::new(tmp.path().join("worktrees"))).unwrap());
    ws.set_deps_hooks(DepsHooks {
        install_sandbox: None,
        ..DepsHooks::default()
    });
    let rec = ws
        .create(&CreateRequest {
            repo_path: repo.clone(),
            workflow_id: "wf-supersede".into(),
            base_ref: "main".into(),
            mode: CheckoutMode::Branch,
            start_from_origin: false,
        })
        .unwrap();

    let blocked = vec![BlockedInstallHost {
        host: "npm.corp.internal".into(),
        port: 8443,
        reason: BlockedReason::PrivateAddress,
        requester: Some("npm".into()),
    }];
    ws.mark_deps_awaiting_blocked_host_approval(&rec.worktree_id, blocked, false)
        .unwrap();

    let mut cfg = WorkflowsConfig::new(tmp.path().join("workflows"), AgentPidRegistry::new());
    cfg.ports.workspace = Some(Arc::clone(&ws));
    let wf = Workflows::open(cfg, tamma_workflows::events::null_sink()).unwrap();
    let started = wf
        .workflow_start(
            json!({
                "definition_id": "adl.plan",
                "issue_id": "ISS-SUPERSEDE",
                "project_id": "proj-supersede",
                "repo_path": repo.to_string_lossy(),
                "dry_run": true,
            }),
            "local-uid:1",
        )
        .unwrap();
    let row = WorkflowRow {
        workflow_id: started["workflow_id"].as_str().unwrap().to_owned(),
        definition_id: "adl.plan".into(),
        definition_version: 1,
        issue_id: "ISS-SUPERSEDE".into(),
        project_id: "proj-supersede".into(),
        correlation_id: "corr-supersede".into(),
        status: "running".into(),
        generation: 0,
        stage_index: 0,
        dry_run: false,
        params: json!({"repo_path": repo}),
        graph: Vec::new(),
        accepted: Default::default(),
        outputs: Default::default(),
        escalation: None,
        occurrence_id: None,
        created_at: String::new(),
        updated_at: String::new(),
    };

    // Host exists in Settings (without allow_private), so the blocked card opens at attempt 1.
    let added = wf
        .governance_install_hosts_add(
            json!({
                "host": "npm.corp.internal:8443",
                "project_id": "proj-supersede",
            }),
            "local-uid:1",
        )
        .unwrap();
    let entry_id = added["entry_id"].as_str().unwrap().to_owned();

    let DepsGate::Wait {
        task_id: first_task,
        ..
    } = wf
        .before_step_deps_check(&row, &rec.worktree_id, StepClass::TestOrRun)
        .unwrap()
    else {
        panic!("expected first Wait card");
    };

    // While first_task is still waiting in the inbox, the person removes the site in Settings.
    wf.governance_install_hosts_remove(json!({"entry_id": entry_id}), "local-uid:1")
        .unwrap();

    // Next step check opens attempt 2 and MUST close first_task so no stale card stays pending.
    let DepsGate::Wait {
        task_id: second_task,
        ..
    } = wf
        .before_step_deps_check(&row, &rec.worktree_id, StepClass::TestOrRun)
        .unwrap()
    else {
        panic!("expected second Wait card");
    };
    assert_ne!(second_task, first_task);

    let pending = wf.task_inbox_local(json!({"state": "pending"})).unwrap();
    let pending_ids: Vec<&str> = pending["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["task_id"].as_str())
        .collect();
    assert_eq!(pending_ids, vec![second_task.as_str()]);

    // Answering the superseded first card must be rejected.
    assert!(wf
        .task_respond_from(
            json!({
                "task_id": first_task,
                "expected_revision": 1,
                "command_id": "cmd-answer-stale",
                "response": "accept",
                "allow_install_hosts": [{"host": "npm.corp.internal", "port": 8443}],
            }),
            "local-uid:1",
            true,
        )
        .is_err());
}
