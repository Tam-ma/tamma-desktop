//! `tamma ai …` against a real daemon and a loopback mock Brain: Free mode refuses remote
//! runs locally (exit 4, zero Brain requests), `login` runs the browser sign-in (Wave 16B)
//! against a mock identity portal without any secret reaching the terminal, `login
//! --token-stdin` never needs the value on the command line, and a paid run with
//! sub-workflows completes end to end.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::io::Write as _;
use std::process::Stdio;
use std::time::Duration;

use common::*;
use serde_json::{json, Value};
use tamma_brain_client::mock::MockBrain;
use tamma_brain_client::mock_auth::{MockAuthOptions, MockAuthServer};
use tamma_brain_client::RetryPolicy;

const MARKER: &str = "SENTINEL-cli-91d0-BRIEF";

fn ok(out: &std::process::Output) -> Value {
    assert_eq!(
        code(out),
        0,
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    stdout_json(out)
}

async fn login_stdin(home: &std::path::Path, material: &str) -> std::process::Output {
    let home = home.to_path_buf();
    let material = material.to_owned();
    tokio::task::spawn_blocking(move || {
        let mut child = tamma_cmd(&home, &["ai", "login", "--token-stdin", "--json"])
            .env_remove("TAMMA_SEAT_JWT")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(format!("{material}\n").as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    })
    .await
    .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tamma_ai_free_and_paid_flows() {
    let fixture = "h.e30.s";
    let mock = MockBrain::start(fixture, MARKER).await.unwrap();
    let auth = MockAuthServer::start(mock.ledger().clone(), MockAuthOptions::default())
        .await
        .unwrap();
    let home = Home::new();
    let factory = tamma_providers::drivers::ScriptedFactory::new();
    let mut cfg = tammad::DaemonConfig::new(home.root.clone());
    cfg.providers = tamma_providers::HubConfig {
        providers_dir: home.path().join("providers"),
        factory,
        clock: std::sync::Arc::new(tamma_providers::clock::SystemClock),
        ambient: tamma_providers::AmbientEnv::Fixed(vec![("PATH".into(), "/usr/bin:/bin".into())]),
        default_mcp_servers: Vec::new(),
        secrets: Some(cfg.secrets.clone()),
        env_secrets: std::sync::Arc::new(tamma_providers::env_secrets::NoKeychain),
        sign_in_keychain: std::sync::Arc::new(tamma_providers::sign_ins::NoKeychainItems),
    };
    cfg.brain.url_override = None;
    cfg.brain.auth_url_override = Some(auth.url());
    cfg.brain.login_poll_unit = Duration::from_millis(10);
    cfg.brain.retry = RetryPolicy {
        attempts: 2,
        base: Duration::from_millis(5),
        max: Duration::from_millis(20),
    };
    let brain_dir = cfg.brain.dir.clone();
    let daemon = tammad::start(cfg).await.unwrap();
    let p = home.path();

    let v = ok(&tamma_async(p, &["ai", "status", "--json"]).await);
    assert_eq!(v["command"], "ai.status");
    assert_eq!(v["mode"], "free_basic_local");
    assert_eq!(v["tamma_ai_enabled"], false);
    let human = tamma_async(p, &["ai", "status"]).await;
    assert!(String::from_utf8_lossy(&human.stdout).contains("Tamma AI: OFF"));

    // Point the daemon at the mock (operator config; the CLI never takes a URL with a value
    // that could be confused for a credential).
    let mut c = client(&daemon).await;
    c.call("brain.configure", json!({"brain_url": mock.url()}))
        .await
        .unwrap();

    // ── browser sign-in: `--no-wait` prints the link + code on stderr, `--status` follows ──
    let out = tamma_cmd(p, &["ai", "login", "--no-wait", "--label", "ci", "--json"])
        .env_remove("TAMMA_SEAT_JWT")
        .output()
        .unwrap();
    let v = ok(&out);
    assert_eq!(v["command"], "ai.login");
    assert_eq!(v["status"], "pending");
    let user_code = auth.latest_user_code().unwrap();
    assert_eq!(v["user_code"], user_code.as_str());
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(stderr.contains(&user_code), "{stderr}");
    assert!(stderr.contains(&auth.url()), "{stderr}");
    let v = ok(&tamma_async(p, &["ai", "login", "--status", "--json"]).await);
    assert_eq!(v["status"], "pending");
    assert!(auth.approve_latest());
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let done = loop {
        let v = ok(&tamma_async(p, &["ai", "login", "--status", "--json"]).await);
        if v["status"] != "pending" {
            break v;
        }
        assert!(std::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert_eq!(done["status"], "completed", "{done}");
    assert_eq!(done["device_registered"], false, "Tamma AI is still off");
    let human = tamma_async(p, &["ai", "login", "--status"]).await;
    assert!(String::from_utf8_lossy(&human.stdout).contains("signed in to Tamma Desktop"));
    let v = ok(&tamma_async(p, &["ai", "logout", "--json"]).await);
    assert_eq!(v["revoked"], true);
    assert_eq!(v["signed_in"], false);

    // ── blocking `login` waits for the approval in the browser ──────────────────────────
    let home_path = p.to_path_buf();
    let waiter = tokio::task::spawn_blocking(move || {
        tamma_cmd(&home_path, &["ai", "login", "--json"])
            .env_remove("TAMMA_SEAT_JWT")
            .output()
            .unwrap()
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while auth.device_codes().len() < 2 {
        assert!(std::time::Instant::now() < deadline, "login never started");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(auth.approve_latest());
    let out = waiter.await.unwrap();
    let v = ok(&out);
    assert_eq!(v["status"], "completed");
    let mut secrets = auth.device_codes();
    secrets.extend(auth.minted_seats());
    secrets.extend(auth.minted_refresh());
    for sec in &secrets {
        assert!(!String::from_utf8_lossy(&out.stdout).contains(sec.as_str()));
        assert!(!String::from_utf8_lossy(&out.stderr).contains(sec.as_str()));
    }
    ok(&tamma_async(p, &["ai", "logout", "--json"]).await);

    let v = ok(&login_stdin(p, fixture).await);
    assert_eq!(v["command"], "ai.login");
    assert_eq!(v["signed_in"], true);
    assert!(!v.to_string().contains(fixture));

    // Free mode: exit 4 (auth/entitlement) and zero Brain requests.
    let out = tamma_async(
        p,
        &[
            "ai",
            "run",
            "start",
            "feature.v1",
            "--title",
            "Fix",
            "--json",
        ],
    )
    .await;
    assert_eq!(code(&out), 4, "{}", String::from_utf8_lossy(&out.stdout));
    let err = stdout_json(&out);
    assert_eq!(err["error"]["daemonCode"], "ENTITLEMENT.TAMMA_AI_REQUIRED");
    assert_eq!(mock.request_count(), 0);

    // `brain.configure` is gated behind the Desktop capability session; CLI `ai enable` is refused.
    let cli_enable = tamma_async(p, &["ai", "enable", "--json"]).await;
    assert_eq!(code(&cli_enable), 9);
    assert_eq!(
        stdout_json(&cli_enable)["error"]["daemonCode"],
        "GOVERNANCE.USER_SESSION_REQUIRED"
    );
    let enabled = c
        .call("brain.configure", json!({"tamma_ai_enabled": true}))
        .await
        .unwrap();
    assert_eq!(enabled["mode"], "paid_tamma_ai");
    let reg = tamma_async(p, &["ai", "device", "register", "--label", "ci", "--json"]).await;
    assert_eq!(
        stdout_json(&reg)["error"]["daemonCode"],
        "BRAIN.CONSENT_REQUIRED"
    );
    // A previously registered computer still needs to accept the notice before a CLI run.
    tamma_brain_client::store::BrainStore::open(&brain_dir)
        .unwrap()
        .set_device_registered(true)
        .unwrap();
    let start = tamma_async(
        p,
        &[
            "ai",
            "run",
            "start",
            "feature.v1",
            "--title",
            "Fix",
            "--json",
        ],
    )
    .await;
    assert_eq!(
        stdout_json(&start)["error"]["daemonCode"],
        "BRAIN.CONSENT_REQUIRED"
    );
    assert_eq!(mock.request_count(), 0);
    c.call("brain.workflow_consent", json!({})).await.unwrap();
    let v = ok(&tamma_async(p, &["ai", "device", "register", "--label", "ci", "--json"]).await);
    assert_eq!(v["device_registered"], true);
    let before_ranking = mock.request_count();

    // An account exists but nobody chose it for any kind of work yet: the run refuses before
    // contacting Tamma AI and says where to choose them.
    c.call(
        "provider.account.register",
        json!({"instance_id": "work", "driver": "claude", "account_home": "isolated", "models": ["opus"]}),
    )
    .await
    .unwrap();
    let unranked = tamma_async(p, &["ai", "run", "start", "feature.v1", "--title", "Fix"]).await;
    assert_ne!(code(&unranked), 0);
    let said = String::from_utf8_lossy(&unranked.stderr);
    assert!(
        said.contains("Settings → AI accounts → Roles") && said.contains("missing: orchestrator"),
        "{said}"
    );
    assert_eq!(mock.request_count(), before_ranking);
    let roles: Vec<Value> = tamma_providers::roles::CanonicalRole::ALL
        .iter()
        .map(|r| json!({"role": r.as_str(), "entries": [{"instance_id": "work", "model": ""}]}))
        .collect();
    c.call("provider.roles.set", json!({"roles": roles}))
        .await
        .unwrap();

    // Without a registered project folder, `tamma ai run start` fails closed with a plain
    // message and non-zero exit code (exit 8 / `BRAIN.NO_WORKSPACE`).
    let no_project = tamma_async(
        p,
        &[
            "ai",
            "run",
            "start",
            "feature.v1",
            "--title",
            "Fix without project",
            "--wait",
        ],
    )
    .await;
    assert_eq!(
        code(&no_project),
        8,
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&no_project.stdout),
        String::from_utf8_lossy(&no_project.stderr)
    );
    let no_project_out = String::from_utf8_lossy(&no_project.stdout);
    assert!(
        no_project_out.contains("Choose a project folder"),
        "expected plain project-folder message, got: {no_project_out}"
    );
    let list = ok(&tamma_async(p, &["ai", "run", "list", "--json"]).await);
    assert_eq!(list["runs"][0]["last_error_code"], "BRAIN.NO_WORKSPACE");

    // Register a project folder so the paid run executes inside a project root.
    let repo = home.dir.path().join("project");
    std::fs::create_dir_all(&repo).unwrap();
    for args in [
        &["init", "-b", "main"][..],
        &["config", "user.name", "Test"][..],
        &["config", "user.email", "test@example.com"][..],
    ] {
        let out = std::process::Command::new("git")
            .current_dir(&repo)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{:?}", out);
    }
    std::fs::write(repo.join("README.md"), "hello\n").unwrap();
    for args in [&["add", "."][..], &["commit", "-m", "init"][..]] {
        let out = std::process::Command::new("git")
            .current_dir(&repo)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{:?}", out);
    }
    c.call("project.add", json!({"path": repo})).await.unwrap();
    // Unattended, with no confirmed test command: nobody can answer the card, so the run
    // ends not done (exit 8) before anything is sent.
    let before_unattended = mock.request_count();
    let unattended = tamma_async(
        p,
        &[
            "ai",
            "run",
            "start",
            "feature.v1",
            "--title",
            "Fix",
            "--wait",
            "--no-person",
            "--json",
        ],
    )
    .await;
    assert_eq!(
        code(&unattended),
        8,
        "{}",
        String::from_utf8_lossy(&unattended.stdout)
    );
    let v = stdout_json(&unattended);
    assert_eq!(v["status"], "not_done", "{v}");
    assert_eq!(v["failed_checks"], json!(["test_command"]), "{v}");
    assert_eq!(mock.request_count(), before_unattended);
    let human = tamma_async(
        p,
        &[
            "ai",
            "run",
            "start",
            "feature.v1",
            "--title",
            "Fix",
            "--no-person",
        ],
    )
    .await;
    assert_eq!(code(&human), 8);
    assert!(
        String::from_utf8_lossy(&human.stdout).contains("no confirmed test command"),
        "{}",
        String::from_utf8_lossy(&human.stdout)
    );
    // The run is done only when Tamma's own check passes on its work: the project's confirmed
    // test command, run in the folder the run worked in.
    c.call(
        "config.set_local",
        json!({"repo_path": repo, "scope": "runtime", "path": "project.test_command", "value": ["git", "diff", "--check"]}),
    )
    .await
    .unwrap();

    // `feature.v1` and `await-human.v1` in `MockBrain` are synthetic non-delivering fixtures
    // (plan + sub-workflow fan-out / human wait, with no review or merge stages). Under
    // workflow-backed `brain.run.start`, a run that delivers changes requires a verified review
    // and landing, and any blocked step (such as the default `feature.v1`'s unapproved MCP call)
    // fails completion honestly; pin `delivers_changes: false` and give `feature.v1` a read-only
    // plan turn so these fixtures exercise real CLI fan-out and wait completion after verifying
    // the delivering test-command gate above.
    mock.set_playbook(
        "feature.v1",
        vec![(
            "plan",
            tamma_brain_client::protocol::Role::Planner,
            vec![tamma_brain_client::protocol::ExactCall::ProviderTurn {
                role: tamma_brain_client::protocol::Role::Planner,
                tier: tamma_brain_client::protocol::ModelTier::Balanced,
                allowed_tools: vec!["read".into()],
                max_turns: Some(4),
                skill: None,
                timeout_ms: None,
            }],
        )],
        MARKER,
    );
    mock.set_start_delivers_changes("feature.v1", Some(false));
    mock.set_start_delivers_changes("await-human.v1", Some(false));

    let v = ok(&tamma_async(
        p,
        &[
            "ai",
            "run",
            "start",
            "feature.v1",
            "--title",
            "Fix retry loop",
            "--summary",
            "Backoff never resets",
            "--label",
            "bug",
            "--language",
            "rust",
            "--wait",
            "--json",
        ],
    )
    .await);
    assert_eq!(v["command"], "ai.run.start");
    assert_eq!(v["status"], "completed", "{v}");
    assert_eq!(v["children"].as_array().unwrap().len(), 2);
    // `tamma ai run start` goes through `brain.run.start`, which runs as a workflow row: v2,
    // every capability and the row's context, salted opaque ids only (#1087).
    let starts: Vec<Value> = mock
        .requests()
        .into_iter()
        .filter(|(p, _)| p.ends_with("/workflows/start"))
        .map(|(_, b)| b)
        .collect();
    let cli_start = starts.last().expect("the CLI start");
    assert!(
        cli_start["protocol_version"] == "v2",
        "the CLI start is not v2"
    );
    assert!(
        cli_start["capabilities"]
            == serde_json::to_value(tamma_brain_client::protocol::START_CAPABILITIES).unwrap(),
        "the CLI start does not declare every capability"
    );
    let ctx: tamma_brain_client::protocol::RunContext =
        serde_json::from_value(cli_start["run_context"].clone()).expect("a run_context");
    assert!(ctx.is_bounded(), "the run context is not bounded");
    assert!(ctx.origin == tamma_brain_client::protocol::RunOrigin::Issue);
    let wire = cli_start["run_context"].to_string();
    assert!(
        !wire.contains('/') && !wire.contains('\\'),
        "the run context holds a path"
    );
    for (field, prefix) in [
        ("thread_id", "t-"),
        ("project_id", "p-"),
        ("request_id", "r-"),
    ] {
        assert!(
            cli_start["run_context"][field]
                .as_str()
                .is_some_and(|v| v.starts_with(prefix)),
            "{field} is not a salted id"
        );
    }
    assert!(!v.to_string().contains(MARKER));
    let run_id = v["run_id"].as_str().unwrap().to_owned();

    let v = ok(&tamma_async(p, &["ai", "run", "status", &run_id, "--json"]).await);
    assert_eq!(v["children_completed"], 2);
    let v = ok(&tamma_async(p, &["ai", "run", "list", "--json"]).await);
    assert_eq!(v["count"], 4);
    let v = ok(&tamma_async(p, &["ai", "run", "cancel", &run_id, "--json"]).await);
    assert_eq!(v["cancelled"], false);

    // ── a run paused on a question, answered unattended (benchmark kit) ──────────────────
    let v = ok(&tamma_async(
        p,
        &[
            "ai",
            "run",
            "start",
            "await-human.v1",
            "--title",
            "Pick a plan",
            "--json",
        ],
    )
    .await);
    let paused_id = v["run_id"].as_str().unwrap().to_owned();
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    let pending = loop {
        let v = ok(&tamma_async(p, &["ai", "run", "pending", &paused_id, "--json"]).await);
        if v["count"] == 1 {
            break v;
        }
        assert!(std::time::Instant::now() < deadline, "never paused: {v}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert_eq!(pending["command"], "ai.run.pending");
    assert_eq!(pending["status"], "awaiting_human");
    assert_eq!(pending["pending"][0]["wait_id"], "wait-1");
    let human = tamma_async(p, &["ai", "run", "pending"]).await;
    let shown = String::from_utf8_lossy(&human.stdout);
    assert!(
        shown.contains("wait-1") && shown.contains("approve"),
        "{shown}"
    );
    // Omitting `--answered-by` is a usage error and never contacts the daemon or Brain.
    let missing_by = tamma_async(
        p,
        &[
            "ai", "run", "respond", &paused_id, "wait-1", "approve", "--json",
        ],
    )
    .await;
    assert_eq!(code(&missing_by), 2);
    assert_eq!(mock.count("/v1/workflows/respond"), 0);

    // Only Tamma Desktop answers: the CLI is refused (and an agent session even before the
    // daemon is asked), and the run keeps waiting.
    const ANSWER: &str = "CLI-ANSWER-CANARY smaller plan please";
    let refused = tamma_async(
        p,
        &[
            "ai",
            "run",
            "respond",
            &paused_id,
            "wait-1",
            "approve",
            "--answered-by",
            "user",
            "--json",
        ],
    )
    .await;
    assert_eq!(code(&refused), 9);
    assert_eq!(
        stdout_json(&refused)["error"]["daemonCode"],
        "GOVERNANCE.USER_SESSION_REQUIRED"
    );
    let home_path = p.to_path_buf();
    let id = paused_id.clone();
    let agent = tokio::task::spawn_blocking(move || {
        tamma_cmd(
            &home_path,
            &[
                "ai",
                "run",
                "respond",
                &id,
                "wait-1",
                "approve",
                "--answered-by",
                "user",
                "--json",
            ],
        )
        .env(tamma_core::AGENT_SESSION_ENV, "1")
        .output()
        .unwrap()
    })
    .await
    .unwrap();
    assert_eq!(code(&agent), 9);
    assert_eq!(
        stdout_json(&agent)["error"]["daemonCode"],
        "GOVERNANCE.AGENT_FORBIDDEN"
    );
    assert_eq!(mock.count("/v1/workflows/respond"), 0);
    // A choice that was not offered is refused and the run keeps waiting.
    c.call(
        "brain.run.respond",
        json!({"run_id": paused_id, "wait_id": "wait-1", "choice": "maybe", "answered_by": "user"}),
    )
    .await
    .unwrap_err();
    // Automation may not approve a plan, and `reject` is not the cell's `decline`: both are
    // refused before any request.
    for choice in ["approve", "reject"] {
        c.call(
            "brain.run.respond",
            json!({"run_id": paused_id, "wait_id": "wait-1", "choice": choice,
                   "answer": ANSWER, "answered_by": "auto"}),
        )
        .await
        .unwrap_err();
    }
    assert_eq!(mock.count("/v1/workflows/respond"), 0);
    let v = c
        .call(
            "brain.run.respond",
            json!({"run_id": paused_id, "wait_id": "wait-1", "choice": "reject",
                   "answer": ANSWER, "answered_by": "user"}),
        )
        .await
        .unwrap();
    assert_eq!(v["responded"], true);
    assert!(!v.to_string().contains("CLI-ANSWER-CANARY"));
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    loop {
        let v = ok(&tamma_async(p, &["ai", "run", "status", &paused_id, "--json"]).await);
        if v["status"] == "completed" {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "never resumed: {v}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let responds: Vec<Value> = mock
        .requests()
        .into_iter()
        .filter(|(path, _)| path == "/v1/workflows/respond")
        .map(|(_, body)| body)
        .collect();
    assert_eq!(responds.len(), 1);
    assert_eq!(responds[0]["answer"], ANSWER);
    assert_eq!(responds[0]["answered_by"], "user");
    let v = ok(&tamma_async(p, &["ai", "run", "events", &paused_id, "--json"]).await);
    assert_eq!(v["command"], "ai.run.events");
    let kinds: Vec<&str> = v["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["kind"].as_str())
        .collect();
    assert!(kinds.contains(&"run.resumed"), "{kinds:?}");
    assert!(!v.to_string().contains("CLI-ANSWER-CANARY"));

    let calls = ok(&tamma_async(p, &["ai", "run", "jev-calls", &paused_id, "--json"]).await);
    let expected = c
        .call("decision.jev_calls", json!({"run_id":paused_id}))
        .await
        .unwrap();
    assert!(expected["calls"].is_array());
    assert!(expected["totals"].is_object());
    assert_eq!(calls["calls"], expected["calls"]);
    assert_eq!(calls["totals"], expected["totals"]);
    let revoke = tamma_async(
        p,
        &[
            "ai",
            "device",
            "revoke",
            "--device-id",
            "unused-device",
            "--json",
        ],
    )
    .await;
    let revoked = ok(&revoke);
    assert_eq!(revoked["device_id"], "unused-device");
    assert_eq!(revoked["revoked"], false);
    assert_eq!(revoked["this_device"], false);
    assert!(mock
        .requests()
        .iter()
        .any(|(path, body)| path == "/v1/devices/revoke" && body["device_id"] == "unused-device"));

    let cli_disable = tamma_async(p, &["ai", "disable", "--json"]).await;
    assert_eq!(code(&cli_disable), 9);
    assert_eq!(
        stdout_json(&cli_disable)["error"]["daemonCode"],
        "GOVERNANCE.USER_SESSION_REQUIRED"
    );
    let disabled = c
        .call("brain.configure", json!({"tamma_ai_enabled": false}))
        .await
        .unwrap();
    assert_eq!(disabled["mode"], "free_basic_local");
    let v = ok(&tamma_async(p, &["ai", "logout", "--json"]).await);
    assert_eq!(v["signed_in"], false);

    drop(c);
    daemon.shutdown().await;
}
