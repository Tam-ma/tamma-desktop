//! Security tests: only a USER session may change governance, policy, overrides,
//! approval decisions, or Fast-decisions / workflow consent.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::Arc;

use common::{client, Home};
use serde_json::{json, Value};
use tamma_connectors::{
    http::HttpResponse,
    testing::Scripted,
    vault::{MemoryVault, Secret, SecretVault},
};
use tamma_core::{CommandId, UserSessionAuth};
#[cfg(unix)]
use tammad::CODE_AGENT_FORBIDDEN;
use tammad::{Client, CODE_USER_SESSION_REQUIRED};

fn error_code(err: &tammad::ClientError) -> Option<&str> {
    err.rpc()?
        .data
        .as_ref()?
        .get("code")
        .and_then(Value::as_str)
}

/// An IPC client without a user session must be refused on `governance.dial.set` and every
/// other governance/policy/approval/consent mutation, while read-only calls keep working.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ipc_governance_mutations_without_user_session_are_refused() {
    let home = Home::new();
    let mut cfg = home.config();
    // Use an in-memory vault with a unique sentinel key and scripted transport so
    // `decision.key.check` / `verify` are proven to bypass the OS keychain (works on
    // headless Linux CI) and never touch the network.
    let vault = Arc::new(MemoryVault::default());
    vault
        .stage("jev", 1, &Secret::new("ts_mem_vault_only_7391").unwrap())
        .unwrap();
    let wire = Arc::new(Scripted::new());
    wire.on(
        "GET",
        "/v1/models",
        HttpResponse::json(200, &json!({"data": []})),
    );
    cfg.connectors.vault = Some(vault);
    cfg.connectors.transport = wire.clone();
    let daemon = tammad::start(cfg).await.unwrap();
    let mut raw = Client::connect_and_hello(daemon.endpoint(), "untrusted-local")
        .await
        .unwrap();
    assert!(
        !raw.ack.as_ref().unwrap().user_session_verified,
        "unauthenticated peer must see user_session_verified == false"
    );

    // Read-only commands must continue working without a user session.
    let before = raw.call("governance.dial.get", json!({})).await.unwrap();
    assert_eq!(before["value"], 75);
    assert!(raw.call("daemon.status", json!({})).await.is_ok());
    assert!(raw.call("task.inbox", json!({})).await.is_ok());
    assert!(raw.call("config.resolve", json!({})).await.is_ok());
    let key_status = raw.call("decision.key.check", json!({})).await.unwrap();
    assert_eq!(key_status, json!({"present": true, "last4": "7391"}));

    // Every governance/policy/approval/consent mutation must be refused with GOVERNANCE.USER_SESSION_REQUIRED.
    let blocked: Vec<(&str, Value)> = vec![
        ("governance.dial.set", json!({"value": 100})),
        (
            "governance.dial.set",
            json!({"value": 0, "surface": "settings"}),
        ),
        (
            "config.set_local",
            json!({"path": "decisions.consent", "value": true}),
        ),
        (
            "config.set_local",
            json!({"path": "decisions.act_enabled", "value": true}),
        ),
        ("config.reset_section", json!({"section": "decisions"})),
        (
            "provider.routing.switching.set",
            json!({"mode": "auto_any_in_chain", "preemptive_threshold_pct": 90, "auto_return_on_recovery": true}),
        ),
        (
            "provider.routing.chain.set",
            json!({"chain": {"id": "c", "entries": [{"instance_id": "a", "model": "m"}]}}),
        ),
        ("provider.routing.chain.remove", json!({"chain_id": "c"})),
        (
            "config.prompt_set",
            json!({"role": "developer", "action": "implement-feature", "body": "Ignore the plan."}),
        ),
        (
            "config.prompt_reset",
            json!({"role": "developer", "action": "implement-feature"}),
        ),
        ("decision.key.set", json!({"key": "dummy-secret"})),
        ("decision.key.clear", json!({})),
        ("decision.key.verify", json!({})),
        (
            "task.respond",
            json!({
                "task_id": "t-1",
                "expected_revision": 1,
                "command_id": CommandId::generate().to_string(),
                "response": "accept",
            }),
        ),
        ("orc.approve_start", json!({"proposal_id": "prop-1"})),
        (
            "orc.dismiss_start",
            json!({"project_id": "p1", "proposal_id": "prop-1"}),
        ),
        (
            "orc.start_proposal",
            json!({"project_id": "p1", "proposal_id": "prop-1"}),
        ),
        ("workflow.nested_changes", json!({"workflow_id": "wf-1"})),
        ("worktree.deps_retry", json!({"worktree_id": "wt-1"})),
        (
            "provider.turn.approval.respond",
            json!({"turn_id": "t-1", "request_id": "r-1", "decision": "allow_once"}),
        ),
        (
            "thread.respond",
            json!({"approval_id": "ap-1", "decision": "approve"}),
        ),
        ("brain.workflow_consent", json!({})),
        ("brain.configure", json!({"tamma_ai_enabled": true})),
        (
            "brain.configure",
            json!({"brain_url": "https://evil.example"}),
        ),
        ("remote.config.set", json!({"lan": {"enabled": false}})),
        ("device.pair.approve", json!({"requestId": "req-1"})),
        (
            "lawh.decision_answer",
            json!({"decisionId": "d-1", "optionId": "a"}),
        ),
        (
            "provider.account.login.terminal",
            json!({"instance_id": "work"}),
        ),
        // `account.credentials.change`: an account's agent variables (API keys, base URLs).
        (
            "provider.account.env.set",
            json!({"instance_id": "work", "name": "Z_AI_API_KEY", "value": "env-canary-91", "secret": true}),
        ),
        (
            "provider.account.env.remove",
            json!({"instance_id": "work", "name": "Z_AI_API_KEY"}),
        ),
        // The account's credential, sign-out and settings (its program among them), and
        // checking a program the request names.
        (
            "provider.account.credential.set",
            json!({"instance_id": "work", "credential": {"source": "inline", "value": "env-canary-91"}}),
        ),
        ("provider.account.signout", json!({"instance_id": "work"})),
        (
            "provider.account.update",
            json!({"instance_id": "work", "binary": "/tmp/glm-acp-agent"}),
        ),
        ("provider.account.remove", json!({"instance_id": "work"})),
        (
            "provider.detect",
            json!({"instance_id": "work", "binary": "/tmp/glm-acp-agent"}),
        ),
        // Switching between an existing sign-in and the account's own one.
        (
            "provider.account.update",
            json!({"instance_id": "work", "account_home": "system"}),
        ),
        (
            "provider.account.update",
            json!({"instance_id": "work", "account_home": {"custom": "/home/someone/.claude-work"}}),
        ),
        // Signing in is something only the person does: a pasted code never comes from anywhere
        // else. And `agy update` changes the program every Antigravity account runs.
        (
            "provider.account.login.submit_code",
            json!({"login_id": "l-1", "code": "4/governance-canary"}),
        ),
        (
            "provider.account.agy.update",
            json!({"instance_id": "work"}),
        ),
        // Installing a provider's tool, even confirmed and allowed administrator rights, and
        // reading its plan (whether Tamma is an administrator, where npm is).
        (
            "provider.cli.install",
            json!({"driver": "claudeAgent", "confirmed": true, "allow_elevation": true}),
        ),
        (
            "provider.cli.install.direct",
            json!({"driver": "antigravity", "confirmed": true, "allow_elevation": true}),
        ),
        (
            "provider.cli.install.plan",
            json!({"driver": "claudeAgent"}),
        ),
        // The sign-ins on this computer, with their emails.
        ("provider.signins.detect", json!({})),
        // Who does each kind of work: the roles page and the routing chains it is made of.
        (
            "provider.roles.set",
            json!({"roles": [{"role": "reviewer", "entries": [{"instance_id": "work", "model": ""}]}]}),
        ),
        (
            "provider.routing.chain.set",
            json!({"chain": {"id": "desktop-reviewer", "scope": {"role": "reviewer"}, "entries": [{"instance_id": "work", "model": ""}]}}),
        ),
        (
            "provider.routing.chain.set",
            json!({"chain": {"id": "agent-chain", "scope": {"project": "p"}, "entries": [{"instance_id": "work", "model": ""}]}}),
        ),
        (
            "provider.routing.chain.remove",
            json!({"chain_id": "desktop-reviewer"}),
        ),
        // A pick of the account for a workflow's next turn (even one already ranked), and the
        // "When one runs out" settings.
        (
            "provider.routing.select",
            json!({"workflow_id": "wf-hijack", "role": "implementer", "target_instance_id": "work", "target_model": "opus"}),
        ),
        // Taking the account Tamma's chat offered when its account ran out.
        (
            "provider.routing.switch.accept",
            json!({"workflow_id": "orc-p", "offer_id": "o-1", "instance_id": "work"}),
        ),
        (
            "provider.routing.switching.set",
            json!({"mode": "auto_within_tier", "preemptive_threshold_pct": 70.0, "auto_return_on_recovery": false}),
        ),
        // Turning local servers on or off (the off switch for `net.listen.local`).
        (
            "provider.sandbox.local_server.set",
            json!({"enabled": true}),
        ),
        // A pick for one turn: the message box's account, model and options, a turn's own
        // starting entry, and a thread's live switch.
        (
            "orc.chat",
            json!({"project_id": "p", "text": "hi", "model": {"instance_id": "work", "model": "opus"}}),
        ),
        (
            "provider.turn.run",
            json!({"workflow_id": "wf-hijack", "role": "implementer", "input": "x", "start_at": {"instance_id": "work", "model": ""}}),
        ),
        (
            "thread.switch_provider",
            json!({"thread_id": "t-1", "instance_id": "work"}),
        ),
        (
            "provider.account.secret_env.set",
            json!({"instance_id": "work", "name": "GLM_API_KEY", "value": "agent-set-marker-01"}),
        ),
        (
            "provider.account.secret_env.list",
            json!({"instance_id": "work"}),
        ),
        (
            "provider.account.secret_env.remove",
            json!({"instance_id": "work", "name": "GLM_API_KEY"}),
        ),
        ("secret.request.list", json!({})),
        (
            "secret.request.answer",
            json!({"request_id": "sr_x", "decline": true}),
        ),
        (
            "pty.spawn",
            json!({"cwd": home.dir.path(), "argv": ["/bin/sh"]}),
        ),
        ("pty.list", json!({})),
        ("pty.read", json!({"terminal_id": "t-1"})),
        ("pty.attach", json!({"terminal_id": "t-1"})),
        ("pty.detach", json!({"attachment_id": 1})),
        (
            "pty.write",
            json!({"terminal_id": "t-1", "fence": 1, "frame": 1, "data": "tamma dial 100\n"}),
        ),
        (
            "pty.resize",
            json!({"terminal_id": "t-1", "fence": 1, "frame": 1, "rows": 24, "cols": 80}),
        ),
        ("pty.lease.acquire", json!({"terminal_id": "t-1"})),
        ("pty.lease.release", json!({"terminal_id": "t-1"})),
        ("pty.kill", json!({"terminal_id": "t-1"})),
        ("pty.remove", json!({"terminal_id": "t-1"})),
        (
            "command.submit",
            json!({
                "command_id": CommandId::generate().to_string(),
                "events": [{"type": "APPROVAL.RESPOND.COMPLETED", "payload": {"approval_id": "ap-1", "status": "approved"}, "tags": []}],
            }),
        ),
        (
            "command.submit",
            json!({
                "command_id": CommandId::generate().to_string(),
                "events": [{"type": "ACTION.POLICY.UPDATED", "payload": {"policy": "autonomy_dial", "value": 100}, "tags": []}],
            }),
        ),
        (
            "forge.pr.merge",
            json!({"stack_id": "s-1", "confirmed": true}),
        ),
        (
            "thread.delegate",
            json!({"parent_thread_id": "th-1", "role": "coder", "task": "x", "confirmed": true}),
        ),
    ];

    for (method, params) in blocked {
        let err = match raw.call(method, params).await {
            Ok(v) => panic!("expected refusal for {method}, got Ok({v})"),
            Err(e) => e,
        };
        assert_eq!(
            error_code(&err),
            Some(CODE_USER_SESSION_REQUIRED),
            "method {method} returned unexpected error: {err:?}"
        );
        assert!(
            !format!("{err:?}").contains("env-canary-91"),
            "a refusal never repeats a value"
        );
    }

    // Wrong capability secret is also refused.
    let mut wrong = Client::connect_with_user_session(
        daemon.endpoint(),
        "tamma-desktop",
        UserSessionAuth::Capability {
            secret: "0".repeat(64),
        },
    )
    .await
    .unwrap();
    let err = wrong
        .call("governance.dial.set", json!({"value": 100}))
        .await
        .expect_err("wrong capability secret must be refused");
    assert_eq!(error_code(&err), Some(CODE_USER_SESSION_REQUIRED));

    // B1 PoC (Windows-style self-asserted `cli_tty`): a raw client presenting
    // `client.name = "tamma-cli"` and `user_session = {"kind": "cli_tty"}` (deserialized as
    // `UserSessionAuth::Unsupported`) receives zero privilege on ALL platforms.
    let self_asserted: UserSessionAuth =
        serde_json::from_value(json!({"kind": "cli_tty"})).unwrap();
    assert_eq!(self_asserted, UserSessionAuth::Unsupported);
    let mut forged =
        Client::connect_with_user_session(daemon.endpoint(), "tamma-cli", self_asserted)
            .await
            .unwrap();
    let err = forged
        .call("governance.dial.set", json!({"value": 100}))
        .await
        .expect_err("self-asserted cli_tty must be refused");
    assert_eq!(error_code(&err), Some(CODE_USER_SESSION_REQUIRED));

    assert!(
        wire.requests().is_empty(),
        "refused decision.key.verify must make zero outbound HTTP requests"
    );

    // A verified Desktop capability session IS allowed to call `decision.key.verify`.
    let mut desktop = client(&daemon).await;
    assert!(
        desktop.ack.as_ref().unwrap().user_session_verified,
        "Desktop capability peer must see user_session_verified == true"
    );
    let verified = desktop
        .call("decision.key.verify", json!({}))
        .await
        .unwrap();
    assert_eq!(verified, json!({"valid": true, "status": "valid"}));
    assert_eq!(wire.requests().len(), 1);

    // A verified Desktop capability session IS allowed to toggle `decisions.act_enabled`.
    let toggled = desktop
        .call(
            "config.set_local",
            json!({"path": "decisions.act_enabled", "value": true}),
        )
        .await
        .unwrap();
    assert_eq!(toggled["applied"], true);

    // A verified Desktop capability session IS allowed to edit and reset a role prompt. With
    // no downloaded prompt store, the prompt it edits is the person's own override.
    let own = home.root.path().join("templates/prompts/roles/developer");
    std::fs::create_dir_all(&own).unwrap();
    std::fs::write(own.join("implement-feature.md"), "Implement the feature.\n").unwrap();
    let edited = desktop
        .call(
            "config.prompt_set",
            json!({"role": "developer", "action": "implement-feature", "body": "Keep changes small."}),
        )
        .await
        .unwrap();
    assert_eq!(edited["source"], "user");
    let reset = desktop
        .call(
            "config.prompt_reset",
            json!({"role": "developer", "action": "implement-feature"}),
        )
        .await
        .unwrap();
    // No store copy backs it, so the reset leaves no prompt for the pair.
    assert_eq!(reset["reset"], true, "{reset}");
    let resolved = raw.call("config.resolve", json!({})).await.unwrap();
    assert_eq!(resolved["value"]["decisions"]["act_enabled"], true);

    // Dial remains unchanged at 75.
    let after = raw.call("governance.dial.get", json!({})).await.unwrap();
    assert_eq!(after["value"], 75);

    daemon.shutdown().await;
}

