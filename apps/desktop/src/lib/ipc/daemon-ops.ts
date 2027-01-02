import type { McpServerWire } from "../connectors/mcp-servers";
import type { FlowTrigger } from "./flow-triggers";

export type AccountHome = "system" | "isolated" | { custom: string };
/**
 * `daemon_call`: the closed set of typed tammad read/act operations (mirrors
 * `src-tauri/src/daemon_ops.rs`). Each op is pinned host-side to exactly one
 * tammad JSON-RPC method; there is no generic passthrough.
 */

/** One blocked package install host chosen by the person on a `deps_install_blocked` card. */
export interface AllowInstallHostWire {
  host: string;
  port?: number;
  scope?: "project" | "computer";
}

export interface DiffCursorWire {
  file: number;
  hunk: number;
  row: number;
}

/** One statement ticked in the automation tutorial, with when it was ticked. */
export interface TutorialTickWire { screen: number; statement: string; at: string }
export interface SettingsEntry { instance_id: string; model: string }
/** The account and model a chat turn is pinned to (an empty `model` is the account's default). */
export interface ChatModelPick { instance_id: string; model: string; options?: TurnOptions }
/** Reasoning options for one turn; each value is checked by the daemon against the model. */
export interface TurnOptions { reasoning_effort?: string; fast_mode?: boolean }
export interface RoleRules { allow: string[]; deny: string[] }
export interface DecisionRoleModelPairWire { small: string; large: string }
export interface DecisionPointPolicyWire {
  mode: "off" | "observe" | "recommend" | "act";
  thresholds: Record<string, number>;
  deadline_ms: number;
  retry_budget: number;
  role_models?: Record<string, DecisionRoleModelPairWire>;
}
export type DaemonOp =
  | { op: "governance_dial_get" }
  | { op: "governance_dial_set"; value: number; surface?: string }
  | { op: "governance_action_override_list" }
  | { op: "governance_action_override_set"; action_id: string; level: number | null; acknowledged?: string }
  // Settings → Automation → Environments: labels for the environment access floor.
  | { op: "governance_environments_list" }
  | {
      op: "governance_environments_set";
      targets: { kind: "connector" | "ssh" | "kube" | "db"; name: string; environment: "local" | "dev" | "qa" | "staging" | "prod"; read_only_role: boolean; redacting: boolean }[];
    }
  // The secret scan's hosts per project (H6): approved hosts and the caller-info lists.
  // Only the person changes them; tammad refuses agents and the CLI.
  | { op: "governance_hosts_list"; project_id: string }
  | { op: "governance_hosts_grant"; project_id: string; host: string; kind?: "secret" | "lan"; port?: number; source_request_id?: string }
  | { op: "governance_hosts_revoke"; project_id: string; entry_id: string }
  | { op: "governance_hosts_clear"; project_id: string; entry_id: string }
  // Approved package install sites (TAM-174): defaults + person-added hosts (project or computer).
  // Only the person changes them; tammad refuses agents, the CLI, and paired phones.
  | { op: "governance_install_hosts_list"; project_id?: string }
  | { op: "governance_install_hosts_add"; host: string; port?: number; scope?: "project" | "computer"; project_id?: string; allow_private?: boolean }
  | { op: "governance_install_hosts_remove"; entry_id: string }
  // Remembered approval decisions, per project (omit project_id for every project), and
  // removing one so Tamma asks again for that shape. Desktop only.
  | { op: "governance_memory_list"; project_id?: string }
  | { op: "governance_memory_remove"; entry_id: string }
  // Settings → Automation → Juice budget: US dollars the designer may spend per project, per
  // calendar month (UTC), without asking. 0 turns it off. Only the person sets it.
  | { op: "governance_design_budget_get"; project_id: string }
  | { op: "governance_design_budget_set"; project_id: string; usd: number }
  // Settings → Storage: what Tamma keeps and how big each part is. Reading is cached and
  // measured in the background; a clear shows its preview first and needs the person.
  | { op: "storage_report" }
  | { op: "storage_refresh" }
  | { op: "storage_clear_preview"; section: string; row: string }
  /** `token` names the preview the person confirmed: only what it listed may go. */
  | { op: "storage_clear"; section: string; row: string; token: string }
  // The automation tutorial: nothing runs by itself until it is finished.
  | { op: "governance_tutorial_status" }
  | { op: "governance_tutorial_levels" }
  | { op: "governance_tutorial_complete"; version: number; level: number; ticks: TutorialTickWire[] }
  | { op: "routing_order_get"; role: string; project_id?: string }
  // Settings → AI accounts → Roles: each kind of work and its ranked accounts and models.
  | { op: "roles_get"; project_id?: string }
  // `rules` replaces the role's allow / deny rules (omitted: kept).
  | { op: "roles_set"; roles: { role: string; entries: SettingsEntry[]; rules?: RoleRules }[]; expected_revision?: number }
  // Whether agent commands may run local servers (on by default, never asked); only the person sets it.
  | { op: "sandbox_local_server_get" }
  | { op: "sandbox_local_server_set"; enabled: boolean }
  | { op: "routing_switching_set"; threshold: number; within_tier: boolean; switch_back: boolean; expected_revision?: number }
  // One project's own Tamma chat model (outranks the global order for that project only).
  | { op: "project_tamma_model_set"; project_id: string; entries: SettingsEntry[]; expected_revision?: number }
  | { op: "project_tamma_model_clear"; project_id: string }
  | { op: "tamma_status"; project_id?: string }
  | {
      op: "orc_chat";
      project_id: string;
      text: string;
      attachments?: { name: string; content: string; mime_type?: string }[];
      command_id?: string;
      model?: ChatModelPick;
      options?: TurnOptions;
    }
  | {
      op: "orc_queue_enqueue";
      project_id: string;
      text: string;
      attachments?: { name: string; content: string; mime_type?: string }[];
      command_id?: string;
      model?: ChatModelPick;
      options?: TurnOptions;
    }
  | { op: "orc_queue_edit"; project_id: string; queue_id: string; text: string; seen?: string }
  | { op: "orc_queue_remove"; project_id: string; queue_id: string }
  | { op: "orc_queue_send_again"; project_id: string; queue_id: string }
  | { op: "orc_queue_resume"; project_id: string }
  | { op: "orc_queue_list"; project_id: string }
  | { op: "orc_approve_start"; project_id: string; proposal_id: string; test_command?: string; lint_command?: string }
  | { op: "orc_dismiss_start"; project_id: string; proposal_id: string }
  | { op: "orc_start_proposal"; project_id: string; proposal_id: string }
  | {
      op: "orc_peer_send";
      message_id?: string;
      from_project_id: string;
      to_project_id: string;
      to_device_id?: string;
      to_computer?: string;
      text: string;
      metadata?: Record<string, unknown>;
      timeout_ms?: number;
      wake?: boolean;
    }
  | { op: "orc_peer_status"; project_id: string; message_id: string }
  | { op: "orc_peer_messages"; project_id: string; limit?: number }
  | { op: "orc_peer_wake"; project_id: string; message_id?: string }
  | { op: "orc_peer_reply"; project_id: string; message_id: string; text: string; metadata?: Record<string, unknown> }
  | { op: "orc_peer_retry_offline"; force?: boolean }
  | { op: "workflow_status"; workflow_id: string }
  // Names of nested repositories that hold back a finished run; never in an event.
  | { op: "workflow_nested_changes"; workflow_id: string }
  | { op: "workflow_timing"; workflow_id: string }
  // The Overview's status: runs `status-answer` and returns its sourced claims (never posts to the chat).
  | { op: "workflow_status_answer"; project_id: string }
  | { op: "workflow_resume"; workflow_id: string; force_retest?: boolean; wait?: boolean }
  | { op: "workflow_cancel"; workflow_id: string }
  | { op: "blocks_v1_status" }
  | {
      op: "blocks_v1_start";
      flow: string;
      work_key: string;
      computer?: string;
      run_id?: string;
      inputs?: Record<string, unknown>;
      project_id?: string;
      run_folder?: string;
    }
  | {
      op: "blocks_v1_answer";
      card_id: string;
      button_id: string;
      tick_checked?: boolean;
      words?: string;
    }
  | { op: "blocks_v1_message"; run_id: string; text: string }
  | { op: "blocks_v1_stop"; run_id: string }
  | { op: "blocks_v1_late_no"; run_id: string }
  | { op: "blocks_v1_check_text"; run_id: string; step_id: string; version: number }
  | { op: "blocks_v1_open_card"; run_id: string }
  | { op: "blocks_v1_list" }
  | { op: "blocks_v1_report"; run_id: string }
  | { op: "blocks_v1_report_seen"; run_id: string }
  | { op: "blocks_v1_project_who_checks_get"; project_id: string }
  | {
      op: "blocks_v1_project_who_checks_set";
      project_id: string;
      allow_same_model_fresh: boolean;
    }
  | { op: "thread_send"; thread_id: string; text: string }
  | { op: "orc_steer_mirror"; project_id: string; sub_thread_id: string; text: string; source_message_id?: string }
  | { op: "provider_turn_list" }
  | { op: "context_search"; project_id?: string; query: string; all_projects?: boolean; limit?: number }
  | { op: "context_recall"; project_id: string; thread_key?: string; include_parent?: boolean; format?: "markdown" | "json" }
  | { op: "context_reindex"; project_id?: string }
  | { op: "daemon_health_check" }
  | { op: "activity_list"; project_id: string; run_id?: string; agent?: string; kind?: "all" | "decisions" | "approvals" | "changes" | "errors"; only_tamma?: boolean; before_seq?: string; limit?: number }
  | { op: "activity_updates"; project_id: string; run_id?: string; agent?: string; kind?: "all" | "decisions" | "approvals" | "changes" | "errors"; only_tamma?: boolean; after_seq: string; limit?: number }
  | { op: "activity_replay"; project_id: string; run_id: string; through_seq?: string }
  | { op: "activity_replay_state"; project_id: string; run_id: string; seq: string }
  // D5-4
  | { op: "worktree_list"; repo_path?: string; include_status?: boolean }
  | { op: "worktree_deps_retry"; worktree_id: string; allow_hosts?: { host: string; port: number }[] }
  | { op: "diff_page"; checkpoint_id?: string; worktree_id?: string; turn_id?: string; cursor?: DiffCursorWire; max_rows?: number }
  | { op: "checkpoint_restore"; checkpoint_id: string; expected_generation: number }
  | { op: "pr_read"; repo: string; number: number; account_id?: string }
  | { op: "ci_checks"; repo: string; number: number; account_id?: string }
  | { op: "pr_review"; repo: string; number: number; commit_sha: string; body: string; comments: { path: string; line: number; body: string }[]; confirmed?: boolean }
  | { op: "stack_status"; stack_id: string }
  // D5-5
  | { op: "pty_list" }
  | { op: "pty_spawn"; worktree_id?: string; cwd?: string; rows?: number; cols?: number }
  | { op: "pty_read"; terminal_id: string; cursor?: { epoch: string; offset: number }; max_bytes?: number }
  | { op: "pty_write"; terminal_id: string; fence: number; frame: number; data: string }
  | { op: "pty_resize"; terminal_id: string; fence: number; frame: number; rows: number; cols: number }
  | { op: "pty_lease_acquire"; terminal_id: string; takeover?: boolean }
  | { op: "pty_lease_release"; terminal_id: string }
  | { op: "pty_kill"; terminal_id: string }
  // Usage & Limits
  | { op: "quota_snapshot"; instance_id?: string }
  | {
      op: "usage_totals";
      project_id?: string;
      run_id?: string;
      account_id?: string;
      since_ms?: number;
      until_ms?: number;
      group_by?: ("run" | "role" | "agent" | "account" | "project" | "model" | "day" | "week")[];
    }
  | { op: "usage_widget"; refresh?: boolean }
    | { op: "quota_probe"; instance_id: string; person?: boolean }
  | { op: "limits_try_again"; instance_id: string }
  | { op: "provider_quota_probe"; instance_id: string }
  // Wave 13D provider setup / official sign-in / streaming turns & BYOK account management.
  | { op: "provider_account_list"; include_removed?: boolean }
  | {
      op: "provider_account_register";
      account_home?: AccountHome;
      instance_id: string;
      driver: string;
      display_name?: string;
      account?: string;
      plan?: string;
      billing?: "subscription" | "api" | "local";
      accent_color?: string;
      enabled?: boolean;
      binary?: string;
      models?: string[];
      base_url?: string;
      credential?: ProviderCredentialWire;
    }
  | {
      op: "provider_account_update";
      account_home?: AccountHome;
      instance_id: string;
      expected_generation?: number;
      display_name?: string;
      enabled?: boolean;
      accent_color?: string;
      binary?: string;
      models?: string[];
      default_model?: string;
      /** The context window Tamma assumes for this account's models (at most 10,000,000); 0 clears it. */
      context_tokens?: number;
    }
  | { op: "provider_acp_verify"; instance_id: string }
  | { op: "provider_acp_agents" }
  | { op: "provider_detect"; instance_id?: string; driver?: string; binary?: string }
  | { op: "provider_tools_refresh"; force?: boolean }
  | { op: "provider_login_terminal_start"; instance_id: string; rows?: number; cols?: number }
  | { op: "provider_account_remove"; instance_id: string; expected_generation?: number }
  | { op: "provider_account_credential_set"; instance_id: string; expected_generation?: number; credential: ProviderCredentialWire }
  | { op: "provider_account_env_set"; instance_id: string; expected_generation?: number; name: string; value: string; secret: boolean }
  | { op: "provider_account_env_remove"; instance_id: string; expected_generation?: number; name: string }
  | { op: "provider_signins_detect" }
  | { op: "provider_account_signout"; instance_id: string; expected_generation?: number }
  | { op: "provider_setup_check"; instance_id: string }
  | { op: "provider_login_start"; instance_id: string }
  | { op: "provider_login_status"; login_id?: string; instance_id?: string }
  | { op: "provider_login_cancel"; login_id: string }
  | { op: "provider_login_submit_code"; login_id: string; code: string }
  | { op: "provider_agy_version"; instance_id: string }
  | { op: "provider_agy_hint"; instance_id: string }
  | { op: "provider_agy_update"; instance_id: string }
  | { op: "provider_cli_install_plan"; driver: string }
  | { op: "provider_cli_install"; driver: string; confirmed?: boolean; allow_elevation?: boolean; rows?: number; cols?: number }
  | { op: "provider_cli_install_direct"; driver: string; confirmed?: boolean; allow_elevation?: boolean }
  | { op: "provider_models_refresh"; instance_id: string }
  | { op: "provider_turn_start"; workflow_id: string; input: string; project_id?: string; role?: string; task?: string; max_output_tokens?: number; interactive?: boolean; approval_timeout_ms?: number }
  | { op: "provider_turn_steer"; turn_id: string; input: string }
  | { op: "provider_turn_cancel"; turn_id: string }
  | { op: "provider_approval_respond"; turn_id: string; request_id: string; decision: ApprovalDecisionWire; reason?: string }
  | { op: "provider_turn_events"; turn_id: string; after_seq?: number; limit?: number }
  | { op: "quota_redeem"; instance_id: string; credit_id: string; window_id?: string }
  | { op: "budget_status"; scope?: string }
  | { op: "handoff_plan"; workflow_id: string; target_instance_id: string }
  | { op: "routing_switch_accept"; workflow_id: string; offer_id: string; instance_id: string; model?: string }
  | { op: "routing_simulate"; role?: string; project_id?: string; task_type?: string; phase?: string; estimated_input_tokens?: number }
  // D9-4
  | { op: "thread_list"; project_id?: string; limit?: number }
  | { op: "thread_tree"; thread_id: string }
  | { op: "project_add"; drop_token?: string; path?: string }
  | { op: "project_remove"; project_id:string }
  | { op: "project_rename"; project_id:string; name:string }
  | { op: "project_git_status"; project_id: string }
  | { op: "project_git_programs_get"; project_id: string }
  | { op: "project_git_programs_answer"; project_id: string; fingerprint: string; use: boolean }
  | { op: "project_claude_extensions_get"; project_id: string }
  | { op: "project_claude_extensions_answer"; project_id: string; entry_id: string; digest: string; allow: boolean }
  | { op: "project_git_init"; project_id: string }
  | { op: "project_repos_list"; project_id: string }
  | { op: "project_repos_add"; project_id: string; path: string }
  | { op: "project_repos_remove"; project_id: string; name: string }
  | { op: "project_repos_discover"; project_id: string; trigger: FlowTrigger }
  | { op: "held_flow_start_cancel"; workflow_id: string }
  | { op: "project_jev_reasoning_get"; project_id: string }
  | { op: "project_jev_reasoning_set"; project_id: string; enabled: boolean }
  | { op: "secret_hook_status" }
  | { op: "secret_hook_set"; enabled: boolean }
  | { op: "project_secret_hook_set"; project_id: string; enabled: boolean | null }
  | { op: "repo_hygiene_status"; project_id: string }
  | { op: "repo_hygiene_run"; project_id: string; trigger: "project-opened" | "chat-request" }
  | { op: "repo_hygiene_proposal"; workflow_id: string }
  | { op: "repo_hygiene_keep"; workflow_id: string; path: string }
  | { op: "repo_hygiene_replaced"; project_id: string }
  | { op: "thread_fork"; parent_thread_id: string; role: string; task: string }
  | { op: "thread_cancel"; thread_id: string; reason?: string }
  | { op: "thread_merge_back"; thread_id: string }
  | { op: "config_resolve"; repo_path?: string; toml?: boolean }
  | { op: "config_layers"; repo_path?: string }
  | { op: "config_validate"; content: string; json?: boolean; repo_path?: string }
  | { op: "config_provenance"; path: string; repo_path?: string }
  // Settings → Automation → Prompts: role+action prompts, their source, edit and reset. `scope`
  // "user" (default) is your edit on this computer; "project" (with repo_path) is an edit for
  // that project kept in Tamma's own settings, never in the repository.
  // `config_prompts` is one page of the list, without prompt text (`after`: the page before's
  // `next_after`); `config_prompt` is one prompt with its text, for the editor.
  | { op: "config_prompts"; repo_path?: string; after?: string }
  | { op: "config_prompt"; role: string; action: string; repo_path?: string }
  | { op: "config_prompt_set"; role: string; action: string; body: string; repo_path?: string; scope?: PromptScope }
  | { op: "config_prompt_reset"; role: string; action: string; repo_path?: string; scope?: PromptScope }
  | { op: "config_set_local"; path: string; value: boolean | number | string | import("../config/studio").StudioConfig | DecisionPointPolicyWire; repo_path?: string; scope?: string; expected_generation?: number }
  | { op: "import_legacy"; archive_path: string; dry_run?: boolean }
  | { op: "import_status"; import_id?: string }
  | { op: "import_reauth_complete"; requirement_id: string }
  // D6-3 document lineage & task gates
  | { op: "document_get"; document_id: string }
  | { op: "document_list"; issue_id?: string; workflow_id?: string; document_type?: string; limit?: number }
  | { op: "document_lineage"; document_id?: string; issue_id?: string }
  | { op: "task_inbox"; state?: "pending" | "resolved" | "cancelled" | "all"; workflow_id?: string; limit?: number }
  | { op: "task_respond"; task_id: string; expected_revision: number; command_id?: string; response: "accept" | "request_revision" | "reject" | "escalate" | "retry"; feedback?: string; reason?: string; wait?: boolean; choice?: string; answers?: { questionId: string; answer: string }[]; lint_command?: string; repo_choice?: "confirm" | "other" | "local_only"; repo?: string; remember_local_only?: boolean; allow_install_hosts?: AllowInstallHostWire[]; run_unconfined?: boolean }
  // D8-6 connectors, branch stacks and document publishing
  | { op: "connector_account_list"; kind?: string }
  | {
      op: "connector_account_bind";
      account_id?: string;
      kind: "github" | "gitlab" | "gitea" | "linear" | "jira";
      host?: string;
      label?: string;
      credential_kind?: "pat" | "oauth" | "app";
      secret: string;
      username?: string;
      scopes?: string[];
      expected_generation?: number;
    }
  | { op: "connector_account_remove"; account_id: string; expected_generation?: number }
  | { op: "connector_account_resources"; account_id: string }
  | { op: "connector_project_repo_confirm"; project_id: string; host?: string; repo: string; repo_id?: number }
  | { op: "connector_project_repo_get"; project_id: string }
  | { op: "connector_project_repo_list" }
  | { op: "connector_project_repo_remove"; project_id: string }
  | { op: "connector_project_local_only_set"; project_id: string; local_only: boolean }
  | { op: "connector_project_local_only_list" }
  | { op: "connector_account_status"; account_id: string; probe?: boolean }
  | { op: "connector_sync_run"; resource: string; account_id?: string; project_id?: string }
  | { op: "connector_sync_remove"; account_id: string; resource: string }
  | { op: "stack_list"; repo_path?: string }
  | { op: "stack_merge"; stack_id: string; confirmed?: boolean }
  | { op: "linear_doc_publish"; linear_project_id: string; document_id: string; account_id?: string; title?: string; confirmed?: boolean }
  | { op: "linear_doc_reconcile"; publication_id: string }
  | { op: "lawh_publish_document"; document: PublishedDocumentWire; project?: string }
  | { op: "lawh_decisions"; workspace?: string; project?: string; page?: string; status?: "open" | "answered" | "stale" | "withdrawn" }
  | { op: "lawh_inbox"; workspace?: string }
  | { op: "lawh_decision_answer"; decision_id: string; revision: number; option_id?: string; notes?: string; expected_seq: number; idempotency_key?: string; workspace?: string }
  | { op: "lawh_hosted_status" }
  | { op: "lawh_hosted_view"; page: string; project?: string; workspace?: string }
  | { op: "lawh_hosted_open"; page?: string; project?: string }
  | { op: "lawh_hosted_sync" }
  | { op: "lawh_hosted_consent"; enabled: boolean }
  | { op: "lawh_hosted_export" }
  | { op: "lawh_hosted_delete_workspace"; confirmed: boolean }
  | { op: "lawh_hosted_delete_account"; confirmed: boolean }
  | { op: "lawh_comment_post"; page: string; body: string; project?: string; workspace?: string; client_id?: string }
  // D11 native consent. `human_confirmed` is set only by an explicit confirmation flow; the
  // host then attaches tammad's consent attestation itself. The attestation never reaches
  // the WebView, so there is deliberately no field for it here.
  | { op: "computer_use_lease_acquire"; thread_id: string; window_id: number; allowed_actions: ComputerUseAction[]; ttl_ms?: number; human_confirmed?: boolean }
  | { op: "computer_use_mode_set"; mode: "scoped_leases" | "confirm_each_mutation" | "isolated_desktop_only"; human_confirmed?: boolean }
  | { op: "computer_use_human_input"; signal: HumanSignalWire; human_confirmed?: boolean }
  | { op: "computer_use_reconcile"; action_id: string; human_confirmed?: boolean }
  | { op: "device_session_resume"; thread_id: string; session_id: string; human_confirmed?: boolean }
  | { op: "browser_profile_delete"; profile_id: string; human_confirmed?: boolean }
  // Wave 14C Tamma AI. The seat credential never crosses the WebView, and runs take a
  // server-side `workflow_id` plus issue fields only — never a workflow definition.
  | { op: "brain_status" }
  | { op: "brain_workflow_consent" }
  | { op: "brain_configure"; tamma_ai_enabled?: boolean; engine?: "full" | "lite" }
  | { op: "brain_device_register"; label?: string }
  | { op: "brain_device_revoke"; device_id?: string }
  | { op: "brain_run_start"; workflow_id: string; title: string; summary?: string; labels?: string[]; language?: string }
  | { op: "brain_run_status"; run_id: string }
  | { op: "brain_run_list"; limit?: number }
  | { op: "brain_run_cancel"; run_id: string }
  | { op: "brain_run_pending"; run_id?: string }
  // The requirements stage before planning: questions in the thread, answers, the document.
  | { op: "requirements_list"; project_id?: string; thread_id?: string; open_only?: boolean }
  | { op: "requirements_get"; run_id: string }
  | { op: "requirements_resume"; project_id?: string; thread_id?: string; run_id?: string }
  | {
      op: "requirements_respond";
      run_id: string;
      wait_id: string;
      choice: "answer" | "proceed" | "escalate" | "approve" | "change";
      answers?: { question_id: string; answer: string }[];
      note?: string;
      change?: string;
      command_id?: string;
    }
  | { op: "requirements_route"; run_id: string; message_id: string; route: "answer" | "new_request" | "dismiss" }
  | { op: "requirements_cancel"; run_id: string }
  | { op: "devruns_list"; project_id?: string; thread_id?: string; open_only?: boolean; limit?: number }
  | { op: "devruns_get"; run_id: string }
  | { op: "devruns_resume"; project_id?: string; thread_id?: string; run_id?: string }
  | {
      op: "devruns_respond";
      run_id: string;
      wait_id: string;
      choice: "answer" | "proceed" | "more_info" | "no_repro" | "escalate" | "retry" | "abort" | "known_issue" | "known_issue_fix_next" | "tech_debt" | "tech_debt_fix_next" | "restore_red_tests" | "approve_red_edit" | "back_to_coding" | "approve" | "skip" | "accept" | "revise";
      answers?: { question_id: string; answer: string }[];
      note?: string;
      command_id?: string;
    }
  | { op: "devruns_cancel"; run_id: string }
  | { op: "devruns_retry"; run_id: string; command_id?: string }
  | { op: "brain_run_respond"; run_id: string; wait_id: string; choice: string; answer?: string }
  // Wave 16B one-click browser sign-in (RFC 8628 device flow run inside tammad). Only a label
  // or login id goes out; replies carry the user code and verification link, never a device
  // code, seat value or refresh value.
  | { op: "brain_login_start"; label?: string }
  | { op: "brain_login_status"; login_id?: string }
  | { op: "brain_login_cancel"; login_id?: string }
  | { op: "brain_logout" }
  // Tamma Desktop GitHub App: the install ticket returns to tammad's loopback port; only a
  // typed fallback code crosses here.
  | { op: "brain_github_status" }
  | { op: "brain_github_connect_start" }
  | { op: "brain_github_connect_code"; code: string }
  | { op: "brain_github_connect_cancel" }
  | { op: "brain_github_disconnect" }
  | { op: "brain_github_sync" }
  // Epic D7 mobile companion pairing & device management (tamma-saqr)
  | { op: "saqr_status" }
  | { op: "saqr_host_bundle" }
  | { op: "remote_status" }
  | { op: "remote_config_get" }
  | { op: "remote_config_set"; lan_enabled: boolean; lan_bind?: string; lan_port?: number; relay_enabled: boolean; relay_url?: string }
  | { op: "device_pair_start"; ttl_ms?: number }
  | { op: "device_pair_pending" }
  | { op: "device_pair_approve"; request_id: string; sas?: string }
  | { op: "device_pair_reject"; request_id: string }
  | { op: "device_list" }
  | { op: "device_revoke"; device_id: string }
  | { op: "device_peer_connect"; uri: string; route?: string }
  | { op: "device_peer_complete"; pairing_id: string; sas: string; label?: string }
  // Epic D12 fast structured decisions (TypeSafe Jev keychain RPCs; write/delete/check/verify only)
  | { op: "decision_key_set"; key: string }
  | { op: "decision_key_clear" }
  | { op: "decision_key_check" }
  | { op: "decision_key_verify" }
  | { op: "decision_key_reference"; provider: string; reference: string }
  // Juice design connector: the person's sign-in only. No op reads a saved key or token back.
  | { op: "connector_juice_status" }
  | { op: "connector_juice_sign_in_start" }
  | { op: "connector_juice_sign_in_cancel" }
  | { op: "connector_juice_key_set"; key: string }
  | { op: "connector_juice_sign_out" }
  // Secret references and private secret requests. Values go to Tamma and never come back.
  | { op: "secret_providers_list" }
  | { op: "secret_request_list" }
  | {
      op: "secret_request_answer";
      request_id: string;
      value?: string;
      provider?: string;
      reference?: string;
      approve?: boolean;
      decline?: boolean;
      add_to_gitignore?: boolean;
    }
  | { op: "provider_secret_env_list"; instance_id: string }
  | { op: "provider_secret_env_set"; instance_id: string; name: string; value?: string; provider?: string; reference?: string }
  | { op: "provider_secret_env_remove"; instance_id: string; name: string }
  // MCP servers the person adds to Tamma. Secret values go to the daemon and never come back.
  | { op: "mcp_servers_list" }
  | { op: "mcp_server_add"; server: McpServerWire }
  | { op: "mcp_server_update"; server: McpServerWire }
  | { op: "mcp_server_remove"; name: string }
  | { op: "mcp_server_set_enabled"; name: string; enabled: boolean }
  | { op: "mcp_servers_import"; json: string }
  | { op: "mcp_server_test"; name: string }
  | { op: "mcp_server_oauth_start"; name: string }
  | { op: "mcp_server_oauth_cancel"; name: string }
  | { op: "mcp_server_oauth_disconnect"; name: string };

