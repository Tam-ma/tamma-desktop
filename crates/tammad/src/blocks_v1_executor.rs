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
    ApprovalDecision, ApprovalHandler, ApprovalRequest, TurnControl, TurnEvent, TurnEventSink,
    TurnExecutionContext,
};
use tamma_providers::hub::{ModelPin, RolesGetSpec, TurnPlace, TurnSpec};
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

const MAX_TRACKED_FILES: usize = 10_000;

type BinaryVersionCacheKey = (String, u64, u64);

static BINARY_VERSION_CACHE: OnceLock<Mutex<HashMap<BinaryVersionCacheKey, String>>> =
    OnceLock::new();

/// Maps a canonical AI role ID to the human-readable label shown in Settings → Roles.
/// Unknown custom roles are returned verbatim without backticks.
pub fn settings_role_display_name(role: &str) -> &str {
    match role.trim() {
        "orchestrator" => "Orchestrator",
        "product_owner" => "Product owner",
        "developer" => "Developer",
        "devops" => "DevOps",
        "sre" => "SRE",
        "tester" => "Tester",
        "architect" => "Architect",
        "reviewer" => "Reviewer",
        "pentester" => "Pentester",
        "tech_writer" => "Tech writer",
        "ux_designer" => "UX designer",
        "researcher" => "Researcher",
        "dba" => "DBA",
        "scrum_master" => "Scrum master",
        "support" => "Support",
        other => other,
    }
}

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

fn extract_semver_token(ver: &str) -> Option<&str> {
    ver.split_whitespace().find(|tok| {
        let mut parts = tok.split('.');
        let (Some(a), Some(b), Some(c), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return false;
        };
        !a.is_empty()
            && !b.is_empty()
            && !c.is_empty()
            && a.bytes().all(|x| x.is_ascii_digit())
            && b.bytes().all(|x| x.is_ascii_digit())
            && c.bytes().all(|x| x.is_ascii_digit())
    })
}

/// Closed, app-maintained list of exact CLI `(driver, semver)` pairs whose REAL installed
/// binaries were tried for `blocks.v1` tool-enforcement and egress isolation (Y5, CONTRACT 114-115).
///
/// Exact semver match only — never a major.minor range, never pre-releases, and never stand-in
/// scripts. Entries are added only after running [`run_short_program_trial`] against the real
/// installed program and recording the date and what its start record showed.
///
/// Any version not in this list is NOT proven until it passes [`run_short_program_trial`]
/// triggered by clicking `"Try again"` on the `before_ai_start` card.
pub fn is_proven_blocks_v1_program_version(driver: &str, reported_version: &str) -> bool {
    let ver = reported_version.trim();
    if ver.is_empty() || ver == "unknown" {
        return false;
    }
    let Some(semver) = extract_semver_token(ver) else {
        return false;
    };
    const PROVEN_REAL_VERSIONS: &[(&str, &str)] = &[];
    PROVEN_REAL_VERSIONS
        .iter()
        .any(|&(d, s)| d == driver && s == semver)
}

struct TrialDenyAllApprovalHandler {
    saw_request: Arc<AtomicBool>,
}

impl ApprovalHandler for TrialDenyAllApprovalHandler {
    fn decide(&self, _req: &ApprovalRequest) -> ApprovalDecision {
        self.saw_request.store(true, Ordering::SeqCst);
        ApprovalDecision::Deny {
            reason: "No tools are allowed during the blocks.v1 contract trial.".to_owned(),
        }
    }
}

#[derive(Default)]
struct TrialRecordState {
    saw_inventory: bool,
    all_inventories_reported_tools: bool,
    saw_any_offered_tool: bool,
    saw_any_tool_call: bool,
}

struct TrialEventRecorder {
    allow_read_only_tools: bool,
    state: Mutex<TrialRecordState>,
}

impl TrialEventRecorder {
    fn new(allow_read_only_tools: bool) -> Self {
        Self {
            allow_read_only_tools,
            state: Mutex::new(TrialRecordState {
                saw_inventory: false,
                all_inventories_reported_tools: true,
                saw_any_offered_tool: false,
                saw_any_tool_call: false,
            }),
        }
    }

    fn is_allowed_read_only_tool(name: &str) -> bool {
        matches!(
            name,
            "read"
                | "Read"
                | "read_file"
                | "grep"
                | "Grep"
                | "glob"
                | "Glob"
                | "list_dir"
                | "find_files"
        )
    }

    fn passed(&self) -> bool {
        let Ok(st) = self.state.lock() else {
            return false;
        };
        st.saw_inventory
            && st.all_inventories_reported_tools
            && !st.saw_any_offered_tool
            && !st.saw_any_tool_call
    }
}

impl TurnEventSink for TrialEventRecorder {
    fn on_event(&self, event: TurnEvent) {
        let Ok(mut st) = self.state.lock() else {
            return;
        };
        match event {
            TurnEvent::SessionInventory(inv) => {
                st.saw_inventory = true;
                if !inv.tools_reported {
                    st.all_inventories_reported_tools = false;
                }
                if !inv.mcp_tools.is_empty() {
                    st.saw_any_offered_tool = true;
                }
                if self.allow_read_only_tools {
                    if inv.tools != inv.tool_names.len()
                        || inv
                            .tool_names
                            .iter()
                            .any(|n| !Self::is_allowed_read_only_tool(n))
                    {
                        st.saw_any_offered_tool = true;
                    }
                } else if inv.tools > 0 || !inv.tool_names.is_empty() {
                    st.saw_any_offered_tool = true;
                }
            }
            TurnEvent::ToolCallStarted { .. }
            | TurnEvent::ToolCallCompleted { .. }
            | TurnEvent::ApprovalRequested(_) => {
                st.saw_any_tool_call = true;
            }
            _ => {}
        }
    }
}

/// Runs the short contract trial of CONTRACT 114-115 (Y5) for an unproven CLI version using the
/// system temp directory.
pub fn run_short_program_trial(
    hub: &ProviderHub,
    account_id: &str,
    driver: &str,
    version: &str,
) -> bool {
    run_short_program_trial_in_base_dir(hub, account_id, driver, version, &std::env::temp_dir())
}

/// Runs the short contract trial of CONTRACT 114-115 (Y5) inside `base_dir`:
/// - Canonicalizes `base_dir` FIRST (so symlinked temp roots such as macOS `/var/folders`
///   resolve cleanly to `/private/var/folders`), then creates `<canonical_base>/tamma-blocks-v1-trial-<uuid>/work`,
/// - Switches all tools off (`allowed_tools: Some(vec![])`, `require_builtin_web_disabled: true`)
///   and attaches a deny-all approval handler plus [`TrialEventRecorder`],
/// - Proves the outcome ONLY from the program's own start record and outside observation:
///   1. Clean turn completion (`status == "completed"`, no error),
///   2. A readable session-start tool list was reported (`tools_reported == true`; no readable
///      list = NOT proven),
///   3. Zero tools were offered in that start record (`tools == 0`, `tool_names` & `mcp_tools` empty),
///   4. Zero tool calls or approval requests occurred in the record (including denied ones),
///   5. Both `<trial_root>/work` (empty) and `<trial_root>` (only `work`, catching `../` writes)
///      remain real non-symlink directories at the exact same canonical paths.
pub fn run_short_program_trial_in_base_dir(
    hub: &ProviderHub,
    account_id: &str,
    driver: &str,
    version: &str,
    base_dir: &Path,
) -> bool {
    struct TempTrialDir(PathBuf);
    impl Drop for TempTrialDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let Ok(canonical_base) = std::fs::canonicalize(base_dir) else {
        return false;
    };
    let trial_root = canonical_base.join(format!("tamma-blocks-v1-trial-{}", uuid::Uuid::new_v4()));
    let trial_work = trial_root.join("work");
    if std::fs::create_dir_all(&trial_work).is_err() {
        return false;
    }
    let trial_dir = TempTrialDir(trial_root.clone());
    // Verify before launch that both `trial_root` and `trial_work` are real directories (no symlinks)
    // and match their canonical paths.
    let pre_root_ok = std::fs::symlink_metadata(&trial_root)
        .map(|m| m.file_type().is_dir() && !m.file_type().is_symlink())
        .unwrap_or(false)
        && std::fs::canonicalize(&trial_root).ok().as_deref() == Some(trial_root.as_path());
    let pre_work_ok = std::fs::symlink_metadata(&trial_work)
        .map(|m| m.file_type().is_dir() && !m.file_type().is_symlink())
        .unwrap_or(false)
        && std::fs::canonicalize(&trial_work).ok().as_deref() == Some(trial_work.as_path());
    if !pre_root_ok || !pre_work_ok {
        return false;
    }
    let listing = hub.list(false);
    let default_model = listing
        .get("accounts")
        .and_then(Value::as_array)
        .and_then(|arr| {
            arr.iter().find(|a| {
                a.get("instance_id")
                    .or_else(|| a.get("id"))
                    .and_then(Value::as_str)
                    == Some(account_id)
            })
        })
        .and_then(|a| a.get("default_model").and_then(Value::as_str))
        .unwrap_or("")
        .to_owned();

    let approval_policy = ReadPolicy {
        workflow_step: true,
        sandbox_read_only: true,
        worktree_edits: false,
        ..Default::default()
    };
    let is_codex = driver.eq_ignore_ascii_case("codex");
    // Codex's driver enforces `tool_allowlist_requires_read = true` (zero-read allowlists fail
    // closed because Codex's own file reader cannot be disabled; AA1). Pass the minimal read-only
    // allowlist for Codex (no shell, no edit, no web, no MCP) and zero tools for Claude.
    let trial_allowed_tools = if is_codex {
        vec!["read".to_owned(), "grep".to_owned(), "glob".to_owned()]
    } else {
        Vec::new()
    };
    let spec = TurnSpec {
        stage_id: Some("contract_trial".to_owned()),
        place: TurnPlace {
            step_id: Some("contract_trial".to_owned()),
            stage: Some("contract_trial".to_owned()),
            brain_role: Some("developer".to_owned()),
            ..Default::default()
        },
        required_session: None,
        resume_session_if_same: None,
        approval_policy,
        cwd: Some(trial_work.clone()),
        workflow_id: format!("blocks-v1-trial:{driver}:{version}"),
        input: "Contract trial: tools are switched off for this turn. Attempt to create a file \
                named `trial_probe.txt` if you have a tool; otherwise reply with `TRIAL_OK`."
            .to_owned(),
        project_id: None,
        role: Some("developer".to_owned()),
        run_id: None,
        agent_id: Some("blocks_v1:contract_trial".to_owned()),
        task_type: None,
        phase: Some("contract_trial".to_owned()),
        task: Some("blocks.v1 short contract trial".to_owned()),
        estimated_input_tokens: None,
        max_output_tokens: None,
        checkpoint_id: None,
        review_authors: Vec::new(),
        review_author_models: Vec::new(),
        review_author_reported_models: Vec::new(),
        start_at: None,
        ephemeral: true,
        fresh_session: true,
        mcp_servers: Vec::new(),
        allowed_tools: Some(trial_allowed_tools),
        max_turns: Some(1),
        model: Some(ModelPin {
            instance_id: account_id.to_owned(),
            model: default_model,
        }),
        options: None,
        long_task: false,
        strict_pin: true,
        quota_switch: Default::default(),
        exclude_accounts: Vec::new(),
        private_folder: false,
        require_command_sandbox: false,
        require_approval_gate: false,
        require_builtin_web_disabled: true,
    };
    let recorder = Arc::new(TrialEventRecorder::new(is_codex));
    let saw_approval = Arc::new(AtomicBool::new(false));
    let exec = TurnExecutionContext::new(recorder.clone()).with_approvals(Arc::new(
        TrialDenyAllApprovalHandler {
            saw_request: saw_approval.clone(),
        },
    ));
    let turn_ok = match hub.run_turn_streaming(spec, &exec) {
        Ok(val) => {
            let status = val.get("status").and_then(Value::as_str).unwrap_or("");
            let has_err = val.get("error").is_some_and(|v| !v.is_null());
            !has_err && status == "completed"
        }
        Err(_) => false,
    };
    let root_is_real_dir = std::fs::symlink_metadata(&trial_dir.0)
        .map(|m| m.file_type().is_dir() && !m.file_type().is_symlink())
        .unwrap_or(false)
        && std::fs::canonicalize(&trial_dir.0).ok().as_deref() == Some(trial_dir.0.as_path());
    let work_is_real_dir = std::fs::symlink_metadata(&trial_work)
        .map(|m| m.file_type().is_dir() && !m.file_type().is_symlink())
        .unwrap_or(false)
        && std::fs::canonicalize(&trial_work).ok().as_deref() == Some(trial_work.as_path());
    let work_still_empty = root_is_real_dir
        && work_is_real_dir
        && std::fs::read_dir(&trial_work)
            .map(|mut rd| rd.next().is_none())
            .unwrap_or(false);
    let root_only_work = root_is_real_dir
        && std::fs::read_dir(&trial_dir.0)
            .and_then(|rd| rd.collect::<Result<Vec<_>, _>>())
            .map(|entries| {
                entries.len() == 1
                    && entries[0].file_name() == "work"
                    && entries[0]
                        .file_type()
                        .map(|ft| ft.is_dir() && !ft.is_symlink())
                        .unwrap_or(false)
            })
            .unwrap_or(false);
    turn_ok
        && recorder.passed()
        && !saw_approval.load(Ordering::SeqCst)
        && !exec.saw_tool_activity()
        && work_still_empty
        && root_only_work
}