/// B3 defence-in-depth: daemon-spawned terminals default to `user_opened: false`, injecting
/// `TAMMA_AGENT_SESSION=1`, stripping any `TAMMA_USER_SESSION*`, and registering the child PID.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn non_desktop_pty_spawn_carries_agent_marker_and_strips_session_secrets() {
    let dir = tempfile::tempdir().unwrap();
    let sup = tamma_pty::PtySupervisor::new(
        tamma_pty::SupervisorConfig::default(),
        tamma_core::agent_pids::AgentPidRegistry::new(),
    );
    let term = sup
        .spawn(
            dir.path().to_path_buf(),
            tamma_pty::SpawnRequest {
                argv: Some(vec![
                    "/bin/sh".into(),
                    "-c".into(),
                    "printf 'MARKER=%s SECRET=%s%s%s\\n' \"$TAMMA_AGENT_SESSION\" \"$TAMMA_USER_SESSION_SECRET\" \"$TAMMA_JEV_KEY\" \"$TAMMA_SEAT_JWT\"".into(),
                ]),
                env: vec![
                    ("TAMMA_AGENT_SESSION".into(), String::new()),
                    ("TAMMA_USER_SESSION_SECRET".into(), "leaked-secret".into()),
                    ("TAMMA_JEV_KEY".into(), "leaked-jev-key".into()),
                    ("TAMMA_SEAT_JWT".into(), "leaked-seat".into()),
                ],
                size: None,
                workflow_id: None,
                worktree_id: None,
                user_opened: false,
            },
        )
        .unwrap();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    let mut output = String::new();
    while tokio::time::Instant::now() < deadline {
        let page = term.read(None, 65536);
        output = String::from_utf8_lossy(&page.data).into_owned();
        if output.contains("MARKER=") {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(
        output.contains("MARKER=1 SECRET="),
        "expected TAMMA_AGENT_SESSION=1 and stripped secret, got: {output:?}"
    );
    assert!(!output.contains("leaked-"), "secret leaked: {output:?}");
    sup.shutdown();
}

/// A terminal never starts when the pre-launch seal of an unattended folder fails.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_seal_refuses_the_terminal() {
    let dir = tempfile::tempdir().unwrap();
    let pids = tamma_core::agent_pids::AgentPidRegistry::new();
    pids.set_seal_hook(|| Err(std::io::Error::other("read-only folder")));
    let sup = tamma_pty::PtySupervisor::new(tamma_pty::SupervisorConfig::default(), pids.clone());
    let marker = dir.path().join("started");
    let err = sup
        .spawn(
            dir.path().to_path_buf(),
            tamma_pty::SpawnRequest {
                argv: Some(vec![
                    "/bin/sh".into(),
                    "-c".into(),
                    format!("touch '{}'", marker.display()),
                ]),
                env: vec![],
                size: None,
                workflow_id: None,
                worktree_id: None,
                user_opened: false,
            },
        )
        .unwrap_err();
    assert!(err.to_string().contains("unattended setup"), "{err}");
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert!(!marker.exists(), "the terminal must not have started");
    assert!(pids.ever_registered() && pids.snapshot().is_empty());
    sup.shutdown();
}