export type ProviderCredentialWire = { source: "inline"; value: string } | { source: "env"; var: string };

/**
 * `allow_always` / `deny_always` remember the decision for the request's command shape in its
 * project; only a request that carries `remember` may be answered with them.
 */
export type ApprovalDecisionWire = "allow_once" | "deny" | "allow_always" | "deny_always";

/** Where a prompt edit is kept: your edit on this computer, or one project's (in Tamma's settings). */
export type PromptScope = "user" | "project";

export type ComputerUseAction = "inspect" | "capture" | "press" | "set_value" | "pointer" | "key" | "scroll";

export type HumanSignalWire =
  | { signal: "mouse_moved"; x: number; y: number }
  | { signal: "key_pressed" }
  | { signal: "kill_switch" }
  | { signal: "app_restarted"; pid: number }
  | { signal: "screen_locked" }
  | { signal: "observer_lost" };

/** `tamma_lawh::publishers::TypedDocument` (the host validates every field again). */
export interface PublishedDocumentWire {
  document_id: string;
  document_type: string;
  schema_version?: number;
  revision?: number;
  digest: string;
  title?: string;
  body: Record<string, unknown>;
}

export type DaemonOpName = DaemonOp["op"];

// ---------------------------------------------------------------------------
// Defensive JSON readers (daemon payloads are untrusted)
// ---------------------------------------------------------------------------

