//! End-to-end tests for generic matrix-key tool resolution in Brain provider turns:
//! - A `tracker_read` step can list/view issues (shell + Tamma MCP) but cannot close one, write
//!   files, run arbitrary shell, or trigger the test gate, and needs no confirmed test command.
//! - Mixed harness + matrix names keep each channel scoped to what authorized it.
//! - Unknown names refuse the turn and name the offending entry.
//! - Matrix actions with no executable tool yet refuse the turn clearly (`tool_unavailable`),
//!   never silently skipped.
//! - A made-up Full-style multi-step flow runs through the real `DaemonExecutor` with a stub
//!   model (zero real flow content).

use super::triage_run::{reply, world};
use super::*;
use serde_json::json;
use tamma_brain_client::protocol::{ModelTier, StepDirective};
use tamma_providers::driver::{ApprovalDecision, ApprovalRequest, TurnExecutionContext};
use tamma_providers::tool_actions::ToolSet;
use tamma_providers::tool_allowlist;

fn tools(names: &[&str]) -> Vec<String> {
    names.iter().map(|s| (*s).to_owned()).collect()
}

fn step_directive(
    step_id: &str,
    step_seq: u32,
    stage_id: &str,
    role: Role,
    allowed_tools: &[&str],
    brief: &str,
) -> StepDirective {
    StepDirective {
        step_id: step_id.into(),
        step_seq,
        stage_id: stage_id.into(),
        pack_version: "made-up-test@1.0.0".into(),
        workflow_version: "made-up-full-flow@1".into(),
        role,
        recommended_tier: ModelTier::Frontier,
        compiled_brief: brief.into(),
        acceptance_checks: vec![],
        exact_calls: vec![ExactCall::ProviderTurn {
            role,
            tier: ModelTier::Frontier,
            allowed_tools: tools(allowed_tools),
            max_turns: Some(8),
            skill: None,
        }],
        max_retries: 1,
        directive_hash: "0".repeat(64),
        expires_at_ms: 0,
        watermark_id: String::new(),
        review_vote: None,
        output_schema: None,
        labels: Vec::new(),
    }
}

fn bash_req(id: &str, cmd: &str) -> ApprovalRequest {
    ApprovalRequest {
        request_id: id.into(),
        tool_name: "Bash".into(),
        input: json!({ "command": cmd }),
        tool_use_id: None,
        suggestions: None,
        tool_set: Some(ToolSet::Claude),
    }
}

fn mcp_req(id: &str, tool: &str, input: Value) -> ApprovalRequest {
    ApprovalRequest {
        request_id: id.into(),
        tool_name: tool.into(),
        input,
        tool_use_id: None,
        suggestions: None,
        tool_set: Some(ToolSet::Claude),
    }
}

fn edit_req(id: &str, path: &std::path::Path) -> ApprovalRequest {
    ApprovalRequest {
        request_id: id.into(),
        tool_name: "Edit".into(),
        input: json!({
            "file_path": path.to_string_lossy(),
            "old_string": "a",
            "new_string": "b",
        }),
        tool_use_id: None,
        suggestions: None,
        tool_set: Some(ToolSet::Claude),
    }
}

