//! The full Brain's `desktop-issue-cycle` names its tools in lower case (`read`, `grep`,
//! `glob`, `edit`, `write`, `bash`; `DesktopCyclePolicy` in the Elsa cell). Benchmark
//! 2026-12-14: its plan step (`["read", "grep", "glob"]`) was refused here as an invalid tool
//! allowlist before any provider turn, the cell paused the run for a person on the blocked
//! receipt, and the work sat at "plan" with nothing on screen.

use super::triage_run::{reply, world};
use super::*;
use tamma_brain_client::protocol::{ModelTier, StepDirective};

fn tools(names: &[&str]) -> Vec<String> {
    names.iter().map(|s| (*s).to_owned()).collect()
}

/// The cell's exact plan step, as `DesktopCyclePolicy` builds it.
fn plan_directive() -> StepDirective {
    StepDirective {
        step_id: "plan".into(),
        step_seq: 1,
        stage_id: "plan".into(),
        pack_version: "tamma-elsa@1.0.0".into(),
        workflow_version: "desktop-issue-cycle@5".into(),
        role: Role::Planner,
        recommended_tier: ModelTier::Frontier,
        compiled_brief: "## plan\nWrite an implementation plan.".into(),
        acceptance_checks: vec![],
        exact_calls: vec![ExactCall::ProviderTurn {
            role: Role::Planner,
            tier: ModelTier::Frontier,
            allowed_tools: tools(&["read", "grep", "glob"]),
            max_turns: Some(24),
        }],
        max_retries: 2,
        directive_hash: "0".repeat(64),
        expires_at_ms: 0,
        watermark_id: String::new(),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_full_brains_plan_step_runs_a_provider_turn_with_its_read_tools() {
    let w = world().await;
    w.account
        .next_turn_from(|_| reply(r#"{"tasks":["Sort the list"]}"#.to_owned()));
    let exec = w.executor("acme/gridcalc#112");
    let directive = plan_directive();
    let cancel = tokio_util::sync::CancellationToken::new();
    let ctx = StepContext {
        run_id: "run-full-plan",
        depth: 0,
        directive: &directive,
        cancel: &cancel,
    };
    let call = directive.exact_calls[0].clone();
    let outcome = tokio::task::block_in_place(|| exec.execute(&ctx, &call));
    assert_eq!(
        (outcome.status, outcome.note.as_deref()),
        (CallStatus::Succeeded, None),
        "the plan step never reached a provider"
    );
    let requests = w.account.requests();
    assert_eq!(requests.len(), 1, "one provider turn for the plan step");
    assert_eq!(
        requests[0].allowed_tools.as_deref(),
        Some(&tools(&["Read", "Grep", "Glob"])[..])
    );
    assert_eq!(requests[0].max_turns, Some(24));
}

#[test]
fn the_full_brains_tool_names_map_to_the_same_permissions_as_the_lite_ones() {
    let full = TurnPermissions::for_call(
        Role::Implementer,
        &tools(&["read", "grep", "glob", "edit", "write", "bash"]),
    )
    .expect("the full Brain's implement tools are known");
    assert_eq!(
        full.tools,
        ["Read", "Grep", "Glob", "Edit", "Write", "Bash"]
    );
    assert!(full.write && full.shell && full.tests && full.lint);
    let lite = TurnPermissions::for_call(
        Role::Implementer,
        &tools(&["read_file", "search", "edit_file", "bash"]),
    )
    .unwrap();
    assert_eq!(full.actions, lite.actions);
    assert_eq!(lite.tools, ["Read", "Grep", "Glob", "Edit", "Bash"]);
    // Read-only steps stay read-only: no write, no shell, no implement approval.
    let plan = TurnPermissions::for_call(Role::Planner, &tools(&["read", "grep", "glob"])).unwrap();
    let lite_plan =
        TurnPermissions::for_call(Role::Planner, &tools(&["read_file", "search"])).unwrap();
    assert_eq!(plan.tools, ["Read", "Grep", "Glob"]);
    assert_eq!(lite_plan.tools, ["Read", "Grep", "Glob"]);
    assert!(tamma_providers::tool_allowlist::allows_full_read_set(
        &lite_plan.tools
    ));
    // End-to-end Lite directive -> Codex capability selection check:
    // A Codex-only account (using real `CodexDriver::capabilities`) MUST satisfy Lite's
    // transformed `["read_file", "search"]` -> `["Read", "Grep", "Glob"]` plan directive.
    {
        let tmp = tempfile::tempdir().unwrap();
        let layout =
            tamma_providers::profiles::ProfileLayout::new(tmp.path().join("providers")).unwrap();
        let mut reg = tamma_providers::registry::Registry::default();
        let inst = reg
            .create(
                tamma_providers::registry::InstanceSpec {
                    instance_id: "codex-only".into(),
                    driver: "codex".into(),
                    account: Some("codex-only".into()),
                    account_home: tamma_providers::registry::AccountHome::Isolated,
                    models: vec!["gpt-5".into()],
                    config: Some(json!({"transport": "app_server"})),
                    ..Default::default()
                },
                1,
            )
            .unwrap()
            .clone();
        let profile = layout.ensure(&inst.instance_id, &inst.driver).unwrap();
        let env = tamma_providers::launch_env::LaunchEnv::build(&inst, &profile, &[], None);
        let ctx = tamma_providers::driver::DriverContext {
            instance: inst,
            env,
            profile_root: profile.root,
            cwd: None,
            mcp_servers: Vec::new(),
            agent_pids: tamma_core::agent_pids::AgentPidRegistry::new(),
            sandbox_write_roots: Vec::new(),
        };
        use tamma_providers::driver::ProviderDriver;
        let caps = tamma_providers::drivers::CodexDriver::new().capabilities(&ctx);
        assert!(
            caps.satisfies(Some(&lite_plan.tools), None),
            "Lite `[\"read_file\", \"search\"]` transformed to {:?} must satisfy Codex",
            lite_plan.tools
        );
    }
    assert!(!plan.write && !plan.shell);
    assert_eq!(
        plan.actions,
        [
            ("agent-action:plan-work", "Plan the requested work?"),
            ("tool:file_read", "Read project files?"),
        ]
    );
    // Anything else still fails closed.
    for name in ["GREP", "rm", "webfetch", "Task", "git.push"] {
        assert!(
            TurnPermissions::for_call(Role::Planner, &tools(&[name])).is_none(),
            "{name}"
        );
    }
}

/// R4-P1: End-to-end Lite `plan` directive (`allowed_tools: ["read_file", "search"]`) through
/// `DaemonExecutor` into a Codex-only `ProviderHub` using real `CodexDriver::capabilities`:
/// Lite `search` expands to both `Grep` and `Glob` so Codex is selected rather than skipped.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn lite_plan_directive_selects_codex_only_account_end_to_end() {
    use tamma_providers::driver::{
        DriverContext, DriverFactory, HealthReport, ProviderDriver, ProviderError, TurnOutcome,
        TurnRequest,
    };
    use tamma_providers::hub::{AmbientEnv, HubConfig, ProviderHub};
    use tamma_providers::registry::ProviderInstance;

    #[derive(Debug)]
    struct CodexCapsStub {
        inner: Arc<dyn ProviderDriver>,
        seen_tools: Arc<std::sync::Mutex<Vec<Option<Vec<String>>>>>,
    }
    impl ProviderDriver for CodexCapsStub {
        fn capabilities(&self, ctx: &DriverContext) -> tamma_providers::driver::Capabilities {
            self.inner.capabilities(ctx)
        }
        fn health(&self, ctx: &DriverContext) -> HealthReport {
            self.inner.health(ctx)
        }
        fn run_turn(
            &self,
            ctx: &DriverContext,
            req: &TurnRequest,
        ) -> Result<TurnOutcome, ProviderError> {
            self.run_turn_streaming(
                ctx,
                req,
                &tamma_providers::driver::TurnExecutionContext::default(),
            )
        }
        fn run_turn_streaming(
            &self,
            _ctx: &DriverContext,
            req: &TurnRequest,
            _exec: &tamma_providers::driver::TurnExecutionContext,
        ) -> Result<TurnOutcome, ProviderError> {
            self.seen_tools
                .lock()
                .unwrap()
                .push(req.allowed_tools.clone());
            Ok(reply(r#"{"tasks":["Lite plan via Codex"]}"#.to_owned()))
        }
    }
    #[derive(Debug)]
    struct CodexCapsFactory {
        seen_tools: Arc<std::sync::Mutex<Vec<Option<Vec<String>>>>>,
    }
    impl DriverFactory for CodexCapsFactory {
        fn driver(&self, instance: &ProviderInstance) -> Arc<dyn ProviderDriver> {
            Arc::new(CodexCapsStub {
                inner: tamma_providers::drivers::OfficialDriverFactory.driver(instance),
                seen_tools: Arc::clone(&self.seen_tools),
            })
        }
    }

    let w = world().await;
    let dir = tempfile::tempdir().unwrap();
    let seen_tools = Arc::new(std::sync::Mutex::new(Vec::new()));
    let hub = Arc::new(
        ProviderHub::open(
            HubConfig {
                providers_dir: dir.path().join("providers"),
                factory: Arc::new(CodexCapsFactory {
                    seen_tools: Arc::clone(&seen_tools),
                }),
                clock: Arc::new(tamma_providers::clock::SystemClock),
                ambient: AmbientEnv::Fixed(vec![
                    ("HOME".into(), dir.path().to_string_lossy().into_owned()),
                    (
                        "USERPROFILE".into(),
                        dir.path().to_string_lossy().into_owned(),
                    ),
                ]),
                default_mcp_servers: Vec::new(),
                secrets: None,
                env_secrets: Arc::new(tamma_providers::env_secrets::NoKeychain),
                sign_in_keychain: Arc::new(tamma_providers::sign_ins::NoKeychainItems),
            },
            Arc::new(|_| {}),
            tamma_core::agent_pids::AgentPidRegistry::new(),
        )
        .unwrap(),
    );
    hub.register(
        serde_json::from_value(json!({
            "instance_id": "codex-only",
            "driver": "codex",
            "account": "codex-only",
            "account_home": "isolated",
            "models": ["gpt-5"],
            "config": {"transport": "app_server"},
        }))
        .unwrap(),
    )
    .unwrap();
    hub.set_chain(
        serde_json::from_value(json!({
            "chain": {
                "id": "lite-plan-chain",
                "scope": {"role": "planner"},
                "entries": [{"instance_id": "codex-only", "model": "gpt-5"}],
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let exec = DaemonExecutor::new(
        Some(hub),
        Some(dir.path().to_path_buf()),
        Arc::downgrade(&w.wf),
        None,
        tamma_core::agent_pids::AgentPidRegistry::new(),
    );
    let mut directive = plan_directive();
    directive.exact_calls = vec![ExactCall::ProviderTurn {
        role: Role::Planner,
        tier: ModelTier::Frontier,
        allowed_tools: tools(&["read_file", "search"]),
        max_turns: None,
    }];
    let cancel = tokio_util::sync::CancellationToken::new();
    let ctx = StepContext {
        run_id: "run-lite-codex",
        depth: 0,
        directive: &directive,
        cancel: &cancel,
    };
    let call = directive.exact_calls[0].clone();
    let outcome = tokio::task::block_in_place(|| exec.execute(&ctx, &call));
    assert_eq!(
        (outcome.status, outcome.note.as_deref()),
        (CallStatus::Succeeded, None),
        "Codex-only user must succeed on Lite plan directive"
    );
    let seen = seen_tools.lock().unwrap();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0], Some(tools(&["Read", "Grep", "Glob"])));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn brain_step_without_max_turns_forwards_none_so_no_turn_cap_is_passed() {
    let w = world().await;
    w.account
        .next_turn_from(|_| reply(r#"{"tasks":["Sort the list"]}"#.to_owned()));
    let exec = w.executor("acme/gridcalc#113");
    let mut directive = plan_directive();
    directive.exact_calls = vec![ExactCall::ProviderTurn {
        role: Role::Planner,
        tier: ModelTier::Frontier,
        allowed_tools: tools(&["read", "grep", "glob"]),
        max_turns: None,
    }];
    let cancel = tokio_util::sync::CancellationToken::new();
    let ctx = StepContext {
        run_id: "run-no-max-turns",
        depth: 0,
        directive: &directive,
        cancel: &cancel,
    };
    let call = directive.exact_calls[0].clone();
    let outcome = tokio::task::block_in_place(|| exec.execute(&ctx, &call));
    assert_eq!(
        (outcome.status, outcome.note.as_deref()),
        (CallStatus::Succeeded, None),
    );
    let requests = w.account.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].max_turns, None);
    assert_eq!(
        requests[0].allowed_tools.as_deref(),
        Some(&tools(&["Read", "Grep", "Glob"])[..])
    );
}

fn held_audit_payloads(w: &super::triage_run::World) -> Vec<Value> {
    // A clear allow's record is written after the answer: let the writer catch up first (with
    // room for a loaded machine; flush alone waits only briefly).
    w.wf.settle_held_records(std::time::Duration::from_secs(30));
    w.wf.flush();
    let conn = rusqlite::Connection::open(&w.workflows_db).unwrap();
    let mut stmt = conn
        .prepare("SELECT payload FROM outbox WHERE event_type = ?1 ORDER BY id")
        .unwrap();
    stmt.query_map([tamma_workflows::decision::DECISION_MADE_EVENT], |r| {
        r.get::<_, String>(0)
    })
    .unwrap()
    .map(|raw| serde_json::from_str::<Value>(&raw.unwrap()).unwrap())
    .filter(|p| p["outsideAllowlist"] == true)
    .collect()
}

/// Warm-up calls before a latency gate measures, and the least it measures.
const LATENCY_WARMUP: usize = 20;
const LATENCY_MEASURED: usize = 200;

/// The latency gates (`latency_gate_*`): p99 of `rulesMs`, the rules evaluation alone (no I/O,
/// lock or thread spawn in it), over `measured`, within 100 ms on every OS. They run alone:
/// nextest's serial `latency-gates` group, and CI's own single-threaded `cargo test` step.
/// The failure message names the five slowest; `decisionMs` (gate entry to decision, with
/// classification and reads) is reported beside it.
fn assert_rules_p99_within_target(label: &str, measured: &[Value]) {
    assert!(
        measured.len() >= LATENCY_MEASURED,
        "{label}: measured {} decisions, want at least {LATENCY_MEASURED}",
        measured.len()
    );
    let mut rules: Vec<f64> = measured
        .iter()
        .map(|ev| {
            ev["rulesMs"]
                .as_f64()
                .expect("rulesMs recorded on every held DECISION.AUDIT.MADE")
        })
        .collect();
    rules.sort_by(f64::total_cmp);
    let p99 = rules[(rules.len() * 99).div_ceil(100) - 1];
    let mut decision: Vec<u64> = measured
        .iter()
        .map(|ev| ev["decisionMs"].as_u64().unwrap_or(0))
        .collect();
    decision.sort_unstable();
    let mut slowest: Vec<(f64, &Value, &Value)> = measured
        .iter()
        .map(|ev| {
            (
                ev["rulesMs"].as_f64().unwrap_or(0.0),
                &ev["actionKey"],
                &ev["outcome"],
            )
        })
        .collect();
    slowest.sort_by(|a, b| b.0.total_cmp(&a.0));
    slowest.truncate(5);
    eprintln!(
        "{label} (N={}): rulesMs p50={:.3} p99={p99:.3} max={:.3}; decisionMs p50={} p99={}",
        measured.len(),
        rules[rules.len() / 2],
        rules[rules.len() - 1],
        decision[decision.len() / 2],
        decision[(decision.len() * 99).div_ceil(100) - 1],
    );
    assert!(
        p99 <= 100.0,
        "{label}: rules decision p99={p99:.3} ms exceeded 100 ms; slowest: {slowest:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn held_write_without_worktree_never_allows_original_checkout_and_enforces_role_denied() {
    use tamma_providers::driver::{ApprovalGate, ApprovalHandler};
    use tamma_providers::tool_allowlist::{AllowlistViolation, ToolCategory};

    let w = world().await;
    w.wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    let repo = tempfile::tempdir().unwrap();
    let repo_root = tamma_core::paths::canonicalize(repo.path()).unwrap();
    let target = repo_root.join("src/lib.rs");
    std::fs::create_dir_all(target.parent().unwrap()).unwrap();
    std::fs::write(&target, "pub fn orig() {}\n").unwrap();

    let req = tamma_providers::driver::ApprovalRequest {
        request_id: "r-edit-orig".into(),
        tool_name: "Edit".into(),
        input: json!({"file_path": target.to_string_lossy()}),
        tool_use_id: None,
        suggestions: None,
        tool_set: Some(tamma_providers::tool_actions::ToolSet::Claude),
    };
    let violation = AllowlistViolation {
        tool_name: "Edit".into(),
        category: ToolCategory::Write,
        allowed_tools: vec!["Read".into()],
    };

    // 1) Planner step with NO managed worktree (`in_worktree = false`): denied immediately by
    //    step boundary / role_denied + routed as `fs.write.outside` (NEVER `fs.write` / `tool:file_write`).
    let planner_handler = BrainStepApprovals {
        step: "plan".into(),
        role: Role::Planner,
        in_worktree: false,
        workflows: Arc::downgrade(&w.wf),
        workflow: None,
        policy: tamma_providers::approvals::ReadPolicy {
            dial: 100,
            worktree_edits: false,
            ..Default::default()
        },
        scope: Some(repo_root.clone()),
        cancel: tokio_util::sync::CancellationToken::new(),
        confined_turn: Arc::new(tamma_providers::sandbox::TurnSandboxController::new()),
    };
    let gate = ApprovalGate::new();
    let (dec, may_change) = planner_handler.decide_outside_allowlist(&req, &violation, &gate);
    assert!(
        !dec.is_allow(),
        "planner without worktree must be denied: {dec:?}"
    );
    assert!(!may_change);

    // 2) Even an Implementer on a writing step with NO managed worktree at dial 100 must NEVER
    //    auto-allow a held write to the original checkout: it routes as `fs.write.outside` (level
    //    101 ALWAYS_HUMAN).
    let impl_handler = BrainStepApprovals {
        step: "implement".into(),
        role: Role::Implementer,
        in_worktree: false,
        workflows: Arc::downgrade(&w.wf),
        workflow: None,
        policy: tamma_providers::approvals::ReadPolicy {
            dial: 100,
            worktree_edits: true,
            ..Default::default()
        },
        scope: Some(repo_root),
        cancel: tokio_util::sync::CancellationToken::new(),
        confined_turn: Arc::new(tamma_providers::sandbox::TurnSandboxController::new()),
    };
    let gate2 = ApprovalGate::new();
    let (dec2, may_change2) = impl_handler.decide_outside_allowlist(&req, &violation, &gate2);
    assert!(
        !dec2.is_allow(),
        "implementer without worktree must NEVER auto-allow edit in original checkout: {dec2:?}"
    );
    assert!(!may_change2);

    // Verify audit events recorded `fs.write.outside` (NOT `fs.write` / `tool:file_write`):
    // - Planner without worktree: immediately `refuse`.
    // - Implementer writing step without worktree at dial 100: `escalate` at level 101
    //   (`always_human`) and denied because standalone has no inbox.
    let held_audits = held_audit_payloads(&w);
    assert_eq!(held_audits.len(), 2, "{held_audits:?}");
    assert_eq!(held_audits[0]["actionKey"], "fs.write.outside");
    assert_eq!(held_audits[0]["outcome"], "refuse");
    assert_eq!(held_audits[1]["actionKey"], "fs.write.outside");
    assert_eq!(held_audits[1]["level"], 101);
    assert_eq!(held_audits[1]["outcome"], "escalate");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn non_writing_steps_verify_and_self_review_deny_edits_even_in_worktree_at_high_dial() {
    use tamma_providers::driver::TurnExecutionContext;
    use tamma_providers::tool_allowlist;

    let w = world().await;
    // Dial 100: would allow any normal worktree write if the step boundary weren't enforced.
    w.wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    let wt = tempfile::tempdir().unwrap();
    let wt_root = tamma_core::paths::canonicalize(wt.path()).unwrap();
    std::fs::create_dir_all(wt_root.join("src")).unwrap();
    let src_file = wt_root.join("src/lib.rs");
    std::fs::write(&src_file, "pub fn ok() {}\n").unwrap();

    let cases = [
        (
            "verify",
            Role::Tester,
            vec![
                "read".to_owned(),
                "grep".to_owned(),
                "glob".to_owned(),
                "bash".to_owned(),
            ],
            75u8,
        ),
        (
            "self-review",
            Role::Implementer,
            vec!["read".to_owned(), "grep".to_owned(), "glob".to_owned()],
            100u8,
        ),
    ];

    for (step, role, allowed_tools, dial) in cases {
        w.wf.governance_dial_set(json!({"value": dial}), "local:test")
            .unwrap();
        let handler = Arc::new(BrainStepApprovals {
            step: step.into(),
            role,
            in_worktree: true,
            workflows: Arc::downgrade(&w.wf),
            workflow: None,
            policy: tamma_providers::approvals::ReadPolicy {
                dial,
                worktree_edits: false, // step's allowed_tools has NO write tool
                ..Default::default()
            },
            scope: Some(wt_root.clone()),
            cancel: tokio_util::sync::CancellationToken::new(),
            confined_turn: Arc::new(tamma_providers::sandbox::TurnSandboxController::new()),
        });
        let exec = TurnExecutionContext::default().with_approvals(handler);

        // Claude Edit inside the managed worktree must be DENIED.
        let edit_req = tamma_providers::driver::ApprovalRequest {
            request_id: format!("r-edit-{step}"),
            tool_name: "Edit".into(),
            input: json!({"file_path": src_file.to_string_lossy()}),
            tool_use_id: None,
            suggestions: None,
            tool_set: Some(tamma_providers::tool_actions::ToolSet::Claude),
        };
        let dec_edit =
            tool_allowlist::decide(&exec, Some(&allowed_tools), Some(&wt_root), &edit_req);
        assert!(
            !dec_edit.is_allow(),
            "non-writing step '{step}' ({role:?}, dial={dial}) MUST deny Edit inside worktree: {dec_edit:?}"
        );

        // Codex apply_patch inside the managed worktree must also be DENIED.
        let patch_req = tamma_providers::driver::ApprovalRequest {
            request_id: format!("r-patch-{step}"),
            tool_name: "apply_patch".into(),
            input: json!({"changes": [{"path": src_file.to_string_lossy()}]}),
            tool_use_id: None,
            suggestions: None,
            tool_set: Some(tamma_providers::tool_actions::ToolSet::Codex),
        };
        let dec_patch =
            tool_allowlist::decide(&exec, Some(&allowed_tools), Some(&wt_root), &patch_req);
        assert!(
            !dec_patch.is_allow(),
            "non-writing step '{step}' ({role:?}, dial={dial}) MUST deny apply_patch inside worktree: {dec_patch:?}"
        );
    }

    let held_audits = held_audit_payloads(&w);
    assert_eq!(held_audits.len(), 4, "{held_audits:?}");
    for audit in &held_audits {
        assert_eq!(
            audit["outcome"], "refuse",
            "every edit on verify/self-review must refuse immediately: {audit}"
        );
        assert_eq!(audit["decider"], "rules");
    }
    assert_eq!(
        std::fs::read_to_string(&src_file).unwrap(),
        "pub fn ok() {}\n"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn held_edit_preserves_matrix_action_and_strictest_level_across_targets() {
    use tamma_providers::driver::{ApprovalGate, ApprovalHandler};
    use tamma_providers::tool_allowlist::{AllowlistViolation, ToolCategory};

    let w = world().await;
    // Dial 50: on a writing step inside a managed worktree, allows `fs.write` (25), but MUST
    // escalate/deny `fs.write.ci` (70).
    w.wf.governance_dial_set(json!({"value": 50}), "local:test")
        .unwrap();
    let wt = tempfile::tempdir().unwrap();
    let wt_root = tamma_core::paths::canonicalize(wt.path()).unwrap();
    std::fs::create_dir_all(wt_root.join("src")).unwrap();
    std::fs::create_dir_all(wt_root.join(".github/workflows")).unwrap();
    let src_file = wt_root.join("src/lib.rs");
    let ci_file = wt_root.join(".github/workflows/ci.yml");
    std::fs::write(&src_file, "pub fn ok() {}\n").unwrap();
    std::fs::write(&ci_file, "name: CI\n").unwrap();

    let handler = BrainStepApprovals {
        step: "implement".into(),
        role: Role::Implementer,
        in_worktree: true,
        workflows: Arc::downgrade(&w.wf),
        workflow: None, // standalone -> level > dial denies immediately instead of blocking
        policy: tamma_providers::approvals::ReadPolicy {
            dial: 50,
            worktree_edits: true,
            ..Default::default()
        },
        scope: Some(wt_root),
        cancel: tokio_util::sync::CancellationToken::new(),
        confined_turn: Arc::new(tamma_providers::sandbox::TurnSandboxController::new()),
    };
    let violation = AllowlistViolation {
        tool_name: "Edit".into(),
        category: ToolCategory::Write,
        allowed_tools: vec!["Read".into()],
    };

    // 1) Normal worktree source edit on a writing step -> `fs.write` (25 <= dial 50) -> Allow.
    let src_req = tamma_providers::driver::ApprovalRequest {
        request_id: "r-src".into(),
        tool_name: "Edit".into(),
        input: json!({"file_path": src_file.to_string_lossy()}),
        tool_use_id: None,
        suggestions: None,
        tool_set: Some(tamma_providers::tool_actions::ToolSet::Claude),
    };
    // Warm up one-time lazy statics (matrix/command-map TOML parse) before calling the 100 ms
    // deadline-enforced rules path so cold process init under parallel test load doesn't trip 100 ms.
    let _ = handler
        .policy
        .classify("", "", handler.scope.as_deref(), &src_req);
    let (dec_src, _) = handler.decide_outside_allowlist(&src_req, &violation, &ApprovalGate::new());
    assert!(
        dec_src.is_allow(),
        "src edit at 25 <= dial 50 should allow on writing step: {dec_src:?}"
    );

    // 2) CI workflow edit -> `fs.write.ci` (70 > dial 50) -> NOT allowed at 25!
    let ci_req = tamma_providers::driver::ApprovalRequest {
        request_id: "r-ci".into(),
        tool_name: "Edit".into(),
        input: json!({"file_path": ci_file.to_string_lossy()}),
        tool_use_id: None,
        suggestions: None,
        tool_set: Some(tamma_providers::tool_actions::ToolSet::Claude),
    };
    let (dec_ci, _) = handler.decide_outside_allowlist(&ci_req, &violation, &ApprovalGate::new());
    assert!(
        !dec_ci.is_allow(),
        "CI workflow edit (level 70) must NOT be collapsed to level 25: {dec_ci:?}"
    );

    // 3) Multi-target `apply_patch` touching BOTH `src/lib.rs` (25) and `.github/workflows/ci.yml`
    //    (70) -> takes strictest level (70) -> NOT allowed!
    let patch_req = tamma_providers::driver::ApprovalRequest {
        request_id: "r-patch".into(),
        tool_name: "apply_patch".into(),
        input: json!({
            "changes": [
                {"path": src_file.to_string_lossy()},
                {"path": ci_file.to_string_lossy()},
            ]
        }),
        tool_use_id: None,
        suggestions: None,
        tool_set: Some(tamma_providers::tool_actions::ToolSet::Codex),
    };
    let patch_violation = AllowlistViolation {
        tool_name: "apply_patch".into(),
        category: ToolCategory::Write,
        allowed_tools: vec!["Read".into()],
    };
    let (dec_patch, _) =
        handler.decide_outside_allowlist(&patch_req, &patch_violation, &ApprovalGate::new());
    assert!(
        !dec_patch.is_allow(),
        "multi-target patch touching CI file must use strictest level 70: {dec_patch:?}"
    );

    // The allow's record is written after its answer, the refusals' before theirs: the outbox
    // order need not be the calls' order, so the records are compared as a set.
    let held_audits = held_audit_payloads(&w);
    let mut seen: Vec<(String, u64)> = held_audits
        .iter()
        .map(|a| {
            (
                a["actionKey"].as_str().unwrap_or_default().to_owned(),
                a["level"].as_u64().unwrap_or_default(),
            )
        })
        .collect();
    seen.sort();
    assert_eq!(
        seen,
        [
            ("fs.write".to_owned(), 25),
            ("fs.write.ci".to_owned(), 70),
            ("fs.write.ci".to_owned(), 70),
        ],
        "{held_audits:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn latency_gate_held_tool_call_end_to_end_p99_is_under_100ms_on_realistic_repo() {
    use std::time::Instant;
    use tamma_providers::tool_allowlist::{AllowlistViolation, ToolCategory};

    let w = world().await;
    w.wf.governance_dial_set(json!({"value": 75}), "local:test")
        .unwrap();

    // Build a realistic git repo fixture: source tree, CI workflow, `.env`, and a sizable
    // `node_modules` directory so matcher walks + git checks run on real disk state.
    let repo = tempfile::tempdir().unwrap();
    let repo_root = tamma_core::paths::canonicalize(repo.path()).unwrap();
    std::fs::create_dir_all(repo_root.join("src/modules")).unwrap();
    std::fs::create_dir_all(repo_root.join(".github/workflows")).unwrap();
    for i in 0..40 {
        std::fs::write(
            repo_root.join(format!("src/modules/mod_{i}.rs")),
            format!("pub fn f_{i}() -> usize {{ {i} }}\n"),
        )
        .unwrap();
    }
    std::fs::write(repo_root.join(".github/workflows/ci.yml"), "name: CI\n").unwrap();
    std::fs::write(repo_root.join(".env"), "API_KEY=secret\n").unwrap();
    for pkg in 0..20 {
        let dir = repo_root.join(format!("node_modules/pkg-{pkg}"));
        std::fs::create_dir_all(&dir).unwrap();
        for f in 0..10 {
            std::fs::write(dir.join(format!("file_{f}.js")), "module.exports = {};\n").unwrap();
        }
    }
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(&repo_root)
            .env("GIT_AUTHOR_NAME", "Tamma Test")
            .env("GIT_AUTHOR_EMAIL", "test@tamma.local")
            .env("GIT_COMMITTER_NAME", "Tamma Test")
            .env("GIT_COMMITTER_EMAIL", "test@tamma.local")
            .output()
            .expect("git");
        assert!(out.status.success(), "git {args:?} failed: {out:?}");
    };
    git(&["init", "-q"]);
    git(&["add", "src", ".github"]);
    git(&["commit", "-q", "-m", "init"]);

    let handler = Arc::new(BrainStepApprovals {
        step: "plan".into(),
        role: Role::Implementer,
        in_worktree: true,
        workflows: Arc::downgrade(&w.wf),
        workflow: None,
        policy: tamma_providers::approvals::ReadPolicy {
            dial: 75,
            worktree_edits: false,
            ..Default::default()
        },
        scope: Some(repo_root.clone()),
        cancel: tokio_util::sync::CancellationToken::new(),
        confined_turn: Arc::new(tamma_providers::sandbox::TurnSandboxController::new()),
    });
    let exec = tamma_providers::driver::TurnExecutionContext::default().with_approvals(handler);

    let src_path = repo_root
        .join("src/modules/mod_0.rs")
        .to_string_lossy()
        .into_owned();
    let ci_path = repo_root
        .join(".github/workflows/ci.yml")
        .to_string_lossy()
        .into_owned();
    let env_path = repo_root.join(".env").to_string_lossy().into_owned();

    let cases = [
        (
            tamma_providers::driver::ApprovalRequest {
                request_id: "e2e-src".into(),
                tool_name: "Edit".into(),
                input: json!({"file_path": src_path}),
                tool_use_id: None,
                suggestions: None,
                tool_set: Some(tamma_providers::tool_actions::ToolSet::Claude),
            },
            AllowlistViolation {
                tool_name: "Edit".into(),
                category: ToolCategory::Write,
                allowed_tools: vec!["Read".into()],
            },
        ),
        (
            tamma_providers::driver::ApprovalRequest {
                request_id: "e2e-ci".into(),
                tool_name: "Edit".into(),
                input: json!({"file_path": ci_path}),
                tool_use_id: None,
                suggestions: None,
                tool_set: Some(tamma_providers::tool_actions::ToolSet::Claude),
            },
            AllowlistViolation {
                tool_name: "Edit".into(),
                category: ToolCategory::Write,
                allowed_tools: vec!["Read".into()],
            },
        ),
        (
            tamma_providers::driver::ApprovalRequest {
                request_id: "e2e-env".into(),
                tool_name: "Read".into(),
                input: json!({"file_path": env_path}),
                tool_use_id: None,
                suggestions: None,
                tool_set: Some(tamma_providers::tool_actions::ToolSet::Claude),
            },
            AllowlistViolation {
                tool_name: "Read".into(),
                category: ToolCategory::Read,
                allowed_tools: vec![],
            },
        ),
        (
            tamma_providers::driver::ApprovalRequest {
                request_id: "e2e-rg".into(),
                tool_name: "Bash".into(),
                input: json!({"command": "rg --files --hidden -g '!.git' src"}),
                tool_use_id: None,
                suggestions: None,
                tool_set: Some(tamma_providers::tool_actions::ToolSet::Claude),
            },
            AllowlistViolation {
                tool_name: "Bash".into(),
                category: ToolCategory::Shell,
                allowed_tools: vec!["Read".into()],
            },
        ),
        (
            tamma_providers::driver::ApprovalRequest {
                request_id: "e2e-ls".into(),
                tool_name: "Bash".into(),
                input: json!({"command": if cfg!(windows) { "ls src" } else { "git status" }}),
                tool_use_id: None,
                suggestions: None,
                tool_set: Some(tamma_providers::tool_actions::ToolSet::Claude),
            },
            AllowlistViolation {
                tool_name: "Bash".into(),
                category: ToolCategory::Shell,
                allowed_tools: vec!["Read".into()],
            },
        ),
    ];

    // Warm up one-time lazy statics (ActionMatrix & CommandMap TOML parse, initialized once
    // per daemon process) for both file tools and shell tools before measuring steady-state p99.
    for i in 0..LATENCY_WARMUP {
        let (req, violation) = &cases[i % cases.len()];
        let _ = exec.decide_outside_allowlist(req, violation);
    }
    let from = held_audit_payloads(&w).len();

    let mut wall_ms = Vec::with_capacity(LATENCY_MEASURED);
    for i in 0..LATENCY_MEASURED {
        let (req, violation) = &cases[i % cases.len()];
        let t0 = Instant::now();
        let _decision = exec.decide_outside_allowlist(req, violation);
        wall_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
    }
    wall_ms.sort_by(f64::total_cmp);
    // Reported only: the wall time also holds classification walks, git checks and each
    // refusal's durable write.
    eprintln!(
        "held_tool_call realistic-repo wall (N={LATENCY_MEASURED}): p50={:.2} ms, max={:.2} ms",
        wall_ms[wall_ms.len() / 2],
        wall_ms[wall_ms.len() - 1]
    );
    assert_rules_p99_within_target("realistic repo", &held_audit_payloads(&w)[from..]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn latency_gate_driver_to_decision_on_15k_file_repo_stays_under_100ms_from_gate_entry() {
    use std::time::Instant;
    use tamma_providers::tool_allowlist;

    let w = world().await;
    w.wf.governance_dial_set(json!({"value": 75}), "local:test")
        .unwrap();

    // Build a 15,000-file repository fixture matching Astra's benchmark (150 dirs x 100 files).
    let repo = tempfile::tempdir().unwrap();
    let repo_root = tamma_core::paths::canonicalize(repo.path()).unwrap();
    for d in 0..150 {
        let dir = repo_root.join(format!("packages/pkg-{d:03}/src"));
        std::fs::create_dir_all(&dir).unwrap();
        for f in 0..100 {
            std::fs::write(dir.join(format!("m_{f:02}.rs")), "pub fn x() {}\n").unwrap();
        }
    }
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(&repo_root)
            .env("GIT_AUTHOR_NAME", "Tamma Test")
            .env("GIT_AUTHOR_EMAIL", "test@tamma.local")
            .env("GIT_COMMITTER_NAME", "Tamma Test")
            .env("GIT_COMMITTER_EMAIL", "test@tamma.local")
            .output()
            .expect("git");
        assert!(out.status.success(), "git {args:?} failed: {out:?}");
    };
    git(&["init", "-q"]);
    git(&["add", "packages/pkg-000"]);
    git(&["commit", "-q", "-m", "init"]);

    let read_only = tools(&["read", "grep", "glob"]);
    let handler = Arc::new(BrainStepApprovals {
        step: "plan".into(),
        role: Role::Planner,
        in_worktree: true,
        workflows: Arc::downgrade(&w.wf),
        workflow: None,
        policy: tamma_providers::approvals::ReadPolicy {
            dial: 75,
            worktree_edits: false,
            commands: vec![vec!["cargo".into(), "test".into()]],
            ..Default::default()
        },
        scope: Some(repo_root.clone()),
        cancel: tokio_util::sync::CancellationToken::new(),
        confined_turn: Arc::new(tamma_providers::sandbox::TurnSandboxController::new()),
    });
    let exec = tamma_providers::driver::TurnExecutionContext::default().with_approvals(handler);

    let codex_requests = [
        (
            "rg_files_hidden",
            tamma_providers::driver::ApprovalRequest {
                request_id: "r-15k-rg".into(),
                tool_name: "shell".into(),
                input: json!({"command": "rg --files --hidden -g '!.git'"}),
                tool_use_id: None,
                suggestions: None,
                tool_set: Some(tamma_providers::tool_actions::ToolSet::Codex),
            },
        ),
        (
            "rg_and_cargo_test",
            tamma_providers::driver::ApprovalRequest {
                request_id: "r-15k-rg-test".into(),
                tool_name: "shell".into(),
                input: json!({"command": "rg --files --hidden -g '!.git' && cargo test"}),
                tool_use_id: None,
                suggestions: None,
                tool_set: Some(tamma_providers::tool_actions::ToolSet::Codex),
            },
        ),
        (
            "ls_and_cargo_test",
            tamma_providers::driver::ApprovalRequest {
                request_id: "r-15k-ls-test".into(),
                tool_name: "shell".into(),
                input: json!({"command": "ls packages && cargo test"}),
                tool_use_id: None,
                suggestions: None,
                tool_set: Some(tamma_providers::tool_actions::ToolSet::Codex),
            },
        ),
    ];

    for i in 0..LATENCY_WARMUP {
        let req = &codex_requests[i % codex_requests.len()].1;
        let _ = tool_allowlist::decide(&exec, Some(&read_only), Some(&repo_root), req);
    }
    let from = held_audit_payloads(&w).len();

    let rounds = LATENCY_MEASURED.div_ceil(codex_requests.len());
    for (label, req) in &codex_requests {
        let mut samples = Vec::with_capacity(rounds);
        for _ in 0..rounds {
            let t0 = Instant::now();
            let dec = tool_allowlist::decide(&exec, Some(&read_only), Some(&repo_root), req);
            assert!(
                !dec.is_allow(),
                "15k-file [{label}] must fail closed / deny rather than auto-approve: {dec:?}"
            );
            samples.push(t0.elapsed().as_secs_f64() * 1000.0);
        }
        samples.sort_by(f64::total_cmp);
        // Reported only: the wall time also holds the walks and each refusal's durable write.
        eprintln!(
            "15k-file driver-to-decision wall [{label}]: p50={:.2} ms, max={:.2} ms",
            samples[rounds / 2],
            samples[rounds - 1],
        );
    }
    assert_rules_p99_within_target("15k-file repo", &held_audit_payloads(&w)[from..]);
}

/// An outside connection holding the store's SQLite write lock until [`HeldWriteLock::release`]:
/// a call that returns while [`HeldWriteLock::held`] is true waited on no write.
struct HeldWriteLock {
    release: std::sync::mpsc::Sender<()>,
    released: Arc<std::sync::atomic::AtomicBool>,
    thread: std::thread::JoinHandle<()>,
}

impl HeldWriteLock {
    fn take(db_path: &std::path::Path) -> Self {
        let db_path = db_path.to_path_buf();
        let (acquired_tx, acquired_rx) = std::sync::mpsc::channel();
        let (release, release_rx) = std::sync::mpsc::channel::<()>();
        let released = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let released_c = Arc::clone(&released);
        let thread = std::thread::spawn(move || {
            let conn = rusqlite::Connection::open(&db_path).unwrap();
            conn.execute_batch("BEGIN IMMEDIATE;").unwrap();
            acquired_tx.send(()).unwrap();
            // Bounded only so a broken test cannot hang the run.
            let _ = release_rx.recv_timeout(std::time::Duration::from_secs(60));
            released_c.store(true, std::sync::atomic::Ordering::Release);
            conn.execute_batch("ROLLBACK;").unwrap();
        });
        acquired_rx
            .recv_timeout(std::time::Duration::from_secs(60))
            .expect("the write lock was taken");
        Self {
            release,
            released,
            thread,
        }
    }

    fn held(&self) -> bool {
        !self.released.load(std::sync::atomic::Ordering::Acquire)
    }

    fn release(self) {
        let _ = self.release.send(());
        self.thread.join().unwrap();
    }
}

/// Under SQLite write contention (an outside connection holding the write lock), a held `Read`
/// under dial 75 is still allowed at once (the rules read past the lock and the record is
/// written after the answer), while a hard refusal (`Read .env`) still refuses. Structural, not
/// a clock: the allow returns while the lock is still held.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn held_tool_call_sqlite_contention_never_delays_an_allow_and_refusals_still_win() {
    use std::sync::Barrier;
    use tamma_providers::driver::{ApprovalDecision, ApprovalRequest, TurnExecutionContext};
    use tamma_providers::tool_actions::ToolSet;
    use tamma_providers::tool_allowlist;

    let w = world().await;
    w.wf.governance_dial_set(json!({"value": 75}), "local:test")
        .unwrap();

    let repo = tempfile::tempdir().unwrap();
    let repo_root = tamma_core::paths::canonicalize(repo.path()).unwrap();
    let readme = repo_root.join("README.md");
    let env_file = repo_root.join(".env");
    std::fs::write(&readme, "hello\n").unwrap();
    std::fs::write(&env_file, "SECRET=1\n").unwrap();

    let handler = Arc::new(BrainStepApprovals {
        step: "plan".into(),
        role: Role::Planner,
        in_worktree: false,
        workflows: Arc::downgrade(&w.wf),
        workflow: None,
        policy: tamma_providers::approvals::ReadPolicy {
            dial: 75,
            worktree_edits: false,
            ..Default::default()
        },
        scope: Some(repo_root.clone()),
        cancel: tokio_util::sync::CancellationToken::new(),
        confined_turn: Arc::new(tamma_providers::sandbox::TurnSandboxController::new()),
    });
    let exec = TurnExecutionContext::default().with_approvals(handler);
    let empty_allowlist: Vec<String> = Vec::new();

    // The write lock is held until released below: the allow's record waits for it on the
    // writer, after the answer.
    let lock = HeldWriteLock::take(&w.workflows_db);
    let read_req = ApprovalRequest {
        request_id: "r-contended-read".into(),
        tool_name: "Read".into(),
        input: json!({"file_path": readme.to_string_lossy()}),
        tool_use_id: None,
        suggestions: None,
        tool_set: Some(ToolSet::Claude),
    };
    let dec = tool_allowlist::decide(&exec, Some(&empty_allowlist), Some(&repo_root), &read_req);
    let answered_under_lock = lock.held();
    lock.release();

    assert!(
        matches!(dec, ApprovalDecision::AllowOnce),
        "a held Read under the dial is allowed whatever the write lock does: {dec:?}"
    );
    assert!(
        answered_under_lock,
        "the allow must return while the write lock is still held"
    );
    let audits = held_audit_payloads(&w);
    assert_eq!(audits.len(), 1, "{audits:?}");
    assert_eq!(audits[0]["actionKey"], "fs.read");
    assert_eq!(audits[0]["outcome"], "proceed");
    assert_eq!(audits[0]["overTarget"], false);

    // Hard refusal (`Read .env`) still wins even under 160 ms SQLite write contention.
    let db_path2 = w.workflows_db.clone();
    let lock_acquired2 = Arc::new(Barrier::new(2));
    let lock_acq2_c = Arc::clone(&lock_acquired2);
    let locker2 = std::thread::spawn(move || {
        let conn = rusqlite::Connection::open(&db_path2).unwrap();
        conn.execute_batch("BEGIN IMMEDIATE;").unwrap();
        lock_acq2_c.wait();
        std::thread::sleep(std::time::Duration::from_millis(160));
        conn.execute_batch("ROLLBACK;").unwrap();
    });
    lock_acquired2.wait();

    let env_req = ApprovalRequest {
        request_id: "r-contended-secret".into(),
        tool_name: "Read".into(),
        input: json!({"file_path": env_file.to_string_lossy()}),
        tool_use_id: None,
        suggestions: None,
        tool_set: Some(ToolSet::Claude),
    };
    let env_dec = tool_allowlist::decide(&exec, Some(&empty_allowlist), Some(&repo_root), &env_req);
    locker2.join().unwrap();
    assert!(
        matches!(env_dec, ApprovalDecision::Deny { ref reason } if reason.to_ascii_lowercase().contains("secret")),
        "a hard refusal must still win under write contention: {env_dec:?}"
    );
}

/// A clear allow is never delayed by its record: a `DECISION.AUDIT.MADE` insert that takes
/// ~180 ms (well past the 100 ms target) runs after the answer, on the record writer. The call
/// is allowed at once, its record still lands (one `proceed` audit), and the recorded
/// `decisionMs` is the rules decision alone, not the slow write.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn held_tool_call_slow_audit_insert_never_delays_an_automatic_allow() {
    use std::time::Instant;
    use tamma_providers::driver::{ApprovalDecision, ApprovalRequest, TurnExecutionContext};
    use tamma_providers::tool_actions::ToolSet;
    use tamma_providers::tool_allowlist;

    let w = world().await;
    w.wf.governance_dial_set(json!({"value": 75}), "local:test")
        .unwrap();

    let repo = tempfile::tempdir().unwrap();
    let repo_root = tamma_core::paths::canonicalize(repo.path()).unwrap();
    let normal_file = repo_root.join("notes.txt");
    std::fs::write(&normal_file, "hello\n").unwrap();

    let handler = Arc::new(BrainStepApprovals {
        step: "plan".into(),
        role: Role::Planner,
        in_worktree: false,
        workflows: Arc::downgrade(&w.wf),
        workflow: None,
        policy: tamma_providers::approvals::ReadPolicy {
            dial: 75,
            worktree_edits: false,
            ..Default::default()
        },
        scope: Some(repo_root.clone()),
        cancel: tokio_util::sync::CancellationToken::new(),
        confined_turn: Arc::new(tamma_providers::sandbox::TurnSandboxController::new()),
    });
    let exec = TurnExecutionContext::default().with_approvals(handler);
    let empty_allowlist: Vec<String> = vec![];

    // Calibrate a deterministic SQLite recursive CTE delay (~180 ms on this CPU) for an
    // `AFTER INSERT ON outbox` trigger matching `DECISION.AUDIT.MADE`.
    let conn = rusqlite::Connection::open(&w.workflows_db).unwrap();
    let t_probe = Instant::now();
    let _: i64 = conn
        .query_row(
            "WITH RECURSIVE c(n) AS (SELECT 0 UNION ALL SELECT n + 1 FROM c WHERE n < 200000) \
             SELECT count(*) FROM c",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let probe_us = t_probe.elapsed().as_micros().max(1);
    let iters_180ms = ((200_000u128 * 180_000) / probe_us).clamp(200_000, 20_000_000) as i64;

    // A slow audit insert (~180 ms) on an automated `Read`: the answer does not wait for it.
    conn.execute_batch(&format!(
        "CREATE TRIGGER slow_audit_insert_test
         AFTER INSERT ON outbox
         WHEN NEW.event_type = 'DECISION.AUDIT.MADE'
         BEGIN
             SELECT count(*) FROM (
                 WITH RECURSIVE c(n) AS (
                     SELECT 0 UNION ALL SELECT n + 1 FROM c WHERE n < {iters_180ms}
                 ) SELECT n FROM c
             );
         END;"
    ))
    .unwrap();

    let read_req = ApprovalRequest {
        request_id: "r-slow-audit".into(),
        tool_name: "Read".into(),
        input: json!({"file_path": normal_file.to_string_lossy()}),
        tool_use_id: None,
        suggestions: None,
        tool_set: Some(ToolSet::Claude),
    };
    // Structural, not a clock: the store's write lock is held while the call is decided, so
    // the slow insert cannot even start before the answer.
    let lock = HeldWriteLock::take(&w.workflows_db);
    let dec = tool_allowlist::decide(&exec, Some(&empty_allowlist), Some(&repo_root), &read_req);
    let answered_under_lock = lock.held();
    lock.release();
    assert!(
        matches!(dec, ApprovalDecision::AllowOnce),
        "a slow audit write must never turn an automatic allow into anything else: {dec:?}"
    );
    assert!(
        answered_under_lock,
        "the allow must return before its audit write could start"
    );

    // The record is written afterwards, once, with the rules' own decision time.
    let audits = held_audit_payloads(&w);
    conn.execute_batch("DROP TRIGGER slow_audit_insert_test;")
        .unwrap();
    assert_eq!(audits.len(), 1, "expected exactly 1 audit row: {audits:?}");
    assert_eq!(audits[0]["actionKey"], "fs.read");
    assert_eq!(audits[0]["outcome"], "proceed");
    assert!(
        audits[0]["decisionMs"].is_u64() && audits[0]["rulesMs"].is_number(),
        "the record keeps the times taken at the answer: {:?}",
        audits[0]
    );
}

/// R3-4: On a fully tracked 15,000-file git repository with a pinned `cargo test` check
/// (`ProjectChecks::live`), the rules decision for BOTH `Role::Planner` and unsandboxed
/// `Role::Tester` stays within 100 ms (p99), and the checkout verification is bounded.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn latency_gate_driver_to_decision_on_tracked_15k_repo_with_pinned_cargo_check_stays_under_100ms(
) {
    use std::time::Instant;
    use tamma_providers::driver::{ApprovalRequest, TurnExecutionContext};
    use tamma_providers::project_checks::ProjectChecks;
    use tamma_providers::tool_actions::ToolSet;
    use tamma_providers::tool_allowlist;

    let w = world().await;
    w.wf.governance_dial_set(json!({"value": 75}), "local:test")
        .unwrap();

    let repo = tempfile::tempdir().unwrap();
    let repo_root = tamma_core::paths::canonicalize(repo.path()).unwrap();
    std::fs::write(
        repo_root.join("Cargo.toml"),
        "[package]\nname = \"big\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    std::fs::create_dir_all(repo_root.join("src")).unwrap();
    std::fs::write(repo_root.join("src/lib.rs"), "pub fn ok() {}\n").unwrap();
    for dir_idx in 0..150 {
        let dir = repo_root.join(format!("packages/pkg_{dir_idx:03}"));
        std::fs::create_dir_all(&dir).unwrap();
        for f_idx in 0..100 {
            std::fs::write(
                dir.join(format!("m_{f_idx:03}.rs")),
                "pub const X: u8 = 1;\n",
            )
            .unwrap();
        }
    }
    let git = |args: &[&str]| -> String {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(&repo_root)
            .env("GIT_AUTHOR_NAME", "Tamma Test")
            .env("GIT_AUTHOR_EMAIL", "test@tamma.local")
            .env("GIT_COMMITTER_NAME", "Tamma Test")
            .env("GIT_COMMITTER_EMAIL", "test@tamma.local")
            .output()
            .expect("git");
        assert!(out.status.success(), "git {args:?} failed: {out:?}");
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    };
    git(&["init", "-q"]);
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "track 15k files"]);
    let head = git(&["rev-parse", "HEAD"]);

    let mut pin = ProjectChecks::live(&repo_root, true).expect("project checks pin");
    pin.base_oid = Some(head);
    let read_only = tools(&["Read", "Grep", "Glob"]);

    let mut measured: Vec<Value> = Vec::new();
    for (role, step) in [(Role::Planner, "plan"), (Role::Tester, "verify")] {
        let handler = Arc::new(BrainStepApprovals {
            step: step.into(),
            role,
            in_worktree: false,
            workflows: Arc::downgrade(&w.wf),
            workflow: None,
            policy: tamma_providers::approvals::ReadPolicy {
                dial: 75,
                worktree_edits: false,
                commands: vec![vec!["cargo".into(), "test".into()]],
                project_checks: Some(pin.clone()),
                ..Default::default()
            },
            scope: Some(repo_root.clone()),
            cancel: tokio_util::sync::CancellationToken::new(),
            confined_turn: Arc::new(tamma_providers::sandbox::TurnSandboxController::new()),
        });
        let exec = TurnExecutionContext::default().with_approvals(handler);

        let requests = [
            (
                "rg_and_cargo_test",
                ApprovalRequest {
                    request_id: format!("r-pin-rg-{step}"),
                    tool_name: "shell".into(),
                    input: json!({"command": "rg --files --hidden -g '!.git' && cargo test"}),
                    tool_use_id: None,
                    suggestions: None,
                    tool_set: Some(ToolSet::Codex),
                },
            ),
            (
                "ls_and_cargo_test",
                ApprovalRequest {
                    request_id: format!("r-pin-ls-{step}"),
                    tool_name: "shell".into(),
                    input: json!({"command": "ls packages && cargo test"}),
                    tool_use_id: None,
                    suggestions: None,
                    tool_set: Some(ToolSet::Codex),
                },
            ),
        ];

        for i in 0..LATENCY_WARMUP / 2 {
            let req = &requests[i % requests.len()].1;
            let _ = tool_allowlist::decide(&exec, Some(&read_only), Some(&repo_root), req);
        }
        let measured_from = held_audit_payloads(&w).len();

        // Half the measured decisions for each role.
        let rounds = (LATENCY_MEASURED / 2).div_ceil(requests.len());
        for (label, req) in &requests {
            let mut max_ms = 0.0f64;
            for _ in 0..rounds {
                let t0 = Instant::now();
                let dec = tool_allowlist::decide(&exec, Some(&read_only), Some(&repo_root), req);
                let ms = t0.elapsed().as_secs_f64() * 1000.0;
                max_ms = max_ms.max(ms);
                // Neither Planner nor unsandboxed cold 15k Tester may auto-approve past budget.
                assert!(
                    !dec.is_allow(),
                    "{role:?} [{label}] must fail closed / deny rather than auto-approve: {dec:?}"
                );
            }
            // Reported only: the wall time also holds the checkout check and the durable write.
            eprintln!("tracked 15k pinned wall [{role:?}/{label}]: max={max_ms:.2} ms");
        }
        measured.extend(held_audit_payloads(&w).into_iter().skip(measured_from));
    }
    assert_rules_p99_within_target("tracked 15k pinned", &measured);
}

/// R6-P1-5: `tool_allowlist::decide` for a Codex `shell` call MUST NOT block synchronously on
/// `allowlist_read_policy` before the timed worker starts: both an unrelated 1,250 ms writer
/// commit AND a slow `allowlist_read_policy` implementation stay bounded by `approval_timeout`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn codex_shell_allowlist_bounds_live_policy_read_under_one_deadline() {
    use std::sync::Barrier;
    use std::time::{Duration, Instant};
    use tamma_providers::driver::{
        ApprovalDecision, ApprovalHandler, ApprovalRequest, TurnExecutionContext,
    };
    use tamma_providers::tool_actions::ToolSet;
    use tamma_providers::tool_allowlist;

    // 1) Real `BrainStepApprovals` with an unrelated writer holding `workflows.sqlite` for 1,250 ms
    //    and a 75 ms `approval_timeout`: must NOT wait 1.30 s behind the writer.
    {
        let w = world().await;
        w.wf.governance_dial_set(json!({"value": 75}), "local:test")
            .unwrap();
        let repo = tempfile::tempdir().unwrap();
        let repo_root = tamma_core::paths::canonicalize(repo.path()).unwrap();

        let db_path = w.workflows_db.clone();
        let acquired = Arc::new(Barrier::new(2));
        let acq_c = Arc::clone(&acquired);
        let ext_writer = std::thread::spawn(move || {
            let conn = rusqlite::Connection::open(&db_path).unwrap();
            conn.execute_batch("BEGIN IMMEDIATE;").unwrap();
            acq_c.wait();
            std::thread::sleep(Duration::from_millis(1250));
            conn.execute_batch("ROLLBACK;").unwrap();
        });
        acquired.wait();

        // Also hold the in-process writer mutex (`self.store.conn`) via an unrelated write
        // blocked on the external SQLite transaction (exact `sync.log` scenario).
        let wf_writer = Arc::clone(&w.wf);
        let inproc_writer = std::thread::spawn(move || {
            let _ = wf_writer.governance_dial_set(json!({"value": 75}), "local:test");
        });
        std::thread::sleep(Duration::from_millis(30));

        let handler = Arc::new(BrainStepApprovals {
            step: "plan".into(),
            role: Role::Planner,
            in_worktree: true,
            workflows: Arc::downgrade(&w.wf),
            workflow: None,
            policy: tamma_providers::approvals::ReadPolicy {
                dial: 75,
                worktree_edits: false,
                ..Default::default()
            },
            scope: Some(repo_root.clone()),
            cancel: tokio_util::sync::CancellationToken::new(),
            confined_turn: Arc::new(tamma_providers::sandbox::TurnSandboxController::new()),
        });
        let exec = TurnExecutionContext::default()
            .with_approval_timeout(Duration::from_millis(75))
            .with_approvals(handler);
        let req = ApprovalRequest {
            request_id: "r-codex-sync-writer".into(),
            tool_name: "shell".into(),
            input: json!({"command": "sh -c 'echo hi'"}),
            tool_use_id: None,
            suggestions: None,
            tool_set: Some(ToolSet::Codex),
        };
        let read_only = tools(&["Read", "Grep", "Glob"]);
        let t0 = Instant::now();
        let dec = tool_allowlist::decide(&exec, Some(&read_only), Some(&repo_root), &req);
        let wall = t0.elapsed();
        assert!(!dec.is_allow(), "expected Deny, got {dec:?}");
        assert!(
            wall < Duration::from_millis(300),
            "Codex shell allowlist must NOT wait 1.25 s behind an unrelated writer (took {wall:?})"
        );
        ext_writer.join().unwrap();
        inproc_writer.join().unwrap();
    }

    // 2) Handler whose `allowlist_read_policy` itself stalls 1,250 ms: bounded by `approval_timeout`
    //    from gate entry, discarding the late result!
    {
        struct SlowPolicyHandler;
        impl ApprovalHandler for SlowPolicyHandler {
            fn decide(&self, _req: &ApprovalRequest) -> ApprovalDecision {
                ApprovalDecision::AllowOnce
            }
            fn allowlist_read_policy(
                &self,
                _req: &ApprovalRequest,
            ) -> Option<(tamma_providers::approvals::ReadPolicy, Option<PathBuf>)> {
                std::thread::sleep(Duration::from_millis(1250));
                Some((tamma_providers::approvals::ReadPolicy::default(), None))
            }
        }
        let exec = TurnExecutionContext::default()
            .with_approval_timeout(Duration::from_millis(75))
            .with_approvals(Arc::new(SlowPolicyHandler));
        let req = ApprovalRequest {
            request_id: "r-codex-slow-policy".into(),
            tool_name: "shell".into(),
            input: json!({"command": "echo hi"}),
            tool_use_id: None,
            suggestions: None,
            tool_set: Some(ToolSet::Codex),
        };
        let read_only = tools(&["Read", "Grep", "Glob"]);
        let t0 = Instant::now();
        let dec = tool_allowlist::decide(&exec, Some(&read_only), None, &req);
        let wall = t0.elapsed();
        assert!(
            !dec.is_allow(),
            "timed-out slow allowlist_read_policy must deny: {dec:?}"
        );
        assert!(
            wall < Duration::from_millis(300),
            "slow allowlist_read_policy must be bounded by 75 ms timeout (took {wall:?})"
        );
    }
}