export type Json = Record<string, unknown>;
export const obj = (v: unknown): Json => (typeof v === "object" && v !== null && !Array.isArray(v) ? (v as Json) : {});
export const arr = (v: unknown): unknown[] => (Array.isArray(v) ? v : []);
export const s = (v: unknown, d = ""): string => (typeof v === "string" ? v : d);
export const sOrNull = (v: unknown): string | null => (typeof v === "string" && v.length > 0 ? v : null);
export const n = (v: unknown, d = 0): number => (typeof v === "number" && Number.isFinite(v) ? v : d);
export const nOrNull = (v: unknown): number | null => (typeof v === "number" && Number.isFinite(v) ? v : null);
export const b = (v: unknown): boolean => v === true;

/** Decode the base64 bytes tammad sends for PTY output (UTF-8, lossy). */
export function decodeB64(data: string): string {
  if (!data) return "";
  try {
    const bin = atob(data);
    const bytes = Uint8Array.from(bin, (c) => c.charCodeAt(0));
    return new TextDecoder("utf-8", { fatal: false }).decode(bytes);
  } catch {
    return "";
  }
}

export function encodeB64(text: string): string {
  const bytes = new TextEncoder().encode(text);
  let bin = "";
  for (const byte of bytes) bin += String.fromCharCode(byte);
  return btoa(bin);
}
