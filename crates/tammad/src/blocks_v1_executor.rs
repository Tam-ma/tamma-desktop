//! Production [`StepExecutor`] for `blocks.v1` backed by `ProviderHub`, `Workflows`, and the
//! run's working folder (U1, U2, U4, W1, W2, W3, W9, section K).
//!
//! Responsibilities:
//! - Builds [`PreStartInput`] from real configured accounts in `ProviderHub`, respecting reviewer
//!   independence (`review_authors`), tool capability requirements, real CLI binary versions, and
//!   recorded contract trials (`blocks_v1_program_trials`).
//! - Attaches [`BlocksV1StepApprovalHandler`] to `TurnExecutionContext` so every tool call is
//!   explicitly checked against the step's translated `allowed_tools` (including `read`, `grep`,
//!   `glob`, `git_read`, `tracker_read`, `forge_read`), read-only check enforcement, and secret
//!   file guards.
//! - Executes AI `task` and `check` steps via `ProviderHub::run_turn_streaming` with immediate
//!   cancellation via `TurnControl::from_token(cancel)` and live OS process PID + start-time
//!   reporting via `TurnAnchorSlot` + `OsProcesses::seen`.
//! - Refuses unbuilt `look` stages plainly before running, saves real `record` content, and
//!   honors `stage["partly"]` option words as `AiStepReply::OnlyAPart`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use serde_json::Value;
use tamma_providers::approvals::ReadPolicy;
use tamma_providers::driver::{
    ApprovalDecision, ApprovalHandler, ApprovalRequest, TurnControl, TurnExecutionContext,
};
use tamma_providers::hub::{ModelPin, TurnPlace, TurnSpec};
use tamma_providers::run_ports::TurnAnchorSlot;
use tamma_providers::ProviderHub;
use tamma_workflows::blocks_v1::approvals::{CardAnswer, ShownCard};
use tamma_workflows::blocks_v1::pre_start::{PreStartInput, ProgramVerification};
use tamma_workflows::blocks_v1::runner::AiStepReply;
use tamma_workflows::blocks_v1::service_ipc;
use tamma_workflows::processes::{OsProcesses, ProcessControl, Seen};
use tamma_workflows::Workflows;
use tokio_util::sync::CancellationToken;

use crate::blocks_v1_loop::StepExecutor;

const MAX_TRACKED_FILES: usize = 2_000;

type BinaryVersionCacheKey = (String, u64, u64);

static BINARY_VERSION_CACHE: OnceLock<Mutex<HashMap<BinaryVersionCacheKey, String>>> =
    OnceLock::new();

/// Default executable name for each canonical CLI driver when account config omits `binary`/`command`.
fn default_driver_binary(driver: &str) -> &'static str {
    match driver {
        "claudeAgent" => "claude",
        "codex" => "codex",
        "cursor" => "cursor-agent",
        "gemini" => "gemini",
        "opencode" => "opencode",
        "pi" => "pi",
        _ => "",
    }
}

/// Ensures verified CLI accounts currently registered in `hub` have a recorded contract trial
/// entry in `blocks_v1_program_trials` (run outside the workflow write lock before driving a run,
/// W9). Never overwrites an existing trial entry (e.g. an explicit failed trial).
pub fn ensure_verified_program_trials_recorded(wf: &Workflows, hub: &ProviderHub) {
    let listing = hub.list(false);
    let Some(accounts) = listing.get("accounts").and_then(Value::as_array) else {
        return;
    };
    for acc in accounts {
        let enabled = acc.get("enabled").and_then(Value::as_bool).unwrap_or(false);
        let state = acc.get("state").and_then(Value::as_str).unwrap_or("active");
        if !enabled || matches!(state, "removed" | "disabled") {
            continue;
        }
        let driver = acc.get("driver").and_then(Value::as_str).unwrap_or("");
        if !matches!(driver, "claudeAgent" | "codex") {
            continue;
        }
        let binary = acc
            .pointer("/config/binary")
            .or_else(|| acc.pointer("/config/command"))
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| default_driver_binary(driver));
        let version = DaemonStepExecutor::probe_binary_version(binary);
        if version == "unknown" {
            continue;
        }
        if wf
            .blocks_v1_has_any_program_trial(driver, &version)
            .unwrap_or(true)
        {
            continue;
        }
        let _ = wf.blocks_v1_record_program_trial(driver, &version, true);
    }
}

#[derive(Debug, Default)]
struct SelectedAccount {
    account_id: Option<String>,
    default_model: Option<String>,
    program: Option<ProgramVerification>,
    permission_revoked: bool,
    over_spending_limit: bool,
}

/// Translated harness tools and per-channel permissions for one `blocks.v1` AI step (W1b, K).
#[derive(Debug, Clone, Default)]
pub struct ResolvedBlocksV1Tools {
    pub harness_tools: Vec<String>,
    pub allow_read: bool,
    pub allow_grep: bool,
    pub allow_glob: bool,
    pub allow_edits: bool,
    pub allow_full_shell: bool,
    pub allow_git_read: bool,
    pub allow_tracker_read: bool,
    pub allow_forge_read: bool,
    pub allow_web: bool,
    pub is_check: bool,
}

