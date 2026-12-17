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
    // Read-only steps stay read-only: no write, no shell, no implement approval.
    let plan = TurnPermissions::for_call(Role::Planner, &tools(&["read", "grep", "glob"])).unwrap();
    assert_eq!(plan.tools, ["Read", "Grep", "Glob"]);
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn held_write_without_worktree_never_allows_original_checkout_and_enforces_role_denied() {
    use std::sync::atomic::AtomicBool;
    use tamma_providers::driver::ApprovalHandler;
    use tamma_providers::tool_allowlist::{AllowlistViolation, ToolCategory};

    let w = world().await;
    w.wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    let repo = tempfile::tempdir().unwrap();
    let target = repo.path().join("src/lib.rs");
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
    //    role_denied + routed as `fs.write.outside` (NEVER `fs.write.worktree` / `tool:file_write`).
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
        scope: Some(repo.path().to_path_buf()),
        cancel: tokio_util::sync::CancellationToken::new(),
        confined_turn: Arc::new(tamma_providers::sandbox::TurnSandboxController::new()),
    };
    let cancel_flag = AtomicBool::new(false);
    let (dec, may_change) =
        planner_handler.decide_outside_allowlist(&req, &violation, &cancel_flag);
    assert!(
        !dec.is_allow(),
        "planner without worktree must be denied: {dec:?}"
    );
    assert!(!may_change);

    // 2) Even an Implementer with NO managed worktree at dial 100 must NEVER auto-allow a held
    //    write to the original checkout: it routes as `fs.write.outside` (level 101 ALWAYS_HUMAN).
    let impl_handler = BrainStepApprovals {
        step: "implement".into(),
        role: Role::Implementer,
        in_worktree: false,
        workflows: Arc::downgrade(&w.wf),
        workflow: None,
        policy: tamma_providers::approvals::ReadPolicy {
            dial: 100,
            worktree_edits: false,
            ..Default::default()
        },
        scope: Some(repo.path().to_path_buf()),
        cancel: tokio_util::sync::CancellationToken::new(),
        confined_turn: Arc::new(tamma_providers::sandbox::TurnSandboxController::new()),
    };
    let (dec2, may_change2) = impl_handler.decide_outside_allowlist(&req, &violation, &cancel_flag);
    assert!(
        !dec2.is_allow(),
        "implementer without worktree must NEVER auto-allow edit in original checkout: {dec2:?}"
    );
    assert!(!may_change2);

    // Verify audit events recorded `fs.write.outside` (NOT `fs.write` / `tool:file_write`):
    // - Planner without worktree: immediately `refuse` (role_denied).
    // - Implementer without worktree at dial 100: `escalate` at level 101 (`always_human`)
    //   and denied because standalone has no inbox.
    let held_audits = held_audit_payloads(&w);
    assert_eq!(held_audits.len(), 2, "{held_audits:?}");
    assert_eq!(held_audits[0]["actionKey"], "fs.write.outside");
    assert_eq!(held_audits[0]["outcome"], "refuse");
    assert_eq!(held_audits[1]["actionKey"], "fs.write.outside");
    assert_eq!(held_audits[1]["level"], 101);
    assert_eq!(held_audits[1]["outcome"], "escalate");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn held_edit_preserves_matrix_action_and_strictest_level_across_targets() {
    use std::sync::atomic::AtomicBool;
    use tamma_providers::driver::ApprovalHandler;
    use tamma_providers::tool_allowlist::{AllowlistViolation, ToolCategory};

    let w = world().await;
    // Dial 50: allows `fs.write.worktree` (25), but MUST escalate/deny `config.ci.write` (70).
    w.wf.governance_dial_set(json!({"value": 50}), "local:test")
        .unwrap();
    let wt = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(wt.path().join("src")).unwrap();
    std::fs::create_dir_all(wt.path().join(".github/workflows")).unwrap();
    let src_file = wt.path().join("src/lib.rs");
    let ci_file = wt.path().join(".github/workflows/ci.yml");
    std::fs::write(&src_file, "pub fn ok() {}\n").unwrap();
    std::fs::write(&ci_file, "name: CI\n").unwrap();

    let handler = BrainStepApprovals {
        step: "verify".into(),
        role: Role::Implementer,
        in_worktree: true,
        workflows: Arc::downgrade(&w.wf),
        workflow: None, // standalone -> level > dial denies immediately instead of blocking
        policy: tamma_providers::approvals::ReadPolicy {
            dial: 50,
            worktree_edits: false,
            ..Default::default()
        },
        scope: Some(wt.path().to_path_buf()),
        cancel: tokio_util::sync::CancellationToken::new(),
        confined_turn: Arc::new(tamma_providers::sandbox::TurnSandboxController::new()),
    };
    let cancel_flag = AtomicBool::new(false);
    let violation = AllowlistViolation {
        tool_name: "Edit".into(),
        category: ToolCategory::Write,
        allowed_tools: vec!["Read".into()],
    };

    // 1) Normal worktree source edit -> `fs.write.worktree` (25 <= dial 50) -> Allow.
    let src_req = tamma_providers::driver::ApprovalRequest {
        request_id: "r-src".into(),
        tool_name: "Edit".into(),
        input: json!({"file_path": src_file.to_string_lossy()}),
        tool_use_id: None,
        suggestions: None,
        tool_set: Some(tamma_providers::tool_actions::ToolSet::Claude),
    };
    let (dec_src, _) = handler.decide_outside_allowlist(&src_req, &violation, &cancel_flag);
    assert!(
        dec_src.is_allow(),
        "src edit at 25 <= dial 50 should allow: {dec_src:?}"
    );

    // 2) CI workflow edit -> `config.ci.write` (70 > dial 50) -> NOT allowed at 25!
    let ci_req = tamma_providers::driver::ApprovalRequest {
        request_id: "r-ci".into(),
        tool_name: "Edit".into(),
        input: json!({"file_path": ci_file.to_string_lossy()}),
        tool_use_id: None,
        suggestions: None,
        tool_set: Some(tamma_providers::tool_actions::ToolSet::Claude),
    };
    let (dec_ci, _) = handler.decide_outside_allowlist(&ci_req, &violation, &cancel_flag);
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
        handler.decide_outside_allowlist(&patch_req, &patch_violation, &cancel_flag);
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
async fn held_tool_call_end_to_end_p99_is_under_100ms_on_realistic_repo() {
    use std::time::Instant;
    use tamma_providers::tool_allowlist::{AllowlistViolation, ToolCategory};

    let w = world().await;
    w.wf.governance_dial_set(json!({"value": 75}), "local:test")
        .unwrap();

    // Build a realistic git repo fixture: source tree, CI workflow, `.env`, and a sizable
    // `node_modules` directory so matcher walks + git checks run on real disk state.
    let repo = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(repo.path().join("src/modules")).unwrap();
    std::fs::create_dir_all(repo.path().join(".github/workflows")).unwrap();
    for i in 0..40 {
        std::fs::write(
            repo.path().join(format!("src/modules/mod_{i}.rs")),
            format!("pub fn f_{i}() -> usize {{ {i} }}\n"),
        )
        .unwrap();
    }
    std::fs::write(repo.path().join(".github/workflows/ci.yml"), "name: CI\n").unwrap();
    std::fs::write(repo.path().join(".env"), "API_KEY=secret\n").unwrap();
    for pkg in 0..20 {
        let dir = repo.path().join(format!("node_modules/pkg-{pkg}"));
        std::fs::create_dir_all(&dir).unwrap();
        for f in 0..10 {
            std::fs::write(dir.join(format!("file_{f}.js")), "module.exports = {};\n").unwrap();
        }
    }
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(repo.path())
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
        scope: Some(repo.path().to_path_buf()),
        cancel: tokio_util::sync::CancellationToken::new(),
        confined_turn: Arc::new(tamma_providers::sandbox::TurnSandboxController::new()),
    });
    let exec = tamma_providers::driver::TurnExecutionContext::default().with_approvals(handler);

    let src_path = repo
        .path()
        .join("src/modules/mod_0.rs")
        .to_string_lossy()
        .into_owned();
    let ci_path = repo
        .path()
        .join(".github/workflows/ci.yml")
        .to_string_lossy()
        .into_owned();
    let env_path = repo.path().join(".env").to_string_lossy().into_owned();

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
                request_id: "e2e-git".into(),
                tool_name: "Bash".into(),
                input: json!({"command": "git status"}),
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
    assert!(
        p99 <= 100.0,
        "end-to-end held tool-call p99 exceeded 100 ms on realistic repo: p50={p50:.2} ms, p99={p99:.2} ms, max={:.2} ms",
        wall_ms[N - 1]
    );

    let held_audits = held_audit_payloads(&w);
    assert!(held_audits.len() >= N + 2);
    // Skip the 2 warmup events and assert p99 of recorded decisionMs <= 100 ms.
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
    assert!(
        rec_p99 <= 100,
        "recorded end-to-end decisionMs p99={rec_p99} exceeded 100 ms"
    );
}