fn read_req(id: &str, path: &std::path::Path) -> ApprovalRequest {
    ApprovalRequest {
        request_id: id.into(),
        tool_name: "Read".into(),
        input: json!({ "file_path": path.to_string_lossy() }),
        tool_use_id: None,
        suggestions: None,
        tool_set: Some(ToolSet::Claude),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tracker_read_step_lists_issues_but_cannot_close_mutate_or_run_arbitrary_shell() {
    let w = world().await;
    let perms = TurnPermissions::for_call(Role::Developer, &tools(&["tracker_read"]))
        .expect("tracker_read resolves");
    assert!(!perms.write, "tracker_read must not grant writes");
    assert!(
        !perms.harness_shell,
        "tracker_read must not grant harness shell"
    );
    assert!(
        !perms.actions.iter().any(|(k, _)| *k == "tool:test_run"),
        "tracker_read must not require tool:test_run gate: {:?}",
        perms.actions
    );
    assert!(
        !perms.needs_worktree(),
        "tracker_read must not require a worktree"
    );

    let step_scope = StepToolScope::from_permissions(&perms);
    let repo = tempfile::tempdir().unwrap();
    let repo_root = tamma_core::paths::canonicalize(repo.path()).unwrap();
    let handler = Arc::new(BrainStepApprovals {
        step: "gather-issues".into(),
        role: Role::Developer,
        in_worktree: false,
        workflows: Arc::downgrade(&w.wf),
        workflow: None,
        policy: tamma_providers::approvals::ReadPolicy {
            dial: 75,
            worktree_edits: false,
            commands: vec![vec!["cargo".into(), "test".into()]],
            allowed_matrix_actions: perms.allowed_matrix_actions.clone(),
            allows_mcp_proxy: perms.allows_mcp_proxy,
            inherited_env: Some(tamma_decide::matrix::InheritedEnv::empty_known()),
            ..Default::default()
        },
        scope: Some(repo_root.clone()),
        cancel: tokio_util::sync::CancellationToken::new(),
        confined_turn: Arc::new(tamma_providers::sandbox::TurnSandboxController::new()),
        inherited_env: Arc::new(std::sync::Mutex::new(Some(
            tamma_decide::matrix::InheritedEnv::empty_known(),
        ))),
        step_scope,
    });
    let exec = TurnExecutionContext::default().with_approvals(handler);
    let allowed = Some(perms.tools.as_slice());

    // Allowed: listing/viewing issues via `gh` and reading via Tamma's issue MCP tool.
    assert_eq!(
        tool_allowlist::decide(
            &exec,
            allowed,
            Some(&repo_root),
            &bash_req("list", "gh issue list --state open --limit 10"),
        ),
        ApprovalDecision::AllowOnce,
        "gh issue list must be allowed on a tracker_read step"
    );
    assert_eq!(
        tool_allowlist::decide(
            &exec,
            allowed,
            Some(&repo_root),
            &bash_req("view", "gh issue view 42"),
        ),
        ApprovalDecision::AllowOnce,
        "gh issue view must be allowed on a tracker_read step"
    );
    assert_eq!(
        tool_allowlist::decide(
            &exec,
            allowed,
            Some(&repo_root),
            &mcp_req(
                "mcp-read",
                "mcp__tamma__tamma_issue_read",
                json!({"issue": "#42"})
            ),
        ),
        ApprovalDecision::AllowOnce,
        "tamma_issue_read must be allowed on a tracker_read step"
    );

    // Denied: closing an issue, mutating an issue, arbitrary shell, tests, or file edits.
    let denied_cases = [
        ("close", bash_req("close", "gh issue close 42")),
        (
            "mcp-update",
            mcp_req(
                "mcp-update",
                "mcp__tamma__tamma_issue_update",
                json!({"issue": "#42", "state": "closed"}),
            ),
        ),
        ("commit", bash_req("commit", "git commit -m nope")),
        ("arbitrary-ls", bash_req("ls", "ls -la")),
        ("cargo-test", bash_req("test", "cargo test")),
        ("rm", bash_req("rm", "rm -rf src")),
        ("edit", edit_req("edit", &repo_root.join("README.md"))),
    ];
    for (label, req) in denied_cases {
        let decision = tool_allowlist::decide(&exec, allowed, Some(&repo_root), &req);
        assert!(
            matches!(decision, ApprovalDecision::Deny { .. }),
            "tracker_read step must refuse '{label}', got {decision:?}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mixed_harness_and_matrix_names_scope_each_channel_independently() {
    let w = world().await;
    let perms = TurnPermissions::for_call(
        Role::Planner,
        &tools(&["read", "grep", "tracker_read", "web_fetch"]),
    )
    .expect("mixed names resolve");
    assert!(perms.harness_read);
    assert!(!perms.harness_write && !perms.write);
    assert!(!perms.harness_shell && perms.matrix_shell);

    let step_scope = StepToolScope::from_permissions(&perms);
    let repo = tempfile::tempdir().unwrap();
    let repo_root = tamma_core::paths::canonicalize(repo.path()).unwrap();
    let sample_file = repo_root.join("sample.txt");
    std::fs::write(&sample_file, "hello\n").unwrap();

    let handler = Arc::new(BrainStepApprovals {
        step: "mixed-step".into(),
        role: Role::Planner,
        in_worktree: false,
        workflows: Arc::downgrade(&w.wf),
        workflow: None,
        policy: tamma_providers::approvals::ReadPolicy {
            dial: 75,
            worktree_edits: false,
            allowed_matrix_actions: perms.allowed_matrix_actions.clone(),
            allows_mcp_proxy: perms.allows_mcp_proxy,
            inherited_env: Some(tamma_decide::matrix::InheritedEnv::empty_known()),
            ..Default::default()
        },
        scope: Some(repo_root.clone()),
        cancel: tokio_util::sync::CancellationToken::new(),
        confined_turn: Arc::new(tamma_providers::sandbox::TurnSandboxController::new()),
        inherited_env: Arc::new(std::sync::Mutex::new(Some(
            tamma_decide::matrix::InheritedEnv::empty_known(),
        ))),
        step_scope,
    });
    let exec = TurnExecutionContext::default().with_approvals(handler);
    let allowed = Some(perms.tools.as_slice());

    // Harness Read is allowed; tracker_read Bash is allowed.
    assert_eq!(
        tool_allowlist::decide(
            &exec,
            allowed,
            Some(&repo_root),
            &read_req("r1", &sample_file),
        ),
        ApprovalDecision::AllowOnce
    );
    assert_eq!(
        tool_allowlist::decide(
            &exec,
            allowed,
            Some(&repo_root),
            &bash_req("b1", "gh issue list"),
        ),
        ApprovalDecision::AllowOnce
    );

    // Unlisted shell action (`ls`, `git status`, `gh issue close`) and edits are refused.
    for (label, req) in [
        ("ls", bash_req("ls", "ls -la")),
        ("git-status", bash_req("gs", "git status")),
        ("close", bash_req("close", "gh issue close 7")),
        ("edit", edit_req("edit", &sample_file)),
    ] {
        let dec = tool_allowlist::decide(&exec, allowed, Some(&repo_root), &req);
        assert!(
            matches!(dec, ApprovalDecision::Deny { .. }),
            "mixed step must deny '{label}', got {dec:?}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unknown_tool_and_no_tool_yet_refuse_turn_and_name_offending_entry() {
    let w = world().await;
    let exec = w.executor("acme/demo#1");
    let cancel = tokio_util::sync::CancellationToken::new();

    // 1. Unknown tool name: refuses turn, names the unknown entry, invokes no provider turn.
    let unknown_dir = step_directive(
        "s-unknown",
        1,
        "gather",
        Role::Planner,
        &["read", "bogus_mystery_tool"],
        "## gather\nMade-up step.",
    );
    let unknown_ctx = StepContext {
        run_id: "run-unknown-tool",
        depth: 0,
        directive: &unknown_dir,
        cancel: &cancel,
    };
    let unknown_out =
        tokio::task::block_in_place(|| exec.execute(&unknown_ctx, &unknown_dir.exact_calls[0]));
    assert_eq!(unknown_out.status, CallStatus::Blocked);
    assert_eq!(
        unknown_out.note.as_deref(),
        Some("provider_turn.invalid_tool_allowlist")
    );
    assert!(
        unknown_out
            .local_detail
            .as_deref()
            .is_some_and(|d| d.contains("bogus_mystery_tool")),
        "error detail must name the unknown tool, got {:?}",
        unknown_out.local_detail
    );

    // 2. Known matrix action with no executable tool yet: refused clearly, never silently skipped.
    let no_tool_dir = step_directive(
        "s-no-tool",
        2,
        "rotate",
        Role::Devops,
        &["read", "secret_rotate"],
        "## rotate\nMade-up step.",
    );
    let no_tool_ctx = StepContext {
        run_id: "run-no-tool-yet",
        depth: 0,
        directive: &no_tool_dir,
        cancel: &cancel,
    };
    let no_tool_out =
        tokio::task::block_in_place(|| exec.execute(&no_tool_ctx, &no_tool_dir.exact_calls[0]));
    assert_eq!(no_tool_out.status, CallStatus::Blocked);
    assert_eq!(
        no_tool_out.note.as_deref(),
        Some("provider_turn.tool_unavailable")
    );
    assert!(
        no_tool_out
            .local_detail
            .as_deref()
            .is_some_and(|d| d.contains("secret.rotate") && d.contains("secret_rotate")),
        "error detail must name the unavailable action, got {:?}",
        no_tool_out.local_detail
    );

    assert!(
        w.account.requests().is_empty(),
        "neither refused step may launch a provider turn"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn full_style_made_up_flow_runs_through_real_executor_with_stub_model() {
    let w = world().await;
    let exec = w.executor("acme/demo#9");
    let cancel = tokio_util::sync::CancellationToken::new();

    // Stub model replies for 3 made-up Full-style steps using matrix keys + harness tools.
    w.account
        .next_turn_from(|_| reply(r#"{"tasks":["Check workflow file"]}"#.to_owned()));
    w.account
        .next_turn_from(|_| reply("Updated made-up CI workflow.".to_owned()));
    w.account
        .next_turn_from(|_| reply("Checked made-up git summary.".to_owned()));

    // Step 1: read + grep + tracker_read (no confirmed test command configured!).
    let step1 = step_directive(
        "madeup-1",
        1,
        "discover",
        Role::Planner,
        &["read", "grep", "tracker_read"],
        "## discover\nList made-up items.",
    );
    let out1 = tokio::task::block_in_place(|| {
        exec.execute(
            &StepContext {
                run_id: "run-madeup-full",
                depth: 0,
                directive: &step1,
                cancel: &cancel,
            },
            &step1.exact_calls[0],
        )
    });
    assert_eq!(
        (out1.status, out1.note.as_deref()),
        (CallStatus::Succeeded, None),
        "step 1 (read + grep + tracker_read) must succeed without a confirmed test command"
    );

    // Step 2: read + fs_write_ci (scoped write to CI files only).
    let step2 = step_directive(
        "madeup-2",
        2,
        "update-ci",
        Role::Developer,
        &["read", "fs_write_ci"],
        "## update-ci\nAdjust made-up CI workflow.",
    );
    let out2 = tokio::task::block_in_place(|| {
        exec.execute(
            &StepContext {
                run_id: "run-madeup-full",
                depth: 0,
                directive: &step2,
                cancel: &cancel,
            },
            &step2.exact_calls[0],
        )
    });
    assert_eq!(
        (out2.status, out2.note.as_deref()),
        (CallStatus::Succeeded, None),
        "step 2 (read + fs_write_ci) must succeed"
    );

    // Step 3: read + git_read (read-only matrix shell without confirmed test command).
    let step3 = step_directive(
        "madeup-3",
        3,
        "summarize",
        Role::Devops,
        &["read", "git_read"],
        "## summarize\nInspect made-up git history.",
    );
    let out3 = tokio::task::block_in_place(|| {
        exec.execute(
            &StepContext {
                run_id: "run-madeup-full",
                depth: 0,
                directive: &step3,
                cancel: &cancel,
            },
            &step3.exact_calls[0],
        )
    });
    assert_eq!(
        (out3.status, out3.note.as_deref()),
        (CallStatus::Succeeded, None),
        "step 3 (read + git_read) must succeed"
    );

    let reqs = w.account.requests();
    assert_eq!(reqs.len(), 3, "all 3 made-up steps must run provider turns");
    let step1_tools = reqs[0].allowed_tools.as_deref().unwrap();
    assert!(step1_tools.iter().any(|t| t == "Read"));
    assert!(step1_tools.iter().any(|t| t == "Grep"));
    assert!(step1_tools.iter().any(|t| t == "Bash"));
    assert!(step1_tools
        .iter()
        .any(|t| t == "mcp__tamma__tamma_issue_read"));

    let step2_tools = reqs[1].allowed_tools.as_deref().unwrap();
    assert!(step2_tools.iter().any(|t| t == "Read"));
    assert!(step2_tools.iter().any(|t| t == "Edit"));
    assert!(
        !step2_tools.iter().any(|t| t == "Bash"),
        "fs_write_ci must not grant Bash"
    );

    let step3_tools = reqs[2].allowed_tools.as_deref().unwrap();
    assert!(step3_tools.iter().any(|t| t == "Read"));
    assert!(step3_tools.iter().any(|t| t == "Bash"));
    assert!(
        !step3_tools.iter().any(|t| t == "Edit"),
        "git_read must not grant Edit"
    );

    // Verify matrix-scoped write enforcement for `fs_write_ci`: editing a CI workflow is in
    // scope (`fs.write.ci`), whereas editing an ordinary source file (`fs.write.worktree`) is
    // outside step scope and denied.
    let ci_perms = TurnPermissions::for_call(Role::Developer, &tools(&["read", "fs_write_ci"]))
        .expect("fs_write_ci resolves");
    let repo = tempfile::tempdir().unwrap();
    let repo_root = tamma_core::paths::canonicalize(repo.path()).unwrap();
    let wf_dir = repo_root.join(".github").join("workflows");
    std::fs::create_dir_all(&wf_dir).unwrap();
    let ci_file = wf_dir.join("ci.yml");
    let src_file = repo_root.join("src_sample.rs");
    std::fs::write(&ci_file, "name: ci\n").unwrap();
    std::fs::write(&src_file, "fn main() {}\n").unwrap();

    let ci_handler = Arc::new(BrainStepApprovals {
        step: "update-ci".into(),
        role: Role::Developer,
        in_worktree: true,
        workflows: Arc::downgrade(&w.wf),
        workflow: None,
        policy: tamma_providers::approvals::ReadPolicy {
            dial: 90,
            worktree_edits: true,
            allowed_matrix_actions: ci_perms.allowed_matrix_actions.clone(),
            allows_mcp_proxy: ci_perms.allows_mcp_proxy,
            inherited_env: Some(tamma_decide::matrix::InheritedEnv::empty_known()),
            ..Default::default()
        },
        scope: Some(repo_root.clone()),
        cancel: tokio_util::sync::CancellationToken::new(),
        confined_turn: Arc::new(tamma_providers::sandbox::TurnSandboxController::new()),
        inherited_env: Arc::new(std::sync::Mutex::new(Some(
            tamma_decide::matrix::InheritedEnv::empty_known(),
        ))),
        step_scope: StepToolScope::from_permissions(&ci_perms),
    });
    let ci_exec = TurnExecutionContext::default().with_approvals(ci_handler);
    let ci_allowed = Some(ci_perms.tools.as_slice());

    assert_eq!(
        tool_allowlist::decide(
            &ci_exec,
            ci_allowed,
            Some(&repo_root),
            &edit_req("ci-edit", &ci_file),
        ),
        ApprovalDecision::AllowOnce,
        "fs_write_ci step must allow editing .github/workflows/ci.yml"
    );
    assert!(
        matches!(
            tool_allowlist::decide(
                &ci_exec,
                ci_allowed,
                Some(&repo_root),
                &edit_req("src-edit", &src_file),
            ),
            ApprovalDecision::Deny { .. }
        ),
        "fs_write_ci step must refuse editing ordinary source files outside fs.write.ci"
    );
}
