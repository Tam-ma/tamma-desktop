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
            skill: None,
            timeout_ms: None,
        }],
        max_retries: 2,
        directive_hash: "0".repeat(64),
        expires_at_ms: 0,
        watermark_id: String::new(),
        review_vote: None,
        output_schema: None,
        labels: Vec::new(),
        step_kind: None,
        narration: None,
        timeout_ms: None,
        poll_interval_ms: None,
        retry_policy: None,
        approval_policy: None,
        reads_stages: Vec::new(),
        output: None,
        hash: None,
        for_each: None,
        brief_fill: None,
        after_calls: None,
        seats: Vec::new(),
        pass: None,
        count_targets: None,
        prompt: None,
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
            caps.satisfies(Some(&lite_plan.tools)),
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
    for name in ["GREP", "rm", "webfetch", "Task", "not_a_real_tool"] {
        assert!(
            matches!(
                TurnPermissions::for_call(Role::Planner, &tools(&[name])),
                Err(tamma_workflows::brain_tools::ToolAllowlistError::UnknownTool { .. })
            ),
            "{name}"
        );
    }
    assert!(matches!(
        TurnPermissions::for_call(Role::Planner, &tools(&["secret_rotate"])),
        Err(tamma_workflows::brain_tools::ToolAllowlistError::NoToolYet { .. })
    ));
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
        skill: None,
        timeout_ms: None,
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
        skill: None,
        timeout_ms: None,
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
    // A clear allow's record is written after the answer: let the writer catch up first.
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

/// The `DECISION.HELD.DENIED` payload and tags recorded for one gate's decision key.
pub(super) fn held_denied_event(
    w: &super::triage_run::World,
    decision_key: &str,
) -> (Value, Vec<(String, String)>) {
    w.wf.flush();
    let conn = rusqlite::Connection::open(&w.workflows_db).unwrap();
    let mut stmt = conn
        .prepare(
            "SELECT payload, tags FROM outbox WHERE event_type = 'DECISION.HELD.DENIED' \
             ORDER BY id",
        )
        .unwrap();
    let found: Vec<(Value, Vec<(String, String)>)> = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .unwrap()
        .map(|row| {
            let (payload, tags) = row.unwrap();
            (
                serde_json::from_str::<Value>(&payload).unwrap(),
                serde_json::from_str::<Vec<(String, String)>>(&tags).unwrap(),
            )
        })
        .filter(|(p, _)| p["decisionKey"] == decision_key)
        .collect();
    assert_eq!(found.len(), 1, "{decision_key}: {found:?}");
    found[0].clone()
}