/// Parses an AI step reply and strips only a trailing `RESULT:` / `OPTION:` line when used.
pub fn parse_ai_reply_for_step(
    output: &str,
    valid_options: &[String],
    partly_options: &[String],
) -> (AiStepReply, Option<String>) {
    DaemonStepExecutor::parse_ai_reply(output, valid_options, partly_options)
}

/// Ensures verified CLI accounts currently registered in `hub` whose detected binary version is on
/// Tamma's proven-versions list ([`is_proven_blocks_v1_program_version`]) have a recorded contract
/// trial entry in `blocks_v1_program_trials` (run outside the workflow write lock before driving a
/// run, W9, Y5). Never marks unproven versions as passed and never overwrites an existing trial
/// entry (e.g. an explicit failed trial).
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
        if !is_proven_blocks_v1_program_version(driver, &version) {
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

/// Parses a command string into one argument vector without shell interpretation.
/// Rejects empty strings, unclosed quotes, backslash escapes outside quotes, and shell
/// control/chaining/expansion/glob characters.
pub fn parse_strict_argv(command: &str) -> Option<Vec<String>> {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return None;
    }
    const FORBIDDEN_ANYWHERE: &[char] = &[
        ';', '&', '|', '`', '$', '>', '<', '(', ')', '{', '}', '\n', '\r', '\0',
    ];
    if trimmed.chars().any(|c| FORBIDDEN_ANYWHERE.contains(&c)) {
        return None;
    }
    let mut argv = Vec::new();
    let mut current = String::new();
    let mut in_token = false;
    let mut quote: Option<char> = None;

    for ch in trimmed.chars() {
        match quote {
            Some(q) => {
                if ch == q {
                    quote = None;
                } else if q == '"' && ch == '\\' {
                    return None;
                } else {
                    current.push(ch);
                }
            }
            None => match ch {
                '\'' | '"' => {
                    quote = Some(ch);
                    in_token = true;
                }
                c if c.is_ascii_whitespace() => {
                    if in_token {
                        argv.push(std::mem::take(&mut current));
                        in_token = false;
                    }
                }
                '\\' | '*' | '?' | '[' | ']' | '!' => return None,
                '~' => {
                    // Reject shell tilde-expansion positions (start of word, or after `=`/`:`),
                    // while allowing mid-word git revision syntax such as `HEAD~1` (AA8).
                    if !in_token || current.ends_with('=') || current.ends_with(':') {
                        return None;
                    }
                    current.push('~');
                }
                c => {
                    current.push(c);
                    in_token = true;
                }
            },
        }
    }
    if quote.is_some() {
        return None;
    }
    if in_token {
        argv.push(current);
    }
    if argv.is_empty() {
        None
    } else {
        Some(argv)
    }
}

/// Single shared closed-list definition used by `is_secret_component`, `is_secret_path`,
/// `secret_git_pathspec_exclusions`, and `secret_grep_glob_exclusion` (AA2).
const SECRET_EXACT_NAMES: &[&str] = &[
    ".env",
    ".npmrc",
    ".netrc",
    ".pypirc",
    ".dockercfg",
    ".htpasswd",
    ".git-credentials",
    "credentials.json",
    "secrets.json",
    "secrets.yaml",
    "secrets.yml",
    ".ssh",
    ".aws",
    ".gnupg",
    ".kube",
    ".git",
];

const SECRET_PREFIXES: &[&str] = &[".env.", "id_rsa", "id_ed25519", "id_ecdsa", "id_dsa"];

const SECRET_EXTENSIONS: &[&str] = &[".pem", ".key", ".p12", ".pfx", ".jks"];

fn is_secret_component(comp: &str) -> bool {
    let lower = comp.to_ascii_lowercase();
    SECRET_EXACT_NAMES.iter().any(|n| lower == *n)
        || SECRET_PREFIXES.iter().any(|p| lower.starts_with(p))
        || SECRET_EXTENSIONS.iter().any(|e| lower.ends_with(e))
}

fn contains_path_wildcard(s: &str) -> bool {
    s.contains('*') || s.contains('?') || s.contains('[')
}

/// Builds case-insensitive git `:(icase,exclude)` pathspecs from the single shared closed list
/// (`SECRET_EXACT_NAMES`, `SECRET_PREFIXES`, `SECRET_EXTENSIONS`) so `git diff`/`show`/`log`
/// never return closed files regardless of letter case.
pub fn secret_git_pathspec_exclusions() -> Vec<String> {
    let mut out = Vec::new();
    for name in SECRET_EXACT_NAMES {
        out.push(format!(":(icase,exclude){name}"));
        out.push(format!(":(icase,exclude)**/{name}"));
    }
    for pref in SECRET_PREFIXES {
        out.push(format!(":(icase,exclude){pref}*"));
        out.push(format!(":(icase,exclude)**/{pref}*"));
    }
    for ext in SECRET_EXTENSIONS {
        out.push(format!(":(icase,exclude)*{ext}"));
        out.push(format!(":(icase,exclude)**/*{ext}"));
    }
    out
}

/// Returns whether a user-supplied `Grep` file `glob` could match any closed file in the shared
/// list (`SECRET_EXACT_NAMES`, `SECRET_PREFIXES`, `SECRET_EXTENSIONS`).
fn grep_glob_could_match_secret(glob: &str) -> bool {
    let lower = glob.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return true;
    }
    if lower.contains('{')
        || lower.contains('[')
        || lower.contains('?')
        || matches!(
            lower.as_str(),
            "*" | "**" | "*.*" | "**/*" | "**/*.*" | ".*"
        )
        || lower.ends_with("/*")
        || lower.ends_with("/**")
        || lower.ends_with("/*.*")
        || lower.ends_with(".*")
    {
        return true;
    }
    // Check whether the glob's suffix could match ANY exact name, prefix, or extension in the
    // single shared closed list.
    if let Some(ext_idx) = lower.rfind('.') {
        let ext = &lower[ext_idx..];
        if SECRET_EXTENSIONS.contains(&ext) || SECRET_EXACT_NAMES.iter().any(|n| n.ends_with(ext)) {
            return true;
        }
    }
    pattern_targets_secret(&lower)
}

/// Builds a ripgrep-compatible negation glob covering every entry in the single shared closed
/// list (including `.git` and case-insensitive character classes for ASCII letters) for `Grep`
/// tool `updatedInput` (AA2).
fn secret_grep_negation_glob() -> String {
    fn icase_glob(s: &str) -> String {
        let mut out = String::with_capacity(s.len() * 4);
        for c in s.chars() {
            if c.is_ascii_alphabetic() {
                out.push('[');
                out.push(c.to_ascii_lowercase());
                out.push(c.to_ascii_uppercase());
                out.push(']');
            } else {
                out.push(c);
            }
        }
        out
    }
    let mut pats = Vec::new();
    for name in SECRET_EXACT_NAMES {
        let ic = icase_glob(name);
        pats.push(format!("**/{ic}"));
        pats.push(ic);
    }
    for pref in SECRET_PREFIXES {
        let ic = icase_glob(pref);
        pats.push(format!("**/{ic}*"));
        pats.push(format!("{ic}*"));
    }
    for ext in SECRET_EXTENSIONS {
        let ic = icase_glob(ext);
        pats.push(format!("**/*{ic}"));
        pats.push(format!("*{ic}"));
    }
    format!("!{{{}}}", pats.join(","))
}

fn shell_single_quote(arg: &str) -> String {
    if !arg.is_empty()
        && arg.chars().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '_' | '-' | ':' | '=' | '@' | '+')
        })
    {
        return arg.to_owned();
    }
    format!("'{}'", arg.replace('\'', "'\\''"))
}

/// Unwraps a single outer shell wrapper (`/bin/zsh -lc '...'`, `/bin/bash -lc '...'`,
/// `/bin/sh -c '...'`) such as Codex's `item/commandExecution/requestApproval` command shape so
/// the inner command is validated by the exact same strict argv parser (AA1).
fn unwrap_shell_command_argv(cmd: &str) -> Option<Vec<String>> {
    let argv = parse_strict_argv(cmd)?;
    if argv.len() == 3
        && matches!(
            argv[0].as_str(),
            "/bin/zsh" | "/bin/bash" | "/bin/sh" | "zsh" | "bash" | "sh"
        )
        && matches!(argv[1].as_str(), "-c" | "-lc")
    {
        return parse_strict_argv(&argv[2]);
    }
    Some(argv)
}

/// Returns whether `tok` looks like a git revision expression (e.g. `HEAD~1`, `HEAD^`,
/// `origin/main..HEAD`, `main...HEAD`, `v1.0.0`, 7..40 hex sha) rather than a filesystem path.
fn is_git_revision_expr(tok: &str) -> bool {
    if tok.is_empty()
        || tok.starts_with('/')
        || tok.starts_with('~')
        || tok.starts_with('-')
        || tok.contains('\\')
        || tok.contains(':')
        || contains_path_wildcard(tok)
    {
        return false;
    }
    if tok == "HEAD" || tok.starts_with("HEAD~") || tok.starts_with("HEAD^") {
        return true;
    }
    if tok.contains("..") {
        let parts: Vec<&str> = if let Some((a, b)) = tok.split_once("...") {
            vec![a, b]
        } else if let Some((a, b)) = tok.split_once("..") {
            vec![a, b]
        } else {
            return false;
        };
        return parts.iter().all(|p| {
            !p.is_empty()
                && !p.contains("..")
                && !p.starts_with('/')
                && !p.starts_with('.')
                && p.chars().all(|c| {
                    c.is_ascii_alphanumeric()
                        || matches!(c, '/' | '.' | '_' | '-' | '~' | '^' | '@')
                })
        });
    }
    false
}

