//! Wire contracts at the point immediately before the socket call. An omitted
//! expected object means every input field is forwarded verbatim.
use super::*;

fn check_case(op: &str, method: &str, fields: &str, expected: Option<&str>) -> Result<(), String> {
    let mut input: Value = serde_json::from_str(fields).unwrap();
    let expected: Value = expected
        .map(|s| serde_json::from_str(s).unwrap())
        .unwrap_or_else(|| input.clone());
    input["op"] = json!(op);
    let parsed: DaemonOp = serde_json::from_value(input).map_err(|e| e.to_string())?;
    assert_eq!(case_name(&parsed), op);
    let (out_method, params) =
        prepare(&parsed, || Ok(Attestation::for_test("testattestation"))).map_err(|e| e.message)?;
    compare(method, expected, out_method, params)
}

pub(crate) fn compare(
    method: &str,
    expected: Value,
    out_method: &str,
    mut params: Value,
) -> Result<(), String> {
    for (key, value) in expected.as_object().unwrap() {
        if value == "<uuid>" {
            let id = params[key]
                .as_str()
                .and_then(|id| uuid::Uuid::parse_str(id).ok());
            if !id.is_some_and(|id| id.get_version_num() == 7) {
                return Err(format!("expected a generated UUIDv7 for {key}"));
            }
            params[key] = json!("<uuid>");
        }
    }
    if out_method != method || params != expected {
        return Err(format!(
            "expected {method} {expected}, got {out_method} {params}"
        ));
    }
    Ok(())
}

// Each test that uses this fixture gets a fresh process: the app inherits tool
// folder settings, and native consent reads the per-launch state directory.
pub(crate) fn run_in_fixture(name: &str) -> bool {
    const MARKER: &str = "TAMMA_IPC_CASE_FIXTURE";
    if std::env::var(MARKER).as_deref() == Ok(name) {
        return false;
    }
    let home = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    let bin = tempfile::Builder::new()
        .prefix("tamma-tools-")
        .tempdir()
        .unwrap();
    let mut child = tamma_core::process::Cmd::new(std::env::current_exe().unwrap());
    #[cfg(unix)]
    child.env("PATH", bin.path()).env("HOME", home.path());
    for (key, _) in std::env::vars_os() {
        if key
            .to_str()
            .is_some_and(tamma_core::tool_folders::is_tool_folder_var)
        {
            child.env_remove(key);
        }
    }
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let path = native_consent::attestation_path(home.path());
        std::fs::create_dir(path.parent().unwrap()).unwrap();
        std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(path)
            .unwrap()
            .write_all(b"testattestation")
            .unwrap();
    }
    let result = child
        .args(["--exact", name, "--include-ignored", "--nocapture"])
        .env(MARKER, name)
        .env("TAMMA_HOME", home.path())
        .env("TAMMA_EXPERIMENTAL", "Beta,case")
        .env("CLAUDE_CONFIG_DIR", "/example/account")
        .output()
        .unwrap();
    assert!(
        result.status.success() && String::from_utf8_lossy(&result.stdout).contains("1 passed"),
        "{}\n{}",
        String::from_utf8_lossy(&result.stderr),
        String::from_utf8_lossy(&result.stdout)
    );
    true
}

macro_rules! optional_expected {
    () => {
        None
    };
    ($expected:literal) => {
        Some($expected)
    };
}

// The exhaustive match and the table are generated from the same rows, so
// adding an operation requires a fixture even for operations with no fields.
macro_rules! cases {
    ($($variant:ident $op:literal => $method:literal, $fields:literal $(=> $expected:literal)?;)+) => {
        pub(crate) const CASES: &[(&str, &str, &str, Option<&str>)] = &[
            $(($op, $method, $fields, optional_expected!($($expected)?)),)+
        ];
        fn case_name(op: &DaemonOp) -> &'static str {
            match op { $(DaemonOp::$variant { .. } => $op,)+ }
        }
        #[test]
        fn every_webview_operation_prepares_the_exact_daemon_request() {
            if run_in_fixture("daemon_ops::daemon_op_cases::every_webview_operation_prepares_the_exact_daemon_request") {
                return;
            }
            let errors: Vec<_> = CASES.iter().copied().filter_map(|(op, method, fields, expected)| {
                check_case(op, method, fields, expected).err().map(|e| format!("{op}: {e}"))
            }).collect();
            assert!(errors.is_empty(), "{}", errors.join("\n"));
        }
    };
}