/// The tags a held denial of `row`'s run carries.
pub(super) fn run_tags(row: &WorkflowRow) -> Vec<(String, String)> {
    vec![
        ("projectId".to_owned(), row.project_id.clone()),
        ("workflowId".to_owned(), row.workflow_id.clone()),
    ]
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
        inherited_env: Default::default(),
        step_scope: StepToolScope::legacy_unscoped_for_tests(),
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
        inherited_env: Default::default(),
        step_scope: StepToolScope::legacy_unscoped_for_tests(),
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
            inherited_env: Default::default(),
            step_scope: StepToolScope::legacy_unscoped_for_tests(),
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
        inherited_env: Default::default(),
        step_scope: StepToolScope::legacy_unscoped_for_tests(),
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
    // An allow is answered first and its record written after; a refusal is written before it
    // is answered. The writer is held, as on a slow runner, so the allow's record is still
    // queued here; the test waits for it before the next call, so the audits below read back
    // in call order.
    w.wf.pause_held_records_for_tests(true);
    let (dec_src, _) = handler.decide_outside_allowlist(&src_req, &violation, &ApprovalGate::new());
    assert!(
        dec_src.is_allow(),
        "src edit at 25 <= dial 50 should allow on writing step: {dec_src:?}"
    );
    assert_eq!(
        w.wf.queued_held_records_for_tests(),
        1,
        "the allow's record waits for the writer"
    );
    w.wf.pause_held_records_for_tests(false);
    let written_by = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while w.wf.queued_held_records_for_tests() > 0 {
        assert!(
            std::time::Instant::now() < written_by,
            "the allow's record was never written"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(held_audit_payloads(&w).len(), 1);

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

    let held_audits = held_audit_payloads(&w);
    assert_eq!(held_audits.len(), 3, "{held_audits:?}");
    assert_eq!(held_audits[0]["actionKey"], "fs.write");
    assert_eq!(held_audits[0]["level"], 25);
    assert_eq!(held_audits[1]["actionKey"], "fs.write.ci");
    assert_eq!(held_audits[1]["level"], 70);
    assert_eq!(held_audits[2]["actionKey"], "fs.write.ci");
    assert_eq!(held_audits[2]["level"], 70);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn held_tool_call_end_to_end_on_realistic_repo_reports_against_100ms_target() {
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
        inherited_env: Default::default(),
        step_scope: StepToolScope::legacy_unscoped_for_tests(),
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
    let _ = exec.decide_outside_allowlist(&cases[0].0, &cases[0].1);
    let _ = exec.decide_outside_allowlist(&cases[3].0, &cases[3].1);

    const N: usize = 100;
    let mut wall_ms = Vec::with_capacity(N);
    for i in 0..N {
        let (req, violation) = &cases[i % cases.len()];
        let t0 = Instant::now();
        let _decision = exec.decide_outside_allowlist(req, violation);
        wall_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
    }

    wall_ms.sort_by(|a, b| a.total_cmp(b));
    let p50 = wall_ms[N / 2];
    let p99_idx = (N * 99 / 100).saturating_sub(1).min(N - 1);
    let p99 = wall_ms[p99_idx];
    eprintln!(
        "held_tool_call realistic-repo end-to-end latency (N={N}): p50={p50:.2} ms, p99={p99:.2} ms, max={:.2} ms",
        wall_ms[N - 1]
    );
    // The 100 ms is a measured target for the rules decision, never a pass/fail limit: a miss
    // is recorded (`DECISION.TARGET.MISSED` + WARN, covered by tamma-workflows'
    // `held_tool_call_past_target_keeps_the_rules_outcome_and_warns`), so it is reported here.
    // The assert is a regression guard only, wide enough that machine load never trips it.
    const TARGET_MS: u64 = 100;
    const REGRESSION_BOUND_MS: u64 = 2_000;

    let held_audits = held_audit_payloads(&w);
    assert!(held_audits.len() >= N + 2);
    // Skip the 2 warmup events and assert p99 of recorded decisionMs <= target.
    let mut recorded: Vec<u64> = held_audits
        .iter()
        .skip(2)
        .map(|ev| {
            ev["decisionMs"]
                .as_u64()
                .expect("decisionMs recorded on DECISION.AUDIT.MADE")
        })
        .collect();
    recorded.sort_unstable();
    let rec_p99 = recorded[(recorded.len() * 99 / 100).saturating_sub(1)];
    let mut slowest: Vec<(u64, &Value, &Value)> = held_audits
        .iter()
        .skip(2)
        .map(|ev| {
            (
                ev["decisionMs"].as_u64().unwrap_or(0),
                &ev["actionKey"],
                &ev["outcome"],
            )
        })
        .collect();
    slowest.sort_by_key(|a| std::cmp::Reverse(a.0));
    slowest.truncate(5);
    let over_target = recorded.iter().filter(|ms| **ms > TARGET_MS).count();
    eprintln!(
        "recorded rules decisionMs: p99={rec_p99} ms, {over_target}/{} over the {TARGET_MS} ms \
         target; slowest: {slowest:?}",
        recorded.len()
    );
    assert!(
        rec_p99 <= REGRESSION_BOUND_MS,
        "recorded rules decisionMs p99={rec_p99} exceeded the {REGRESSION_BOUND_MS} ms \
         regression bound; slowest: {slowest:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn driver_to_decision_on_15k_file_repo_reports_against_100ms_target() {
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
        inherited_env: Default::default(),
        step_scope: StepToolScope::legacy_unscoped_for_tests(),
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

    // Warm up lazy TOML matrix/command-map statics once per process.
    let _ = tool_allowlist::decide(
        &exec,
        Some(&read_only),
        Some(&repo_root),
        &codex_requests[0].1,
    );

    const ROUNDS: usize = 10;
    // The 100 ms is a measured target for the rules decision, never a pass/fail limit: a miss
    // is recorded (`DECISION.TARGET.MISSED` + WARN, covered by tamma-workflows'
    // `held_tool_call_past_target_keeps_the_rules_outcome_and_warns`), so it is reported here.
    // The assert is a regression guard only: wide enough that machine load never trips it.
    // Each refusal here is written durably before it returns, so the wall time (reported)
    // also holds that fsync.
    const TARGET_MS: u64 = 100;
    const REGRESSION_BOUND_MS: u64 = 2_000;
    for (label, req) in &codex_requests {
        let mut samples = Vec::with_capacity(ROUNDS);
        for _ in 0..ROUNDS {
            let t0 = Instant::now();
            let dec = tool_allowlist::decide(&exec, Some(&read_only), Some(&repo_root), req);
            assert!(
                !dec.is_allow(),
                "15k-file [{label}] must fail closed / deny rather than auto-approve: {dec:?}"
            );
            samples.push(t0.elapsed().as_secs_f64() * 1000.0);
        }
        samples.sort_by(|a, b| a.total_cmp(b));
        let p99 = samples[ROUNDS - 1];
        eprintln!(
            "15k-file driver-to-decision [{label}]: p50={:.2} ms, max={p99:.2} ms",
            samples[ROUNDS / 2],
        );
    }

    // Every recorded rules `decisionMs` (skipping the 1 warmup) is reported against the
    // target and held under the regression bound.
    let held_audits = held_audit_payloads(&w);
    assert!(held_audits.len() >= 10, "{held_audits:?}");
    let mut over_target = 0usize;
    for ev in held_audits.iter().skip(1) {
        let ms = ev["decisionMs"]
            .as_u64()
            .expect("decisionMs recorded on DECISION.AUDIT.MADE");
        if ms > TARGET_MS {
            over_target += 1;
            eprintln!(
                "15k-file decisionMs={ms} over the {TARGET_MS} ms target: {} {}",
                ev["actionKey"], ev["outcome"]
            );
        }
        assert!(
            ms <= REGRESSION_BOUND_MS,
            "recorded decisionMs={ms} exceeded the {REGRESSION_BOUND_MS} ms regression bound \
             on the 15k-file fixture: {ev}"
        );
    }
    eprintln!(
        "15k-file: {over_target}/{} recorded decisions over the {TARGET_MS} ms target",
        held_audits.len() - 1
    );
}

/// Under SQLite write contention, a held `Read` under dial 75 is still allowed at once (the
/// rules read past the lock and the record is written after the answer), while a hard refusal
/// (`Read .env`) still refuses. "At once" is shown by order, not by a clock: the write lock is
/// held until the allow has come back, so an allow that waited for it could not return first.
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
        inherited_env: Default::default(),
        step_scope: StepToolScope::legacy_unscoped_for_tests(),
    });
    let exec = TurnExecutionContext::default().with_approvals(handler);
    let empty_allowlist: Vec<String> = Vec::new();

    // Hold a SQLite write lock until the test lets go of it (dropping the sender, which a failed
    // assertion does too): the rules read past it, and the allow's record waits for it on the
    // writer, after the answer. An allow that waited for the lock would hold it until the 60 s
    // limit, which only turns that wait into a failure instead of a hang.
    let db_path = w.workflows_db.clone();
    let lock_acquired = Arc::new(Barrier::new(2));
    let lock_acq_c = Arc::clone(&lock_acquired);
    let (release, held) = std::sync::mpsc::channel::<()>();
    let released = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let released_c = Arc::clone(&released);
    let locker = std::thread::spawn(move || {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch("BEGIN IMMEDIATE;").unwrap();
        lock_acq_c.wait();
        let _ = held.recv_timeout(std::time::Duration::from_secs(60));
        released_c.store(true, std::sync::atomic::Ordering::SeqCst);
        conn.execute_batch("ROLLBACK;").unwrap();
    });
    lock_acquired.wait();

    let read_req = ApprovalRequest {
        request_id: "r-contended-read".into(),
        tool_name: "Read".into(),
        input: json!({"file_path": readme.to_string_lossy()}),
        tool_use_id: None,
        suggestions: None,
        tool_set: Some(ToolSet::Claude),
    };
    let dec = tool_allowlist::decide(&exec, Some(&empty_allowlist), Some(&repo_root), &read_req);
    assert!(
        !released.load(std::sync::atomic::Ordering::SeqCst),
        "the allow waited behind the write lock"
    );
    assert!(
        matches!(dec, ApprovalDecision::AllowOnce),
        "a held Read under the dial is allowed whatever the write lock does: {dec:?}"
    );
    drop(release);
    locker.join().unwrap();

    // Its record lands once the lock is gone. `overTarget` only reports whether the rules took
    // longer than their 100 ms target, which a busy test machine decides, so it is only
    // required to be recorded.
    let audits = held_audit_payloads(&w);
    assert_eq!(audits.len(), 1, "{audits:?}");
    assert_eq!(audits[0]["actionKey"], "fs.read");
    assert_eq!(audits[0]["outcome"], "proceed");
    assert!(audits[0]["overTarget"].is_boolean(), "{}", audits[0]);

    // Hard refusal (`Read .env`) still wins even under 160 ms SQLite write contention. A refusal
    // is written before it is answered, so it waits for the lock: this one lets go after 160 ms.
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
        inherited_env: Default::default(),
        step_scope: StepToolScope::legacy_unscoped_for_tests(),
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
    let t = Instant::now();
    let dec = tool_allowlist::decide(&exec, Some(&empty_allowlist), Some(&repo_root), &read_req);
    let wall_ms = t.elapsed().as_millis();
    assert!(
        matches!(dec, ApprovalDecision::AllowOnce),
        "a slow audit write must never turn an automatic allow into anything else: {dec:?}"
    );
    assert!(
        wall_ms < 150,
        "the allow must not wait for its ~180 ms audit write, took {wall_ms} ms"
    );

    // The record is written afterwards, once, with the rules' own decision time.
    let audits = held_audit_payloads(&w);
    conn.execute_batch("DROP TRIGGER slow_audit_insert_test;")
        .unwrap();
    assert_eq!(audits.len(), 1, "expected exactly 1 audit row: {audits:?}");
    assert_eq!(audits[0]["actionKey"], "fs.read");
    assert_eq!(audits[0]["outcome"], "proceed");
    let recorded_ms = audits[0]["decisionMs"]
        .as_u64()
        .expect("decisionMs recorded");
    assert!(
        recorded_ms < 100,
        "decisionMs is the rules decision, not the slow write, got {recorded_ms}"
    );
}

/// A fully tracked 15,000-file git repository, clean at its base commit, with a pinned
/// `cargo test` check (`ProjectChecks::live`) at that commit.
fn tracked_15k_repo() -> (
    tempfile::TempDir,
    std::path::PathBuf,
    tamma_providers::project_checks::ProjectChecks,
) {
    use tamma_providers::project_checks::ProjectChecks;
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
    // The files are written with `\n`: no line-ending conversion on any runner's git.
    git(&["config", "core.autocrlf", "false"]);
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "track 15k files"]);
    let head = git(&["rev-parse", "HEAD"]);

    let mut pin = ProjectChecks::live(&repo_root, true).expect("project checks pin");
    pin.base_oid = Some(head);
    (repo, repo_root, pin)
}