impl ResolvedBlocksV1Tools {
    /// Translates `stage["allowed_tools"]` into concrete harness tools and approval scopes.
    /// Returns `Err(unsupported_names)` when any declared tool cannot be offered so the step is
    /// refused openly before starting (never silently dropping a tool).
    pub fn from_stage_tools(raw_tools: &[String], is_check: bool) -> Result<Self, Vec<String>> {
        let mut out = Self {
            is_check,
            ..Default::default()
        };
        let mut unsupported = Vec::new();
        let mut push_tool = |name: &str| {
            if !out.harness_tools.iter().any(|t| t == name) {
                out.harness_tools.push(name.to_owned());
            }
        };

        for raw in raw_tools {
            match raw.as_str() {
                "read" | "Read" => {
                    out.allow_read = true;
                    push_tool("Read");
                }
                "grep" | "Grep" | "search" => {
                    out.allow_grep = true;
                    push_tool("Grep");
                }
                "glob" | "Glob" => {
                    out.allow_glob = true;
                    push_tool("Glob");
                }
                "edit" | "edit_files" | "write" | "write_files" | "Edit" | "Write" => {
                    if !is_check {
                        out.allow_edits = true;
                        push_tool("Edit");
                        push_tool("Write");
                        push_tool("MultiEdit");
                        push_tool("apply_patch");
                    }
                }
                "git_read" => {
                    out.allow_git_read = true;
                    push_tool("Bash");
                }
                "tracker_read" => {
                    out.allow_tracker_read = true;
                    push_tool("Bash");
                }
                "forge_read" => {
                    out.allow_forge_read = true;
                    push_tool("Bash");
                }
                "bash" | "shell" | "Bash" | "run_tests" | "run_lint" => {
                    if !is_check {
                        out.allow_full_shell = true;
                        push_tool("Bash");
                    }
                }
                "web" | "web_search" | "web_fetch" | "browse" | "internet" => {
                    out.allow_web = true;
                    push_tool("WebSearch");
                    push_tool("WebFetch");
                }
                other => {
                    unsupported.push(other.to_owned());
                }
            }
        }

        if !unsupported.is_empty() {
            return Err(unsupported);
        }
        Ok(out)
    }

    pub fn needs_any_tool(&self) -> bool {
        !self.harness_tools.is_empty()
    }
}

/// Step-scoped [`ApprovalHandler`] attached to every `blocks.v1` AI turn (W1b, section K).
#[derive(Debug)]
pub struct BlocksV1StepApprovalHandler {
    resolved: ResolvedBlocksV1Tools,
    run_folder: Option<PathBuf>,
    policy: ReadPolicy,
}

impl BlocksV1StepApprovalHandler {
    pub fn new(
        resolved: ResolvedBlocksV1Tools,
        run_folder: Option<PathBuf>,
        policy: ReadPolicy,
    ) -> Self {
        Self {
            resolved,
            run_folder,
            policy,
        }
    }

    fn is_scoped_readonly_command(&self, command: &str) -> bool {
        let trimmed = command.trim();
        if trimmed.is_empty() {
            return false;
        }
        // Reject shell chaining, subshells, pipes, and redirections on scoped read-only channels.
        const FORBIDDEN_METACHARS: &[&str] = &[";", "&&", "||", "|", "`", "$(", ">", "<", "\n"];
        if FORBIDDEN_METACHARS.iter().any(|m| trimmed.contains(m)) {
            return false;
        }
        let tokens: Vec<&str> = trimmed.split_whitespace().collect();
        if tokens.is_empty() {
            return false;
        }
        // Never allow interactive browser/watch flags on forge/tracker reads.
        if tokens
            .iter()
            .any(|t| matches!(*t, "--web" | "-w" | "--watch"))
        {
            return false;
        }
        if self.resolved.allow_git_read && tokens[0] == "git" {
            let sub = match tokens.get(1).copied() {
                Some(s) => s,
                None => return false,
            };
            let args = &tokens[2..];
            // Strict per-subcommand flag allowlist: reject any unknown `-*` option so mutating or
            // file-writing flags (`-c`, `--output`, `--ext-diff`, `--no-index`, etc.) can never pass.
            let is_safe_arg = |a: &str, allowed_flags: &[&str], allow_positionals: bool| -> bool {
                if a == "--" {
                    return allow_positionals;
                }
                if a.starts_with('-') {
                    if allowed_flags.contains(&a) {
                        return true;
                    }
                    if allowed_flags.contains(&"-n")
                        && a.strip_prefix("-n")
                            .is_some_and(|d| !d.is_empty() && d.chars().all(|c| c.is_ascii_digit()))
                    {
                        return true;
                    }
                    return false;
                }
                allow_positionals && !a.is_empty()
            };
            return match sub {
                "status" => args.iter().all(|a| {
                    is_safe_arg(
                        a,
                        &[
                            "-s",
                            "--short",
                            "--porcelain",
                            "-b",
                            "--branch",
                            "-u",
                            "--untracked-files=all",
                            "--untracked-files=no",
                            "--untracked-files=normal",
                        ],
                        true,
                    )
                }),
                "diff" => args.iter().all(|a| {
                    is_safe_arg(
                        a,
                        &[
                            "--stat",
                            "--name-only",
                            "--name-status",
                            "--cached",
                            "--staged",
                            "--no-color",
                            "--unified=0",
                            "--unified=3",
                            "-U0",
                            "-U3",
                            "-w",
                            "--ignore-all-space",
                        ],
                        true,
                    )
                }),
                "log" => args.iter().all(|a| {
                    is_safe_arg(
                        a,
                        &[
                            "--oneline",
                            "--stat",
                            "--name-only",
                            "--name-status",
                            "--no-merges",
                            "--graph",
                            "--decorate",
                            "-n",
                            "--no-color",
                        ],
                        true,
                    )
                }),
                "show" => args.iter().all(|a| {
                    is_safe_arg(
                        a,
                        &[
                            "--stat",
                            "--name-only",
                            "--name-status",
                            "--no-patch",
                            "-s",
                            "--no-color",
                        ],
                        true,
                    )
                }),
                "rev-parse" => args.iter().all(|a| {
                    is_safe_arg(
                        a,
                        &[
                            "--short",
                            "--abbrev-ref",
                            "--show-toplevel",
                            "--is-inside-work-tree",
                            "--verify",
                        ],
                        true,
                    )
                }),
                "ls-files" => args.iter().all(|a| {
                    is_safe_arg(
                        a,
                        &[
                            "-c",
                            "--cached",
                            "-o",
                            "--others",
                            "--exclude-standard",
                            "-m",
                            "--modified",
                            "-d",
                            "--deleted",
                        ],
                        true,
                    )
                }),
                "describe" => args.iter().all(|a| {
                    is_safe_arg(
                        a,
                        &["--tags", "--always", "--abbrev=0", "--dirty", "--long"],
                        true,
                    )
                }),
                "branch" => args.iter().all(|a| {
                    is_safe_arg(
                        a,
                        &[
                            "--list",
                            "-l",
                            "-a",
                            "--all",
                            "-r",
                            "--remotes",
                            "--show-current",
                            "-v",
                            "-vv",
                        ],
                        false,
                    )
                }),
                "tag" => args
                    .iter()
                    .all(|a| is_safe_arg(a, &["--list", "-l", "-n"], false)),
                _ => false,
            };
        }
        if self.resolved.allow_forge_read
            && tokens.len() >= 3
            && tokens[0] == "gh"
            && tokens[1] == "pr"
        {
            return matches!(tokens[2], "list" | "view" | "status" | "checks" | "diff");
        }
        if self.resolved.allow_tracker_read
            && tokens.len() >= 3
            && tokens[0] == "gh"
            && tokens[1] == "issue"
        {
            return matches!(tokens[2], "list" | "view" | "status");
        }
        false
    }
}