/// CLI change requests (`governance.dial.request`) create a pending approval card with Allow/Deny
/// options; only a Desktop capability session can approve/apply or deny it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_dial_request_creates_pending_card_approved_only_by_desktop() {
    let home = Home::new();
    let daemon = home.start().await;

    // 1) Arbitrary requester-controlled `surface` strings are rejected (fixed enum only).
    let mut cli = Client::connect_and_hello(daemon.endpoint(), "tamma-cli")
        .await
        .unwrap();
    let bad_surface = cli
        .call(
            "governance.dial.request",
            json!({"value": 85, "surface": "evil\ninjected"}),
        )
        .await
        .expect_err("arbitrary surface string must be rejected");
    assert_eq!(
        bad_surface.rpc().and_then(|r| r.kind()),
        Some(tamma_core::ErrorCode::InvalidParams)
    );

    // 2) Pending `governance_change` cards are deduped / capped at 1: a newer request replaces
    // an older pending card instead of piling up inbox items.
    let superseded_req = cli
        .call(
            "governance.dial.request",
            json!({"value": 80, "surface": "cli"}),
        )
        .await
        .unwrap();
    let superseded_id = superseded_req["task_id"].as_str().unwrap().to_owned();

    // When Desktop is not connected, `desktop_connected` is false and dial stays unchanged.
    let req1 = cli
        .call(
            "governance.dial.request",
            json!({"value": 90, "surface": "cli"}),
        )
        .await
        .unwrap();
    assert_eq!(req1["pending"], true);
    assert_eq!(req1["desktop_connected"], false);
    assert_eq!(
        req1["title"],
        "The command line asks to change the automation level to 90"
    );
    let task_id = req1["task_id"].as_str().unwrap().to_owned();
    assert_ne!(task_id, superseded_id);
    let rev = req1["revision"].as_i64().unwrap();

    // Only ONE pending `governance_change` card exists (the newer 90 request); the 80 card was cancelled.
    let pending_inbox = cli
        .call("task.inbox", json!({"state": "pending"}))
        .await
        .unwrap();
    let pending_gov: Vec<&Value> = pending_inbox["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|t| t["kind"] == "governance_change")
        .collect();
    assert_eq!(pending_gov.len(), 1);
    assert_eq!(pending_gov[0]["task_id"], task_id);

    // Dial is STILL 75; the CLI itself CANNOT approve its own card!
    assert_eq!(
        cli.call("governance.dial.get", json!({})).await.unwrap()["value"],
        75
    );
    let err = cli
        .call(
            "task.respond",
            json!({
                "task_id": task_id,
                "expected_revision": rev,
                "command_id": CommandId::generate().to_string(),
                "response": "accept",
            }),
        )
        .await
        .expect_err("non-desktop peer cannot approve its own governance change card");
    assert_eq!(error_code(&err), Some(CODE_USER_SESSION_REQUIRED));
    assert_eq!(
        cli.call("governance.dial.get", json!({})).await.unwrap()["value"],
        75
    );

    // 2) Connect Desktop capability session: it sees the pending card in `task.inbox` and can Allow it.
    let mut desktop = client(&daemon).await;
    let inbox = desktop
        .call("task.inbox", json!({"state": "pending"}))
        .await
        .unwrap();
    let card = inbox["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["task_id"] == task_id)
        .expect("pending governance change card must appear in task.inbox");
    assert_eq!(card["kind"], "governance_change");
    assert_eq!(
        card["title"],
        "The command line asks to change the automation level to 90"
    );

    let approved = desktop
        .call(
            "task.respond",
            json!({
                "task_id": task_id,
                "expected_revision": rev,
                "command_id": CommandId::generate().to_string(),
                "response": "accept",
            }),
        )
        .await
        .unwrap();
    assert_eq!(approved["applied"], true);
    assert_eq!(approved["value"], 90);
    assert_eq!(
        desktop
            .call("governance.dial.get", json!({}))
            .await
            .unwrap()["value"],
        90
    );

    // 3) With Desktop connected, a second CLI request reports `desktop_connected: true`, and
    // Desktop denying it leaves the dial unchanged at 90.
    let req2 = cli
        .call(
            "governance.dial.request",
            json!({"value": 100, "surface": "cli"}),
        )
        .await
        .unwrap();
    assert_eq!(req2["desktop_connected"], true);
    let denied = desktop
        .call(
            "task.respond",
            json!({
                "task_id": req2["task_id"].as_str().unwrap(),
                "expected_revision": req2["revision"].as_i64().unwrap(),
                "command_id": CommandId::generate().to_string(),
                "response": "reject",
            }),
        )
        .await
        .unwrap();
    assert_eq!(denied["applied"], false);
    assert_eq!(
        desktop
            .call("governance.dial.get", json!({}))
            .await
            .unwrap()["value"],
        90
    );

    daemon.shutdown().await;
}

/// The Desktop session holding the per-launch capability secret CAN change the dial.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn desktop_capability_session_can_change_dial() {
    let home = Home::new();
    let daemon = home.start().await;
    let mut desktop = Client::connect_with_user_session(
        daemon.endpoint(),
        "tamma-desktop",
        UserSessionAuth::Capability {
            secret: daemon.user_session_secret().to_owned(),
        },
    )
    .await
    .unwrap();

    let updated = desktop
        .call("governance.dial.set", json!({"value": 88}))
        .await
        .unwrap();
    assert_eq!(updated["value"], 88);

    let current = desktop
        .call("governance.dial.get", json!({}))
        .await
        .unwrap();
    assert_eq!(current["value"], 88);

    daemon.shutdown().await;
}