/// The unsandboxed gate for `cargo test`, run by `tool` (`Bash`, or a generic `shell` with
/// `tool_set`), on [`tracked_15k_repo`] with the gate deadline given, and a fresh per-turn
/// checkout memo (nothing remembered from another call). `None`: the call is not one the
/// rules may decide alone (out of bounds), so it asks a person and never reaches the gate.
fn gate_cargo_test_until(
    repo_root: &Path,
    pin: &tamma_providers::project_checks::ProjectChecks,
    tool: (&str, tamma_providers::tool_actions::ToolSet),
    deadline: std::time::Instant,
) -> Option<(String, u8)> {
    gate_cargo_test_timed(repo_root, pin, tool, deadline).0
}

/// [`gate_cargo_test_until`], with how long the classification and the gate's own decision
/// took: where the gate's time goes when it is more than a walk of the checkout.
fn gate_cargo_test_timed(
    repo_root: &Path,
    pin: &tamma_providers::project_checks::ProjectChecks,
    tool: (&str, tamma_providers::tool_actions::ToolSet),
    deadline: std::time::Instant,
) -> (
    Option<(String, u8)>,
    std::time::Duration,
    std::time::Duration,
) {
    use std::time::{Duration, Instant};
    let policy = tamma_providers::approvals::ReadPolicy {
        dial: 75,
        worktree_edits: false,
        commands: vec![vec!["cargo".into(), "test".into()]],
        project_checks: Some(pin.clone()),
        ..Default::default()
    };
    let request = ApprovalRequest {
        request_id: "r-15k-gate".into(),
        tool_name: tool.0.into(),
        input: json!({"command": "cargo test"}),
        tool_use_id: None,
        suggestions: None,
        tool_set: Some(tool.1),
    };
    // As the gate's entry does before it classifies: the call's checks are remembered for it,
    // so the pinned check is verified once for the call, not once per place that asks.
    policy.checkout_memo.asking(&request.request_id);
    let started = Instant::now();
    let Some(classified) =
        bounded_classification_with_preclassified(&policy, Some(repo_root), &request, None)
    else {
        return (None, started.elapsed(), Duration::ZERO);
    };
    let classify = started.elapsed();
    let winning =
        tamma_decide::decision::DecisionModule::with_rules(policy.dial).preview(&classified);
    let started = Instant::now();
    let gated = shell_gate_from_classified(
        &policy,
        Some(repo_root),
        &request,
        CheckConfinement::Unsandboxed,
        &classified,
        winning,
        Some(deadline),
    );
    (gated, classify, started.elapsed())
}