cases! {
    OrcApproveStart "orc_approve_start" => "orc.approve_start", r#"{"project_id":"p1","proposal_id":"proposal-2","test_command":"npm test","lint_command":""}"#;
    OrcDismissStart "orc_dismiss_start" => "orc.dismiss_start", r#"{"project_id":"p1","proposal_id":"proposal-2"}"#;
    OrcStartProposal "orc_start_proposal" => "orc.start_proposal", r#"{"project_id":"p1","proposal_id":"prop-1"}"#;
    WorkflowStatus "workflow_status" => "workflow.status", r#"{"workflow_id":"wf-5"}"#;
    WorkflowNestedChanges "workflow_nested_changes" => "workflow.nested_changes", r#"{"workflow_id":"wf-5"}"#;
    WorkflowTiming "workflow_timing" => "workflow.timing", r#"{"workflow_id":"wf-5"}"#;
    WorkflowStatusAnswer "workflow_status_answer" => "workflow.status_answer", r#"{"project_id":"p1"}"#;
    WorkflowCancel "workflow_cancel" => "workflow.cancel", r#"{"workflow_id":"wf-1"}"#;
    BlocksV1Status "blocks_v1_status" => "blocks_v1.status", r#"{}"#;
    BlocksV1Start "blocks_v1_start" => "blocks_v1.start", r#"{"flow":"demo","work_key":"wk-1"}"#;
    BlocksV1Answer "blocks_v1_answer" => "blocks_v1.answer", r#"{"card_id":"card-1","button_id":"yes","tick_checked":false}"#;
    BlocksV1Message "blocks_v1_message" => "blocks_v1.message", r#"{"run_id":"r-1","text":"hi"}"#;
    BlocksV1Stop "blocks_v1_stop" => "blocks_v1.stop", r#"{"run_id":"r-1"}"#;
    BlocksV1LateNo "blocks_v1_late_no" => "blocks_v1.late_no", r#"{"run_id":"r-1"}"#;
    BlocksV1CheckText "blocks_v1_check_text" => "blocks_v1.check_text", r#"{"run_id":"r-1","step_id":"b1/check","version":2}"#;
    BlocksV1OpenCard "blocks_v1_open_card" => "blocks_v1.open_card", r#"{"run_id":"r-1"}"#;
    BlocksV1List "blocks_v1_list" => "blocks_v1.list", r#"{}"#;
    BlocksV1Report "blocks_v1_report" => "blocks_v1.report", r#"{"run_id":"r-1"}"#;
    BlocksV1ReportSeen "blocks_v1_report_seen" => "blocks_v1.report_seen", r#"{"run_id":"r-1"}"#;
    BlocksV1ProjectWhoChecksGet "blocks_v1_project_who_checks_get" => "blocks_v1.project_who_checks_get", r#"{"project_id":"p1"}"#;
    BlocksV1ProjectWhoChecksSet "blocks_v1_project_who_checks_set" => "blocks_v1.project_who_checks_set", r#"{"project_id":"p1","allow_same_model_fresh":false}"#;
    WorkflowResume "workflow_resume" => "workflow.resume", r#"{"workflow_id":"wf-1","force_retest":true,"wait":false}"#;
    OrcChat "orc_chat" => "orc.chat", r#"{"project_id":"p","text":"message","command_id":"web-id"}"#;
    OrcQueueEnqueue "orc_queue_enqueue" => "orc.queue.enqueue", r#"{"project_id":"p","text":" message ","model":{"instance_id":"claude-1","model":"opus"}}"#
        => r#"{"project_id":"p","text":"message","command_id":"<uuid>","model":{"instance_id":"claude-1","model":"opus"}}"#;
    OrcQueueEdit "orc_queue_edit" => "orc.queue.edit", r#"{"project_id":"p","queue_id":"q1","text":" again ","seen":"{}"}"#
        => r#"{"project_id":"p","queue_id":"q1","text":"again","seen":"{}"}"#;
    OrcQueueRemove "orc_queue_remove" => "orc.queue.remove", r#"{"project_id":"p","queue_id":"q1"}"#;
    OrcQueueSendAgain "orc_queue_send_again" => "orc.queue.send_again", r#"{"project_id":"p","queue_id":"q1"}"#;
    OrcQueueResume "orc_queue_resume" => "orc.queue.resume", r#"{"project_id":"p"}"#;
    OrcQueueList "orc_queue_list" => "orc.queue.list", r#"{"project_id":"p"}"#;
    OrcPeerSend "orc_peer_send" => "orc.peer.send", r#"{"from_project_id":"p1","to_project_id":"p2","text":"hi","message_id":"sent-id"}"#;
    OrcPeerStatus "orc_peer_status" => "orc.peer.status", r#"{"project_id":"p1","message_id":"m1"}"#;
    OrcPeerMessages "orc_peer_messages" => "orc.peer.messages", r#"{"project_id":"p1"}"#;
    OrcPeerWake "orc_peer_wake" => "orc.peer.wake", r#"{"project_id":"p2"}"#;
    OrcPeerReply "orc_peer_reply" => "orc.peer.reply", r#"{"project_id":"p2","message_id":"m1","text":"ok"}"#;
    OrcPeerRetryOffline "orc_peer_retry_offline" => "orc.peer.retry_offline", r#"{"force":true}"#;
    ThreadSend "thread_send" => "thread.send", r#"{"thread_id":"t","text":"hi"}"#;
    OrcSteerMirror "orc_steer_mirror" => "orc.steer_mirror", r#"{"project_id":"p","sub_thread_id":"t","text":"hi"}"#
        => r#"{"project_id":"p","sub_thread_id":"t","text":"hi","command_id":"<uuid>"}"#;
    ProviderTurnList "provider_turn_list" => "provider.turn.list", "{}";
    ContextSearch "context_search" => "context.search", r#"{"project_id":"p1","query":"fts5","all_projects":false,"limit":10}"#;
    ContextRecall "context_recall" => "context.recall", r#"{"project_id":"p1","thread_key":"t:sub-1","include_parent":true,"format":"markdown"}"#;
    ContextReindex "context_reindex" => "context.reindex", r#"{"project_id":"p1"}"#;
    DaemonHealthCheck "daemon_health_check" => "daemon.health.check", "{}" => r#"{"quiet":true}"#;
    ActivityList "activity_list" => "activity.list", r#"{"project_id":"p"}"#;
    ActivityUpdates "activity_updates" => "activity.updates", r#"{"project_id":"p","after_seq":"0"}"#;
    ActivityReplay "activity_replay" => "activity.replay", r#"{"project_id":"p","run_id":"r"}"#;
    ActivityReplayState "activity_replay_state" => "activity.replay_state", r#"{"project_id":"p","run_id":"r","seq":"1"}"#;
    WorktreeList "worktree_list" => "worktree.list", "{}";
    WorktreeDepsRetry "worktree_deps_retry" => "worktree.deps_retry", r#"{"worktree_id":"wt-1","allow_hosts":[{"host":"packages.example","port":443}]}"#;
    DiffPage "diff_page" => "worktree.diff", r#"{"checkpoint_id":"cp-1"}"#;
    CheckpointRestore "checkpoint_restore" => "worktree.restore", r#"{"checkpoint_id":"cp-1","expected_generation":3}"#;
    PrRead "pr_read" => "forge.pr.read", r#"{"repo":"acme/app","number":7}"#;
    CiChecks "ci_checks" => "forge.ci.checks", r#"{"repo":"acme/app","number":7}"#;
    PrReview "pr_review" => "forge.pr.review", r#"{"repo":"org/repo","number":8,"commit_sha":"abcdef1234","body":"Review","comments":[],"confirmed":true}"#
        => r#"{"repo":"org/repo","number":8,"commit_sha":"abcdef1234","body":"Review","comments":[],"confirmed":true,"event":"comment","command_id":"<uuid>"}"#;
    StackStatus "stack_status" => "stack.status", r#"{"stack_id":"s1"}"#;
    PtyList "pty_list" => "pty.list", "{}";
    PtySpawn "pty_spawn" => "pty.spawn", r#"{"worktree_id":"wt","cols":94,"rows":28}"#;
    PtyRead "pty_read" => "pty.read", r#"{"terminal_id":"t","cursor":{"epoch":"epoch-2","offset":30},"max_bytes":400}"#;
    PtyWrite "pty_write" => "pty.write", r#"{"terminal_id":"t","fence":3,"frame":5,"data":"hello"}"#;
    PtyResize "pty_resize" => "pty.resize", r#"{"terminal_id":"t","fence":2,"frame":6,"rows":24,"cols":90}"#;
    PtyLeaseAcquire "pty_lease_acquire" => "pty.lease.acquire", r#"{"terminal_id":"t1","takeover":true}"#;
    PtyLeaseRelease "pty_lease_release" => "pty.lease.release", r#"{"terminal_id":"t1"}"#;
    PtyKill "pty_kill" => "pty.kill", r#"{"terminal_id":"t1"}"#;
    QuotaSnapshot "quota_snapshot" => "provider.quota.snapshot", "{}";
    QuotaProbe "quota_probe" => "provider.quota.probe", r#"{"instance_id":"acct"}"#;
    LimitsTryAgain "limits_try_again" => "provider.limits.try_again", r#"{"instance_id":"a"}"#;
    ProviderAccountList "provider_account_list" => "provider.account.list", "{}";
    ProviderAccountRegister "provider_account_register" => "provider.account.register", r##"{"instance_id":"claude-main","driver":"claudeAgent","display_name":"Claude","accent_color":"#2563eb","binary":"/usr/local/bin/claude","models":["test-model"]}"##
        => r##"{"instance_id":"claude-main","driver":"claudeAgent","display_name":"Claude","accent_color":"#2563eb","models":["test-model"],"config":{"binary":"/usr/local/bin/claude"}}"##;
    ProviderAccountUpdate "provider_account_update" => "provider.account.update", r##"{"instance_id":"claude-main","display_name":"Claude Work","enabled":false,"accent_color":"#10b981","binary":""}"##;
    ProviderAcpVerify "provider_acp_verify" => "provider.acp.verify", r#"{"instance_id":"acct"}"#;
    ProviderAcpAgents "provider_acp_agents" => "provider.acp.agents", "{}";
    ProviderDetect "provider_detect" => "provider.detect", r#"{"driver":"claudeAgent"}"#;
    ProviderToolsRefresh "provider_tools_refresh" => "provider.tools.refresh", r#"{"force":true}"#;
    ProviderLoginTerminalStart "provider_login_terminal_start" => "provider.account.login.terminal", r#"{"instance_id":"claude-main","rows":24,"cols":80}"#;
    ProviderAccountRemove "provider_account_remove" => "provider.account.remove", r#"{"instance_id":"claude-main"}"#;
    ProviderAccountCredentialSet "provider_account_credential_set" => "provider.account.credential.set", r#"{"instance_id":"openai-api","credential":{"source":"env","var":"OPENAI_API_KEY"}}"#;
    ProviderAccountEnvSet "provider_account_env_set" => "provider.account.env.set", r#"{"instance_id":"glm","name":"Z_AI_API_KEY","value":"k","secret":true}"#;
    ProviderAccountEnvRemove "provider_account_env_remove" => "provider.account.env.remove", r#"{"instance_id":"glm","name":"Z_AI_API_KEY"}"#;
    ProviderSigninsDetect "provider_signins_detect" => "provider.signins.detect", "{}"
        => r#"{"inherited":[["CLAUDE_CONFIG_DIR","/example/account"]]}"#;
    ProviderAccountSignout "provider_account_signout" => "provider.account.signout", r#"{"instance_id":"claude-main"}"#;
    ProviderSetupCheck "provider_setup_check" => "provider.account.setup.check", r#"{"instance_id":"a"}"#;
    ProviderLoginStart "provider_login_start" => "provider.account.login.start", r#"{"instance_id":"a"}"#;
    ProviderLoginStatus "provider_login_status" => "provider.account.login.status", r#"{"login_id":"l1"}"#;
    ProviderLoginCancel "provider_login_cancel" => "provider.account.login.cancel", r#"{"login_id":"l1"}"#;
    ProviderLoginSubmitCode "provider_login_submit_code" => "provider.account.login.submit_code", r#"{"login_id":"l1","code":"4/abc"}"#;
    ProviderAgyVersion "provider_agy_version" => "provider.account.agy.version", r#"{"instance_id":"a"}"#;
    ProviderAgyHint "provider_agy_hint" => "provider.account.agy.hint", r#"{"instance_id":"a"}"#;
    ProviderAgyUpdate "provider_agy_update" => "provider.account.agy.update", r#"{"instance_id":"a"}"#;
    ProviderCliInstallPlan "provider_cli_install_plan" => "provider.cli.install.plan", r#"{"driver":"acpRegistry:kimi-code"}"#;
    ProviderCliInstall "provider_cli_install" => "provider.cli.install", r#"{"driver":"claudeAgent","rows":24,"cols":88}"# => r#"{"driver":"claudeAgent","confirmed":false,"allow_elevation":false,"rows":24,"cols":88}"#;
    ProviderCliInstallDirect "provider_cli_install_direct" => "provider.cli.install.direct", r#"{"driver":"antigravity"}"# => r#"{"driver":"antigravity","confirmed":false,"allow_elevation":false}"#;
    ProviderModelsRefresh "provider_models_refresh" => "provider.account.models.refresh", r#"{"instance_id":"a"}"#;
    ProviderTurnStart "provider_turn_start" => "provider.turn.start", r#"{"workflow_id":"wf","input":"go"}"#;
    ProviderTurnSteer "provider_turn_steer" => "provider.turn.steer", r#"{"turn_id":"t","input":"faster"}"#;
    ProviderTurnCancel "provider_turn_cancel" => "provider.turn.cancel", r#"{"turn_id":"t"}"#;
    ProviderApprovalRespond "provider_approval_respond" => "provider.turn.approval.respond", r#"{"turn_id":"t","request_id":"r","decision":"allow_once"}"#;
    ProviderTurnEvents "provider_turn_events" => "provider.turn.events", r#"{"turn_id":"t","after_seq":4}"#;
    QuotaRedeem "quota_redeem" => "provider.quota.redeem", r#"{"instance_id":"acct","credit_id":"credit","window_id":"win"}"#
        => r#"{"instance_id":"acct","credit_id":"credit","window_id":"win","command_id":"<uuid>"}"#;
    BudgetStatus "budget_status" => "provider.budget.status", "{}";
    UsageTotals "usage_totals" => "provider.usage.totals", r#"{"run_id":"wf-1","group_by":["role","account"]}"#;
    UsageWidget "usage_widget" => "provider.usage.widget", r#"{"refresh":true}"#;
    HandoffPlan "handoff_plan" => "provider.handoff.plan", r#"{"workflow_id":"wf-1","target_instance_id":"claude-max"}"#;
    GovernanceDialGet "governance_dial_get" => "governance.dial.get", "{}";
    GovernanceEnvironmentsList "governance_environments_list" => "governance.environments.list", "{}";
    GovernanceEnvironmentsSet "governance_environments_set" => "governance.environments.set", r#"{"targets":[{"kind":"ssh","name":"web-1","environment":"dev","read_only_role":true,"redacting":true}]}"#;
    GovernanceDialSet "governance_dial_set" => "governance.dial.set", r#"{"value":0}"#;
    GovernanceActionOverrideList "governance_action_override_list" => "governance.action_override.list", "{}";
    GovernanceActionOverrideSet "governance_action_override_set" => "governance.action_override.set", r#"{"action_id":"orc.resolve.ambiguity","level":100,"acknowledged":"always-ask-warning/1"}"#;
    GovernanceHostsList "governance_hosts_list" => "governance.hosts.list", r#"{"project_id":"p1"}"#;
    GovernanceHostsGrant "governance_hosts_grant" => "governance.hosts.grant", r#"{"project_id":"p1","host":"api.vendor.example","port":8443,"source_request_id":"r1"}"#
        => r#"{"project_id":"p1","host":"api.vendor.example","port":8443,"source_request_id":"r1","kind":"secret"}"#;
    GovernanceHostsRevoke "governance_hosts_revoke" => "governance.hosts.revoke", r#"{"project_id":"p1","entry_id":"ah-1"}"#;
    GovernanceHostsClear "governance_hosts_clear" => "governance.hosts.clear", r#"{"project_id":"p1","entry_id":"ci-1"}"#;
    GovernanceInstallHostsList "governance_install_hosts_list" => "governance.install_hosts.list", r#"{"project_id":"p1"}"#;
    GovernanceInstallHostsAdd "governance_install_hosts_add" => "governance.install_hosts.add", r#"{"host":"npm.corp.internal","port":8443,"scope":"project","project_id":"p1","allow_private":true}"#;
    GovernanceInstallHostsRemove "governance_install_hosts_remove" => "governance.install_hosts.remove", r#"{"entry_id":"ih-1"}"#;
    GovernanceMemoryList "governance_memory_list" => "governance.memory.list", r#"{"project_id":"p1"}"#;
    GovernanceMemoryRemove "governance_memory_remove" => "governance.memory.remove", r#"{"entry_id":"am-1"}"#;
    GovernanceDesignBudgetGet "governance_design_budget_get" => "governance.design_budget.get", r#"{"project_id":"p1"}"#;
    GovernanceDesignBudgetSet "governance_design_budget_set" => "governance.design_budget.set", r#"{"project_id":"p1","usd":20.0}"#;
    StorageReport "storage_report" => "storage.report", "{}";
    StorageRefresh "storage_refresh" => "storage.refresh", "{}";
    StorageClearPreview "storage_clear_preview" => "storage.clear.preview", r#"{"section":"logs","row":"old_logs"}"#;
    StorageClear "storage_clear" => "storage.clear", r#"{"section":"worktrees","row":"worktree:wt-1","token":"0a1b2c"}"#;
    GovernanceTutorialStatus "governance_tutorial_status" => "governance.tutorial.status", "{}";
    GovernanceTutorialLevels "governance_tutorial_levels" => "governance.tutorial.levels", "{}";
    GovernanceTutorialComplete "governance_tutorial_complete" => "governance.tutorial.complete", r#"{"version":1,"level":50,"ticks":[{"screen":1,"statement":"understood","at":"now"}]}"#;
    RoutingOrderGet "routing_order_get" => "provider.routing.chain.get", r#"{"role":"implementer"}"#;
    ProjectTammaModelSet "project_tamma_model_set" => "provider.routing.chain.set", r#"{"project_id":"p","entries":[{"instance_id":"a","model":"m"}]}"#
        => r#"{"chain":{"id":"desktop-orchestrator@p","scope":{"role":"orchestrator","project":"p"},"entries":[{"instance_id":"a","model":"m"}]}}"#;
    RolesGet "roles_get" => "provider.roles.get", "{}";
    RolesSet "roles_set" => "provider.roles.set", r#"{"roles":[{"role":"developer","entries":[{"instance_id":"a","model":"m"}]}],"expected_revision":3}"#;
    RoutingSwitchingSet "routing_switching_set" => "provider.routing.switching.set", r#"{"threshold":90,"within_tier":true,"switch_back":true,"expected_revision":0}"#
        => r#"{"auto_return_on_recovery":true,"expected_revision":0,"mode":"auto_within_tier","preemptive_threshold_pct":90}"#;
    SandboxLocalServerGet "sandbox_local_server_get" => "provider.sandbox.local_server", "{}";
    SandboxLocalServerSet "sandbox_local_server_set" => "provider.sandbox.local_server.set", r#"{"enabled":false}"#;
    ProjectTammaModelClear "project_tamma_model_clear" => "provider.routing.chain.remove", r#"{"project_id":"p"}"#
        => r#"{"chain_id":"desktop-orchestrator@p"}"#;
    TammaStatus "tamma_status" => "orc.status", "{}";
    RoutingSwitchAccept "routing_switch_accept" => "provider.routing.switch.accept", r#"{"workflow_id":"orc-shop","offer_id":"o-1","instance_id":"account-5","model":"opus"}"#;
    RoutingSimulate "routing_simulate" => "provider.routing.simulate", r#"{"role":"coder"}"#;
    ProjectAdd "project_add" => "project.add", r#"{"drop_token":"native-drop"}"#
        => "{}";
    ProjectRename "project_rename" => "project.rename", r#"{"project_id":"p1","name":"Updated name"}"#;
    ProjectRemove "project_remove" => "project.remove", r#"{"project_id":"p2"}"#;
    ProjectGitStatus "project_git_status" => "project.git_status", r#"{"project_id":"p"}"#;
    ProjectGitProgramsGet "project_git_programs_get" => "project.git_programs.get", r#"{"project_id":"p"}"#;
    ProjectGitProgramsAnswer "project_git_programs_answer" => "project.git_programs.answer", r#"{"project_id":"p","fingerprint":"f1","use":true}"#;
    ProjectClaudeExtensionsGet "project_claude_extensions_get" => "project.claude_extensions.get", r#"{"project_id":"p"}"#;
    ProjectClaudeExtensionsAnswer "project_claude_extensions_answer" => "project.claude_extensions.answer", r#"{"project_id":"p","entry_id":"mcp:.mcp.json:srv","digest":"d1","allow":true}"#;
    ProjectGitInit "project_git_init" => "project.git_init", r#"{"project_id":"p"}"#;
    ProjectReposList "project_repos_list" => "project.repos.list", r#"{"project_id":"p"}"#;
    ProjectReposAdd "project_repos_add" => "project.repos.add", r#"{"project_id":"p","path":"/work/shop/web"}"#;
    ProjectReposRemove "project_repos_remove" => "project.repos.remove", r#"{"project_id":"p","name":"web"}"#;
    ProjectReposDiscover "project_repos_discover" => "workflow.shared.run", r#"{"project_id":"p","trigger":"person-request"}"#
        => r#"{"project_id":"p","command_id":"project.repos.discover:person-request","trigger":"person-request","flow_id":"project.repos.discover","wait":true}"#;
    HeldFlowStartCancel "held_flow_start_cancel" => "workflow.cancel", r#"{"workflow_id":"held-1"}"#;
    ProjectJevReasoningGet "project_jev_reasoning_get" => "project.jev_reasoning.get", r#"{"project_id":"p"}"#;
    ProjectJevReasoningSet "project_jev_reasoning_set" => "project.jev_reasoning.set", r#"{"project_id":"p","enabled":true}"#;
    SecretHookStatus "secret_hook_status" => "secret_hook.status", "{}";
    SecretHookSet "secret_hook_set" => "secret_hook.set", r#"{"enabled":false}"#;
    ProjectSecretHookSet "project_secret_hook_set" => "project.secret_hook.set", r#"{"project_id":"p","enabled":null}"#;
    RepoHygieneStatus "repo_hygiene_status" => "repo.hygiene.status", r#"{"project_id":"p1"}"#;
    RepoHygieneRun "repo_hygiene_run" => "repo.hygiene.run", r#"{"project_id":"p1","trigger":"project-opened"}"#;
    RepoHygieneProposal "repo_hygiene_proposal" => "repo.hygiene.proposal", r#"{"workflow_id":"wf-1"}"#;
    RepoHygieneKeep "repo_hygiene_keep" => "repo.hygiene.keep", r#"{"workflow_id":"wf-1","path":"a b/.env"}"#;
    RepoHygieneReplaced "repo_hygiene_replaced" => "repo.hygiene.replaced", r#"{"project_id":"p1"}"#;
    ThreadList "thread_list" => "thread.list", r#"{"project_id":"p1","limit":45}"#;
    ThreadTree "thread_tree" => "thread.tree", r#"{"thread_id":"th-1"}"#;
    ThreadFork "thread_fork" => "thread.delegate", r#"{"parent_thread_id":"parent","role":"tester","task":"Check settings"}"#
        => r#"{"parent_thread_id":"parent","role":"tester","task":"Check settings","confirmed":true,"fork_from":"parent","command_id":"<uuid>"}"#;
    ThreadCancel "thread_cancel" => "thread.cancel", r#"{"thread_id":"th3","reason":"Finished"}"#;
    ThreadMergeBack "thread_merge_back" => "thread.merge_back", r#"{"thread_id":"th-1"}"#;
    ConfigResolve "config_resolve" => "config.resolve", r#"{"toml":true}"#
        => r#"{"format":"toml"}"#;
    ConfigLayers "config_layers" => "config.layers", r#"{"repo_path":"/workspace"}"#;
    ConfigValidate "config_validate" => "config.validate", r#"{"content":"autonomy = 80","json":true}"#
        => r#"{"content":"autonomy = 80","format":"json"}"#;
    ConfigProvenance "config_provenance" => "config.provenance", r#"{"path":"routing.default"}"#;
    ConfigPrompts "config_prompts" => "config.prompts", r#"{"after":"roles/tester/write-tests"}"#;
    ConfigPrompt "config_prompt" => "config.prompt", r#"{"role":"tester","action":"write-tests"}"#;
    ConfigPromptSet "config_prompt_set" => "config.prompt_set", r#"{"role":"senior_developer","action":"code-review","body":"Review it."}"#;
    ConfigPromptReset "config_prompt_reset" => "config.prompt_reset", r#"{"role":"tester","action":"_system"}"#;
    ConfigSetLocal "config_set_local" => "config.set_local", r#"{"path":"agents.messaging.enabled","value":false}"#;
    ImportLegacy "import_legacy" => "import.legacy_v1", r#"{"archive_path":"/tmp/export.tar","dry_run":true}"#;
    ImportStatus "import_status" => "import.status", r#"{"import_id":"import-3"}"#;
    ImportReauthComplete "import_reauth_complete" => "import.reauth.complete", r#"{"requirement_id":"rq-1"}"#;
    DocumentGet "document_get" => "document.get", r#"{"document_id":"doc-1"}"#;
    DocumentList "document_list" => "document.list", r#"{"document_type":"plan"}"#;
    DocumentLineage "document_lineage" => "document.lineage", r#"{"document_id":"doc-1"}"#;
    TaskInbox "task_inbox" => "task.inbox", r#"{"state":"pending","limit":5}"#;
    TaskRespond "task_respond" => "task.respond", r#"{"task_id":"task-123","expected_revision":1,"response":"accept","command_id":"task-response"}"#
        => r#"{"task_id":"task-123","expected_revision":1,"response":"accept","command_id":"task-response","wait":false}"#;
    ConnectorAccountList "connector_account_list" => "connector.account.list", "{}";
    ConnectorAccountBind "connector_account_bind" => "connector.account.bind", r#"{"account_id":"gh-test","kind":"github","secret":"fixture","label":"Work","host":"github.example","scopes":["repo"]}"#
        => r#"{"account_id":"gh-test","kind":"github","label":"Work","host":"github.example","scopes":["repo"],"credential":{"kind":"pat","secret":"fixture"}}"#;
    ConnectorAccountRemove "connector_account_remove" => "connector.account.remove", r#"{"account_id":"gh-test","expected_generation":8}"#;
    ConnectorAccountResources "connector_account_resources" => "connector.account.resources", r#"{"account_id":"gh-test"}"#;
    ConnectorProjectRepoConfirm "connector_project_repo_confirm" => "connector.project_repo.confirm", r#"{"project_id":"proj","host":"github.com","repo":"acme/app"}"#;
    ConnectorProjectRepoGet "connector_project_repo_get" => "connector.project_repo.get", r#"{"project_id":"proj"}"#;
    ConnectorProjectRepoList "connector_project_repo_list" => "connector.project_repo.list", r#"{}"#;
    ConnectorProjectRepoRemove "connector_project_repo_remove" => "connector.project_repo.remove", r#"{"project_id":"proj"}"#;
    ConnectorProjectLocalOnlySet "connector_project_local_only_set" => "connector.project_local_only.set", r#"{"project_id":"proj","local_only":true}"#;
    ConnectorProjectLocalOnlyList "connector_project_local_only_list" => "connector.project_local_only.list", r#"{}"#;
    ConnectorRepoConsentRecord "connector_repo_consent_record" => "connector.repo_consent.record", r#"{"run_id":"run-1","host":"github.com","repo":"other/repo","action":"forge.pr.read","access":"read","decision":"allow"}"#;
    ConnectorAccountStatus "connector_account_status" => "connector.account.status", r#"{"account_id":"gh-work","probe":true}"#;
    ConnectorSyncRun "connector_sync_run" => "connector.sync.run", r#"{"resource":"github_project:PVT_demo"}"#;
    ConnectorSyncRemove "connector_sync_remove" => "connector.sync.remove", r#"{"account_id":"gh-work","resource":"repo:acme/app"}"#;
    StackList "stack_list" => "stack.list", "{}";
    StackMerge "stack_merge" => "stack.merge", r#"{"stack_id":"s1","confirmed":true}"#
        => r#"{"stack_id":"s1","confirmed":true,"command_id":"<uuid>"}"#;
    LinearDocPublish "linear_doc_publish" => "tracker.linear.doc.publish", r#"{"linear_project_id":"p1","document_id":"doc-1","title":"Workflow report","confirmed":true}"#
        => r#"{"linear_project_id":"p1","document_id":"doc-1","title":"Workflow report","confirmed":true,"command_id":"<uuid>"}"#;
    LinearDocReconcile "linear_doc_reconcile" => "tracker.linear.doc.reconcile", r#"{"publication_id":"pub-1"}"#;
    LawhPublishDocument "lawh_publish_document" => "lawh.publish_document", r#"{"document":{"document_id":"doc-1","document_type":"plan","title":"Design notes","digest":"1111111111111111111111111111111111111111111111111111111111111111","body":{"summary":"Plan"}}}"#
        => r#"{"document":{"document_id":"doc-1","document_type":"plan","title":"Design notes","digest":"1111111111111111111111111111111111111111111111111111111111111111","body":{"summary":"Plan"},"revision":1,"schema_version":1},"destination":"local","idempotency_key":"desktop:doc-1:1"}"#;
    LawhDecisions "lawh_decisions" => "lawh.decisions", r#"{"workspace":"acme","project":"default","page":"design","status":"open"}"#;
    LawhInbox "lawh_inbox" => "lawh.inbox", r#"{"workspace":"acme"}"#;
    LawhDecisionAnswer "lawh_decision_answer" => "lawh.decision_answer", r#"{"decision_id":"dc_01","revision":2,"option_id":"accept","expected_seq":3,"idempotency_key":"answer-id"}"#;
    LawhHostedStatus "lawh_hosted_status" => "lawh.hosted_status", "{}";
    LawhHostedView "lawh_hosted_view" => "lawh.hosted_view", r#"{"page":"design","project":"default"}"#;
    LawhHostedOpen "lawh_hosted_open" => "lawh.hosted_open", r#"{"page":"design"}"#;
    LawhHostedSync "lawh_hosted_sync" => "lawh.hosted_sync", "{}";
    LawhHostedConsent "lawh_hosted_consent" => "lawh.hosted_consent", r#"{"enabled":true}"#;
    LawhHostedExport "lawh_hosted_export" => "lawh.hosted_export", "{}";
    LawhHostedDeleteWorkspace "lawh_hosted_delete_workspace" => "lawh.hosted_delete_workspace", r#"{"confirmed":true}"# => "{}";
    LawhHostedDeleteAccount "lawh_hosted_delete_account" => "lawh.hosted_delete_account", r#"{"confirmed":true}"# => "{}";
    LawhCommentPost "lawh_comment_post" => "lawh.comment_post", r#"{"page":"design","body":"Looks right","client_id":"c-1"}"#;
    ComputerUseLeaseAcquire "computer_use_lease_acquire" => "computer_use.lease.acquire", r#"{"thread_id":"t","window_id":1,"ttl_ms":42000,"allowed_actions":["inspect","press"],"human_confirmed":true}"#
        => r#"{"thread_id":"t","window_id":1,"ttl_ms":42000,"allowed_actions":["inspect","press"],"approved_by_human":true,"entry_point":"desktop","consent_attestation":"testattestation"}"#;
    ComputerUseModeSet "computer_use_mode_set" => "computer_use.mode.set", r#"{"mode":"confirm_each_mutation","human_confirmed":true}"#
        => r#"{"mode":"confirm_each_mutation","consent_attestation":"testattestation"}"#;
    ComputerUseHumanInput "computer_use_human_input" => "computer_use.human_input", r#"{"signal":{"signal":"mouse_moved","x":3,"y":4},"human_confirmed":true}"#
        => r#"{"signal":"mouse_moved","x":3,"y":4,"consent_attestation":"testattestation"}"#;
    ComputerUseReconcile "computer_use_reconcile" => "computer_use.reconcile", r#"{"action_id":"ca_1","human_confirmed":true}"#
        => r#"{"action_id":"ca_1","by_human":true,"consent_attestation":"testattestation"}"#;
    DeviceSessionResume "device_session_resume" => "device.session.resume", r#"{"thread_id":"t","session_id":"ds_1","human_confirmed":true}"#
        => r#"{"thread_id":"t","session_id":"ds_1","consent_attestation":"testattestation"}"#;
    BrowserProfileDelete "browser_profile_delete" => "browser.profile.delete", r#"{"profile_id":"default","human_confirmed":true}"#
        => r#"{"profile_id":"default","consent_attestation":"testattestation"}"#;
    BrainStatus "brain_status" => "brain.status", "{}";
    BrainWorkflowConsent "brain_workflow_consent" => "brain.workflow_consent", "{}";
    BrainConfigure "brain_configure" => "brain.configure", r#"{"tamma_ai_enabled":true}"#;
    BrainDeviceRegister "brain_device_register" => "brain.device.register", r#"{"label":"Laptop"}"#;
    BrainDeviceRevoke "brain_device_revoke" => "brain.device.revoke", "{}";
    BrainRunStart "brain_run_start" => "brain.run.start", r#"{"workflow_id":"feature.v1","title":"Fix","labels":["bug"]}"#
        => r#"{"workflow_id":"feature.v1","issue":{"title":"Fix","labels":["bug"]},"wait":false,"client_request_id":"<uuid>"}"#;
    BrainRunStatus "brain_run_status" => "brain.run.status", r#"{"run_id":"run-1"}"#;
    BrainRunList "brain_run_list" => "brain.run.list", r#"{"limit":8}"#;
    BrainRunCancel "brain_run_cancel" => "brain.run.cancel", r#"{"run_id":"run-1"}"#;
    BrainRunPending "brain_run_pending" => "brain.run.pending", "{}";
    BrainRunRespond "brain_run_respond" => "brain.run.respond", r#"{"run_id":"run-1","wait_id":"wait-1","choice":"approve"}"#
        => r#"{"run_id":"run-1","wait_id":"wait-1","choice":"approve","answered_by":"user"}"#;
    RequirementsList "requirements_list" => "requirements.list", "{}";
    RequirementsGet "requirements_get" => "requirements.get", r#"{"run_id":"req-1"}"#;
    RequirementsResume "requirements_resume" => "requirements.resume", r#"{"project_id":"p1","thread_id":"orc:p1","run_id":"req-1"}"#;
    RequirementsRespond "requirements_respond" => "requirements.respond", r#"{"run_id":"req","wait_id":"w","choice":"answer","answers":[{"question_id":"q","answer":"Daily"}]}"#;
    RequirementsRoute "requirements_route" => "requirements.route", r#"{"run_id":"r","message_id":"m","route":"answer"}"#;
    RequirementsCancel "requirements_cancel" => "requirements.cancel", r#"{"run_id":"req-1"}"#;
    DevrunsList "devruns_list" => "devruns.list", r#"{"open_only":false,"limit":50}"#;
    DevrunsGet "devruns_get" => "devruns.get", r#"{"run_id":"dbg-1"}"#;
    DevrunsResume "devruns_resume" => "devruns.resume", r#"{"project_id":"p1","thread_id":"orc:p1","run_id":"dbg-1"}"#;
    DevrunsRespond "devruns_respond" => "devruns.respond", r#"{"run_id":"dev","wait_id":"w","choice":"answer","answers":[{"question_id":"q","answer":"Intermittent"}]}"#;
    DevrunsCancel "devruns_cancel" => "devruns.cancel", r#"{"run_id":"dbg-1"}"#;
    DevrunsRetry "devruns_retry" => "devruns.retry", r#"{"run_id":"dbg-1","command_id":"c1"}"#;
    BrainLoginStart "brain_login_start" => "brain.login.start", "{}";
    BrainLoginStatus "brain_login_status" => "brain.login.status", "{}";
    BrainLoginCancel "brain_login_cancel" => "brain.login.cancel", r#"{"login_id":"login-1"}"#;
    BrainLogout "brain_logout" => "brain.logout", "{}";
    BrainGithubStatus "brain_github_status" => "brain.github.status", "{}";
    BrainGithubConnectStart "brain_github_connect_start" => "brain.github.connect.start", "{}";
    BrainGithubConnectCode "brain_github_connect_code" => "brain.github.connect.code", r#"{"code":"abcde-12345"}"#;
    BrainGithubConnectCancel "brain_github_connect_cancel" => "brain.github.connect.cancel", "{}";
    BrainGithubDisconnect "brain_github_disconnect" => "brain.github.disconnect", "{}";
    BrainGithubSync "brain_github_sync" => "brain.github.sync", "{}";
    SaqrStatus "saqr_status" => "saqr.status", "{}";
    SaqrHostBundle "saqr_host_bundle" => "saqr.host.bundle", "{}";
    RemoteStatus "remote_status" => "remote.status", "{}";
    RemoteConfigGet "remote_config_get" => "remote.config.get", "{}";
    RemoteConfigSet "remote_config_set" => "remote.config.set", r#"{"lan_enabled":true,"relay_enabled":true,"relay_url":"https://relay.example"}"#
        => r#"{"lan":{"enabled":true},"relay":{"enabled":true,"url":"https://relay.example"}}"#;
    DevicePairStart "device_pair_start" => "device.pair.start", "{}";
    DevicePairPending "device_pair_pending" => "device.pair.pending", "{}";
    DevicePairApprove "device_pair_approve" => "device.pair.approve", r#"{"request_id":"req-1","sas":"7K2M"}"#
        => r#"{"sas":"7K2M","requestId":"req-1"}"#;
    DevicePairReject "device_pair_reject" => "device.pair.reject", r#"{"request_id":"req-1"}"#
        => r#"{"requestId":"req-1"}"#;
    DeviceList "device_list" => "device.list", "{}";
    DeviceRevoke "device_revoke" => "device.revoke", r#"{"device_id":"dev-1"}"#
        => r#"{"deviceId":"dev-1"}"#;
    DevicePeerConnect "device_peer_connect" => "device.peer.connect", r#"{"uri":"tamma://pair?v=1&host=h1&sfp=a&nfp=b&inv=c&exp=1"}"#;
    DevicePeerComplete "device_peer_complete" => "device.peer.complete", r#"{"pairing_id":"pair-1","sas":"7K2M","label":"Mac Studio"}"#
        => r#"{"sas":"7K2M","label":"Mac Studio","pairingId":"pair-1"}"#;
    DecisionKeySet "decision_key_set" => "decision.key.set", r#"{"key":"test-only"}"#;
    DecisionKeyClear "decision_key_clear" => "decision.key.clear", "{}";
    DecisionKeyCheck "decision_key_check" => "decision.key.check", "{}";
    DecisionKeyVerify "decision_key_verify" => "decision.key.verify", "{}";
    DecisionKeyReference "decision_key_reference" => "decision.key.set", r#"{"provider":"one_password","reference":"op://Dev/Item/field"}"# => r#"{"key":{"provider":"one_password","reference":"op://Dev/Item/field"}}"#;
    SecretProvidersList "secret_providers_list" => "secret.providers.list", "{}";
    SecretRequestList "secret_request_list" => "secret.request.list", "{}";
    SecretRequestAnswer "secret_request_answer" => "secret.request.answer", r#"{"request_id":"sr_1","provider":"keychain","reference":"slot","add_to_gitignore":true}"# => r#"{"request_id":"sr_1","value":{"provider":"keychain","reference":"slot"},"add_to_gitignore":true}"#;
    ProviderSecretEnvList "provider_secret_env_list" => "provider.account.secret_env.list", r#"{"instance_id":"glm"}"#;
    ProviderSecretEnvSet "provider_secret_env_set" => "provider.account.secret_env.set", r#"{"instance_id":"glm","name":"GLM_API_KEY","value":"test-only"}"#;
    ProviderSecretEnvRemove "provider_secret_env_remove" => "provider.account.secret_env.remove", r#"{"instance_id":"glm","name":"GLM_API_KEY"}"#;
    ConnectorJuiceStatus "connector_juice_status" => "connector.juice.status", "{}";
    ConnectorJuiceSignInStart "connector_juice_sign_in_start" => "connector.juice.sign_in.start", "{}";
    ConnectorJuiceSignInCancel "connector_juice_sign_in_cancel" => "connector.juice.sign_in.cancel", "{}";
    ConnectorJuiceKeySet "connector_juice_key_set" => "connector.juice.key.set", r#"{"key":"test-only"}"#;
    ConnectorJuiceSignOut "connector_juice_sign_out" => "connector.juice.sign_out", "{}";
    McpServersList "mcp_servers_list" => "mcp.servers.list", "{}";
    McpServerAdd "mcp_server_add" => "mcp.servers.add", r#"{"server":{"name":"notes","kind":"stdio","command":"npx","args":["-y","notes-mcp"],"env":[{"name":"MODE","value":"fast"},{"name":"NOTES_TOKEN","value":"test-only","secret":true},{"name":"OP_TOKEN","provider":"one_password","reference":"op://Dev/notes/token"}]}}"#
        => r#"{"name":"notes","kind":"stdio","command":"npx","args":["-y","notes-mcp"],"env":{"MODE":{"value":"fast","secret":false},"NOTES_TOKEN":{"value":"test-only","secret":true},"OP_TOKEN":{"reference":{"provider":"one_password","reference":"op://Dev/notes/token"}}}}"#;
    McpServerUpdate "mcp_server_update" => "mcp.servers.update", r#"{"server":{"name":"docs","kind":"http","url":"https://mcp.example.com/mcp","headers":[{"name":"Authorization","secret":true,"keep":true}],"oauth":true,"enabled":false}}"#
        => r#"{"name":"docs","kind":"http","enabled":false,"url":"https://mcp.example.com/mcp","headers":{"Authorization":{"secret":true}},"oauth":true}"#;
    McpServerRemove "mcp_server_remove" => "mcp.servers.remove", r#"{"name":"notes"}"#;
    McpServerSetEnabled "mcp_server_set_enabled" => "mcp.servers.set_enabled", r#"{"name":"notes","enabled":false}"#;
    McpServersImport "mcp_servers_import" => "mcp.servers.import", r#"{"json":"{\"mcpServers\":{}}"}"#;
    McpServerTest "mcp_server_test" => "mcp.list_tools", r#"{"name":"notes"}"# => r#"{"server":"notes"}"#;
    McpServerOauthStart "mcp_server_oauth_start" => "mcp.servers.oauth.start", r#"{"name":"docs"}"#;
    McpServerOauthCancel "mcp_server_oauth_cancel" => "mcp.servers.oauth.cancel", r#"{"name":"docs"}"#;
    McpServerOauthDisconnect "mcp_server_oauth_disconnect" => "mcp.servers.oauth.disconnect", r#"{"name":"docs"}"#;
}

