//! Persist each kind of account, then exercise the same adapter contracts routing consumes.
#![allow(clippy::unwrap_used)]

use serde_json::json;
use tamma_providers::driver::{DriverContext, DriverFactory, Protocol};
use tamma_providers::drivers::OfficialDriverFactory;
use tamma_providers::handoff::{CanonicalRun, HandoffStrategy, Lineage};
use tamma_providers::ids::{Billing, DriverFamily};
use tamma_providers::launch_env::LaunchEnv;
use tamma_providers::profiles::ProfileLayout;
use tamma_providers::registry::{AccountHome, InstanceSpec, Registry};
use tamma_providers::setup::{login_method, LoginMethod};
use tamma_providers::DriverKind;

// The same declaration generates the rows and an exhaustive match. Adding a DriverKind
// requires a corresponding row, including kinds whose wire form carries a string.
macro_rules! cases {
    ($($variant:ident $(($value:literal))? => $expect:expr),+ $(,)?) => {{
        let expected = |kind: &DriverKind| match kind {
            $(DriverKind::$variant $((cases!(@field $value)))? => $expect),+
        };
        [$(DriverKind::$variant $(($value.into()))?),+].map(|kind| {
            let row = expected(&kind);
            (kind, row)
        })
    }};
    (@field $unused:literal) => { _ };
}