impl ApprovalHandler for BlocksV1StepApprovalHandler {
    fn decide(&self, req: &ApprovalRequest) -> ApprovalDecision {
        if tamma_providers::approvals::reads_secret_file_in(
            self.run_folder.as_deref(),
            req,
            &self.policy.shell_env(),
        ) {
            return ApprovalDecision::deny(
                "Refused: this targets a secret file. Continue without reading or writing secrets.",
            );
        }

        let canonical = tamma_providers::tool_actions::canonical(req);
        let name = canonical.tool_name.as_str();

        match name {
            "Read" => {
                if self.resolved.allow_read {
                    ApprovalDecision::AllowOnce
                } else {
                    ApprovalDecision::deny("Refused: `read` is not allowed for this step.")
                }
            }
            "Grep" => {
                if self.resolved.allow_grep {
                    ApprovalDecision::AllowOnce
                } else {
                    ApprovalDecision::deny("Refused: `grep` is not allowed for this step.")
                }
            }
            "Glob" => {
                if self.resolved.allow_glob {
                    ApprovalDecision::AllowOnce
                } else {
                    ApprovalDecision::deny("Refused: `glob` is not allowed for this step.")
                }
            }
            "Edit" | "Write" | "MultiEdit" | "apply_patch" => {
                if self.resolved.is_check {
                    ApprovalDecision::deny("Refused: check steps are strictly read-only.")
                } else if self.resolved.allow_edits {
                    ApprovalDecision::AllowOnce
                } else {
                    ApprovalDecision::deny("Refused: file edits are not allowed for this step.")
                }
            }
            "WebSearch" | "WebFetch" => {
                if self.resolved.allow_web {
                    ApprovalDecision::AllowOnce
                } else {
                    ApprovalDecision::deny("Refused: web tools are not allowed for this step.")
                }
            }
            "Bash" | "shell" => {
                let cmd = canonical
                    .input
                    .get("command")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if (self.resolved.allow_full_shell && !self.resolved.is_check)
                    || self.is_scoped_readonly_command(cmd)
                {
                    ApprovalDecision::AllowOnce
                } else {
                    ApprovalDecision::deny(
                        "Refused: shell command is outside this step's allowed read-only tools.",
                    )
                }
            }
            other => ApprovalDecision::deny(format!(
                "Refused: tool `{other}` is not allowed for this step."
            )),
        }
    }
}

/// Production `blocks.v1` step executor wired to the daemon's `ProviderHub` and run folder (U1).
pub struct DaemonStepExecutor {
    providers: Option<Arc<ProviderHub>>,
    workflows: Arc<Workflows>,
    project_id: Option<String>,
    run_folder: Option<PathBuf>,
    run_id: String,
    selected_pin: Option<ModelPin>,
    selected_excluded_authors: Vec<String>,
}

impl std::fmt::Debug for DaemonStepExecutor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DaemonStepExecutor")
            .field("has_providers", &self.providers.is_some())
            .field("project_id", &self.project_id)
            .field("run_folder", &self.run_folder)
            .field("run_id", &self.run_id)
            .finish()
    }
}