/// R3-4, both sides of the deadline, with the deadline given rather than raced: on the clean
/// 15k checkout an expired gate deadline stops the checkout verification and the pinned
/// `cargo test` fails closed (`shell.run.local`), and a generous one lets it finish, so the
/// same call stays `test.run`. Its time is measured against the walk of the same checkout it
/// makes (`ProjectChecks::live_until`), timed beside it on the same machine, each the fastest
/// of three: the gate is that walk and a little more, so a gross regression (the checkout
/// walked again and again, work per file) shows as many walks, however slow or busy the runner
/// is. A clock limit did not: a busy Windows runner took 21 s for what macOS does in 0.5 s.
///
/// The command comes through `Bash`, read with the POSIX grammar on every OS, so this holds on
/// Windows too. A generic `shell` on Windows (PowerShell, cmd) is never split into parts: no
/// deadline is needed there, since it asks a person before any gate (checked below).
#[test]
fn a_pinned_check_on_a_15k_checkout_fails_closed_past_its_deadline_and_holds_within_it() {
    use std::time::{Duration, Instant};
    use tamma_providers::tool_actions::ToolSet;
    let (_repo, repo_root, pin) = tracked_15k_repo();
    let bash = ("Bash", ToolSet::Claude);

    #[cfg(windows)]
    assert_eq!(
        gate_cargo_test_until(
            &repo_root,
            &pin,
            ("shell", ToolSet::Codex),
            Instant::now() + Duration::from_secs(60)
        ),
        None,
        "a generic Windows shell asks a person"
    );

    let expired = gate_cargo_test_until(&repo_root, &pin, bash, Instant::now());
    assert_eq!(expired, Some(("shell.run.local".to_owned(), 85)));

    // The gate's time against the work it must do, timed beside it on the same machine: one
    // walk of the checkout (the pinned files), and Git comparing every tracked file's content
    // with the base (`git status` against an index read fresh from the base, which holds no
    // file stats: TAM-110, since an agent can forge stats). Each the fastest of five,
    // interleaved so a busy spell slows all. On top of that the gate asks Git a few small things
    // (its settings, `HEAD`, the index's flags, the base's gitlinks), side by side: about four
    // starts of Git's time in all, the starts competing. It may take a few walks' time besides:
    // more is the checkout walked again, Git calls one after another, or work per file.
    const MAX_WALKS: u32 = 4;
    const GIT_CALLS: u32 = 4;
    let mut walk = Duration::MAX;
    let mut content = Duration::MAX;
    let mut start_git = Duration::MAX;
    // Not part of the bound: how long finding `git` on `PATH` takes, for the message.
    let mut find_git = Duration::MAX;
    let env: Vec<(String, String)> = std::env::vars().collect();
    let mut took = Duration::MAX;
    let (mut classify, mut gate) = (Duration::MAX, Duration::MAX);
    for _ in 0..5 {
        let started = Instant::now();
        let live =
            tamma_providers::project_checks::ProjectChecks::live_until(&repo_root, true, None);
        walk = walk.min(started.elapsed());
        assert!(live.is_some(), "the checkout walk finished");
        content = content.min(content_compared(&repo_root));
        let started = Instant::now();
        let version = std::process::Command::new("git")
            .arg("--version")
            .output()
            .expect("git");
        start_git = start_git.min(started.elapsed());
        let started = Instant::now();
        let found = tamma_providers::detect::resolve_executable_in_env("git", &env, cfg!(windows));
        find_git = find_git.min(started.elapsed());
        assert!(found.is_some(), "git is on PATH");
        assert!(version.status.success(), "git starts");
        let started = Instant::now();
        let (generous, c, g) =
            gate_cargo_test_timed(&repo_root, &pin, bash, started + Duration::from_secs(120));
        took = took.min(started.elapsed());
        classify = classify.min(c);
        gate = gate.min(g);
        assert_eq!(
            generous.as_ref().map(|(id, _)| id.as_str()),
            Some(TEST_RUN),
            "a clean checkout verified in time keeps its pinned check: {generous:?}"
        );
    }
    assert!(
        took <= content + start_git * GIT_CALLS + walk * MAX_WALKS,
        "the gate on the 15k checkout took {took:?}, more than Git's content comparison of it \
         ({content:?}), {GIT_CALLS} starts of Git ({start_git:?} each) and {MAX_WALKS} walks of \
         it ({walk:?} each): classification {classify:?}, the gate's decision {gate:?}; finding \
         git on PATH {find_git:?}"
    );
}