#[test]
fn saved_accounts_drive_launch_restrictions_and_context_continuity() {
    use Billing::{Api, Local, Subscription};
    use DriverFamily::{AcpRegistry, ApiKey, LocalCli, LocalInference, SubscriptionCli, Unknown};
    use Protocol::{Acp, AppServerRpc, CliStructured, Http};
    let rows = cases! {
        ClaudeAgent => ("claudeAgent", SubscriptionCli, Subscription, CliStructured, true, None),
        Codex => ("codex", SubscriptionCli, Subscription, AppServerRpc, true, None),
        Antigravity => ("antigravity", SubscriptionCli, Subscription, Acp, true, None),
        OpenCode => ("opencode", LocalCli, Subscription, AppServerRpc, true, None),
        Cursor => ("cursor", LocalCli, Subscription, CliStructured, true, None),
        Gemini => ("gemini", LocalCli, Subscription, CliStructured, true, None),
        Pi => ("pi", LocalCli, Subscription, AppServerRpc, true, None),
        AcpRegistry("kimi-code") => ("acpRegistry:kimi-code", AcpRegistry, Subscription, Acp, true, None),
        AnthropicApi => ("anthropicApi", ApiKey, Api, Http, false, Some("ANTHROPIC_API_KEY")),
        OpenAiApi => ("openaiApi", ApiKey, Api, Http, false, Some("OPENAI_API_KEY")),
        OpenRouter => ("openrouter", ApiKey, Api, Http, false, Some("OPENROUTER_API_KEY")),
        Ollama => ("ollama", LocalInference, Local, Http, false, None),
        LmStudio => ("lmstudio", LocalInference, Local, Http, false, None),
        Unknown("future") => ("future", Unknown, Subscription, CliStructured, false, None),
    };
    for (kind, (wire, family, billing, protocol, resume, key)) in rows {
        let tmp = tempfile::tempdir().unwrap();
        let layout = ProfileLayout::new(tmp.path().to_owned()).unwrap();
        let program = tmp.path().join("antigravity-acp");
        std::fs::write(&program, include_bytes!("../fixtures/matrix_agent.py")).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let mut registry = Registry::default();
        registry
            .create(
                InstanceSpec {
                    instance_id: "Work".into(),
                    driver: wire.into(),
                    account_home: AccountHome::Isolated,
                    models: vec!["test-model".into()],
                    config: Some(json!({"binary":program,"auth_status_args":["fixture-status"],"login_args":["fixture-login"]})),
                    ..Default::default()
                },
                1,
            )
            .unwrap();
        registry
            .create(
                InstanceSpec {
                    instance_id: "Backup".into(),
                    driver: wire.into(),
                    models: vec!["test-model".into()],
                    ..Default::default()
                },
                1,
            )
            .unwrap();
        let persisted: Registry =
            serde_json::from_value(serde_json::to_value(&registry).unwrap()).unwrap();
        check_switch(&persisted, &kind);
        let instance = persisted.get("WORK").unwrap().clone();
        let harness = tamma_providers::drivers::ExtraHarness::from_driver(&kind);
        assert_eq!(
            harness.map(|h| h.driver_kind()),
            (family == LocalCli).then(|| kind.clone())
        );
        let http = tamma_providers::drivers::HttpApi::from_driver(&kind);
        assert_eq!(
            http.map(|h| h.driver_kind()),
            (protocol == Http).then(|| kind.clone())
        );
        let mut signed = instance.clone();
        assert_eq!(signed.identity(), None);
        signed.auth_identity = Some(tamma_providers::registry::AuthIdentity {
            hash: "fixture".to_owned(),
            credential_generation: signed.credential_generation,
        });
        assert_eq!(signed.identity(), Some("fixture"));
        signed.credential_generation += 1;
        assert_eq!(signed.identity(), None);
        assert_eq!(instance.driver, kind);
        assert_eq!(instance.driver.family(), family);
        assert_eq!(instance.billing, billing);
        assert_eq!(instance.models, ["test-model"]);
        assert_eq!(instance.admissible(), family != Unknown);
        let profile = layout.ensure(&instance.instance_id, &kind).unwrap();
        let env = LaunchEnv::build(
            &instance,
            &profile,
            &[
                ("HOME".into(), tmp.path().to_string_lossy().into_owned()),
                ("OPENAI_API_KEY".into(), "ambient-fixture".into()),
            ],
            Some("bound-fixture"),
        );
        for name in ["ANTHROPIC_API_KEY", "OPENAI_API_KEY", "OPENROUTER_API_KEY"] {
            assert_eq!(
                env.get(name),
                key.filter(|k| *k == name).map(|_| "bound-fixture"),
                "{wire}"
            );
        }
        let http = tamma_providers::drivers::HttpApiDriver::for_driver(&kind);
        let peer = tamma_providers::drivers::ExtraHarnessDriver::for_driver(&kind);
        assert_eq!(
            http.map(|d| d.api().driver_kind()),
            (protocol == Http).then(|| kind.clone())
        );
        assert_eq!(
            peer.map(|d| d.harness().driver_kind()),
            (family == LocalCli).then(|| kind.clone())
        );
        let driver = OfficialDriverFactory.driver(&instance);
        let ctx = DriverContext {
            instance,
            env,
            profile_root: profile.root,
            cwd: None,
            mcp_servers: vec![],
            agent_pids: tamma_core::agent_pids::AgentPidRegistry::new(),
            sandbox_write_roots: Vec::new(),
            read_roots: Vec::new(),
            dial: None,
        };
        if protocol == Http {
            check_http_methods(&kind, driver.as_ref(), ctx.clone());
        } else {
            #[cfg(unix)]
            check_cli_methods(&kind, driver.as_ref(), &ctx);
        }
        let credit = driver
            .redeem_reset_credit(&ctx, "fixture-credit", None)
            .unwrap_err();
        assert_eq!(
            credit.kind,
            tamma_providers::driver::ErrorKind::Unsupported,
            "{wire}"
        );
        assert!(
            credit.to_string().contains("reset credits"),
            "{wire}: {credit}"
        );
        check_fallback_options(&kind, &ctx.instance.config);
        let login = match (family, &kind) {
            (ApiKey, _) => LoginMethod::ApiKey,
            (LocalInference, _) => LoginMethod::LocalEndpoint,
            (Unknown, _) => LoginMethod::Manual,
            (AcpRegistry, _) | (_, DriverKind::Antigravity) => LoginMethod::AcpAuthenticate,
            _ => LoginMethod::OfficialCli,
        };
        assert_eq!(login_method(&kind), login, "{wire}");
        assert_eq!(
            driver.probe_runs_model(),
            kind == DriverKind::ClaudeAgent,
            "{wire}"
        );
        assert_eq!(
            driver.catalog_is_builtin(),
            kind == DriverKind::ClaudeAgent,
            "{wire}"
        );
        let caps = driver.capabilities(&ctx);
        assert_eq!(caps.protocol, protocol, "{wire}");
        assert_eq!(
            caps.structured_turns,
            family != Unknown,
            "{wire}: {:?}",
            caps.notes
        );
        assert_eq!(caps.native_resume, resume, "{wire}");
        assert_eq!(caps.handoff_injection, family != Unknown, "{wire}");
        assert!(caps.satisfies(None));
        assert!(caps.satisfies(None), "{wire}: max_turns never excludes");
        // Custom `config.binary` (`matrix_agent.py`) disqualifies ACP drivers from claiming
        // allowlist enforcement (fail closed on custom launch configs).
        let enforces_named = matches!(kind, DriverKind::ClaudeAgent | DriverKind::Codex);
        let enforces_empty = protocol == Http || matches!(kind, DriverKind::ClaudeAgent);
        assert_eq!(caps.satisfies(Some(&[])), enforces_empty, "{wire}");
        assert_eq!(
            caps.satisfies(Some(&["Read".into(), "Grep".into(), "Glob".into()])),
            enforces_named,
            "{wire}"
        );
        if kind == DriverKind::Codex {
            assert!(!caps.satisfies(Some(&["Read".into()])), "{wire}");
            assert!(!caps.satisfies(Some(&["Glob".into()])), "{wire}");
        }

        let mut history = Lineage::new("workflow");
        history.record_run(
            CanonicalRun {
                ordinal: 0,
                instance_id: "Work".into(),
                model: "test-model".into(),
                native_thread_id: Some("session".into()),
                input: "first request".into(),
                output: "earlier result".into(),
                checkpoint_id: None,
                at_ms: 1,
                handoff_id: None,
                interrupted: None,
            },
            1,
            None,
        );
        let handoff = history.plan("switch".into(), "Work", 1, caps.native_resume, 2);
        assert_eq!(
            handoff.strategy,
            if resume {
                HandoffStrategy::None
            } else {
                HandoffStrategy::Full
            },
            "{wire}"
        );
        let prompt = handoff.framed_prompt("next request");
        assert!(prompt.ends_with("next request"));
        assert_eq!(prompt.contains("earlier result"), !resume, "{wire}");
        let reauth = history.plan("reauth".into(), "Work", 2, caps.native_resume, 3);
        assert!(reauth.target_native_thread_id.is_none());
        assert!(reauth.framed_prompt("resume").contains("earlier result"));
    }
}