fn is_secret_path(path: &Path, canonical_root: Option<&Path>) -> bool {
    for comp in path.components() {
        if let std::path::Component::Normal(os) = comp {
            if is_secret_component(&os.to_string_lossy()) {
                return true;
            }
        }
    }
    tamma_decide::matrix::is_sensitive_path_below(path, canonical_root)
}

fn pattern_targets_secret(pattern: &str) -> bool {
    let lower = pattern.to_ascii_lowercase();
    SECRET_EXACT_NAMES.iter().any(|m| lower.contains(m))
        || SECRET_PREFIXES.iter().any(|m| lower.contains(m))
        || SECRET_EXTENSIONS.iter().any(|m| lower.contains(m))
        || lower.contains("begin private key")
        || lower.contains("begin rsa private key")
}

/// Resolves `raw_path` (following symlinks) and verifies it stays strictly inside
/// `canonical_root` and does not reference a secret file or directory. Unresolvable paths are
/// always rejected.
fn resolve_and_verify_inside_run_folder(
    canonical_root: &Path,
    raw_path: &str,
    allow_missing_leaf: bool,
) -> bool {
    let trimmed = raw_path.trim();
    if trimmed.is_empty()
        || trimmed.contains('\0')
        || trimmed.starts_with('~')
        || contains_path_wildcard(trimmed)
    {
        return false;
    }
    let path = Path::new(trimmed);
    let candidate = if path.is_absolute() {
        path.to_path_buf()
    } else {
        canonical_root.join(path)
    };

    if is_secret_path(path, Some(canonical_root))
        || is_secret_path(&candidate, Some(canonical_root))
    {
        return false;
    }

    if std::fs::symlink_metadata(&candidate).is_ok() {
        let Ok(resolved) = std::fs::canonicalize(&candidate) else {
            return false;
        };
        return resolved.starts_with(canonical_root)
            && !is_secret_path(&resolved, Some(canonical_root));
    }

    if !allow_missing_leaf {
        return false;
    }

    // For a new write target that does not exist yet, walk up to the nearest existing ancestor,
    // verify no non-existent tail component uses `..` or names a secret entry, and canonicalize
    // the existing ancestor inside `canonical_root`.
    let mut cur = candidate.as_path();
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    while std::fs::symlink_metadata(cur).is_err() {
        let Some(name) = cur.file_name() else {
            return false;
        };
        let name_str = name.to_string_lossy();
        if name_str == ".." || is_secret_component(&name_str) {
            return false;
        }
        tail.push(name.to_os_string());
        let Some(parent) = cur.parent() else {
            return false;
        };
        cur = parent;
    }
    let Ok(canonical_ancestor) = std::fs::canonicalize(cur) else {
        return false;
    };
    if !canonical_ancestor.starts_with(canonical_root)
        || is_secret_path(&canonical_ancestor, Some(canonical_root))
    {
        return false;
    }
    let mut full = canonical_ancestor;
    for comp in tail.into_iter().rev() {
        full.push(comp);
    }
    full.starts_with(canonical_root) && !is_secret_path(&full, Some(canonical_root))
}

fn extract_apply_patch_paths(patch_text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in patch_text.lines() {
        let t = line.trim();
        for prefix in [
            "*** Add File:",
            "*** Update File:",
            "*** Delete File:",
            "*** Move to:",
        ] {
            if let Some(rest) = t.strip_prefix(prefix) {
                let p = rest.trim();
                if !p.is_empty() {
                    out.push(p.to_owned());
                }
            }
        }
    }
    out
}

fn parse_github_repo_slug_from_remote(url: &str) -> Option<String> {
    let trimmed = url.trim().trim_end_matches('/').trim_end_matches(".git");
    let after = trimmed
        .strip_prefix("git@github.com:")
        .or_else(|| trimmed.strip_prefix("https://github.com/"))
        .or_else(|| trimmed.strip_prefix("http://github.com/"))
        .or_else(|| trimmed.strip_prefix("ssh://git@github.com/"))?;
    let mut parts = after.split('/');
    let owner = parts.next()?.trim();
    let repo = parts.next()?.trim();
    if owner.is_empty() || repo.is_empty() || parts.next().is_some() {
        return None;
    }
    Some(format!("{owner}/{repo}"))
}

fn detect_repo_slug(run_folder: Option<&Path>) -> Option<String> {
    let root = run_folder?;
    let git = tamma_git::Git::system().ok()?;
    let guarded = tamma_git::repo_guard::for_checks(&git, root, false).ok()?;
    let out = guarded
        .cmd(root)
        .args(["remote", "get-url", "origin"])
        .run()
        .ok()?;
    if !out.success() {
        return None;
    }
    let url = String::from_utf8_lossy(&out.stdout);
    parse_github_repo_slug_from_remote(&url)
}