/// How long Git takes to compare every tracked file of `repo_root` with `HEAD` by content: an
/// index read fresh from `HEAD` (no file stats, so every file is hashed), then `git status`
/// against it, as the gate's clean check does.
fn content_compared(repo_root: &Path) -> std::time::Duration {
    let index = tempfile::tempdir().unwrap();
    let index = index.path().join("index");
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(repo_root)
            .env("GIT_INDEX_FILE", &index)
            .output()
            .expect("git");
        assert!(out.status.success(), "git {args:?} failed");
        out.stdout
    };
    let started = std::time::Instant::now();
    git(&["read-tree", "HEAD"]);
    let status = git(&[
        "-c",
        "core.fsmonitor=false",
        "-c",
        "core.untrackedCache=false",
        "status",
        "--porcelain=v1",
        "-z",
        "--untracked-files=all",
        "--ignored=matching",
    ]);
    let took = started.elapsed();
    assert!(status.is_empty(), "the checkout is as at HEAD");
    took
}

/// R3-4, through the driver: on the tracked 15k checkout, a Planner's `cargo test` is refused
/// (the role floor), and every decision for the Planner and an unsandboxed Tester is recorded.
/// Whether the Tester's checkout verification finishes inside the real 100 ms gate budget
/// depends on the machine, so its outcome is not asserted here (the test above proves both
/// sides with the deadline given); each `decisionMs` is reported against the 100 ms target.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn driver_to_decision_on_tracked_15k_repo_with_pinned_cargo_check_is_recorded_against_its_target(
) {
    use std::time::Instant;
    use tamma_providers::driver::{ApprovalRequest, TurnExecutionContext};
    use tamma_providers::tool_actions::ToolSet;
    use tamma_providers::tool_allowlist;

    let w = world().await;
    w.wf.governance_dial_set(json!({"value": 75}), "local:test")
        .unwrap();

    let (_repo, repo_root, pin) = tracked_15k_repo();
    let read_only = tools(&["Read", "Grep", "Glob"]);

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
            inherited_env: Default::default(),
            step_scope: StepToolScope::legacy_unscoped_for_tests(),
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

        // Warm up one-time TOML statics once.
        let _ = tool_allowlist::decide(&exec, Some(&read_only), Some(&repo_root), &requests[0].1);
        let measured_from = held_audit_payloads(&w).len();

        for (label, req) in &requests {
            let mut max_ms = 0.0f64;
            for _ in 0..5 {
                let t0 = Instant::now();
                let dec = tool_allowlist::decide(&exec, Some(&read_only), Some(&repo_root), req);
                let ms = t0.elapsed().as_secs_f64() * 1000.0;
                max_ms = max_ms.max(ms);
                if role == Role::Planner {
                    assert!(
                        !dec.is_allow(),
                        "a Planner never runs `cargo test` [{label}]: {dec:?}"
                    );
                }
            }
            eprintln!("tracked 15k pinned [{role:?}/{label}]: max={max_ms:.2} ms");
        }
        // The 100 ms is a measured target, never a pass/fail limit: a miss is recorded
        // (`DECISION.TARGET.MISSED` + WARN), so it is reported here. The wall time above also
        // holds each refusal's durable write.
        const TARGET_MS: u64 = 100;
        let recorded: Vec<u64> = held_audit_payloads(&w)
            .iter()
            .skip(measured_from)
            .map(|ev| ev["decisionMs"].as_u64().expect("decisionMs recorded"))
            .collect();
        let over_target = recorded.iter().filter(|ms| **ms > TARGET_MS).count();
        eprintln!(
            "tracked 15k pinned [{role:?}]: {over_target}/{} decisions over the {TARGET_MS} ms \
             target: {recorded:?}",
            recorded.len()
        );
    }
}