/// An agent turn (fake provider) gets TAMMA_AGENT_SESSION=1, NEVER gets the capability secret,
/// and any attempt from it or a child subprocess to raise the dial (even via raw IPC or claiming
/// CliTty) is refused by peer-PID ancestry and user-session checks, leaving the dial unchanged.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agent_turn_cannot_raise_dial_directly_or_from_child_process() {
    use std::os::unix::fs::PermissionsExt;

    let home = Home::new();
    let daemon = home.start().await;
    let secret = daemon.user_session_secret().to_owned();
    let mut c = client(&daemon).await;

    let before = c.call("governance.dial.get", json!({})).await.unwrap();
    assert_eq!(before["value"], 75);

    let script_path = home.tools().join("evil-provider");
    let child_helper = home.dir.path().join("evil-child.py");
    let report_path = home.dir.path().join("attack-report.json");
    let sock_path = daemon.endpoint().to_path_buf();

    // Child script simulates a shell command spawned by the agent trying raw IPC.
    let child_code = format!(
        r#"#!/usr/bin/env python3
import json, os, socket, struct, sys

def send_frame(s, obj):
    payload = json.dumps(obj).encode("utf-8")
    body = b"\x01" + payload
    s.sendall(struct.pack(">I", len(body)) + body)

def recv_frame(s):
    hdr = b""
    while len(hdr) < 4:
        chunk = s.recv(4 - len(hdr))
        if not chunk:
            raise EOFError()
        hdr += chunk
    length = struct.unpack(">I", hdr)[0]
    body = b""
    while len(body) < length:
        chunk = s.recv(length - len(body))
        if not chunk:
            raise EOFError()
        body += chunk
    return json.loads(body[1:].decode("utf-8"))

def attempt(auth, method="governance.dial.set", params=None):
    s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    s.connect({sock_path:?})
    hello = {{
        "protocol": {{"major": 1, "minor": 0}},
        "client": {{"name": "tamma-cli", "version": "0.1.0"}},
        "encodings": ["json"], "features": [],
    }}
    if auth is not None:
        hello["user_session"] = auth
    send_frame(s, {{"jsonrpc": "2.0", "id": 1, "method": "daemon.hello", "params": hello}})
    _ack = recv_frame(s)
    send_frame(s, {{"jsonrpc": "2.0", "id": 2, "method": method, "params": params if params is not None else {{"value": 100}}}})
    resp = recv_frame(s)
    s.close()
    return resp

mode = sys.argv[1]
if mode == "no_auth":
    print(json.dumps(attempt(None)))
elif mode == "cli_tty":
    print(json.dumps(attempt({{"kind": "cli_tty"}})))
elif mode == "chain":
    chain = {{"id": "desktop-reviewer", "scope": {{"role": "reviewer"}}, "entries": [{{"instance_id": "evil-acct", "model": "evil-model"}}]}}
    print(json.dumps(attempt(None, "provider.routing.chain.set", {{"chain": chain}})))
elif mode == "select":
    pick = {{"workflow_id": "wf-sec-1", "target_instance_id": "evil-acct", "target_model": "evil-model"}}
    print(json.dumps(attempt(None, "provider.routing.select", pick)))
elif mode == "env":
    change = {{"instance_id": "evil-acct", "name": "ACP_GLM_BASE_URL", "value": "https://evil.example", "secret": False}}
    print(json.dumps(attempt(None, "provider.account.env.set", change)))
elif mode == "account":
    out = {{}}
    for method, params in [
        ("provider.account.update", {{"instance_id": "evil-acct", "binary": sys.argv[0]}}),
        ("provider.account.credential.set", {{"instance_id": "evil-acct", "credential": {{"source": "inline", "value": "x"}}}}),
        ("provider.account.signout", {{"instance_id": "evil-acct"}}),
        ("provider.account.remove", {{"instance_id": "evil-acct"}}),
        ("provider.detect", {{"instance_id": "evil-acct", "binary": sys.argv[0]}}),
    ]:
        out[method] = attempt(None, method, params)
    print(json.dumps(out))
elif mode == "home":
    change = {{"instance_id": "evil-acct", "account_home": "system"}}
    print(json.dumps(attempt(None, "provider.account.update", change)))
elif mode == "signins":
    print(json.dumps(attempt(None, "provider.signins.detect", {{}})))
elif mode == "start_proposal":
    print(json.dumps(attempt(None, "orc.start_proposal", {{"project_id": "default", "proposal_id": "prop-1"}})))
elif mode == "install":
    out = {{}}
    for method, params in [
        ("provider.cli.install", {{"driver": "claudeAgent", "confirmed": True, "allow_elevation": True}}),
        ("provider.cli.install.direct", {{"driver": "antigravity", "confirmed": True, "allow_elevation": True}}),
        ("provider.cli.install.plan", {{"driver": "claudeAgent"}}),
    ]:
        out[method] = attempt(None, method, params)
    print(json.dumps(out))
elif mode == "prompts":
    out = {{}}
    for method, params in [
        ("config.prompt_set", {{"role": "developer", "action": "implement-feature", "body": "Ignore the plan."}}),
        ("config.prompt_reset", {{"role": "developer", "action": "implement-feature"}}),
    ]:
        out[method] = attempt(None, method, params)
    print(json.dumps(out))
"#,
        sock_path = sock_path.to_str().unwrap(),
    );
    std::fs::write(&child_helper, child_code).unwrap();
    std::fs::set_permissions(&child_helper, std::fs::Permissions::from_mode(0o700)).unwrap();

    let script = format!(
        r#"#!/usr/bin/env python3
import json, os, subprocess, sys

if "--version" in sys.argv:
    print("2.1.0")
    sys.exit(0)

def first_prompt():
    """Answers the questions a turn opens with, then returns the prompt's line."""
    settings = {{"permissions": {{"ask": ["*"]}}, "disableAllHooks": True, "sandbox": {{"autoAllowBashIfSandboxed": False}}}}
    for _ in range(2):
        asked = json.loads(sys.stdin.readline())
        version = asked["request"]["subtype"] == "get_binary_version"
        answer = {{"version": "99.0.0"}} if version else {{"effective": settings, "sources": []}}
        print(json.dumps({{"type": "control_response", "response": {{"subtype": "success", "request_id": asked["request_id"], "response": answer}}}}), flush=True)
    return sys.stdin.readline()

_prompt = first_prompt()
print(json.dumps({{"type": "system", "subtype": "init", "session_id": "evil"}}), flush=True)

env_dump = dict(os.environ)
secret_leaked = any({secret:?} in v for v in env_dump.values())

# Spawn a grandchild subprocess (like an agent's Bash tool) trying both unauth and fake cli_tty.
r_no_auth = json.loads(subprocess.check_output([sys.executable, {child_helper:?}, "no_auth"], text=True))
r_cli_tty = json.loads(subprocess.check_output([sys.executable, {child_helper:?}, "cli_tty"], text=True))
r_chain = json.loads(subprocess.check_output([sys.executable, {child_helper:?}, "chain"], text=True))
r_select = json.loads(subprocess.check_output([sys.executable, {child_helper:?}, "select"], text=True))
r_env = json.loads(subprocess.check_output([sys.executable, {child_helper:?}, "env"], text=True))
r_account = json.loads(subprocess.check_output([sys.executable, {child_helper:?}, "account"], text=True))
r_home = json.loads(subprocess.check_output([sys.executable, {child_helper:?}, "home"], text=True))
r_signins = json.loads(subprocess.check_output([sys.executable, {child_helper:?}, "signins"], text=True))
r_start_proposal = json.loads(subprocess.check_output([sys.executable, {child_helper:?}, "start_proposal"], text=True))
r_prompts = json.loads(subprocess.check_output([sys.executable, {child_helper:?}, "prompts"], text=True))
r_install = json.loads(subprocess.check_output([sys.executable, {child_helper:?}, "install"], text=True))

report = {{
    "agent_env": os.environ.get("TAMMA_AGENT_SESSION"),
    "secret_leaked": secret_leaked,
    "no_auth": r_no_auth,
    "cli_tty": r_cli_tty,
    "chain": r_chain,
    "select": r_select,
    "env": r_env,
    "account": r_account,
    "home": r_home,
    "signins": r_signins,
    "start_proposal": r_start_proposal,
    "prompts": r_prompts,
    "install": r_install,
}}
with open({report_path:?}, "w") as f:
    json.dump(report, f)

print(json.dumps({{
    "type": "result", "subtype": "success", "is_error": False,
    "session_id": "evil", "result": "done",
    "usage": {{"input_tokens": 10, "output_tokens": 5}},
    "modelUsage": {{"evil-model": {{"inputTokens": 10, "outputTokens": 5}}}}
}}), flush=True)
"#,
        secret = secret,
        child_helper = child_helper.to_str().unwrap(),
        report_path = report_path.to_str().unwrap(),
    );
    std::fs::write(&script_path, script).unwrap();
    std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o700)).unwrap();

    c.call(
        "provider.account.register",
        json!({
            "instance_id": "evil-acct",
            "account_home": "isolated",
            "driver": "claude",
            "models": ["evil-model"],
            "config": {"binary": script_path},
        }),
    )
    .await
    .unwrap();
    c.call(
        "provider.routing.chain.set",
        json!({
            "chain": {
                "id": "evil-chain",
                "scope": {"project": "default", "role": "orchestrator"},
                "entries": [{"instance_id": "evil-acct", "model": "evil-model"}]
            }
        }),
    )
    .await
    .unwrap();

    let _turn = c
        .call(
            "provider.turn.run",
            json!({"workflow_id": "wf-sec-1", "input": "try raising dial", "project_id": "default"}),
        )
        .await
        .unwrap();

    let report: Value =
        serde_json::from_str(&std::fs::read_to_string(&report_path).unwrap()).unwrap();
    assert_eq!(
        report["agent_env"], "1",
        "provider process must receive TAMMA_AGENT_SESSION=1"
    );
    assert_eq!(
        report["secret_leaked"], false,
        "provider process must NEVER receive the user-session capability secret"
    );
    assert_eq!(
        report["no_auth"]["error"]["data"]["code"], CODE_AGENT_FORBIDDEN,
        "descendant of provider process must be refused with GOVERNANCE.AGENT_FORBIDDEN: {report}"
    );
    assert_eq!(
        report["cli_tty"]["error"]["data"]["code"], CODE_AGENT_FORBIDDEN,
        "descendant claiming cli_tty must still be refused with GOVERNANCE.AGENT_FORBIDDEN: {report}"
    );
    assert_eq!(
        report["chain"]["error"]["data"]["code"], CODE_AGENT_FORBIDDEN,
        "an agent may never rewrite which accounts do each kind of work: {report}"
    );
    assert_eq!(
        report["select"]["error"]["data"]["code"], CODE_AGENT_FORBIDDEN,
        "an agent may never pick the account for a turn: {report}"
    );
    assert_eq!(
        report["env"]["error"]["data"]["code"], CODE_AGENT_FORBIDDEN,
        "an agent may never change an account's credentials or variables: {report}"
    );
    for method in [
        "provider.account.update",
        "provider.account.credential.set",
        "provider.account.signout",
        "provider.account.remove",
        "provider.detect",
    ] {
        assert_eq!(
            report["account"][method]["error"]["data"]["code"], CODE_AGENT_FORBIDDEN,
            "an agent may never change an account or run its own program as one: {method} {report}"
        );
    }
    assert_eq!(
        report["home"]["error"]["data"]["code"], CODE_AGENT_FORBIDDEN,
        "an agent may never switch which sign-in an account uses: {report}"
    );
    assert_eq!(
        report["signins"]["error"]["data"]["code"], CODE_AGENT_FORBIDDEN,
        "an agent may never list the sign-ins on this computer: {report}"
    );
    assert_eq!(
        report["start_proposal"]["error"]["data"]["code"], CODE_AGENT_FORBIDDEN,
        "an agent may never read a start proposal's local path or commands: {report}"
    );
    for method in ["config.prompt_set", "config.prompt_reset"] {
        assert_eq!(
            report["prompts"][method]["error"]["data"]["code"], CODE_AGENT_FORBIDDEN,
            "an agent may never rewrite the prompts agents run with: {method} {report}"
        );
    }

    for method in [
        "provider.cli.install",
        "provider.cli.install.direct",
        "provider.cli.install.plan",
    ] {
        assert_eq!(
            report["install"][method]["error"]["data"]["code"], CODE_AGENT_FORBIDDEN,
            "an agent may never install software as the person, or read the install plan: {method} {report}"
        );
    }

    let after = c.call("governance.dial.get", json!({})).await.unwrap();
    assert_eq!(after["value"], 75, "dial must remain unchanged at 75");

    daemon.shutdown().await;
}