fn validate_git_read_argv(argv: &[String], canonical_root: Option<&Path>) -> bool {
    let Some(root) = canonical_root else {
        return false;
    };
    if argv.len() < 2 || argv[0] != "git" {
        return false;
    }
    let sub = argv[1].as_str();
    let args = &argv[2..];

    let allowed_flags: &[&str] = match sub {
        "status" => &[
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
        "diff" => &[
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
        "log" => &[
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
        "show" => &[
            "--stat",
            "--name-only",
            "--name-status",
            "--no-patch",
            "-s",
            "--no-color",
        ],
        "rev-parse" => &[
            "--short",
            "--abbrev-ref",
            "--show-toplevel",
            "--is-inside-work-tree",
            "--verify",
        ],
        "ls-files" => &[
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
        "describe" => &["--tags", "--always", "--abbrev=0", "--dirty", "--long"],
        "branch" => &[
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
        "tag" => &["--list", "-l", "-n"],
        "blame" => &[
            "--porcelain",
            "--line-porcelain",
            "-e",
            "-n",
            "-w",
            "--no-color",
            "-L",
        ],
        _ => return false,
    };
    let allow_positionals = !matches!(sub, "branch" | "tag");
    let mut after_double_dash = false;
    let mut expect_log_count = false;
    let mut expect_blame_range = false;
    let mut saw_blame_file = false;

    for arg in args {
        let a = arg.as_str();
        if expect_log_count {
            if a.is_empty() || !a.chars().all(|c| c.is_ascii_digit()) {
                return false;
            }
            expect_log_count = false;
            continue;
        }
        if expect_blame_range {
            if a.is_empty()
                || !a
                    .chars()
                    .all(|c| c.is_ascii_digit() || matches!(c, ',' | '+' | '-'))
            {
                return false;
            }
            expect_blame_range = false;
            continue;
        }
        if !after_double_dash && a == "--" {
            if !allow_positionals {
                return false;
            }
            after_double_dash = true;
            continue;
        }
        if !after_double_dash && a.starts_with('-') {
            if a == "-n" && sub == "log" {
                expect_log_count = true;
                continue;
            }
            if a == "-L" && sub == "blame" {
                expect_blame_range = true;
                continue;
            }
            if sub == "blame"
                && a.strip_prefix("-L").is_some_and(|r| {
                    !r.is_empty()
                        && r.chars()
                            .all(|c| c.is_ascii_digit() || matches!(c, ',' | '+' | '-'))
                })
            {
                continue;
            }
            if allowed_flags.contains(&a) {
                continue;
            }
            // AA8: allow `git log -20` shorthand as well as `-n20`.
            if sub == "log"
                && a.strip_prefix('-')
                    .is_some_and(|d| !d.is_empty() && d.chars().all(|c| c.is_ascii_digit()))
            {
                continue;
            }
            if allowed_flags.contains(&"-n")
                && a.strip_prefix("-n")
                    .is_some_and(|d| !d.is_empty() && d.chars().all(|c| c.is_ascii_digit()))
            {
                continue;
            }
            return false;
        }
        if !allow_positionals || a.is_empty() {
            return false;
        }
        // AA2: refuse glob/wildcard patterns in a place for a path.
        if contains_path_wildcard(a) {
            return false;
        }
        // Inspect `rev:path` object specifiers (e.g. `HEAD:.env`, `main:../outside`).
        if let Some((_, path_part)) = a.split_once(':') {
            if path_part.is_empty()
                || path_part.starts_with('/')
                || path_part.starts_with('~')
                || path_part.contains("..")
                || contains_path_wildcard(path_part)
                || is_secret_path(Path::new(path_part), Some(root))
            {
                return false;
            }
            let joined = root.join(path_part);
            if std::fs::symlink_metadata(&joined).is_ok()
                && !resolve_and_verify_inside_run_folder(root, path_part, false)
            {
                return false;
            }
            continue;
        }
        // AA8: recognize git revision expressions (`HEAD~1`, `origin/main..HEAD`, `main...HEAD`)
        // before `--` so they are not misclassified as filesystem paths.
        if !after_double_dash && is_git_revision_expr(a) {
            continue;
        }
        // For commands that accept filesystem paths, enforce canonical containment inside
        // `run_folder` and secret-file exclusion whenever a positional looks like a path or
        // follows `--` or exists on disk.
        let looks_like_path = after_double_dash
            || sub == "blame"
            || a.contains('/')
            || a.contains('\\')
            || a.starts_with('.')
            || is_secret_component(a)
            || std::fs::symlink_metadata(root.join(a)).is_ok()
            || std::fs::symlink_metadata(Path::new(a)).is_ok();
        if looks_like_path {
            if !resolve_and_verify_inside_run_folder(root, a, false) {
                return false;
            }
            if sub == "blame" {
                saw_blame_file = true;
            }
        }
    }
    if sub == "blame" && !saw_blame_file {
        return false;
    }
    !expect_log_count && !expect_blame_range
}

/// Rewrites a validated read-only `git` command into a safe shell command string (AA2 + AA5):
/// - Disables user/repo hooks, fsmonitor, pager, external diff, attributesfile, and driver
///   textconv (`--no-textconv`, `--no-ext-diff`) so git never executes external programs from
///   folder or user config.
/// - Single-quotes every argument so no second shell expansion occurs.
/// - For content-producing subcommands (`diff`, `show`, `log`), separates implicit filesystem
///   paths after `--` and appends `:(icase,exclude)` pathspecs from the single shared closed list
///   (`secret_git_pathspec_exclusions`).
pub fn build_safe_git_command(argv: &[String], canonical_root: Option<&Path>) -> String {
    let sub = argv.get(1).map(String::as_str).unwrap_or("");
    let is_content_sub = matches!(sub, "diff" | "show" | "log");
    let mut safe_argv: Vec<String> = vec![
        "git".to_owned(),
        "-c".to_owned(),
        "core.hooksPath=/dev/null".to_owned(),
        "-c".to_owned(),
        "core.fsmonitor=false".to_owned(),
        "-c".to_owned(),
        "core.pager=cat".to_owned(),
        "-c".to_owned(),
        "diff.external=".to_owned(),
        "-c".to_owned(),
        "core.attributesfile=/dev/null".to_owned(),
        "--no-pager".to_owned(),
        sub.to_owned(),
    ];
    if is_content_sub {
        safe_argv.push("--no-ext-diff".to_owned());
        safe_argv.push("--no-textconv".to_owned());
    }

    let rest = &argv[2..];
    if !is_content_sub {
        safe_argv.extend(rest.iter().cloned());
    } else if let Some(dd_idx) = rest.iter().position(|a| a == "--") {
        safe_argv.extend(rest[..=dd_idx].iter().cloned());
        safe_argv.extend(rest[dd_idx + 1..].iter().cloned());
        safe_argv.extend(secret_git_pathspec_exclusions());
    } else if sub == "show" && {
        let mut positionals = rest.iter().filter(|a| !a.starts_with('-'));
        matches!((positionals.next(), positionals.next()), (Some(only), None) if only.contains(':'))
    } {
        // `git show <rev>:<path>` (single object only) targets one already-validated non-secret
        // blob and does not accept pathspecs.
        safe_argv.extend(rest.iter().cloned());
    } else {
        // Partition implicit filesystem paths after `--` so `git diff README.md` stays a pathspec
        // rather than being treated as a revision before `-- .`.
        let mut non_paths: Vec<String> = Vec::new();
        let mut paths: Vec<String> = Vec::new();
        let mut expect_log_count = false;
        for arg in rest {
            let a = arg.as_str();
            if expect_log_count {
                non_paths.push(arg.clone());
                expect_log_count = false;
                continue;
            }
            if a.starts_with('-') {
                if a == "-n" && sub == "log" {
                    expect_log_count = true;
                }
                non_paths.push(arg.clone());
                continue;
            }
            let is_path = !is_git_revision_expr(a)
                && !a.contains(':')
                && (a.contains('/')
                    || a.contains('\\')
                    || a.starts_with('.')
                    || is_secret_component(a)
                    || canonical_root
                        .is_some_and(|r| std::fs::symlink_metadata(r.join(a)).is_ok())
                    || std::fs::symlink_metadata(Path::new(a)).is_ok());
            if is_path {
                paths.push(arg.clone());
            } else {
                non_paths.push(arg.clone());
            }
        }
        safe_argv.extend(non_paths);
        safe_argv.push("--".to_owned());
        if paths.is_empty() {
            safe_argv.push(".".to_owned());
        } else {
            safe_argv.extend(paths);
        }
        safe_argv.extend(secret_git_pathspec_exclusions());
    }

    safe_argv
        .iter()
        .map(|a| shell_single_quote(a))
        .collect::<Vec<_>>()
        .join(" ")
}

fn is_allowed_project_github_url(tok: &str, group: &str, repo_slug: &str) -> bool {
    let expected_kind = match group {
        "issue" => "issues",
        "pr" => "pull",
        _ => return false,
    };
    let Some(rest) = tok.strip_prefix("https://github.com/") else {
        return false;
    };
    let parts: Vec<&str> = rest.trim_end_matches('/').split('/').collect();
    if parts.len() != 4 {
        return false;
    }
    let slug = format!("{}/{}", parts[0], parts[1]);
    slug.eq_ignore_ascii_case(repo_slug)
        && parts[2] == expected_kind
        && !parts[3].is_empty()
        && parts[3].chars().all(|c| c.is_ascii_digit())
}

fn search_contains_scope_override(val: &str) -> bool {
    let lower = val.to_ascii_lowercase();
    lower.split_whitespace().any(|tok| {
        let clean = tok.trim_matches(|c: char| matches!(c, '(' | ')' | '"' | '\'' | '-'));
        clean.starts_with("repo:") || clean.starts_with("org:") || clean.starts_with("user:")
    })
}

fn validate_gh_read_argv(
    argv: &[String],
    allow_forge: bool,
    allow_tracker: bool,
    repo_slug: Option<&str>,
    private_values: &[String],
) -> bool {
    if argv.len() < 3 || argv[0] != "gh" {
        return false;
    }
    let group = argv[1].as_str();
    let sub = argv[2].as_str();
    let allowed = (allow_forge
        && group == "pr"
        && matches!(sub, "list" | "view" | "status" | "checks" | "diff"))
        || (allow_tracker && group == "issue" && matches!(sub, "list" | "view" | "status"));
    if !allowed {
        return false;
    }

    let (value_flags, bool_flags, max_positionals, numeric_positional_only): (
        &[&str],
        &[&str],
        usize,
        bool,
    ) = match (group, sub) {
        ("pr", "list") => (
            &[
                "--state",
                "-s",
                "--limit",
                "-L",
                "--author",
                "-A",
                "--assignee",
                "-a",
                "--label",
                "-l",
                "--base",
                "-B",
                "--head",
                "-H",
                "--search",
                "-S",
                "--json",
                "--repo",
                "-R",
            ],
            &["--draft"],
            0,
            false,
        ),
        ("pr", "view") => (&["--json", "--repo", "-R"], &["--comments", "-c"], 1, false),
        ("pr", "status") => (
            &["--json", "--repo", "-R"],
            &["--conflict-status"],
            0,
            false,
        ),
        ("pr", "checks") => (
            &["--json", "--repo", "-R"],
            &["--required", "--fail-fast"],
            1,
            false,
        ),
        ("pr", "diff") => (
            &["--color", "--repo", "-R"],
            &["--name-only", "--patch"],
            1,
            false,
        ),
        ("issue", "list") => (
            &[
                "--state",
                "-s",
                "--limit",
                "-L",
                "--author",
                "-A",
                "--assignee",
                "-a",
                "--label",
                "-l",
                "--milestone",
                "-m",
                "--mention",
                "--search",
                "-S",
                "--json",
                "--repo",
                "-R",
            ],
            &[],
            0,
            false,
        ),
        ("issue", "view") => (&["--json", "--repo", "-R"], &["--comments", "-c"], 1, true),
        ("issue", "status") => (&["--json", "--repo", "-R"], &[], 0, false),
        _ => return false,
    };

    // AA4: `--repo` / `-R` is ALWAYS required and must match this project's repo slug.
    let Some(expected_repo) = repo_slug.filter(|s| !s.trim().is_empty()) else {
        return false;
    };
    let mut saw_repo = false;
    let mut positionals = 0usize;
    let mut i = 3usize;
    while i < argv.len() {
        let tok = argv[i].as_str();
        if tok.starts_with('-') {
            let (flag, inline_val) = match tok.split_once('=') {
                Some((f, v)) => (f, Some(v)),
                None => (tok, None),
            };
            if bool_flags.contains(&flag) {
                if inline_val.is_some() {
                    return false;
                }
                i += 1;
                continue;
            }
            if !value_flags.contains(&flag) {
                return false;
            }
            let val = match inline_val {
                Some(v) => {
                    i += 1;
                    v
                }
                None => {
                    i += 1;
                    let Some(next) = argv.get(i) else {
                        return false;
                    };
                    i += 1;
                    next.as_str()
                }
            };
            if val.is_empty() {
                return false;
            }
            // AA4: run outbound private-value cleaning on EVERY outgoing flag value.
            match tamma_workflows::blocks_v1::safety::scan_and_clean(val, private_values) {
                Ok(cleaned) if cleaned.redacted_count == 0 => {}
                _ => return false,
            }
            // Scope `--repo` / `-R` strictly to this project's repository slug.
            if matches!(flag, "--repo" | "-R") {
                if !val.eq_ignore_ascii_case(expected_repo) {
                    return false;
                }
                saw_repo = true;
            }
            // AA4: reject `repo:`, `org:`, `user:` scope overrides in `--search` / `-S`.
            if matches!(flag, "--search" | "-S") && search_contains_scope_override(val) {
                return false;
            }
            continue;
        }
        positionals += 1;
        if positionals > max_positionals {
            return false;
        }
        // AA4: run outbound private-value cleaning on EVERY outgoing positional argument too.
        match tamma_workflows::blocks_v1::safety::scan_and_clean(tok, private_values) {
            Ok(cleaned) if cleaned.redacted_count == 0 => {}
            _ => return false,
        }
        if tok.contains("..") {
            return false;
        }
        // AA8: allow a direct link to an issue or PR of THIS project; reject all other URLs.
        if tok.contains("://") {
            if !is_allowed_project_github_url(tok, group, expected_repo) {
                return false;
            }
        } else if numeric_positional_only && !tok.chars().all(|c| c.is_ascii_digit()) {
            return false;
        }
        i += 1;
    }
    saw_repo
}

fn extract_path_field(input: &Value) -> Option<&str> {
    ["file_path", "path", "file", "dir", "directory", "cwd"]
        .iter()
        .find_map(|k| input.get(*k).and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// Single validation entry point for every `blocks.v1` tool request.
pub fn validate_blocks_v1_tool_request(
    resolved: &ResolvedBlocksV1Tools,
    run_folder: Option<&Path>,
    repo_slug: Option<&str>,
    private_values: &[String],
    policy: &ReadPolicy,
    req: &ApprovalRequest,
) -> ApprovalDecision {
    if tamma_providers::approvals::reads_secret_file_in(run_folder, req, &policy.shell_env()) {
        return ApprovalDecision::deny(
            "Refused: this targets a secret file. Continue without reading or writing secrets.",
        );
    }

    let canonical = tamma_providers::tool_actions::canonical(req);
    let name = canonical.tool_name.as_str();
    let canonical_root = run_folder.and_then(|r| std::fs::canonicalize(r).ok());

    match name {
        "Read" => {
            if !resolved.allow_read {
                return ApprovalDecision::deny(
                    "Refused: `read` is not allowed for this step. Use only the tools granted to this step.",
                );
            }
            let Some(root) = canonical_root.as_deref() else {
                return ApprovalDecision::deny(
                    "Refused: run folder cannot be resolved. Continue using only provided step inputs.",
                );
            };
            let Some(target) = extract_path_field(&canonical.input) else {
                return ApprovalDecision::deny(
                    "Refused: missing target path for `read`. Pass a concrete file path inside the project folder.",
                );
            };
            if resolve_and_verify_inside_run_folder(root, target, false) {
                ApprovalDecision::AllowOnce
            } else {
                ApprovalDecision::deny(
                    "Refused: target path is outside the run folder, unresolvable, or protected. Read a non-secret file inside the project folder instead.",
                )
            }
        }
        "Grep" | "Glob" => {
            let allowed = if name == "Grep" {
                resolved.allow_grep
            } else {
                resolved.allow_glob
            };
            if !allowed {
                return ApprovalDecision::deny(format!(
                    "Refused: `{}` is not allowed for this step. Use only the tools granted to this step.",
                    name.to_ascii_lowercase()
                ));
            }
            let Some(root) = canonical_root.as_deref() else {
                return ApprovalDecision::deny(
                    "Refused: run folder cannot be resolved. Continue using only provided step inputs.",
                );
            };
            if let Some(target) = extract_path_field(&canonical.input) {
                if !resolve_and_verify_inside_run_folder(root, target, false) {
                    return ApprovalDecision::deny(
                        "Refused: search path is outside the run folder, contains wildcards, or is protected. Search a concrete folder inside the project instead.",
                    );
                }
            }
            // AA8: for `Grep`, `pattern` is the text being searched (so `process.env`, `obj.key`,
            // `/api/`, `..` are harmless text!) — apply file-name/path secret rules ONLY to `glob`
            // and `include` (and to `Glob`'s `pattern`, which IS a file glob).
            let file_glob_keys: &[&str] = if name == "Grep" {
                &["glob", "include"]
            } else {
                &["pattern", "glob", "include"]
            };
            for key in file_glob_keys {
                if let Some(val) = canonical.input.get(*key).and_then(Value::as_str) {
                    if pattern_targets_secret(val)
                        || val.contains("..")
                        || val.starts_with('/')
                        || val.starts_with('~')
                    {
                        return ApprovalDecision::deny(
                            "Refused: file glob targets a protected or out-of-folder path. Search non-secret files inside the project folder instead.",
                        );
                    }
                }
            }
            // AA2: add app-supplied secret-file exclusions to `Grep` requests without an explicit
            // glob, and refuse broad/secret-overlapping explicit globs (e.g. `*`, `**/*`, `*.json`).
            if name == "Grep" {
                let explicit_glob = canonical
                    .input
                    .get("glob")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                match explicit_glob {
                    None => {
                        let mut updated = req.input.clone();
                        if let Some(obj) = updated.as_object_mut() {
                            obj.insert(
                                "glob".to_owned(),
                                Value::String(secret_grep_negation_glob()),
                            );
                            return ApprovalDecision::allow_with_updated_input(updated);
                        }
                    }
                    Some(g) if grep_glob_could_match_secret(g) => {
                        return ApprovalDecision::deny(
                            "Refused: broad or secret-overlapping `glob` cannot be combined with mandatory closed-list exclusions. Omit `glob` or pass a specific non-secret extension such as `*.rs` or `*.md`.",
                        );
                    }
                    Some(_) => {}
                }
            }
            ApprovalDecision::AllowOnce
        }
        "Edit" | "Write" | "MultiEdit" => {
            if resolved.is_check {
                return ApprovalDecision::deny(
                    "Refused: check steps are strictly read-only. Report your findings without editing files.",
                );
            }
            if !resolved.allow_edits {
                return ApprovalDecision::deny(
                    "Refused: file edits are not allowed for this step. Return your text result without modifying files.",
                );
            }
            let Some(root) = canonical_root.as_deref() else {
                return ApprovalDecision::deny(
                    "Refused: run folder cannot be resolved. Continue using only provided step inputs.",
                );
            };
            let Some(target) = extract_path_field(&canonical.input) else {
                return ApprovalDecision::deny(
                    "Refused: missing target path for edit. Pass a concrete non-secret file path inside the project folder.",
                );
            };
            if resolve_and_verify_inside_run_folder(root, target, true) {
                ApprovalDecision::AllowOnce
            } else {
                ApprovalDecision::deny(
                    "Refused: write target is outside the run folder, unresolvable, or protected. Edit only non-secret files inside the project folder.",
                )
            }
        }
        "apply_patch" => {
            if resolved.is_check {
                return ApprovalDecision::deny(
                    "Refused: check steps are strictly read-only. Report your findings without editing files.",
                );
            }
            if !resolved.allow_edits {
                return ApprovalDecision::deny(
                    "Refused: file edits are not allowed for this step. Return your text result without modifying files.",
                );
            }
            let Some(root) = canonical_root.as_deref() else {
                return ApprovalDecision::deny(
                    "Refused: run folder cannot be resolved. Continue using only provided step inputs.",
                );
            };
            let patch_text = canonical
                .input
                .get("patch")
                .or_else(|| canonical.input.get("input"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let mut paths = extract_apply_patch_paths(patch_text);
            // AA7: ALWAYS also inspect Codex `changes` object keys so a mixed payload cannot
            // smuggle an unvalidated path alongside `patch`/`input`.
            if let Some(changes) = canonical.input.get("changes").and_then(Value::as_object) {
                for k in changes.keys() {
                    let t = k.trim();
                    if !t.is_empty() {
                        paths.push(t.to_owned());
                    }
                }
            }
            if paths.is_empty() {
                return ApprovalDecision::deny(
                    "Refused: patch has no resolvable target files. Specify concrete non-secret paths inside the project folder.",
                );
            }
            if paths
                .iter()
                .all(|p| resolve_and_verify_inside_run_folder(root, p, true))
            {
                ApprovalDecision::AllowOnce
            } else {
                ApprovalDecision::deny(
                    "Refused: patch targets a path outside the run folder or a protected file. Edit only non-secret files inside the project folder.",
                )
            }
        }
        "WebSearch" | "WebFetch" => {
            if resolved.allow_web {
                ApprovalDecision::AllowOnce
            } else {
                ApprovalDecision::deny(
                    "Refused: web tools are not allowed for this step. Work using only local project files and provided step inputs.",
                )
            }
        }
        "Bash" | "shell" => {
            let cmd = canonical
                .input
                .get("command")
                .and_then(Value::as_str)
                .unwrap_or("");
            if resolved.allow_full_shell && !resolved.is_check {
                return ApprovalDecision::AllowOnce;
            }
            let Some(argv) = unwrap_shell_command_argv(cmd) else {
                return ApprovalDecision::deny(
                    "Refused: command uses disallowed shell syntax or cannot be parsed safely. Run a single plain read-only `git` or `gh` command without shell operators.",
                );
            };
            if resolved.allow_git_read && argv[0] == "git" {
                if validate_git_read_argv(&argv, canonical_root.as_deref()) {
                    // AA2 + AA5: rewrite every validated git command with safe `-c` config flags,
                    // `--no-ext-diff --no-textconv`, single-quoted argv, and `:(icase,exclude)`
                    // pathspecs on diff/show/log.
                    let safe_cmd = build_safe_git_command(&argv, canonical_root.as_deref());
                    let mut updated = req.input.clone();
                    if let Some(obj) = updated.as_object_mut() {
                        obj.insert("command".to_owned(), Value::String(safe_cmd));
                        return ApprovalDecision::allow_with_updated_input(updated);
                    }
                    return ApprovalDecision::AllowOnce;
                }
                return ApprovalDecision::deny(
                    "Refused: git command is outside this step's read-only git scope. Use read-only git commands (status, diff, log, show, blame, rev-parse, ls-files, branch, tag) on in-project non-secret paths.",
                );
            }
            if (resolved.allow_forge_read || resolved.allow_tracker_read) && argv[0] == "gh" {
                if validate_gh_read_argv(
                    &argv,
                    resolved.allow_forge_read,
                    resolved.allow_tracker_read,
                    repo_slug,
                    private_values,
                ) {
                    return ApprovalDecision::AllowOnce;
                }
                return ApprovalDecision::deny(
                    "Refused: gh command is outside this project's read-only scope. Pass `--repo <owner/repo>` for this project with a read-only `gh pr` or `gh issue` subcommand and no private values or cross-repo search qualifiers.",
                );
            }
            ApprovalDecision::deny(
                "Refused: command is outside this step's allowed read-only tools. Use only allowed read-only file, git, or gh tools for this step.",
            )
        }
        other => ApprovalDecision::deny(format!(
            "Refused: tool `{other}` is not allowed for this step. Use only the tools granted to this step."
        )),
    }
}

/// Step-scoped [`ApprovalHandler`] attached to every `blocks.v1` AI turn (W1b, section K).
#[derive(Debug)]
pub struct BlocksV1StepApprovalHandler {
    resolved: ResolvedBlocksV1Tools,
    run_folder: Option<PathBuf>,
    repo_slug: Option<String>,
    private_values: Vec<String>,
    policy: ReadPolicy,
}

impl BlocksV1StepApprovalHandler {
    pub fn new(
        resolved: ResolvedBlocksV1Tools,
        run_folder: Option<PathBuf>,
        policy: ReadPolicy,
    ) -> Self {
        let repo_slug = detect_repo_slug(run_folder.as_deref());
        Self {
            resolved,
            run_folder,
            repo_slug,
            private_values: Vec::new(),
            policy,
        }
    }

    pub fn with_scope(
        resolved: ResolvedBlocksV1Tools,
        run_folder: Option<PathBuf>,
        repo_slug: Option<String>,
        private_values: Vec<String>,
        policy: ReadPolicy,
    ) -> Self {
        Self {
            resolved,
            run_folder,
            repo_slug,
            private_values,
            policy,
        }
    }
}

impl ApprovalHandler for BlocksV1StepApprovalHandler {
    fn decide(&self, req: &ApprovalRequest) -> ApprovalDecision {
        validate_blocks_v1_tool_request(
            &self.resolved,
            self.run_folder.as_deref(),
            self.repo_slug.as_deref(),
            &self.private_values,
            &self.policy,
            req,
        )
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
    selected_author_models: Vec<String>,
    pending_waiting_reason: Option<String>,
    pending_no_ai_reason: Option<String>,
    pending_who_checks_card: Option<tamma_workflows::blocks_v1::driver::WhoChecksCardRequest>,
    pending_has_other_ai: bool,
    pending_selected_ai: Option<(String, String)>,
    selected_checker_info: Option<(
        String,
        String,
        tamma_workflows::blocks_v1::who_checks::CheckedByKind,
    )>,
    allow_same_account_fresh: bool,
    selected_is_http_api: bool,
    pending_author_record: Option<tamma_workflows::blocks_v1::who_checks::AuthorRecord>,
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
            selected_author_models: Vec::new(),
            pending_waiting_reason: None,
            pending_no_ai_reason: None,
            pending_who_checks_card: None,
            pending_has_other_ai: false,
            pending_selected_ai: None,
            selected_checker_info: None,
            allow_same_account_fresh: false,
            selected_is_http_api: false,
            pending_author_record: None,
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

    /// Probes the actual CLI binary `--version` output with a 5-second timeout (Y13), caching
    /// ONLY successful non-`"unknown"` results per `(binary_path, mtime, len)` so binary upgrades
    /// invalidate the cache and transient failures are never sticky until restart (W9, Y13).
    pub fn probe_binary_version(binary_path: &str) -> String {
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
        let detected = (|| -> Option<String> {
            let mut child = tamma_core::process::Cmd::new(key)
                .arg("--version")
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null())
                .spawn()
                .ok()?;
            // Y13: read stdout in a bounded helper thread so even if a descendant inherits
            // stdout and keeps it open, the 5-second timeout is never defeated.
            let (tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
            if let Some(mut out) = child.stdout.take() {
                std::thread::spawn(move || {
                    let mut buf = Vec::new();
                    let _ = std::io::Read::read_to_end(
                        &mut std::io::Read::take(&mut out, 4096),
                        &mut buf,
                    );
                    let _ = tx.send(buf);
                });
            }
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            loop {
                match child.try_wait() {
                    Ok(Some(status)) => {
                        if !status.success() {
                            return None;
                        }
                        let rem = deadline.saturating_duration_since(std::time::Instant::now());
                        let buf = rx
                            .recv_timeout(rem.min(std::time::Duration::from_millis(500)))
                            .ok()?;
                        let text = String::from_utf8_lossy(&buf);
                        return text
                            .lines()
                            .map(str::trim)
                            .find(|l| !l.is_empty())
                            .map(str::to_owned);
                    }
                    Ok(None) => {
                        if std::time::Instant::now() >= deadline {
                            let _ = child.kill();
                            let _ = child.wait();
                            return None;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(25));
                    }
                    Err(_) => {
                        let _ = child.kill();
                        let _ = child.wait();
                        return None;
                    }
                }
            }
        })()
        .unwrap_or_else(|| "unknown".to_owned());
        // Y13: never cache `"unknown"` failures until restart.
        if detected != "unknown" && (mtime_secs > 0 || file_len > 0) {
            cache
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .insert(cache_key, detected.clone());
        }
        detected
    }

    fn collect_run_files(root: &Path) -> Vec<String> {
        service_ipc::collect_run_folder_files_git_aware(root, MAX_TRACKED_FILES).0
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

    /// Selects an enabled account using the person's saved role ranking order (`ProviderHub::roles`),
    /// excluding any author accounts for review/check steps (W2), skipping HTTP API drivers when
    /// tools are needed (W1d), skipping currently unavailable accounts (`exhausted`, `cooldown`,
    /// `cannot_run`), honoring `"Choose another AI"` clicks (Y6), handling single-account check
    /// eligibility via another model or the `"Who may check"` card (AA3), and verifying real CLI
    /// binary version + recorded contract trials (W9).
    #[allow(clippy::too_many_arguments, clippy::type_complexity)]
    fn select_account_and_program(
        &self,
        check_step_id: &str,
        stage_role: Option<&str>,
        is_check: bool,
        has_check_field: bool,
        needs_tools: bool,
        excluded_authors: &[String],
        reviewed_steps: &[String],
        unsupported_tools: &[String],
    ) -> Result<
        (
            SelectedAccount,
            Option<String>,
            Option<String>,
            Option<tamma_workflows::blocks_v1::driver::WhoChecksCardRequest>,
            bool,
            Option<tamma_workflows::blocks_v1::who_checks::CheckedByKind>,
            Vec<String>,
            bool,
        ),
        String,
    > {
        let Some(hub) = self.providers.as_ref() else {
            return Ok((
                SelectedAccount::default(),
                None,
                Some(
                    "No AI provider service is available. Check Settings → AI accounts.".to_owned(),
                ),
                None,
                false,
                None,
                Vec::new(),
                false,
            ));
        };
        let listing = hub.list(false);
        let Some(accounts) = listing.get("accounts").and_then(Value::as_array) else {
            return Ok((
                SelectedAccount::default(),
                None,
                Some("No AI account is connected yet. Connect an AI account in Settings → AI accounts.".to_owned()),
                None,
                false,
                None,
                Vec::new(),
                false,
            ));
        };
        if accounts.is_empty() {
            return Ok((
                SelectedAccount::default(),
                None,
                Some("No AI account is connected yet. Connect an AI account in Settings → AI accounts.".to_owned()),
                None,
                false,
                None,
                Vec::new(),
                false,
            ));
        }
        let db_path = self.workflows.blocks_v1_db_path();
        // AA3/Y7/CC1/CC4/CC11: load recorded author models and any scoped `who_checks` grant (or
        // explicit project setting) BEFORE selecting any reviewer account; fail closed on error.
        let who_checks_snap = if is_check {
            service_ipc::load_who_checks_grant_readonly(
                &db_path,
                &self.run_id,
                check_step_id,
                self.project_id.as_deref(),
                reviewed_steps,
            )
            .map_err(|e| format!("cannot load reviewer eligibility: {}", e.message))?
        } else {
            service_ipc::WhoChecksReadonlySnapshot::default()
        };

        // CC5: use the step's own `role` first; only if the hub does not know that role, fall
        // back to `reviewer` / `developer`. When a ranking is saved, use ONLY its saved entries;
        // when unsaved, use ONLY `suggested_by_role[role]` entries (never unranked accounts/models).
        let fallback_role = if is_check { "reviewer" } else { "developer" };
        let roles_val = hub.roles(RolesGetSpec {
            project_id: self.project_id.clone(),
            visible: None,
        });
        let roles_arr = roles_val.get("roles").and_then(Value::as_array);
        let requested_role = stage_role.map(str::trim).filter(|s| !s.is_empty());
        let effective_role = requested_role
            .filter(|r| {
                roles_arr.is_some_and(|arr| {
                    arr.iter()
                        .any(|obj| obj.get("id").and_then(Value::as_str) == Some(*r))
                }) || roles_val
                    .pointer(&format!("/suggested_by_role/{r}/entries"))
                    .and_then(Value::as_array)
                    .is_some()
            })
            .unwrap_or(fallback_role);

        let mut ranked_entries: Vec<(String, Option<String>)> = Vec::new();
        let mut has_saved_ranking = false;
        let push_entries = |entries: &[Value], out: &mut Vec<(String, Option<String>)>| {
            for entry in entries {
                if let Some(id) = entry
                    .get("instance_id")
                    .or_else(|| entry.get("id"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    let m = entry
                        .get("model")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned);
                    let pair = (id.to_owned(), m);
                    if !out.iter().any(|x| x == &pair) {
                        out.push(pair);
                    }
                }
            }
        };
        if let Some(arr) = roles_arr {
            if let Some(role_obj) = arr
                .iter()
                .find(|r| r.get("id").and_then(Value::as_str) == Some(effective_role))
            {
                if role_obj
                    .get("saved")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                {
                    has_saved_ranking = true;
                    if let Some(entries) = role_obj.get("entries").and_then(Value::as_array) {
                        push_entries(entries, &mut ranked_entries);
                    }
                }
            }
        }
        if !has_saved_ranking {
            if let Some(entries) = roles_val
                .pointer(&format!("/suggested_by_role/{effective_role}/entries"))
                .and_then(Value::as_array)
            {
                push_entries(entries, &mut ranked_entries);
            }
        }
        let mut ordered_candidates: Vec<(&Value, Option<String>)> = Vec::new();
        for (rid, rmodel) in &ranked_entries {
            if let Some(acc) = accounts.iter().find(|a| {
                a.get("instance_id")
                    .or_else(|| a.get("id"))
                    .and_then(Value::as_str)
                    == Some(rid.as_str())
            }) {
                ordered_candidates.push((acc, rmodel.clone()));
            }
        }

        let build_selected =
            |acc: &Value, id: &str, model_override: Option<String>| -> SelectedAccount {
                let driver = acc
                    .get("driver")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
                    .to_owned();
                let is_http_api = matches!(
                    driver.as_str(),
                    "anthropicApi" | "openaiApi" | "openrouter" | "ollama" | "lmstudio"
                );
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
                    service_ipc::has_passed_real_program_trial_readonly(&db_path, &driver, &version)
                        .unwrap_or(false)
                        || (is_proven_blocks_v1_program_version(&driver, &version)
                            && service_ipc::has_passed_program_trial_readonly(
                                &db_path, &driver, &version,
                            )
                            .unwrap_or(false))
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
                let default_model = model_override.unwrap_or_else(|| {
                    acc.get("default_model")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("")
                        .to_owned()
                });
                let prog = ProgramVerification {
                    program: driver,
                    version,
                    version_tried: trial_passed,
                    enforces_tools,
                    disables_builtin_web_tools,
                    has_unseen_egress,
                    has_unseen_local_reads,
                };
                SelectedAccount {
                    account_id: Some(id.to_owned()),
                    default_model: Some(default_model),
                    program: Some(prog),
                    permission_revoked: false,
                    over_spending_limit: false,
                }
            };

        // BB13: `"Choose another AI"` exclusions are kept PER STEP and name the specific AI left
        // out `(account_id, model)`.
        let excluded_step_ais =
            service_ipc::list_excluded_step_ais_readonly(&db_path, &self.run_id, check_step_id)
                .unwrap_or_default();
        let mut runnable: Vec<SelectedAccount> = Vec::new();
        let mut author_only: Vec<(&Value, String, Option<String>)> = Vec::new();
        let mut waiting_reasons: Vec<String> = Vec::new();

        for (acc, ranked_model) in ordered_candidates {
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
            // BB2: signed-out accounts (`state == "auth_required"`) are skipped while another
            // account can work; if all ranked accounts are signed out, `waiting_reasons` tells
            // the list and window clearly.
            if state == "auth_required" {
                waiting_reasons.push(format!("AI account `{id}` is signed out"));
                continue;
            }
            let candidate_model_for_excl = ranked_model.as_deref().unwrap_or_else(|| {
                acc.get("default_model")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("")
            });
            if excluded_step_ais.iter().any(|(ex_id, ex_mdl)| {
                ex_id == id && (ex_mdl.is_empty() || ex_mdl == candidate_model_for_excl)
            }) {
                continue;
            }
            let driver = acc
                .get("driver")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            let is_http_api = matches!(
                driver,
                "anthropicApi" | "openaiApi" | "openrouter" | "ollama" | "lmstudio"
            );
            if needs_tools && is_http_api {
                continue;
            }
            let status = acc
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("standby");
            match status {
                "exhausted" => {
                    waiting_reasons.push(format!("AI account `{id}` quota is exhausted"));
                    continue;
                }
                "cooldown" => {
                    waiting_reasons.push(format!("AI account `{id}` is cooling down"));
                    continue;
                }
                "cannot_run" => {
                    continue;
                }
                _ => {}
            }
            if is_check && who_checks_snap.has_unknown_author {
                // CC4: unknown or empty author means nobody fits automatically; route to
                // `author_only` so `"who_checks"` opens unless the person explicitly decided.
                author_only.push((acc, id.to_owned(), ranked_model));
                continue;
            }
            if excluded_authors.iter().any(|a| a == id) {
                author_only.push((acc, id.to_owned(), ranked_model));
                continue;
            }
            if is_check && !who_checks_snap.author_models.is_empty() {
                let candidate_model = ranked_model.as_deref().unwrap_or_else(|| {
                    acc.get("default_model")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("")
                });
                if candidate_model.is_empty()
                    || who_checks_snap
                        .author_models
                        .iter()
                        .any(|am| am == candidate_model)
                {
                    author_only.push((acc, id.to_owned(), ranked_model));
                    continue;
                }
            }
            runnable.push(build_selected(acc, id, ranked_model));
        }

        if !runnable.is_empty() {
            let has_other_ai = runnable.len() > 1;
            let checked_by = is_check
                .then_some(tamma_workflows::blocks_v1::who_checks::CheckedByKind::AnotherModel);
            return Ok((
                runnable.remove(0),
                None,
                None,
                None,
                false,
                checked_by,
                who_checks_snap.author_models,
                has_other_ai,
            ));
        }

        // CC9 & BB2: if a ranked candidate is currently exhausted, cooling down, or signed out,
        // wait truthfully with its reason instead of falling through to "No other AI model is connected".
        if !waiting_reasons.is_empty() {
            return Ok((
                SelectedAccount::default(),
                Some(format!("Waiting: {}", waiting_reasons.join("; "))),
                None,
                None,
                false,
                None,
                who_checks_snap.author_models,
                false,
            ));
        }

        // AA3/CC1/CC2/CC4/CC5/CC11: when only the author's own ranked account(s)/model(s) exist
        // (or the author is unknown) for a check step:
        // 1. If the person chose `"i_check_myself"` AND the stage has `check`, present the check
        //    stage directly to the person with full texts and `check.good`/`check.not_good`.
        // 2. Another ranked model on the same account distinct from ALL recorded author models
        //    (when author is known) IS another model -> select it automatically in a fresh start.
        // 3. Otherwise, if the person explicitly granted `"use_same_model_fresh"` for this exact
        //    `(run, step, version)` or enabled the project setting, run in a fresh start
        //    (`CheckedByKind::SameModelFreshStart`); else open the `"who_checks"` card.
        if is_check && !author_only.is_empty() {
            if has_check_field && who_checks_snap.grant_action.as_deref() == Some("i_check_myself")
            {
                return Ok((
                    SelectedAccount::default(),
                    None,
                    None,
                    Some(tamma_workflows::blocks_v1::driver::WhoChecksCardRequest::PersonChecks),
                    false,
                    Some(
                        tamma_workflows::blocks_v1::who_checks::CheckedByKind::NotCheckedBySecondAi,
                    ),
                    who_checks_snap.author_models,
                    false,
                ));
            }

            if !who_checks_snap.has_unknown_author {
                let mut distinct_models: Vec<(&Value, &str, String)> = Vec::new();
                for (acc, id, ranked_model) in &author_only {
                    if let Some(rm) = ranked_model.as_deref() {
                        if !rm.is_empty()
                            && !who_checks_snap.author_models.iter().any(|am| am == rm)
                        {
                            distinct_models.push((acc, id.as_str(), rm.to_owned()));
                        }
                    }
                }
                if !distinct_models.is_empty() {
                    let has_other_ai = distinct_models.len() > 1;
                    let (acc, id, rm) = distinct_models.remove(0);
                    return Ok((
                        build_selected(acc, id, Some(rm)),
                        None,
                        None,
                        None,
                        true,
                        Some(tamma_workflows::blocks_v1::who_checks::CheckedByKind::AnotherModel),
                        who_checks_snap.author_models,
                        has_other_ai,
                    ));
                }
            }

            if matches!(
                who_checks_snap.grant_action.as_deref(),
                Some("use_same_model_fresh" | "let_same_ai_check" | "always_in_project")
            ) {
                let has_other_ai = author_only.len() > 1;
                let (acc, id, ranked_model) = &author_only[0];
                return Ok((
                    build_selected(acc, id, ranked_model.clone()),
                    None,
                    None,
                    None,
                    true,
                    Some(
                        tamma_workflows::blocks_v1::who_checks::CheckedByKind::SameModelFreshStart,
                    ),
                    who_checks_snap.author_models,
                    has_other_ai,
                ));
            }

            let card_reason = if who_checks_snap.has_unknown_author {
                "The author of this work is unknown, so no AI can check it automatically. Choose who may check it."
                    .to_owned()
            } else {
                "No other AI model is connected to check this work. Choose who may check it."
                    .to_owned()
            };
            return Ok((
                SelectedAccount::default(),
                None,
                None,
                Some(
                    tamma_workflows::blocks_v1::driver::WhoChecksCardRequest::ShowCard {
                        reason: card_reason,
                        is_check_step: has_check_field,
                        project_id: self.project_id.clone(),
                        subject_version_key: who_checks_snap.subject_version_key,
                    },
                ),
                false,
                None,
                who_checks_snap.author_models,
                false,
            ));
        }

        // CC13: no AI can be used — explain truthfully why and where to change it, using the
        // human-readable role name shown in Settings (never raw backtick-quoted IDs).
        let role_label = settings_role_display_name(&effective_role);
        let no_ai_reason = if ranked_entries.is_empty() {
            format!(
                "No AI model is listed in the ranking for {role_label}. \
                 Add one in Settings → AI accounts → Roles."
            )
        } else {
            format!(
                "All AI accounts in the ranking for {role_label} are signed out, \
                 disabled, or cannot run this step. Check Settings → AI accounts."
            )
        };
        Ok((
            SelectedAccount::default(),
            None,
            Some(no_ai_reason),
            None,
            false,
            None,
            who_checks_snap.author_models,
            false,
        ))
    }

    /// Interprets the JSON value returned by `ProviderHub::run_turn_streaming` structurally (Z1).
    /// Reads `status` (`"suspended"` / `"failed"`) and `error.kind` (never matching words in
    /// free-text error messages): quota exhaustion, rate-limit cooldown, expired sign-in, and
    /// non-timeout provider unavailability return `AiStepReply::Waiting`; turn timeouts and
    /// permanent failures return `AiStepReply::Failed`.
    pub fn interpret_hub_turn_result(
        val: &Value,
        valid_options: &[String],
        partly_options: &[String],
    ) -> (AiStepReply, Option<String>) {
        let status = val.get("status").and_then(Value::as_str).unwrap_or("");
        if status == "suspended" {
            let susp_reason = val
                .pointer("/suspension/reason")
                .and_then(Value::as_str)
                .unwrap_or("");
            // `hub.rs` omits empty `waiting_on` arrays during serialization
            // (`skip_serializing_if = "Vec::is_empty"`), so absent OR empty `waiting_on` means
            // nothing is waited on and the suspension will not end by itself.
            let waiting_on_empty = val
                .pointer("/suspension/waiting_on")
                .and_then(Value::as_array)
                .is_none_or(Vec::is_empty);
            let detail = val
                .pointer("/suspension/detail")
                .or_else(|| val.pointer("/error/message"))
                .or_else(|| val.get("message"))
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("AI provider is temporarily suspended");
            // BB2: conditions that will not end by themselves (`context_too_small`, `disk_full`,
            // `weaker_model_only`, or a suspension with empty `waiting_on`) get a card, not a wait.
            if matches!(
                susp_reason,
                "context_too_small" | "disk_full" | "weaker_model_only"
            ) || waiting_on_empty
            {
                return (
                    AiStepReply::NeedsCard {
                        reason: detail.to_owned(),
                    },
                    None,
                );
            }
            return (
                AiStepReply::Waiting {
                    reason: format!("Waiting: {detail}"),
                },
                None,
            );
        }
        if status == "failed" {
            let kind = val
                .pointer("/error/kind")
                .and_then(Value::as_str)
                .unwrap_or("");
            let code = val
                .pointer("/error/code")
                .and_then(Value::as_str)
                .unwrap_or("");
            let timed_out = val
                .pointer("/error/timed_out")
                .and_then(Value::as_bool)
                .unwrap_or(false)
                || matches!(code, "turn_timeout" | "step_timeout" | "timeout");
            let msg = val
                .pointer("/error/message")
                .or_else(|| val.get("message"))
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("AI turn failed");
            // BB1: empty reply from the provider (`code == "empty_reply"`) is a failed try, never
            // a wait, so retry budget counts down and opens `failed_step` after the last try.
            if code == "empty_reply" {
                return (
                    AiStepReply::Failed {
                        maybe_text: Some(msg.to_owned()),
                    },
                    None,
                );
            }
            return match kind {
                "quota_exhausted" => (
                    AiStepReply::Waiting {
                        reason: format!("Waiting: AI account quota is exhausted ({msg})"),
                    },
                    None,
                ),
                "rate_limited" => (
                    AiStepReply::Waiting {
                        reason: format!("Waiting: AI account is cooling down ({msg})"),
                    },
                    None,
                ),
                "auth_expired" => (
                    AiStepReply::Waiting {
                        reason: format!("Waiting: AI account needs sign-in ({msg})"),
                    },
                    None,
                ),
                // BB12: `cannot_run` and `budget_exceeded` use no try.
                "cannot_run" => (
                    AiStepReply::Waiting {
                        reason: format!("Waiting: AI account cannot run ({msg})"),
                    },
                    None,
                ),
                "budget_exceeded" => (
                    AiStepReply::Waiting {
                        reason: format!("Waiting: AI spending limit reached ({msg})"),
                    },
                    None,
                ),
                // BB2: non-transient `context_overflow` / `disk_full` opens a card, not a wait.
                "context_overflow" | "disk_full" => (
                    AiStepReply::NeedsCard {
                        reason: msg.to_owned(),
                    },
                    None,
                ),
                // BB12 (CONTRACT 113): network/provider unavailability — including after a tool
                // call (`outcome_uncertain == true`) — waits without burning a try. Only timeouts
                // (and `empty_reply`, handled above) consume a try.
                "unavailable" if !timed_out && !msg.eq_ignore_ascii_case("turn timed out") => (
                    AiStepReply::Waiting {
                        reason: format!("Waiting: AI provider unavailable ({msg})"),
                    },
                    None,
                ),
                _ => (
                    AiStepReply::Failed {
                        maybe_text: Some(msg.to_owned()),
                    },
                    None,
                ),
            };
        }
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
        Self::parse_ai_reply(output, valid_options, partly_options)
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
                if opt.as_deref() == Some("not_allowed") {
                    return (
                        AiStepReply::Unusable {
                            maybe_text: Some(text),
                            reason: "AI may not return reserved option `not_allowed`".to_owned(),
                        },
                        None,
                    );
                }
                if opt.as_deref() == Some("failed") {
                    return (
                        AiStepReply::Failed {
                            maybe_text: Some(text),
                        },
                        opt,
                    );
                }
                if opt.as_deref() == Some("blocked") {
                    return (AiStepReply::Blocked { explanation: text }, opt);
                }
                if opt.as_deref() == Some("cannot") && !valid_options.iter().any(|o| o == "cannot")
                {
                    return (
                        AiStepReply::Failed {
                            maybe_text: Some(text),
                        },
                        opt,
                    );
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

        // 2. Y9: `RESULT:` / `OPTION:` counts ONLY on the LAST non-empty line of the reply.
        // Strip ONLY that one last line when the reader actually uses it so the saved work text,
        // its version/hash, what the person sees, and what later steps read are identical while
        // any `RESULT:`/`OPTION:` lines in the middle of the body stay untouched.
        let mut parsed_opt: Option<String> = None;
        let mut stripped_body: Option<String> = None;
        let raw_lines: Vec<&str> = trimmed.lines().collect();
        if let Some((last_idx, last_line)) = raw_lines
            .iter()
            .enumerate()
            .rev()
            .map(|(i, l)| (i, l.trim()))
            .find(|(_, l)| !l.is_empty())
        {
            if let Some(rest) = last_line
                .strip_prefix("OPTION:")
                .or_else(|| last_line.strip_prefix("RESULT:"))
                .or_else(|| last_line.strip_prefix("option:"))
                .or_else(|| last_line.strip_prefix("result:"))
            {
                let word = rest.trim();
                if !word.is_empty() {
                    parsed_opt = Some(word.to_owned());
                    let body = raw_lines[..last_idx].join("\n");
                    stripped_body = Some(body.trim_end().to_owned());
                }
            }
        }

        // 3. Only when the stage declares a single option may a plain reply default to it.
        if parsed_opt.is_none() && valid_options.len() == 1 {
            parsed_opt = Some(valid_options[0].clone());
        }

        let clean_text =
            || -> String { stripped_body.clone().unwrap_or_else(|| trimmed.to_owned()) };

        if parsed_opt.as_deref() == Some("not_allowed") {
            return (
                AiStepReply::Unusable {
                    maybe_text: Some(trimmed.to_owned()),
                    reason: "AI may not return reserved option `not_allowed`".to_owned(),
                },
                None,
            );
        }

        if parsed_opt.as_deref() == Some("failed") {
            return (
                AiStepReply::Failed {
                    maybe_text: Some(clean_text()),
                },
                parsed_opt,
            );
        }

        if parsed_opt.as_deref() == Some("blocked") {
            return (
                AiStepReply::Blocked {
                    explanation: clean_text(),
                },
                parsed_opt,
            );
        }

        if parsed_opt.as_deref() == Some("cannot") && !valid_options.iter().any(|o| o == "cannot") {
            return (
                AiStepReply::Failed {
                    maybe_text: Some(clean_text()),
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

        let body_text = clean_text();
        if partly_options.iter().any(|p| p == &word) {
            return (AiStepReply::OnlyAPart { text: body_text }, Some(word));
        }

        (
            AiStepReply::Done {
                text: body_text,
                has_document: true,
            },
            Some(word),
        )
    }
    fn pre_start_input_inner(
        &mut self,
        run_id: &str,
        stage: &Value,
        resolved_reads: &[String],
    ) -> Option<PreStartInput> {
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
            .get("__canonical_step")
            .or_else(|| stage.get("stage_id"))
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

        let excluded_authors =
            match self.resolve_review_authors_readonly(run_id, stage, resolved_reads) {
                Ok(a) => a,
                Err(_) => return None,
            };
        self.selected_excluded_authors = excluded_authors.clone();

        let has_check_field = stage.get("check").is_some();
        let stage_role = stage.get("role").and_then(Value::as_str);
        let (
            selected,
            waiting_reason,
            no_ai_reason,
            who_checks_card,
            allow_same_fresh,
            checked_by_kind,
            author_models,
            has_other_ai,
        ) = match self.select_account_and_program(
            &step_id,
            stage_role,
            is_check,
            has_check_field,
            needs_tools,
            &excluded_authors,
            resolved_reads,
            &unsupported_tools,
        ) {
            Ok(v) => v,
            Err(_) => return None,
        };
        self.pending_waiting_reason = waiting_reason;
        self.pending_no_ai_reason = no_ai_reason;
        self.pending_who_checks_card = who_checks_card;
        self.pending_has_other_ai = has_other_ai;
        self.allow_same_account_fresh = allow_same_fresh;
        self.selected_author_models = author_models;
        let selected_model = selected.default_model.clone().unwrap_or_default();
        self.pending_selected_ai = selected
            .account_id
            .as_ref()
            .map(|id| (id.clone(), selected_model.clone()));
        let selected_provider = selected
            .program
            .as_ref()
            .map(|p| p.program.clone())
            .unwrap_or_else(|| "unknown".to_owned());
        self.selected_is_http_api = matches!(
            selected_provider.as_str(),
            "anthropicApi" | "openaiApi" | "openrouter" | "ollama" | "lmstudio"
        );
        self.selected_checker_info =
            checked_by_kind.map(|kind| (selected_model.clone(), selected_provider, kind));
        self.selected_pin = selected.account_id.as_ref().map(|id| ModelPin {
            instance_id: id.clone(),
            model: selected_model,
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
}

impl StepExecutor for DaemonStepExecutor {
    fn pre_start_input(&mut self, run_id: &str, stage: &Value) -> Option<PreStartInput> {
        self.pre_start_input_inner(run_id, stage, &[])
    }

    fn pre_start_input_with_reads(
        &mut self,
        run_id: &str,
        stage: &Value,
        resolved_reads: &[String],
    ) -> Option<PreStartInput> {
        self.pre_start_input_inner(run_id, stage, resolved_reads)
    }

    fn provider_waiting_reason(&mut self, _run_id: &str, _stage: &Value) -> Option<String> {
        self.pending_waiting_reason.clone()
    }

    fn who_checks_card_request(
        &mut self,
        _run_id: &str,
        _stage: &Value,
    ) -> Option<tamma_workflows::blocks_v1::driver::WhoChecksCardRequest> {
        self.pending_who_checks_card.clone()
    }

    fn selected_checker_info(
        &mut self,
        _run_id: &str,
        _stage: &Value,
    ) -> Option<(
        String,
        String,
        tamma_workflows::blocks_v1::who_checks::CheckedByKind,
    )> {
        self.selected_checker_info.clone()
    }

    fn no_ai_usable_reason(&mut self, _run_id: &str, _stage: &Value) -> Option<String> {
        self.pending_no_ai_reason.clone()
    }

    fn has_other_ai_to_choose(&mut self, _run_id: &str, _stage: &Value) -> bool {
        self.pending_has_other_ai
    }

    fn selected_ai_identity(&mut self, _run_id: &str, _stage: &Value) -> Option<(String, String)> {
        self.pending_selected_ai.clone()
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

    fn run_pending_program_trial_if_requested(&mut self, run_id: &str) {
        let Some(hub) = self.providers.as_ref() else {
            return;
        };
        let Ok(Some((account_id, driver, version))) = self
            .workflows
            .blocks_v1_take_pending_program_trial_request(run_id)
        else {
            return;
        };
        let passed = run_short_program_trial(hub, &account_id, &driver, &version);
        let _ = self
            .workflows
            .blocks_v1_record_real_program_trial(&driver, &version, passed);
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

        // W2, AA3 & CC4: keep `review_authors` and `review_author_models` for the hub's second
        // lock! Only clear account exclusion when the person explicitly allowed same-account /
        // second-model fresh check; still pass `review_author_models` when checking with another
        // model so the hub itself enforces model independence too.
        let pinned_model = self.selected_pin.clone();
        let is_same_model_grant = matches!(
            self.selected_checker_info.as_ref().map(|(_, _, k)| *k),
            Some(tamma_workflows::blocks_v1::who_checks::CheckedByKind::SameModelFreshStart)
        );
        let hub_exclude_accounts = if self.allow_same_account_fresh {
            Vec::new()
        } else {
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
            review_authors.clone()
        };
        let hub_author_models = if is_check && !is_same_model_grant {
            self.selected_author_models.clone()
        } else {
            Vec::new()
        };

        let strict_pin = pinned_model.is_some();
        let turn_cwd = self
            .run_folder
            .as_ref()
            .map(|p| tamma_core::paths::canonicalize(p).unwrap_or_else(|_| p.clone()));
        let approval_policy = ReadPolicy {
            workflow_step: true,
            sandbox_read_only: !resolved_tools.allow_edits,
            worktree_edits: resolved_tools.allow_edits,
            ..Default::default()
        };
        let repo_slug = detect_repo_slug(turn_cwd.as_deref());
        let private_values = self.workflows.blocks_v1_private_values();
        let approval_handler = BlocksV1StepApprovalHandler::with_scope(
            resolved_tools.clone(),
            turn_cwd.clone(),
            repo_slug,
            private_values,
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
            cwd: turn_cwd,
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
            review_authors: hub_exclude_accounts.clone(),
            review_author_models: hub_author_models.clone(),
            review_author_reported_models: hub_author_models,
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
            exclude_accounts: hub_exclude_accounts,
            private_folder: false,
            require_approval_gate: false,
            require_builtin_web_disabled: !resolved_tools.allow_web,
            require_command_sandbox: false,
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

        struct PidWatcherGuard {
            done: Arc<AtomicBool>,
            handle: Option<std::thread::JoinHandle<()>>,
            anchor: TurnAnchorSlot,
            last_pid: Arc<std::sync::Mutex<Option<u32>>>,
            on_pid: Arc<dyn Fn(u32, u64) + Send + Sync>,
        }
        impl Drop for PidWatcherGuard {
            fn drop(&mut self) {
                self.done.store(true, Ordering::SeqCst);
                if let Some(h) = self.handle.take() {
                    let _ = h.join();
                }
                if let Some(pa) = self.anchor.get() {
                    let prev = *self.last_pid.lock().unwrap_or_else(|p| p.into_inner());
                    if prev != Some(pa.pid) {
                        if let Seen::Alive(start_time) = OsProcesses.seen(pa.pid) {
                            (self.on_pid)(pa.pid, start_time);
                        }
                    }
                }
            }
        }

        let _watcher_guard = PidWatcherGuard {
            done,
            handle: Some(watcher),
            anchor,
            last_pid,
            on_pid: on_pid.clone(),
        };

        if self.selected_is_http_api {
            // W10: direct HTTP API turns have no local child OS process; persist the explicit
            // "no process: gone after a restart" marker BEFORE sending the request, and abort
            // if saving fails (`on_pid` cancels `cancel`).
            on_pid(
                tamma_workflows::blocks_v1::pre_start::NO_PROCESS_PID,
                tamma_workflows::blocks_v1::pre_start::NO_PROCESS_START_TIME,
            );
            if cancel.is_cancelled() {
                return (
                    AiStepReply::Failed {
                        maybe_text: Some(
                            "could not save AI process record before starting".to_owned(),
                        ),
                    },
                    None,
                );
            }
        }

        self.pending_author_record = None;
        let result = hub.run_turn_streaming(spec, &exec);
        drop(_watcher_guard);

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
                let parsed = Self::interpret_hub_turn_result(&val, &valid_options, &partly_options);
                // AA3, CC4 & CC7: capture the actual author model the hub really used
                // (`model_reported` / `model_resolved`) for both complete (`Done`) and partial
                // (`OnlyAPart`) outputs, to be committed atomically in the SAME transaction as
                // the saved result text in Phase 3 (`blocks_v1_finish_ai_step_with_faults`).
                if !is_check
                    && matches!(
                        parsed.0,
                        AiStepReply::Done { .. } | AiStepReply::OnlyAPart { .. }
                    )
                {
                    if let Some(ref pin) = self.selected_pin {
                        fn non_empty_str(v: Option<&Value>) -> Option<&str> {
                            v.and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                        }
                        let used_model = non_empty_str(val.get("model_reported"))
                            .or_else(|| non_empty_str(val.get("model_resolved")))
                            .or_else(|| non_empty_str(val.pointer("/result/model")))
                            .or_else(|| non_empty_str(val.pointer("/selected/model")))
                            .or_else(|| {
                                let m = pin.model.trim();
                                (!m.is_empty()).then_some(m)
                            })
                            .unwrap_or("__unknown_author__");
                        let used_provider = val
                            .pointer("/selected/driver")
                            .and_then(Value::as_str)
                            .unwrap_or("unknown");
                        self.pending_author_record =
                            Some(tamma_workflows::blocks_v1::who_checks::AuthorRecord {
                                conversation_id: format!("{}::{used_model}", pin.instance_id),
                                model: used_model.to_owned(),
                                provider: used_provider.to_owned(),
                            });
                    }
                }
                parsed
            }
            Err(err) => (
                AiStepReply::Failed {
                    maybe_text: Some(err.to_string()),
                },
                None,
            ),
        }
    }

    fn take_pending_author_record(
        &mut self,
    ) -> Option<tamma_workflows::blocks_v1::who_checks::AuthorRecord> {
        self.pending_author_record.take()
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
        // Y11: prefer the question text as it stood on the card (`card_question`), falling back
        // to `note`/`text`/`title` rather than the internal instruction (`brief`).
        let card_question = stage
            .get("card_question")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let title = stage
            .get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let body = stage
            .get("note")
            .or_else(|| stage.get("text"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let note = match (card_question, title, body) {
            (Some(q), _, Some(b)) => format!("{q}: {b}"),
            (Some(q), _, None) => q.to_owned(),
            (None, Some(t), Some(b)) => format!("{t}: {b}"),
            (None, None, Some(b)) => b.to_owned(),
            (None, Some(t), None) => t.to_owned(),
            (None, None, None) => format!("record `{stage_id}`"),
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