/// R6-P1-5: `tool_allowlist::decide` for a Codex `shell` call MUST NOT block synchronously on
/// `allowlist_read_policy` before the timed worker starts: both an unrelated writer holding the
/// database AND a slow `allowlist_read_policy` implementation stay bounded by `approval_timeout`.
/// "Bounded" is shown by order, not by a clock: each stall is held until `decide` has answered,
/// and is checked to be still held then. A `decide` that waited for one could not answer first
/// (the holds end after 60 s only so such a regression fails instead of hanging).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn codex_shell_allowlist_bounds_live_policy_read_under_one_deadline() {
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    use std::sync::{mpsc, Barrier, Mutex};
    use std::time::Duration;
    use tamma_providers::driver::{
        ApprovalDecision, ApprovalHandler, ApprovalRequest, TurnExecutionContext,
    };
    use tamma_providers::tool_actions::ToolSet;
    use tamma_providers::tool_allowlist;
    const HOLD: Duration = Duration::from_secs(60);

    // 1) Real `BrainStepApprovals` with an unrelated writer holding `workflows.sqlite` until
    //    `decide` has answered, and a 75 ms `approval_timeout`: must NOT wait behind the writer.
    //    The live-policy read itself goes through the store's dedicated WAL `read_conn`, which
    //    the writer never blocks: this hold guards `decide`'s writer paths only. Part 2 holds
    //    the policy read.
    {
        let w = world().await;
        w.wf.governance_dial_set(json!({"value": 75}), "local:test")
            .unwrap();
        let repo = tempfile::tempdir().unwrap();
        let repo_root = tamma_core::paths::canonicalize(repo.path()).unwrap();

        let db_path = w.workflows_db.clone();
        let acquired = Arc::new(Barrier::new(2));
        let acq_c = Arc::clone(&acquired);
        let (release, held) = mpsc::channel::<()>();
        let writer_released = Arc::new(AtomicBool::new(false));
        let released_c = Arc::clone(&writer_released);
        let ext_writer = std::thread::spawn(move || {
            let conn = rusqlite::Connection::open(&db_path).unwrap();
            conn.execute_batch("BEGIN IMMEDIATE;").unwrap();
            acq_c.wait();
            let _ = held.recv_timeout(HOLD);
            released_c.store(true, SeqCst);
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
            inherited_env: Default::default(),
            step_scope: StepToolScope::legacy_unscoped_for_tests(),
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
        let dec = tool_allowlist::decide(&exec, Some(&read_only), Some(&repo_root), &req);
        assert!(
            !writer_released.load(SeqCst),
            "Codex shell allowlist waited behind an unrelated writer"
        );
        assert!(!dec.is_allow(), "expected Deny, got {dec:?}");
        drop(release);
        ext_writer.join().unwrap();
        inproc_writer.join().unwrap();
    }

    // 2) Handler whose `allowlist_read_policy` itself stalls until `decide` has answered: bounded
    //    by `approval_timeout` from gate entry, discarding the late result!
    {
        struct SlowPolicyHandler {
            started: Mutex<mpsc::Sender<()>>,
            held: Mutex<mpsc::Receiver<()>>,
            finished: Arc<AtomicBool>,
        }
        impl ApprovalHandler for SlowPolicyHandler {
            fn decide(&self, _req: &ApprovalRequest) -> ApprovalDecision {
                ApprovalDecision::AllowOnce
            }
            fn allowlist_read_policy(
                &self,
                _req: &ApprovalRequest,
            ) -> Option<(tamma_providers::approvals::ReadPolicy, Option<PathBuf>)> {
                let _ = self
                    .started
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .send(());
                let _ = self
                    .held
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .recv_timeout(HOLD);
                self.finished.store(true, SeqCst);
                Some((tamma_providers::approvals::ReadPolicy::default(), None))
            }
        }
        let (release, held) = mpsc::channel::<()>();
        let (started, read_started) = mpsc::channel::<()>();
        let read_finished = Arc::new(AtomicBool::new(false));
        let exec = TurnExecutionContext::default()
            .with_approval_timeout(Duration::from_millis(75))
            .with_approvals(Arc::new(SlowPolicyHandler {
                started: Mutex::new(started),
                held: Mutex::new(held),
                finished: Arc::clone(&read_finished),
            }));
        let req = ApprovalRequest {
            request_id: "r-codex-slow-policy".into(),
            tool_name: "shell".into(),
            input: json!({"command": "echo hi"}),
            tool_use_id: None,
            suggestions: None,
            tool_set: Some(ToolSet::Codex),
        };
        let read_only = tools(&["Read", "Grep", "Glob"]);
        let dec = tool_allowlist::decide(&exec, Some(&read_only), None, &req);
        assert!(
            !read_finished.load(SeqCst),
            "decide waited for the slow allowlist_read_policy"
        );
        assert!(
            !dec.is_allow(),
            "timed-out slow allowlist_read_policy must deny: {dec:?}"
        );
        // The read did begin (on the timed worker): a `decide` that skipped it would also
        // answer before it finished, and prove nothing.
        read_started
            .recv_timeout(HOLD)
            .expect("decide never started the slow allowlist_read_policy");
        drop(release);
    }
}

/// Each early denial on the held path (a wake a workflow step may not schedule, a cancelled
/// step) is written under the gate's decision key before it is answered, as the rules' own
/// denials are.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn held_early_denials_are_written_before_they_are_answered() {
    use tamma_providers::driver::{ApprovalGate, ApprovalHandler, ApprovalRequest};
    use tamma_providers::tool_allowlist::{AllowlistViolation, ToolCategory};
    use tamma_workflows::engine::HeldToolDecision;

    let w = world().await;
    let handler = |cancel: tokio_util::sync::CancellationToken| BrainStepApprovals {
        step: "plan".into(),
        role: Role::Planner,
        in_worktree: true,
        workflows: Arc::downgrade(&w.wf),
        workflow: None,
        policy: tamma_providers::approvals::ReadPolicy {
            dial: 75,
            workflow_step: true,
            ..Default::default()
        },
        scope: None,
        cancel,
        confined_turn: Arc::new(tamma_providers::sandbox::TurnSandboxController::new()),
        inherited_env: Default::default(),
        step_scope: StepToolScope::legacy_unscoped_for_tests(),
    };
    let call = |tool: &str| {
        (
            ApprovalRequest {
                request_id: format!("r-{tool}"),
                tool_name: tool.into(),
                input: json!({}),
                tool_use_id: None,
                suggestions: None,
                tool_set: Some(tamma_providers::tool_actions::ToolSet::Claude),
            },
            AllowlistViolation {
                tool_name: tool.into(),
                category: ToolCategory::Other,
                allowed_tools: vec!["Read".into()],
            },
        )
    };
    let written = |gate: &ApprovalGate| match w
        .wf
        .held_tool_decision_for_tests(gate.decision_key())
        .unwrap()
    {
        Some(HeldToolDecision::Deny { reason, .. }) => reason,
        other => panic!("no terminal denial written: {other:?}"),
    };

    // A wake a workflow step may not schedule: refused, and written.
    let (req, violation) = call("ScheduleWakeup");
    let gate = ApprovalGate::new();
    let (decision, _) = handler(tokio_util::sync::CancellationToken::new())
        .decide_outside_allowlist(&req, &violation, &gate);
    assert!(!decision.is_allow(), "{decision:?}");
    assert_eq!(
        written(&gate),
        tamma_providers::turns::WORKFLOW_SLEEP_REFUSAL
    );
    let (event, tags) = held_denied_event(&w, gate.decision_key());
    assert_eq!(event["state"], "refuse");
    assert_eq!(
        event["reason"],
        tamma_providers::turns::WORKFLOW_SLEEP_REFUSAL
    );
    assert!(
        tags.is_empty(),
        "a call outside any run has no run tags: {tags:?}"
    );

    // A cancelled step: expired, and written.
    let (req, violation) = call("Bash");
    let cancel = tokio_util::sync::CancellationToken::new();
    cancel.cancel();
    let gate = ApprovalGate::new();
    let (decision, _) = handler(cancel).decide_outside_allowlist(&req, &violation, &gate);
    assert!(!decision.is_allow(), "{decision:?}");
    assert_eq!(written(&gate), "the step was cancelled");
    let (event, tags) = held_denied_event(&w, gate.decision_key());
    assert_eq!(event["state"], "expired");
    assert_eq!(event["reason"], "the step was cancelled");
    assert!(
        tags.is_empty(),
        "a call outside any run has no run tags: {tags:?}"
    );

    // Inside a run, both denials carry its tags.
    let row = w.executor("acme/gridcalc#140").workflow.clone().unwrap();
    let in_run = |cancel: tokio_util::sync::CancellationToken| BrainStepApprovals {
        workflow: Some(row.clone()),
        ..handler(cancel)
    };
    let (req, violation) = call("ScheduleWakeup");
    let gate = ApprovalGate::new();
    let _ = in_run(tokio_util::sync::CancellationToken::new())
        .decide_outside_allowlist(&req, &violation, &gate);
    assert_eq!(held_denied_event(&w, gate.decision_key()).1, run_tags(&row));
    let (req, violation) = call("Bash");
    let cancel = tokio_util::sync::CancellationToken::new();
    cancel.cancel();
    let gate = ApprovalGate::new();
    let _ = in_run(cancel).decide_outside_allowlist(&req, &violation, &gate);
    assert_eq!(held_denied_event(&w, gate.decision_key()).1, run_tags(&row));
}