use tamma_providers::chains::{
    evaluate, ChainConfig, Exclusion, Oracle, ProviderChain, RoutingRequest, SwitchContext,
};
use tamma_providers::registry::ProviderInstance;
use tamma_providers::usage::{PlanLimit, UsageState, WindowKind};

struct Accounts<'a> {
    registry: &'a Registry,
    exhausted: UsageState,
}

impl Oracle for Accounts<'_> {
    fn instance(&self, id: &str) -> Option<&ProviderInstance> {
        self.registry.get(id)
    }

    fn usage(&self, id: &str) -> Option<&UsageState> {
        id.eq_ignore_ascii_case("work").then_some(&self.exhausted)
    }

    fn limits(&self, _: &str) -> &[PlanLimit] {
        &[]
    }
    fn budget(&self, _: &ProviderInstance, _: &str) -> Result<(), String> {
        Ok(())
    }
    fn now_ms(&self) -> i64 {
        10
    }
}

fn check_switch(registry: &Registry, kind: &DriverKind) {
    let mut state = UsageState::new(1);
    state.record_quota_error(
        Some("weekly".into()),
        Some(WindowKind::Weekly),
        None,
        Some(100),
        5,
    );
    let accounts = Accounts {
        registry,
        exhausted: state,
    };
    let chain: ProviderChain = serde_json::from_value(json!({
        "id":"test", "entries":[{"instance_id":"Work", "model":"test-model"},
                                {"instance_id":"Backup","model":"test-model"}]
    }))
    .unwrap();
    let from = registry.get("work").unwrap();
    for exhausted in [false, true] {
        let switch = SwitchContext {
            from,
            from_tier: None,
            exhausted,
            past_threshold: false,
            too_small: false,
        };
        let rows = evaluate(
            &ChainConfig::default(),
            &chain,
            &RoutingRequest::default(),
            &accounts,
            Some(&switch),
        );
        assert_eq!(rows[0].next_eligible_at_ms, Some(100));
        assert!(!rows[0].hard_eligible());
        assert!(rows[0].exclusions.iter().any(|e| matches!(e, Exclusion::QuotaExhausted {window:Some(w),resets_at_ms:Some(100)} if w == "weekly")));
        assert_eq!(
            rows[1].eligible,
            kind.is_known() && (exhausted || from.billing != Billing::Subscription),
            "{kind} exhausted={exhausted}"
        );
    }
}