/// Put this test executable alongside a private bundle and give it a private HOME and PATH.
#[cfg(unix)]
pub(crate) fn run_beside_sidecar(test: &str) -> bool {
    const CHILD: &str = "TAMMA_TEST_SIDECAR_BUNDLE";
    if std::env::var(CHILD).as_deref() == Ok(test) {
        return false;
    }
    let exe = std::env::current_exe().unwrap();
    let temp = tempfile::tempdir_in(exe.parent().unwrap()).unwrap();
    let bundle = temp.path().canonicalize().unwrap();
    let runner = bundle.join("bundle-test");
    std::fs::hard_link(exe, &runner).unwrap();
    let home = bundle.join("home");
    std::fs::create_dir_all(home.join(".local/bin")).unwrap();
    let out = tamma_core::process::Cmd::new(&runner)
        .args(["--exact", test, "--include-ignored", "--nocapture"])
        .env(CHILD, test)
        .env("TAMMA_HOME", home.join("state"))
        .env("HOME", &home)
        .env("PATH", home.join(".local/bin"))
        .env_remove("APPIMAGE")
        .output()
        .unwrap();
    assert!(
        out.status.success() && String::from_utf8_lossy(&out.stdout).contains("1 passed"),
        "{} {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    true
}

#[test]
fn invalid_fixture_and_operation_have_actionable_diagnostics() {
    let unknown = check_case("no_such_operation", "unused", "{}", None).unwrap_err();
    assert!(unknown.contains("no_such_operation"));
    let bad = check_case("provider_detect", "provider.detect", "{}", None).unwrap_err();
    assert!(bad.contains("instance_id or driver"));
}

#[tokio::test]
async fn dialog_results_distinguish_a_selection_cancel_invalid_url_and_lost_callback() {
    use tauri_plugin_dialog::FilePath;
    let directory = tempfile::tempdir().unwrap();
    for path in [None, Some(directory.path().to_owned())] {
        let (send, receive) = tokio::sync::oneshot::channel();
        send.send(path.clone().map(FilePath::Path)).unwrap();
        assert_eq!(picked_path(receive).await.unwrap(), path);
    }
    let (send, receive) = tokio::sync::oneshot::channel();
    send.send(Some(FilePath::Url(
        "https://example.invalid/".parse().unwrap(),
    )))
    .unwrap();
    assert_eq!(picked_path(receive).await.unwrap_err().code, "DIALOG.PATH");
    let (send, receive) = tokio::sync::oneshot::channel();
    drop(send);
    assert_eq!(
        picked_path(receive).await.unwrap_err().code,
        "DIALOG.CLOSED"
    );
}

#[tokio::test]
async fn main_thread_picker_delivers_paths_and_identifies_the_failed_stage() {
    let selected = tempfile::tempdir().unwrap();
    for path in [None, Some(selected.path().to_owned())] {
        let returned = path.clone();
        assert_eq!(
            pick_on_main_thread(
                |task| {
                    task();
                    Ok(())
                },
                move || returned
            )
            .await
            .unwrap(),
            path
        );
    }
    let never_open = || panic!("the native panel must not open");
    let closed = pick_on_main_thread(|_| Ok(()), never_open)
        .await
        .unwrap_err();
    assert_eq!(closed.code, "DIALOG.CLOSED");
    let refused = pick_on_main_thread(|_| Err(tauri::Error::UnknownPath), never_open)
        .await
        .unwrap_err();
    assert_eq!(refused.code, "DIALOG.OPEN");
    assert_eq!(refused.message, tauri::Error::UnknownPath.to_string());
}