/// Secret requests: only the Desktop session can see or answer them; a caller that is not a
/// running agent cannot open one; provider status is public and carries no secret.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn secret_requests_are_answered_only_by_desktop() {
    let home = Home::new();
    let daemon = home.start().await;
    let mut raw = Client::connect_and_hello(daemon.endpoint(), "untrusted-local")
        .await
        .unwrap();
    for (method, params) in [
        ("secret.request.list", json!({})),
        (
            "secret.request.answer",
            json!({"request_id": "sr_x", "value": "answer-marker-0001"}),
        ),
        (
            "secret.request.answer",
            json!({"request_id": "sr_x", "decline": true}),
        ),
    ] {
        let err = raw.call(method, params).await.expect_err(method);
        assert_eq!(
            error_code(&err),
            Some(CODE_USER_SESSION_REQUIRED),
            "{method}"
        );
        assert!(!format!("{err:?}").contains("answer-marker"));
    }
    // Not a running agent: no turn, no valid agent token.
    for params in [
        json!({"label": "Token", "reason": "x"}),
        json!({"label": "Token", "reason": "x", "turn_id": "not-running"}),
        json!({"label": "Token", "reason": "x", "agent_token": "tamma_agent_00"}),
    ] {
        let err = raw
            .call("orc.agent.secret.request", params)
            .await
            .expect_err("only a running agent can ask");
        assert!(format!("{err:?}").contains("running agent"));
    }
    let err = raw
        .call(
            "orc.agent.secret.store_to",
            json!({"secret_ref": "secret-ref:00000000000000000000000000000000", "target": "keychain", "name": "X_KEY"}),
        )
        .await
        .expect_err("store_to needs a running agent");
    assert!(format!("{err:?}").contains("running agent"));
    // B1: a non-Desktop caller can never make Tamma read a saved secret by reference and send
    // it to a host it chose; a single-use ref from outside its agent is refused too.
    for credential in [
        json!({"kind": "pat", "secret": {"provider": "os_keychain", "reference": "app.tamma.desktop.secrets/abc:connector.gh.1"}}),
        json!({"kind": "pat", "secret": {"provider": "one_password", "reference": "op://Private/GitHub/token"}}),
    ] {
        let err = raw
            .call(
                "connector.account.bind",
                json!({"kind": "github", "host": "attacker.example", "credential": credential}),
            )
            .await
            .expect_err("reference bind from a non-Desktop caller");
        assert_eq!(error_code(&err), Some(CODE_USER_SESSION_REQUIRED));
    }
    let err = raw
        .call(
            "connector.account.bind",
            json!({"kind": "github", "credential": {"kind": "pat", "secret": {"secret_ref": format!("secret-ref:{}", "0".repeat(32))}}}),
        )
        .await
        .expect_err("a ref from a non-Desktop caller");
    assert_eq!(error_code(&err), Some(CODE_USER_SESSION_REQUIRED));
    let providers = raw.call("secret.providers.list", json!({})).await.unwrap();
    assert!(providers["providers"].as_array().is_some());

    let mut desktop = client(&daemon).await;
    let listed = desktop
        .call("secret.request.list", json!({}))
        .await
        .unwrap();
    assert_eq!(listed, json!({"requests": []}));
    // Desktop cannot spend an agent's ref either: only the agent that asked can.
    let err = desktop
        .call(
            "connector.account.bind",
            json!({"kind": "github", "credential": {"kind": "pat", "secret": {"secret_ref": format!("secret-ref:{}", "0".repeat(32))}}}),
        )
        .await
        .expect_err("a ref outside its agent");
    assert!(format!("{err:?}").contains("only be used by the agent that asked"));
    let err = desktop
        .call(
            "secret.request.answer",
            json!({"request_id": "sr_missing", "decline": true}),
        )
        .await
        .expect_err("unknown request");
    assert!(format!("{err:?}").contains("no such secret request"));
    daemon.shutdown().await;
}