fn check_fallback_options(kind: &DriverKind, config: &serde_json::Value) {
    use tamma_providers::driver::{
        check_turn_options, model_options, trim_turn_options, TurnOptions,
    };
    let is_claude = kind == &DriverKind::ClaudeAgent;
    let model = if is_claude { "opus" } else { "gpt-5" };
    let supports_effort = matches!(
        kind,
        DriverKind::Codex | DriverKind::OpenAiApi | DriverKind::ClaudeAgent
    );
    let supported = model_options(kind, config, model);
    for choice in ["medium", "unlisted"] {
        let asked = TurnOptions {
            reasoning_effort: Some(choice.into()),
            fast_mode: Some(false),
        };
        let (kept, dropped) = trim_turn_options(&asked, &supported, &str::to_owned);
        let keep_effort = supports_effort && choice == "medium";
        assert_eq!(
            dropped.contains(&"reasoning_effort".to_owned()),
            !keep_effort,
            "{kind}"
        );
        assert_eq!(
            dropped.contains(&"fast_mode".to_owned()),
            !is_claude,
            "{kind}"
        );
        let kept = kept.unwrap_or_default();
        assert_eq!(
            kept.reasoning_effort.as_deref(),
            keep_effort.then_some(choice)
        );
        assert_eq!(kept.fast_mode, is_claude.then_some(false));
        assert!(check_turn_options(&kept, &supported).is_ok());
        assert_eq!(
            check_turn_options(&asked, &supported).is_ok(),
            dropped.is_empty()
        );
    }
}

use tamma_providers::driver::{
    CollectingSink, ErrorKind, HealthStatus, ProviderDriver, TurnControl, TurnEvent,
    TurnExecutionContext, TurnRequest,
};
use tamma_providers::setup::AuthState;

fn check_session_methods(kind: &DriverKind, driver: &dyn ProviderDriver, ctx: &DriverContext) {
    let req = TurnRequest::new("wf", "attempt", "test-model", "hello");
    let sink = std::sync::Arc::new(CollectingSink::new());
    let exec = TurnExecutionContext::new(sink.clone());
    exec.cancel.cancel();
    let err = driver.run_turn_streaming(ctx, &req, &exec).unwrap_err();
    assert_eq!(err.kind, ErrorKind::Cancelled, "{kind}");
    assert!(matches!(sink.events().as_slice(), [TurnEvent::TurnFailed(e)] if e.kind == err.kind));
    let err = driver.fork_session(ctx, &req, &exec).unwrap_err();
    let fork_kind = match kind {
        DriverKind::ClaudeAgent
        | DriverKind::Codex
        | DriverKind::OpenCode
        | DriverKind::Pi
        | DriverKind::Gemini
        | DriverKind::Cursor => ErrorKind::Cancelled,
        _ => ErrorKind::Unsupported,
    };
    assert_eq!(err.kind, fork_kind, "{kind}");
    let rollback = driver.rollback_session(ctx, "fixture-session", 1);
    if kind == &DriverKind::Codex {
        rollback.unwrap();
    } else {
        assert_eq!(rollback.unwrap_err().kind, ErrorKind::Unsupported, "{kind}");
    }
}