impl DaemonStepExecutor {
    pub fn new(
        providers: Option<Arc<ProviderHub>>,
        workflows: Arc<Workflows>,
        run_id: String,
        project_id: Option<String>,
        run_folder: Option<PathBuf>,
    ) -> Self {
        Self {
            providers,
            workflows,
            project_id,
            run_folder,
            run_id,
            selected_pin: None,
            selected_excluded_authors: Vec::new(),
        }
    }

    fn stage_options(stage: &Value) -> Vec<String> {
        stage
            .get("options")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    }

    fn stage_partly_options(stage: &Value) -> Vec<String> {
        stage
            .get("partly")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    }

    fn stage_tools(stage: &Value) -> Vec<String> {
        stage
            .get("allowed_tools")
            .or_else(|| stage.get("tools"))
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    }

    fn is_review_stage(stage: &Value) -> bool {
        let kind = stage.get("kind").and_then(Value::as_str).unwrap_or("task");
        kind == "check"
            || stage.get("check").is_some()
            || stage.get("work").and_then(Value::as_str) == Some("review")
    }

    /// Probes the actual CLI binary `--version` output (cached per `(binary_path, mtime, len)` so
    /// binary upgrades invalidate the cache immediately) so `ProgramVerification.version` reflects
    /// the real AI program binary version instead of a settings generation number (W9).
    fn probe_binary_version(binary_path: &str) -> String {
        let key = binary_path.trim();
        if key.is_empty() {
            return "unknown".to_owned();
        }
        let (mtime_secs, file_len) = std::fs::metadata(key)
            .ok()
            .map(|m| {
                let mt = m
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                (mt, m.len())
            })
            .unwrap_or((0, 0));
        let cache_key = (key.to_owned(), mtime_secs, file_len);
        let cache = BINARY_VERSION_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
        if mtime_secs > 0 || file_len > 0 {
            if let Some(cached) = cache
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .get(&cache_key)
            {
                return cached.clone();
            }
        }
        let detected = tamma_core::process::Cmd::new(key)
            .arg("--version")
            .output()
            .ok()
            .filter(|o| o.status.success())
            .and_then(|o| {
                let text = String::from_utf8_lossy(&o.stdout);
                text.lines()
                    .map(str::trim)
                    .find(|l| !l.is_empty())
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| "unknown".to_owned());
        if mtime_secs > 0 || file_len > 0 {
            cache
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .insert(cache_key, detected.clone());
        }
        detected
    }

    fn collect_run_files(root: &Path) -> Vec<String> {
        let mut out = Vec::new();
        let mut stack = vec![root.to_path_buf()];
        while let Some(dir) = stack.pop() {
            if out.len() >= MAX_TRACKED_FILES {
                break;
            }
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            let mut children: Vec<_> = entries.filter_map(|e| e.ok()).collect();
            children.sort_by_key(|e| e.file_name());
            for entry in children {
                if out.len() >= MAX_TRACKED_FILES {
                    break;
                }
                let name = entry.file_name();
                let name_str = name.to_string_lossy();
                if matches!(
                    name_str.as_ref(),
                    ".git" | "target" | "node_modules" | ".tamma" | "dist"
                ) {
                    continue;
                }
                let path = entry.path();
                if let Ok(ft) = entry.file_type() {
                    if ft.is_dir() {
                        stack.push(path);
                    } else if ft.is_file() {
                        out.push(path.to_string_lossy().into_owned());
                    }
                }
            }
        }
        out.sort();
        out
    }

    /// Resolves author account IDs that must be excluded when checking/reviewing `stage` (W2).
    /// Uses a separate read-only SQLite connection so it is safe to call inside `pre_start_input`
    /// while `BlockDriver` holds the workflow write mutex.
    fn resolve_review_authors_readonly(
        &self,
        run_id: &str,
        stage: &Value,
        canonical_reads: &[String],
    ) -> Result<Vec<String>, String> {
        if !Self::is_review_stage(stage) {
            return Ok(Vec::new());
        }
        let db_path = self.workflows.blocks_v1_db_path();
        let mut queries: Vec<String> = canonical_reads.to_vec();
        if queries.is_empty() {
            if let Some(arr) = stage.get("reads").and_then(Value::as_array) {
                for v in arr {
                    if let Some(s) = v.as_str() {
                        queries.push(s.to_owned());
                    }
                }
            }
        }
        let mut authors = Vec::new();
        for q in &queries {
            let found =
                service_ipc::list_step_authors_readonly(&db_path, run_id, q).map_err(|e| {
                    format!(
                        "cannot verify reviewer independence for `{q}`: {}",
                        e.message
                    )
                })?;
            for a in found {
                if !authors.contains(&a) {
                    authors.push(a);
                }
            }
        }
        Ok(authors)
    }

    /// Selects an enabled account from `ProviderHub::list(false)`, excluding any author accounts
    /// for review/check steps (W2), skipping HTTP API drivers when tools are needed (W1d), and
    /// verifying real CLI binary version + recorded contract trials (W9).
    fn select_account_and_program(
        &self,
        needs_tools: bool,
        excluded_authors: &[String],
        unsupported_tools: &[String],
    ) -> SelectedAccount {
        let Some(hub) = self.providers.as_ref() else {
            return SelectedAccount::default();
        };
        let listing = hub.list(false);
        let Some(accounts) = listing.get("accounts").and_then(Value::as_array) else {
            return SelectedAccount::default();
        };
        let db_path = self.workflows.blocks_v1_db_path();
        for acc in accounts {
            let enabled = acc.get("enabled").and_then(Value::as_bool).unwrap_or(false);
            let state = acc.get("state").and_then(Value::as_str).unwrap_or("active");
            if !enabled || matches!(state, "removed" | "disabled") {
                continue;
            }
            let Some(id) = acc
                .get("instance_id")
                .or_else(|| acc.get("id"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            // W2: an author may never check its own work.
            if excluded_authors.iter().any(|a| a == id) {
                continue;
            }
            let driver = acc
                .get("driver")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
                .to_owned();
            // Canonical `DriverKind::wire()` HTTP API drivers (no local shell/FS tools of their own).
            let is_http_api = matches!(
                driver.as_str(),
                "anthropicApi" | "openaiApi" | "openrouter" | "ollama" | "lmstudio"
            );
            // W1d: direct HTTP API accounts cannot run local tools; skip them for tool steps.
            if needs_tools && is_http_api {
                continue;
            }
            // Real `ProviderHub::account_status` values:
            // "cannot_run" | "exhausted" | "cooldown" | "active" | "standby".
            // W2: cooldown / exhausted are waiting states, NOT permission revoked.
            let status = acc
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("standby");
            let permission_revoked = status == "cannot_run";
            let over_spending_limit = matches!(status, "exhausted" | "cooldown");
            let version = if is_http_api {
                acc.get("default_model")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("http-api")
                    .to_owned()
            } else {
                let binary = acc
                    .pointer("/config/binary")
                    .or_else(|| acc.pointer("/config/command"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| default_driver_binary(&driver));
                Self::probe_binary_version(binary)
            };
            let trial_passed = if is_http_api {
                !needs_tools
            } else {
                service_ipc::has_passed_program_trial_readonly(&db_path, &driver, &version)
                    .unwrap_or(false)
            };
            let is_verified_cli = matches!(driver.as_str(), "claudeAgent" | "codex");
            let enforces_tools = unsupported_tools.is_empty()
                && (is_http_api
                    || is_verified_cli
                    || matches!(driver.as_str(), "cursor" | "gemini" | "opencode" | "pi")
                    || driver.starts_with("acpRegistry:"));
            let disables_builtin_web_tools = is_http_api || is_verified_cli;
            let has_unseen_egress = !(is_http_api || is_verified_cli);
            let has_unseen_local_reads = !is_http_api;
            let default_model = acc
                .get("default_model")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let prog = ProgramVerification {
                program: driver,
                version,
                version_tried: trial_passed,
                enforces_tools,
                disables_builtin_web_tools,
                has_unseen_egress,
                has_unseen_local_reads,
            };
            return SelectedAccount {
                account_id: Some(id.to_owned()),
                default_model: Some(default_model),
                program: Some(prog),
                permission_revoked,
                over_spending_limit,
            };
        }
        SelectedAccount::default()
    }

    /// Parses an AI turn output into `(AiStepReply, Option<String>)`, admitting ONLY option words
    /// declared in `valid_options` and classifying `partly_options` as `AiStepReply::OnlyAPart`
    /// (W1c, W3).
    pub fn parse_ai_reply(
        output: &str,
        valid_options: &[String],
        partly_options: &[String],
    ) -> (AiStepReply, Option<String>) {
        let trimmed = output.trim();
        if trimmed.is_empty() {
            return (
                AiStepReply::Unusable {
                    maybe_text: None,
                    reason: "AI returned an empty reply".to_owned(),
                },
                None,
            );
        }

        // 1. Check structured JSON reply (`{"option"|"result": "...", "text": "...", "partial": bool}`).
        if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
            if let Some(obj) = val.as_object() {
                let opt = obj
                    .get("option")
                    .or_else(|| obj.get("result"))
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let text = obj
                    .get("text")
                    .or_else(|| obj.get("summary"))
                    .and_then(Value::as_str)
                    .unwrap_or(trimmed)
                    .to_owned();
                let is_partial_flag = obj.get("partial").and_then(Value::as_bool).unwrap_or(false);
                if opt.as_deref() == Some("blocked") {
                    return (AiStepReply::Blocked { explanation: text }, opt);
                }
                if let Some(word) = opt {
                    if !valid_options.is_empty() && !valid_options.iter().any(|o| o == &word) {
                        return (
                            AiStepReply::Unusable {
                                maybe_text: Some(text),
                                reason: format!("AI returned undeclared option `{word}`"),
                            },
                            None,
                        );
                    }
                    if is_partial_flag || partly_options.iter().any(|p| p == &word) {
                        return (AiStepReply::OnlyAPart { text }, Some(word));
                    }
                    return (
                        AiStepReply::Done {
                            text,
                            has_document: true,
                        },
                        Some(word),
                    );
                }
            }
        }

        // 2. Check explicit `OPTION: <word>` / `RESULT: <word>` trailer line.
        let mut parsed_opt: Option<String> = None;
        for line in trimmed.lines().rev() {
            let l = line.trim();
            if let Some(rest) = l
                .strip_prefix("OPTION:")
                .or_else(|| l.strip_prefix("RESULT:"))
                .or_else(|| l.strip_prefix("option:"))
                .or_else(|| l.strip_prefix("result:"))
            {
                let word = rest.trim();
                if !word.is_empty() {
                    parsed_opt = Some(word.to_owned());
                    break;
                }
            }
        }

        // 3. Only when the stage declares a single option may a plain reply default to it.
        if parsed_opt.is_none() && valid_options.len() == 1 {
            parsed_opt = Some(valid_options[0].clone());
        }

        if parsed_opt.as_deref() == Some("blocked") {
            return (
                AiStepReply::Blocked {
                    explanation: trimmed.to_owned(),
                },
                parsed_opt,
            );
        }

        let Some(word) = parsed_opt else {
            return (
                AiStepReply::Unusable {
                    maybe_text: Some(trimmed.to_owned()),
                    reason: "AI reply omitted a declared result word".to_owned(),
                },
                None,
            );
        };

        if !valid_options.is_empty() && !valid_options.iter().any(|o| o == &word) {
            return (
                AiStepReply::Unusable {
                    maybe_text: Some(trimmed.to_owned()),
                    reason: format!("AI returned undeclared option `{word}`"),
                },
                None,
            );
        }

        if partly_options.iter().any(|p| p == &word) {
            return (
                AiStepReply::OnlyAPart {
                    text: trimmed.to_owned(),
                },
                Some(word),
            );
        }

        (
            AiStepReply::Done {
                text: trimmed.to_owned(),
                has_document: true,
            },
            Some(word),
        )
    }
}

impl StepExecutor for DaemonStepExecutor {
    fn pre_start_input(&mut self, run_id: &str, stage: &Value) -> Option<PreStartInput> {
        let raw_tools = Self::stage_tools(stage);
        let is_check = Self::is_review_stage(stage);
        let (resolved_opt, unsupported_tools) =
            match ResolvedBlocksV1Tools::from_stage_tools(&raw_tools, is_check) {
                Ok(r) => (Some(r), Vec::new()),
                Err(u) => (None, u),
            };
        let needs_tools = resolved_opt
            .as_ref()
            .is_some_and(ResolvedBlocksV1Tools::needs_any_tool)
            || !unsupported_tools.is_empty();
        let step_allows_web = resolved_opt.as_ref().is_some_and(|r| r.allow_web);
        let step_id = stage
            .get("stage_id")
            .and_then(Value::as_str)
            .unwrap_or("step")
            .to_owned();
        let work_kind = stage
            .get("work")
            .or_else(|| stage.get("role"))
            .or_else(|| stage.get("kind"))
            .and_then(Value::as_str)
            .unwrap_or("task")
            .to_owned();

        let excluded_authors = match self.resolve_review_authors_readonly(run_id, stage, &[]) {
            Ok(a) => a,
            Err(_) => return None,
        };
        self.selected_excluded_authors = excluded_authors.clone();

        let selected =
            self.select_account_and_program(needs_tools, &excluded_authors, &unsupported_tools);
        self.selected_pin = selected.account_id.as_ref().map(|id| ModelPin {
            instance_id: id.clone(),
            model: selected.default_model.unwrap_or_default(),
        });
        Some(PreStartInput {
            run_id: run_id.to_owned(),
            // W9: never substitute a `"default"` fallback project ID.
            project_id: self.project_id.clone().unwrap_or_default(),
            step_id,
            work_kind,
            is_orchestrator: false,
            step_allows_web,
            account_id: selected.account_id,
            permission_revoked: selected.permission_revoked,
            over_spending_limit: selected.over_spending_limit,
            message_waiting: false,
            brief_too_long_for_ai: false,
            has_other_ai_with_larger_window: false,
            program: selected.program,
        })
    }

    fn run_folder(&mut self, _run_id: &str) -> Option<PathBuf> {
        self.run_folder.clone()
    }

    fn tracked_files(&mut self, run_id: &str, _stage: &Value) -> Vec<String> {
        let mut files = match self.run_folder.as_deref() {
            Some(root) if root.is_dir() => Self::collect_run_files(root),
            _ => Vec::new(),
        };
        if let Ok(deleted) =
            service_ipc::list_deleted_files_readonly(&self.workflows.blocks_v1_db_path(), run_id)
        {
            for p in deleted {
                if !files.contains(&p) {
                    files.push(p);
                }
            }
        }
        files.sort();
        files
    }

    fn run_task(&mut self, stage: &Value, brief: &str) -> (AiStepReply, Option<String>) {
        self.run_task_cancellable(
            stage,
            brief,
            &[],
            CancellationToken::new(),
            Arc::new(|_, _| {}),
        )
    }

    fn run_task_cancellable(
        &mut self,
        stage: &Value,
        brief: &str,
        canonical_reads: &[String],
        cancel: CancellationToken,
        on_pid: Arc<dyn Fn(u32, u64) + Send + Sync>,
    ) -> (AiStepReply, Option<String>) {
        if cancel.is_cancelled() {
            return (
                AiStepReply::Failed {
                    maybe_text: Some("step was cancelled before starting".to_owned()),
                },
                None,
            );
        }
        let Some(hub) = self.providers.as_ref() else {
            return (
                AiStepReply::Failed {
                    maybe_text: Some("no AI provider hub is available".to_owned()),
                },
                None,
            );
        };

        let stage_id = stage
            .get("stage_id")
            .and_then(Value::as_str)
            .unwrap_or("step")
            .to_owned();
        let kind = stage.get("kind").and_then(Value::as_str).unwrap_or("task");
        let is_check = Self::is_review_stage(stage);
        let role = stage
            .get("role")
            .and_then(Value::as_str)
            .unwrap_or(if is_check { "reviewer" } else { "implementer" })
            .to_owned();
        let raw_tools = Self::stage_tools(stage);
        let resolved_tools = match ResolvedBlocksV1Tools::from_stage_tools(&raw_tools, is_check) {
            Ok(r) => r,
            Err(unsupported) => {
                return (
                    AiStepReply::Failed {
                        maybe_text: Some(format!(
                            "unsupported tool(s) for this step: {}",
                            unsupported.join(", ")
                        )),
                    },
                    None,
                );
            }
        };
        let valid_options = Self::stage_options(stage);
        let partly_options = Self::stage_partly_options(stage);

        // W2: reviewer independence across both `check` and `work: "review"` stages.
        let mut review_authors =
            match self.resolve_review_authors_readonly(&self.run_id, stage, canonical_reads) {
                Ok(a) => a,
                Err(msg) => {
                    return (
                        AiStepReply::Failed {
                            maybe_text: Some(msg),
                        },
                        None,
                    );
                }
            };
        for a in &self.selected_excluded_authors {
            if !review_authors.contains(a) {
                review_authors.push(a.clone());
            }
        }

        // W2: fail closed if the pre-start approved account is in `review_authors`; never swap
        // silently to an unverified replacement account after pre-start.
        let pinned_model = self.selected_pin.clone();
        if let Some(ref pin) = pinned_model {
            if review_authors.iter().any(|a| a == &pin.instance_id) {
                return (
                    AiStepReply::Failed {
                        maybe_text: Some(
                            "pre-start approved account authored the work under review; \
                             cannot run check without an independent verified reviewer"
                                .to_owned(),
                        ),
                    },
                    None,
                );
            }
        }

        let strict_pin = pinned_model.is_some();
        let approval_policy = ReadPolicy {
            workflow_step: true,
            sandbox_read_only: !resolved_tools.allow_edits,
            worktree_edits: resolved_tools.allow_edits,
            ..Default::default()
        };
        let approval_handler = BlocksV1StepApprovalHandler::new(
            resolved_tools.clone(),
            self.run_folder.clone(),
            approval_policy.clone(),
        );

        let spec = TurnSpec {
            stage_id: Some(stage_id.clone()),
            place: TurnPlace {
                step_id: Some(stage_id.clone()),
                stage: Some(stage_id.clone()),
                brain_role: Some(role.clone()),
                ..Default::default()
            },
            required_session: None,
            resume_session_if_same: None,
            approval_policy,
            cwd: self.run_folder.clone(),
            workflow_id: self.run_id.clone(),
            input: brief.to_owned(),
            project_id: self.project_id.clone(),
            role: Some(role.clone()),
            run_id: Some(self.run_id.clone()),
            agent_id: Some(format!("blocks_v1:{role}")),
            task_type: None,
            phase: Some(stage_id.clone()),
            task: Some(format!("blocks.v1 {kind} {stage_id}")),
            estimated_input_tokens: None,
            max_output_tokens: None,
            checkpoint_id: None,
            review_authors: review_authors.clone(),
            review_author_models: Vec::new(),
            review_author_reported_models: Vec::new(),
            start_at: None,
            ephemeral: true,
            fresh_session: true,
            mcp_servers: Vec::new(),
            allowed_tools: Some(resolved_tools.harness_tools),
            max_turns: None,
            model: pinned_model,
            options: None,
            long_task: false,
            strict_pin,
            quota_switch: Default::default(),
            exclude_accounts: review_authors,
            private_folder: false,
            require_approval_gate: false,
            require_builtin_web_disabled: !resolved_tools.allow_web,
        };

        let anchor = TurnAnchorSlot::new();
        let exec = TurnExecutionContext::default()
            .with_approvals(Arc::new(approval_handler))
            .with_agent_anchor(anchor.clone())
            .with_control(TurnControl::from_token(cancel.clone()));

        let done = Arc::new(AtomicBool::new(false));
        let done_watch = done.clone();
        let anchor_watch = anchor.clone();
        let on_pid_watch = on_pid.clone();
        let last_pid = Arc::new(std::sync::Mutex::new(None::<u32>));
        let last_pid_watch = last_pid.clone();
        let watcher = std::thread::spawn(move || {
            while !done_watch.load(Ordering::SeqCst) {
                if let Some(pa) = anchor_watch.get() {
                    let prev = *last_pid_watch.lock().unwrap_or_else(|p| p.into_inner());
                    if prev != Some(pa.pid) {
                        if let Seen::Alive(start_time) = OsProcesses.seen(pa.pid) {
                            on_pid_watch(pa.pid, start_time);
                            *last_pid_watch.lock().unwrap_or_else(|p| p.into_inner()) =
                                Some(pa.pid);
                        }
                    }
                }
                std::thread::sleep(Duration::from_millis(15));
            }
        });

        let result = hub.run_turn_streaming(spec, &exec);
        done.store(true, Ordering::SeqCst);
        let _ = watcher.join();

        if let Some(pa) = anchor.get() {
            let prev = *last_pid.lock().unwrap_or_else(|p| p.into_inner());
            if prev != Some(pa.pid) {
                if let Seen::Alive(start_time) = OsProcesses.seen(pa.pid) {
                    on_pid(pa.pid, start_time);
                }
            }
        }

        if cancel.is_cancelled() {
            return (
                AiStepReply::Failed {
                    maybe_text: Some("step was stopped".to_owned()),
                },
                None,
            );
        }

        match result {
            Ok(val) => {
                let output = val
                    .get("output")
                    .and_then(Value::as_str)
                    .or_else(|| {
                        val.get("result")
                            .and_then(|r| r.get("output"))
                            .and_then(Value::as_str)
                    })
                    .or_else(|| val.as_str())
                    .unwrap_or("");
                Self::parse_ai_reply(output, &valid_options, &partly_options)
            }
            Err(err) => {
                let msg = err.to_string();
                let lower = msg.to_ascii_lowercase();
                // W11: no network, account exhausted/cooldown, or signed out waits without
                // burning a failed try.
                let is_transient_wait = lower.contains("network")
                    || lower.contains("offline")
                    || lower.contains("timed out")
                    || lower.contains("timeout")
                    || lower.contains("connection refused")
                    || lower.contains("dns")
                    || lower.contains("exhausted")
                    || lower.contains("cooldown")
                    || lower.contains("rate limit")
                    || lower.contains("429")
                    || lower.contains("503")
                    || lower.contains("401")
                    || lower.contains("unauthorized")
                    || lower.contains("signed out")
                    || lower.contains("temporarily unavailable");
                if is_transient_wait {
                    (AiStepReply::Waiting { reason: msg }, None)
                } else {
                    (
                        AiStepReply::Failed {
                            maybe_text: Some(msg),
                        },
                        None,
                    )
                }
            }
        }
    }

    fn answer_question(&mut self, _stage: &Value, card: &ShownCard) -> CardAnswer {
        tamma_workflows::blocks_v1::driver::person_choice_answer(&card.question_id, "", false)
    }

    fn check_look_supported(&mut self, stage: &Value) -> Result<(), String> {
        let options = Self::stage_options(stage);
        let has_cannot_tell = options.iter().any(|o| o == "cannot_tell");
        let look_kind = stage
            .get("look")
            .or_else(|| stage.get("look_kind"))
            .and_then(Value::as_str);
        if matches!(look_kind, Some("git_status" | "working_tree_clean")) || has_cannot_tell {
            return Ok(());
        }
        let stage_id = stage
            .get("stage_id")
            .and_then(Value::as_str)
            .unwrap_or("look");
        Err(format!(
            "look stage `{stage_id}` is not built yet and cannot be run"
        ))
    }

    fn run_look_with_text(&mut self, stage: &Value) -> (Option<String>, String) {
        let options = Self::stage_options(stage);
        let stage_id = stage
            .get("stage_id")
            .and_then(Value::as_str)
            .unwrap_or("look");
        let look_kind = stage
            .get("look")
            .or_else(|| stage.get("look_kind"))
            .and_then(Value::as_str);

        if matches!(look_kind, Some("git_status" | "working_tree_clean")) {
            if let Some(root) = self.run_folder.as_deref() {
                if let Ok(git) = tamma_git::Git::system() {
                    if let Ok(git) = tamma_git::repo_guard::for_checks(&git, root, false) {
                        if let Ok(out) = git.cmd(root).args(["status", "--porcelain"]).run() {
                            let dirty = !String::from_utf8_lossy(&out.stdout).trim().is_empty();
                            let candidates: &[&str] = if dirty {
                                &["changed", "dirty", "yes"]
                            } else {
                                &["clean", "unchanged", "no"]
                            };
                            if let Some(word) =
                                candidates.iter().find(|c| options.iter().any(|o| o == **c))
                            {
                                return (
                                    Some(format!(
                                        "look `{stage_id}`: git_status dirty={dirty}, result={word}"
                                    )),
                                    (*word).to_owned(),
                                );
                            }
                        }
                    }
                }
            }
        }

        // W3: never pick a result by its position in `options`. Only return `cannot_tell` when
        // explicitly declared by the stage.
        if options.iter().any(|o| o == "cannot_tell") {
            return (
                Some(format!("look `{stage_id}`: cannot_tell")),
                "cannot_tell".to_owned(),
            );
        }
        (None, String::new())
    }

    fn run_record(&mut self, stage: &Value) -> (String, String) {
        let options = Self::stage_options(stage);
        let stage_id = stage
            .get("stage_id")
            .and_then(Value::as_str)
            .unwrap_or("record");
        let title = stage
            .get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let body = stage
            .get("note")
            .or_else(|| stage.get("text"))
            .or_else(|| stage.get("brief"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        // W3: persist the actual record content, not just the title.
        let note = match (title, body) {
            (Some(t), Some(b)) => format!("{t}: {b}"),
            (None, Some(b)) => b.to_owned(),
            (Some(t), None) => t.to_owned(),
            (None, None) => format!("record `{stage_id}`"),
        };
        let chosen = ["done", "recorded", "ok", "saved"]
            .iter()
            .find(|c| options.iter().any(|o| o == **c))
            .map(|s| (*s).to_owned())
            .or_else(|| (options.len() == 1).then(|| options[0].clone()))
            .unwrap_or_default();
        (note, chosen)
    }
}