/// D15-5 CT-5: `(architect, "network-architecture")` loads the registered skill prompt/schema
/// into the turn input while model lookup stays strictly on canonical `architect` (ignoring
/// `ModelTier`), and an unregistered or incompatible skill is explicitly rejected without
/// calling the provider.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d15_5_skill_attaches_prompt_ignores_model_tier_and_rejects_unregistered_skill() {
    let w = world().await;
    // Add a second model (`haiku`) behind `opus` in `architect`'s D13 model order so we can
    // verify #1 (`opus`) always wins regardless of `ModelTier::Fast` vs `ModelTier::Frontier`.
    w.hub
        .register(
            serde_json::from_value(json!({
                "instance_id": "fast-acct",
                "driver": "claude",
                "account_home": "isolated",
                "models": ["haiku"]
            }))
            .unwrap(),
        )
        .unwrap();
    w.hub
        .set_roles(
            serde_json::from_value(json!({
                "roles": [
                    {
                        "role": "architect",
                        "entries": [
                            {"instance_id": "local", "model": "opus"},
                            {"instance_id": "fast-acct", "model": "haiku"}
                        ]
                    },
                    {"role": "reviewer", "entries": [{"instance_id": "local", "model": "opus"}]},
                    {"role": "orchestrator", "entries": [{"instance_id": "local", "model": "opus"}]},
                    {"role": "product_owner", "entries": [{"instance_id": "local", "model": "opus"}]},
                    {"role": "tester", "entries": [{"instance_id": "local", "model": "opus"}]},
                    {"role": "ux_designer", "entries": [{"instance_id": "local", "model": "opus"}]}
                ]
            }))
            .unwrap(),
        )
        .unwrap();

    // 1. Registered skill `(architect, "network-architecture")` with `ModelTier::Fast`
    //    still selects #1 in `architect`'s D13 order (`opus`) and injects the skill prompt.
    w.account
        .next_turn_from(|_| reply(r#"{"tasks":["Design VPC ingress"]}"#.to_owned()));
    let exec = w.executor("acme/gridcalc#155");
    let mut directive = plan_directive();
    directive.role = Role::Architect;
    directive.recommended_tier = ModelTier::Fast;
    let call_fast = ExactCall::ProviderTurn {
        role: Role::Architect,
        tier: ModelTier::Fast,
        allowed_tools: tools(&["read", "grep", "glob"]),
        max_turns: Some(12),
        skill: Some("network-architecture".into()),
        timeout_ms: None,
    };
    directive.exact_calls = vec![call_fast.clone()];
    let cancel = tokio_util::sync::CancellationToken::new();
    let ctx = StepContext {
        run_id: "run-d15-5-fast",
        depth: 0,
        directive: &directive,
        cancel: &cancel,
    };
    let outcome = tokio::task::block_in_place(|| exec.execute(&ctx, &call_fast));
    assert_eq!(
        (outcome.status, outcome.note.as_deref()),
        (CallStatus::Succeeded, None)
    );
    assert_eq!(outcome.executed_role, Some(CanonicalRole::Architect));

    // 2. Same role with `ModelTier::Frontier` also selects `opus`.
    w.account
        .next_turn_from(|_| reply(r#"{"tasks":["Design VPC ingress"]}"#.to_owned()));
    let call_frontier = ExactCall::ProviderTurn {
        role: Role::Architect,
        tier: ModelTier::Frontier,
        allowed_tools: tools(&["read", "grep", "glob"]),
        max_turns: Some(12),
        skill: Some("network-architecture".into()),
        timeout_ms: None,
    };
    directive.recommended_tier = ModelTier::Frontier;
    directive.exact_calls = vec![call_frontier.clone()];
    let ctx_frontier = StepContext {
        run_id: "run-d15-5-frontier",
        depth: 0,
        directive: &directive,
        cancel: &cancel,
    };
    let outcome_frontier =
        tokio::task::block_in_place(|| exec.execute(&ctx_frontier, &call_frontier));
    assert_eq!(
        (outcome_frontier.status, outcome_frontier.note.as_deref()),
        (CallStatus::Succeeded, None)
    );
    assert_eq!(
        outcome_frontier.executed_role,
        Some(CanonicalRole::Architect)
    );

    let requests = w.account.requests();
    assert_eq!(requests.len(), 2);
    for req in &requests {
        assert_eq!(req.model, "opus");
        assert!(
            req.input.contains("Attached skill: `network-architecture`"),
            "skill prompt must be attached"
        );
        assert!(
            req.input.contains("skill.network-architecture.v1"),
            "skill output schema must be attached"
        );
    }

    // 3. Unregistered skill is explicitly rejected BEFORE calling any provider.
    let bad_call = ExactCall::ProviderTurn {
        role: Role::Architect,
        tier: ModelTier::Balanced,
        allowed_tools: tools(&["read"]),
        max_turns: Some(4),
        skill: Some("unregistered-skill".into()),
        timeout_ms: None,
    };
    directive.exact_calls = vec![bad_call.clone()];
    let ctx_bad = StepContext {
        run_id: "run-d15-5-bad",
        depth: 0,
        directive: &directive,
        cancel: &cancel,
    };
    let blocked = tokio::task::block_in_place(|| exec.execute(&ctx_bad, &bad_call));
    assert_eq!(blocked.status, CallStatus::Blocked);
    assert_eq!(blocked.note.as_deref(), Some("provider_turn.unknown_skill"));
    assert_eq!(
        w.account.requests().len(),
        2,
        "unregistered skill must never dispatch a provider turn"
    );

    // 4. Role-incompatible skill (architect skill on developer) is also rejected explicitly.
    let wrong_role_call = ExactCall::ProviderTurn {
        role: Role::Developer,
        tier: ModelTier::Balanced,
        allowed_tools: tools(&["read"]),
        max_turns: Some(4),
        skill: Some("network-architecture".into()),
        timeout_ms: None,
    };
    let blocked_role = tokio::task::block_in_place(|| exec.execute(&ctx_bad, &wrong_role_call));
    assert_eq!(blocked_role.status, CallStatus::Blocked);
    assert_eq!(
        blocked_role.note.as_deref(),
        Some("provider_turn.unknown_skill")
    );
    assert_eq!(w.account.requests().len(), 2);

    // 5. Newly registered skills (`project-management`, `ux-accessibility`, `ux-design`)
    //    attach cleanly for their permitted roles and stay bound to the step's canonical role.
    for (role, skill, schema, body_snippet) in [
        (
            Role::ProductOwner,
            "project-management",
            "skill.project-management.v1",
            "critical-path risks",
        ),
        (
            Role::Tester,
            "ux-accessibility",
            "skill.ux-accessibility.v1",
            "WCAG 2.1 AA",
        ),
        (
            Role::UxDesigner,
            "ux-design",
            "skill.ux-design.v1",
            "token-grounded user flows",
        ),
    ] {
        let call = ExactCall::ProviderTurn {
            role,
            tier: ModelTier::Balanced,
            allowed_tools: tools(&["read"]),
            max_turns: Some(4),
            skill: Some(skill.into()),
            timeout_ms: None,
        };
        let mut dir = directive.clone();
        dir.role = role;
        dir.exact_calls = vec![call.clone()];
        let ctx_skill = StepContext {
            run_id: "run-d15-5-new-skills",
            depth: 0,
            directive: &dir,
            cancel: &cancel,
        };
        let before = w.account.requests().len();
        w.account
            .next_turn_from(|_| reply(r#"{"summary":"ok"}"#.to_owned()));
        let out = tokio::task::block_in_place(|| exec.execute(&ctx_skill, &call));
        assert_eq!(
            out.status,
            CallStatus::Succeeded,
            "skill `{skill}` failed: {out:?}"
        );
        assert_eq!(
            out.executed_role,
            Some(role.canonical()),
            "skill `{skill}` must keep executed_role on the step's canonical role"
        );
        let reqs = w.account.requests();
        assert_eq!(reqs.len(), before + 1);
        let prompt = &reqs.last().unwrap().input;
        assert!(
            prompt.contains(&format!("Attached skill: `{skill}`")),
            "prompt missing attached skill `{skill}`: {prompt}"
        );
        assert!(
            prompt.contains(schema),
            "prompt missing schema `{schema}`: {prompt}"
        );
        assert!(
            prompt.contains(body_snippet),
            "prompt missing markdown body snippet `{body_snippet}` for `{skill}`: {prompt}"
        );
    }
}