fn check_http_methods(kind: &DriverKind, driver: &dyn ProviderDriver, mut ctx: DriverContext) {
    use super::{serve, Canned};
    let catalog = Canned::json(
        200,
        r#"{"data":[{"id":"test-model"}],"models":[{"name":"test-model"}]}"#,
    );
    let local = kind.family() == DriverFamily::LocalInference;
    let usage = match kind {
        DriverKind::OpenRouter => vec![Canned::json(200, r#"{"data":{"limit":100,"usage":37}}"#)],
        DriverKind::Ollama => vec![
            Canned::json(200, r#"{"version":"fixture"}"#),
            Canned::json(200, r#"{"models":[]}"#),
        ],
        _ => vec![catalog.clone()],
    };
    let mut replies = vec![catalog.clone(); usize::from(local) + 3];
    replies.extend(usage.iter().cloned());
    replies.extend(usage);
    replies.push(Canned::json(429, r#"{"error":{"message":"rate limited"}}"#));
    let (base, _requests) = serve(replies);
    ctx.instance.config["base_url"] = json!(base);
    ctx.instance.config["health_probe"] = json!(true);
    let report = driver.health(&ctx);
    assert_eq!(
        report.status,
        if local {
            HealthStatus::Healthy
        } else {
            HealthStatus::Unknown
        },
        "{kind}"
    );
    assert_eq!(
        driver.discover_models(&ctx).unwrap(),
        ["test-model"],
        "{kind}"
    );
    assert_eq!(
        driver.auth_status(&ctx).state,
        if local {
            AuthState::NotNeeded
        } else {
            AuthState::Authenticated
        },
        "{kind}"
    );
    let login = driver.login(&ctx, &TurnControl::new(), &|_| {}).unwrap();
    assert!(login.verified);
    assert_eq!(login.models, ["test-model"]);
    for snap in [driver.probe_usage(&ctx), driver.probe_usage_fresh(&ctx)] {
        let snap = snap.unwrap();
        match kind {
            DriverKind::OpenRouter => assert_eq!(snap.windows[0].used_percent, 37.),
            DriverKind::LmStudio => assert_eq!(snap.runtime.unwrap()["models_available"], 1),
            DriverKind::Ollama => assert_eq!(snap.runtime.unwrap()["version"], "fixture"),
            _ => assert_eq!(
                snap.source,
                tamma_providers::usage::Provenance::PassiveTelemetry
            ),
        }
    }
    let req = TurnRequest::new("wf", "attempt", "test-model", "hello");
    assert_eq!(
        driver.run_turn(&ctx, &req).unwrap_err().kind,
        ErrorKind::RateLimited,
        "{kind}"
    );
    check_session_methods(kind, driver, &ctx);
}

#[cfg(unix)]
fn check_cli_methods(kind: &DriverKind, driver: &dyn ProviderDriver, ctx: &DriverContext) {
    let report = driver.health(ctx);
    assert_eq!(report.status, HealthStatus::Healthy, "{kind}: {report:?}");
    assert_eq!(report.version.as_deref(), Some("fixture 1.0.0"));
    let catalog = driver.discover_models(ctx);
    match kind {
        DriverKind::ClaudeAgent => assert!(catalog.unwrap().contains(&"sonnet".into())),
        DriverKind::Codex => assert_eq!(catalog.unwrap(), ["fixture/first", "fixture/test-model"]),
        DriverKind::Antigravity
        | DriverKind::AcpRegistry(_)
        | DriverKind::Pi
        | DriverKind::OpenCode => assert_eq!(catalog.unwrap(), ["fixture/test-model"], "{kind}"),
        _ => assert_eq!(catalog.unwrap_err().kind, ErrorKind::Unsupported, "{kind}"),
    }
    let status = driver.auth_status(ctx);
    assert_eq!(status.state, AuthState::Authenticated, "{kind}: {status:?}");
    let login = driver.login(ctx, &TurnControl::new(), &|_| {});
    if kind.is_known() {
        assert!(login.unwrap().verified, "{kind}");
    } else {
        assert_eq!(login.unwrap_err().kind, ErrorKind::Unsupported);
    }
    for result in [driver.probe_usage(ctx), driver.probe_usage_fresh(ctx)] {
        match kind {
            DriverKind::ClaudeAgent | DriverKind::Antigravity | DriverKind::Codex => {
                assert_eq!(result.unwrap().windows[0].used_percent, 37.)
            }
            DriverKind::AcpRegistry(_) => {
                assert!(result.unwrap_err().message.contains("sign in to Kimi Code"))
            }
            _ => assert_eq!(result.unwrap_err().kind, ErrorKind::Unsupported),
        }
    }
    let mut req = TurnRequest::new("wf", "attempt", "test-model", "hello");
    if kind.is_known() {
        let out = driver
            .run_turn(ctx, &req)
            .unwrap_or_else(|e| panic!("{kind}: {e}"));
        assert_eq!(out.output, "fixture reply", "{kind}");
    } else {
        assert_eq!(
            driver.run_turn(ctx, &req).unwrap_err().kind,
            ErrorKind::Unsupported
        );
    }
    req.max_turns = Some(1);
    let result = driver.run_turn(ctx, &req);
    if kind.is_known() {
        assert_eq!(result.unwrap().output, "fixture reply", "{kind}");
    } else {
        assert_eq!(result.unwrap_err().kind, ErrorKind::Unsupported, "{kind}");
    }
    req.allowed_tools = Some(vec!["Read".into(), "Grep".into(), "Glob".into()]);
    let restricted_result = driver.run_turn(ctx, &req);
    // In this matrix, every account uses a custom fixture `config.binary` (`matrix_agent.py`),
    // so ACP drivers (`Antigravity` / `kimi-code`) reject custom launch configs for allowlist
    // enforcement and fail closed; Claude and Codex still enforce through their protocols.
    if matches!(kind, DriverKind::ClaudeAgent | DriverKind::Codex) {
        assert_eq!(restricted_result.unwrap().output, "fixture reply", "{kind}");
    } else {
        assert_eq!(
            restricted_result.unwrap_err().kind,
            ErrorKind::Unsupported,
            "{kind}"
        );
    }
    check_session_methods(kind, driver, ctx);
    if matches!(
        kind,
        DriverKind::Antigravity | DriverKind::Codex | DriverKind::AcpRegistry(_)
    ) {
        let request = TurnRequest::new("wf", "refused", "test-model", "hello");
        let fixture = std::path::Path::new(ctx.instance.config["binary"].as_str().unwrap())
            .with_file_name("refuse-method");
        if kind == &DriverKind::Codex {
            for method in ["model/list", "thread/resume", "account/rateLimits/read"] {
                std::fs::write(&fixture, method).unwrap();
                let err = match method {
                    "model/list" => driver.discover_models(ctx).unwrap_err(),
                    "thread/resume" => driver
                        .rollback_session(ctx, "fixture-session", 1)
                        .unwrap_err(),
                    _ => driver.probe_usage_fresh(ctx).unwrap_err(),
                };
                assert_eq!(err.kind, ErrorKind::Unsupported, "{method}: {err}");
            }
        } else {
            std::fs::write(&fixture, "session/set_model").unwrap();
            let err = driver.run_turn(ctx, &request).unwrap_err();
            assert_eq!(err.kind, ErrorKind::Unsupported);
            if kind == &DriverKind::Antigravity {
                std::fs::write(&fixture, "_fixture/quota").unwrap();
                assert_eq!(
                    driver.probe_usage_fresh(ctx).unwrap_err().kind,
                    ErrorKind::Unsupported
                );
            }
        }
    }
}

#[test]
fn scripted_provider_preserves_steering_and_tracks_the_unspent_credit_after_a_lost_reply() {
    use tamma_providers::driver::{McpServerSpec, RedeemOutcome};
    use tamma_providers::drivers::{InteractiveTurn, RedeemMode, ScriptedFactory};

    let (_dir, mut ctx) = super::mk_ctx("codex", json!({}), None);
    let factory = ScriptedFactory::new();
    let account = factory.account(ctx.instance.instance_id.as_str());
    let driver = factory.driver(&ctx.instance);
    ctx.mcp_servers
        .push(McpServerSpec::new("fixture-tools", "fixture"));
    account.next_interactive_turn(InteractiveTurn {
        text_before: "before".into(),
        wait_for_steer: true,
        text_after: " after".into(),
        ..Default::default()
    });
    let (sink, mut execution) = super::collecting();
    execution.steer_channel().send("revise".into()).unwrap();
    let out = driver
        .run_turn_streaming(&ctx, &TurnRequest::new("wf", "a", "m", "input"), &execution)
        .unwrap();
    assert_eq!(out.output, "before [steered: revise] after");
    assert_eq!(account.steers(), ["revise"]);
    assert_eq!(account.mcp_seen(), [vec![String::from("fixture-tools")]]);
    assert!(sink
        .events()
        .iter()
        .any(|event| matches!(event,TurnEvent::TextDelta{text} if text.contains("revise"))));

    account.set_credits(&["first", "second"]);
    account.set_redeem_mode(RedeemMode::TimeoutAfterSpend);
    let lost = driver.redeem_reset_credit(&ctx, "first", None).unwrap_err();
    assert_eq!(lost.kind, ErrorKind::Unavailable);
    assert_eq!(account.credits_remaining(), ["second"]);
    assert_eq!(
        driver.redeem_reset_credit(&ctx, "first", None).unwrap(),
        RedeemOutcome::AlreadyRedeemed
    );
    assert_eq!(account.counters().credits_spent, 1);
}