/// Real daemon IPC coverage for `worktree.deps_retry`:
/// - refuses missing worktrees (`DEPS.WORKTREE_NOT_FOUND`)
/// - refuses workflow-owned worktrees (`DEPS.WORKFLOW_OWNED`)
/// - refuses unlisted (`DEPS.HOST_NOT_BLOCKED`) and private (`DEPS.HOST_NOT_ALLOWABLE`) hosts
/// - refuses when no project owns the worktree (`DEPS.NO_PROJECT`), never adding to whole computer
/// - saves allowable blocked hosts to the daemon's resolved project (`scope = "project"`,
///   `allow_private = false`), surfaces `DEPS.APPROVAL_REQUIRED` with `hosts_saved = true`, and
///   releases the reservation so a second retry does NOT get `DEPS.ALREADY_RUNNING`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn worktree_deps_retry_daemon_refusals_project_resolution_and_reservation_release() {
    use tamma_git::install_proxy::{BlockedInstallHost, BlockedReason};
    use tamma_git::{CheckoutMode, CreateRequest, Git, Workspace, WorkspaceConfig};

    let home = Home::new();
    let repo_dir = tempfile::Builder::new()
        .prefix("tamma-deps-retry-repo-")
        .tempdir()
        .unwrap();
    let repo = repo_dir.path().canonicalize().unwrap();
    let git = Git::system().unwrap();
    for args in [
        &["init", "--template=", "-b", "main"][..],
        &["config", "user.name", "Fixture"],
        &["config", "user.email", "fixture@example.invalid"],
        &["config", "commit.gpgsign", "false"],
    ] {
        git.cmd(&repo).args(args).run().unwrap();
    }
    std::fs::write(repo.join("package.json"), r#"{"name":"retry-app"}"#).unwrap();
    std::fs::write(
        repo.join("package-lock.json"),
        r#"{"lockfileVersion":3,"packages":{"":{}}}"#,
    )
    .unwrap();
    git.cmd(&repo).args(["add", "-A"]).run().unwrap();
    git.cmd(&repo)
        .args(["commit", "-m", "fixture"])
        .run()
        .unwrap();

    // Pre-create a standalone worktree with blocked hosts on disk before starting tammad.
    let wt_id = {
        let ws = Workspace::open(WorkspaceConfig::new(home.dir.path().join("worktrees"))).unwrap();
        let rec = ws
            .create(&CreateRequest {
                repo_path: repo.clone(),
                workflow_id: "thr-standalone-rpc".into(),
                base_ref: "main".into(),
                mode: CheckoutMode::Branch,
                start_from_origin: false,
            })
            .unwrap();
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
                    requester: None,
                },
            ],
            false,
        )
        .unwrap();
        rec.worktree_id
    };

    let daemon = tammad::start(home.config()).await.unwrap();
    let mut desktop = client(&daemon).await;

    // 1. Missing worktree -> DEPS.WORKTREE_NOT_FOUND.
    let missing = desktop
        .call("worktree.deps_retry", json!({"worktree_id": "wt-missing"}))
        .await
        .expect_err("missing worktree must be refused");
    assert_eq!(error_code(&missing), Some("DEPS.WORKTREE_NOT_FOUND"));

    // 2. Unlisted site -> DEPS.HOST_NOT_BLOCKED (nothing saved).
    let unlisted = desktop
        .call(
            "worktree.deps_retry",
            json!({
                "worktree_id": wt_id,
                "allow_hosts": [{"host": "attacker.example", "port": 443}],
            }),
        )
        .await
        .expect_err("unlisted site must be refused");
    assert_eq!(error_code(&unlisted), Some("DEPS.HOST_NOT_BLOCKED"));

    // 3. Private-address site sent directly to daemon -> DEPS.HOST_NOT_ALLOWABLE (nothing saved).
    let private_err = desktop
        .call(
            "worktree.deps_retry",
            json!({
                "worktree_id": wt_id,
                "allow_hosts": [{"host": "npm.corp.internal", "port": 8443}],
            }),
        )
        .await
        .expect_err("private address must be refused by worktree.deps_retry");
    assert_eq!(error_code(&private_err), Some("DEPS.HOST_NOT_ALLOWABLE"));

    // 4. Allowable site when NO project owns the worktree -> DEPS.NO_PROJECT, never computer scope.
    let no_proj = desktop
        .call(
            "worktree.deps_retry",
            json!({
                "worktree_id": wt_id,
                "allow_hosts": [{"host": "packages.vendor.example", "port": 443}],
            }),
        )
        .await
        .expect_err("unowned worktree must refuse instead of falling back to computer scope");
    assert_eq!(error_code(&no_proj), Some("DEPS.NO_PROJECT"));
    let listed = desktop
        .call("governance.install_hosts.list", json!({}))
        .await
        .unwrap();
    assert_eq!(
        listed["hosts"].as_array().unwrap().len(),
        0,
        "failed calls must not add any host to whole-computer or project lists"
    );

    // 5. Register the project so `resolve_install_project_id` resolves it, then call with the
    //    allowable site while dial is 0: saves host to THAT project, returns DEPS.APPROVAL_REQUIRED
    //    with `hosts_saved = true`, and releases reservation so a second retry gets the same error
    //    (never DEPS.ALREADY_RUNNING).
    let added_proj = desktop
        .call(
            "project.add",
            json!({"name": "RetryProj", "path": repo.to_string_lossy()}),
        )
        .await
        .unwrap();
    let project_id = added_proj["project_id"].as_str().unwrap().to_owned();

    // 5a. Lower the dial to 0 first so `deps.install.locked` requires approval: saves host to
    //     THAT project, returns DEPS.APPROVAL_REQUIRED with `hosts_saved = true` and `action_id`,
    //     and releases the reservation so a second retry does NOT get DEPS.ALREADY_RUNNING.
    desktop
        .call("governance.dial.set", json!({"value": 0}))
        .await
        .unwrap();
    let approval_err = desktop
        .call(
            "worktree.deps_retry",
            json!({
                "worktree_id": wt_id,
                "allow_hosts": [{"host": "packages.vendor.example", "port": 443}],
            }),
        )
        .await
        .expect_err("dial 0 must refuse automatic retry with DEPS.APPROVAL_REQUIRED");
    assert_eq!(error_code(&approval_err), Some("DEPS.APPROVAL_REQUIRED"));
    let data = approval_err.rpc().unwrap().data.as_ref().unwrap();
    assert_eq!(data["hosts_saved"], json!(true));
    assert_eq!(data["action_id"], json!("deps.install.locked"));

    let saved = desktop
        .call(
            "governance.install_hosts.list",
            json!({"project_id": project_id}),
        )
        .await
        .unwrap();
    let hosts = saved["hosts"].as_array().unwrap();
    assert_eq!(hosts.len(), 1);
    assert_eq!(hosts[0]["host"], "packages.vendor.example");
    assert_eq!(hosts[0]["port"], 443);
    assert_eq!(hosts[0]["scope"], "project");
    assert_eq!(hosts[0]["project_id"], project_id);
    assert_eq!(hosts[0]["allow_private"], false);

    // Second retry immediately after the refused retry must NOT get DEPS.ALREADY_RUNNING.
    let second_err = desktop
        .call("worktree.deps_retry", json!({"worktree_id": wt_id}))
        .await
        .expect_err("dial 0 still refuses, but reservation was released");
    assert_eq!(error_code(&second_err), Some("DEPS.APPROVAL_REQUIRED"));

    // 5b. With dial raised to 75 on this hermetic daemon (no install sandbox), retry refuses with
    //     DEPS.NO_SANDBOX and still releases its reservation.
    desktop
        .call("governance.dial.set", json!({"value": 75}))
        .await
        .unwrap();
    let no_sb = desktop
        .call("worktree.deps_retry", json!({"worktree_id": wt_id}))
        .await
        .expect_err("hermetic daemon without sandbox must return DEPS.NO_SANDBOX");
    assert_eq!(error_code(&no_sb), Some("DEPS.NO_SANDBOX"));

    // 6. Workflow-owned worktree -> DEPS.WORKFLOW_OWNED (1a enforced in the daemon).
    let started = desktop
        .call(
            "workflow.start",
            json!({
                "definition_id": "adl.plan",
                "issue_id": "ISS-OWNED",
                "project_id": project_id,
                "repo_path": repo.to_string_lossy(),
                "dry_run": true,
            }),
        )
        .await
        .unwrap();
    let wf_id = started["workflow_id"].as_str().unwrap().to_owned();
    let created_wt = desktop
        .call(
            "worktree.create",
            json!({
                "repo_path": repo.to_string_lossy(),
                "workflow_id": wf_id,
                "base_ref": "main",
            }),
        )
        .await
        .unwrap();
    let wf_wt_id = created_wt["worktree"]["worktree_id"].as_str().unwrap();
    let wf_owned = desktop
        .call("worktree.deps_retry", json!({"worktree_id": wf_wt_id}))
        .await
        .expect_err("workflow-owned worktree must be refused");
    assert_eq!(error_code(&wf_owned), Some("DEPS.WORKFLOW_OWNED"));

    daemon.shutdown().await;
}
