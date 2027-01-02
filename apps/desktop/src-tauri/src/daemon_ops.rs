//! Closed, typed read/act operations against a live `tammad` (Stories D5-4, D5-5, D9-4,
//! and the Usage & Limits surface).
//!
//! This is deliberately **not** a generic JSON-RPC passthrough: the webview names one
//! [`DaemonOp`] variant, every field is bounded and validated here, and each variant maps to
//! exactly one fixed tammad method. Anything else fails to deserialize. Mutating ops that
//! tammad routes through D4 governance (restore, thread cancel / merge-back, review post,
//! credit redemption) still get the daemon's own confirmation semantics.

use crate::daemon_client::{new_command_id, ClientError, DaemonClient};
use crate::daemon_link::Link;
use crate::ipc::CommandError;
use crate::native_consent::{self, Attestation, ConsentError, ATTESTATION_PARAM};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use tamma_core::roles::CanonicalRole;

const MAX_ID: usize = 128;
const MAX_PATH: usize = 4096;
const MAX_BODY: usize = 16_000;
/// Matches `tamma_providers::turns::DENY_REASON_MAX_BYTES`, what the agent receives in full.
const MAX_DENY_REASON: usize = 2_000;
const MAX_CONFIG: usize = 256 * 1024;
const MAX_PTY_WRITE: usize = 64 * 1024;
const MAX_COMMENTS: usize = 50;
const MAX_CHAT_ATTACHMENTS: usize = 8;
const MAX_CHAT_ATTACHMENT_BYTES: usize = 256 * 1024;
const MAX_CHAT_ATTACHMENTS_TOTAL_BYTES: usize = 512 * 1024;
const MAX_CHAT_ATTACHMENT_NAME: usize = 120;

/// One pasted text file attached to a chat message.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ChatAttachment {
    pub name: String,
    pub content: String,
    #[serde(default)]
    pub mime_type: Option<String>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DiffCursor {
    pub file: u64,
    pub hunk: u64,
    pub row: u64,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PtyCursor {
    pub epoch: String,
    pub offset: u64,
}

/// One blocked site chosen on a standalone thread notice for `worktree_deps_retry`.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct WorktreeRetryAllowHost {
    pub host: String,
    pub port: u16,
}

/// One blocked package install site chosen on a `deps_install_blocked` card.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct AllowInstallHostInput {
    pub host: String,
    #[serde(default)]
    pub port: Option<u16>,
    #[serde(default)]
    pub scope: Option<String>,
}

/// One answer to a clarity-check question, sent with `task_respond` accept.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ClarificationAnswer {
    #[serde(rename = "questionId")]
    pub question_id: String,
    pub answer: String,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ReviewComment {
    pub path: String,
    pub line: u32,
    pub body: String,
}

/// One statement ticked in the automation tutorial.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct TutorialTick {
    pub screen: u8,
    pub statement: String,
    pub at: String,
}

/// An operator's answer to an interactive tool approval (decision 15: no session-wide allow).
/// `AllowAlways` / `DenyAlways` remember the decision for the request's command shape in its
/// project; tammad refuses them for a request it cannot remember.
#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalDecisionChoice {
    AllowOnce,
    Deny,
    AllowAlways,
    DenyAlways,
}

impl ApprovalDecisionChoice {
    fn wire(self) -> &'static str {
        match self {
            ApprovalDecisionChoice::AllowOnce => "allow_once",
            ApprovalDecisionChoice::Deny => "deny",
            ApprovalDecisionChoice::AllowAlways => "allow_always",
            ApprovalDecisionChoice::DenyAlways => "deny_always",
        }
    }
}

/// Bounds of a streaming turn's steering / input text.
const MAX_TURN_INPUT: usize = 64 * 1024;
const MAX_STEER: usize = 16 * 1024;

/// One environment label from Settings (the environment access floor).
#[derive(Debug, Clone, Deserialize, serde::Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct EnvironmentLabel {
    kind: String,
    name: String,
    environment: String,
    #[serde(default)]
    read_only_role: bool,
    #[serde(default)]
    redacting: bool,
}

const MAX_ENV_LABELS: usize = 2000;

fn environment_labels(targets: &[EnvironmentLabel]) -> Result<Value, CommandError> {
    if targets.len() > MAX_ENV_LABELS {
        return Err(bad(format!(
            "at most {MAX_ENV_LABELS} targets can be labeled"
        )));
    }
    targets
        .iter()
        .map(|t| {
            if !matches!(t.kind.as_str(), "connector" | "ssh" | "kube" | "db") {
                return Err(bad("unknown target kind"));
            }
            if !matches!(
                t.environment.as_str(),
                "local" | "dev" | "qa" | "staging" | "prod"
            ) {
                return Err(bad("unknown environment"));
            }
            let name = t.name.trim();
            if name.is_empty() || name.len() > 256 || name.chars().any(char::is_control) {
                return Err(bad("each target name must be 1-256 characters"));
            }
            Ok(json!({
                "kind": t.kind,
                "name": name,
                "environment": t.environment,
                "read_only_role": t.read_only_role,
                "redacting": t.redacting,
            }))
        })
        .collect::<Result<Vec<_>, _>>()
        .map(Value::Array)
}

/// The complete set of operations the desktop may run against tammad.
#[derive(Debug, Clone, Deserialize, serde::Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SettingsRoleModels {
    allow: Vec<String>,
    deny: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, serde::Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SettingsEntry {
    instance_id: String,
    model: String,
}

/// The account and model chosen in the message box for one chat turn. An empty `model` is the
/// account's own default.
#[derive(Debug, Clone, Deserialize, serde::Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ChatModelPick {
    instance_id: String,
    #[serde(default)]
    model: String,
}

/// Reasoning options chosen with a model for one chat turn. tammad checks each against what
/// the model supports; the host bounds the shape.
#[derive(Debug, Clone, Deserialize, serde::Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ChatTurnOptions {
    #[serde(default)]
    reasoning_effort: Option<String>,
    #[serde(default)]
    fast_mode: Option<bool>,
}

/// A model id or option level from the WebView: a short printable token without spaces.
fn token(field: &str, v: &str, max: usize) -> Result<String, CommandError> {
    let t = v.trim();
    if t.is_empty() || t.len() > max || t.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(bad(format!(
            "{field} must be 1-{max} characters without spaces"
        )));
    }
    Ok(t.to_owned())
}

/// A model id, which may be empty (the account's default).
fn model_id(field: &str, v: &str) -> Result<String, CommandError> {
    if v.is_empty() {
        return Ok(String::new());
    }
    token(field, v, 200)
}

fn chat_pick(pick: &Option<ChatModelPick>) -> Result<Option<Value>, CommandError> {
    pick.as_ref()
        .map(|p| {
            Ok(json!({
                "instance_id": id("instance_id", &p.instance_id)?,
                "model": model_id("model", &p.model)?,
            }))
        })
        .transpose()
}

fn chat_options(options: &Option<ChatTurnOptions>) -> Result<Option<Value>, CommandError> {
    options
        .as_ref()
        .map(|o| {
            let effort = o
                .reasoning_effort
                .as_deref()
                .map(|e| token("reasoning_effort", e, 32))
                .transpose()?;
            if effort.is_none() && o.fast_mode.is_none() {
                return Err(bad("choose a reasoning effort or fast mode"));
            }
            Ok(json!({
                "reasoning_effort": effort,
                "fast_mode": o.fast_mode,
            }))
        })
        .transpose()
}

/// One kind of work's ranking (Settings → AI accounts → Roles).
#[derive(Debug, Clone, Deserialize, serde::Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct RoleRanking {
    pub role: String,
    pub entries: Vec<SettingsEntry>,
    /// The role's allow / deny rules; omitted keeps the rules already saved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rules: Option<SettingsRoleModels>,
}

/// The shared local flow that finds a project's repositories (`tamma_workflows::shared_flows`).
const REPOS_DISCOVER_FLOW: &str = "project.repos.discover";
/// What the id of a start kept until its flow arrives starts with.
const HELD_PREFIX: &str = "held-";
/// The triggers Desktop fires it with (`tamma_workflows::shared_flows::trigger`).
const REPOS_DISCOVER_TRIGGERS: [&str; 2] = ["project-opened", "person-request"];

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum DaemonOp {
    OrcApproveStart {
        project_id: String,
        proposal_id: String,
        /// The test command as the person left or edited it on the start card.
        #[serde(default)]
        test_command: Option<String>,
        /// The lint command as the person left or edited it on the start card (empty: declined).
        #[serde(default)]
        lint_command: Option<String>,
    },
    OrcDismissStart {
        project_id: String,
        proposal_id: String,
    },
    OrcStartProposal {
        project_id: String,
        proposal_id: String,
    },
    WorkflowStatus {
        workflow_id: String,
    },
    /// Which nested repositories hold back a finished run (`workflow.nested_changes`): local only.
    WorkflowNestedChanges {
        workflow_id: String,
    },
    /// The Overview's status: a `status-answer` run's sourced claims (`workflow.status_answer`).
    WorkflowStatusAnswer {
        project_id: String,
    },
    /// Where a run's time went, from the event store (`workflow.timing`).
    WorkflowTiming {
        workflow_id: String,
    },
    /// Cancels a work run (`workflow.cancel`): work waiting for a flow the store turned off,
    /// or for a store it cannot read, can only be cancelled.
    WorkflowCancel {
        workflow_id: String,
    },
    /// Reads `blocks.v1` readiness and piece support (`blocks_v1.status`).
    BlocksV1Status {},
    /// Starts a `blocks.v1` run (`blocks_v1.start`).
    BlocksV1Start {
        flow: String,
        work_key: String,
        #[serde(default)]
        computer: Option<String>,
        #[serde(default)]
        run_id: Option<String>,
        #[serde(default)]
        inputs: Option<Value>,
        #[serde(default)]
        project_id: Option<String>,
        #[serde(default)]
        run_folder: Option<String>,
    },
    /// Records a person's button click on a daemon-owned `blocks.v1` card (`blocks_v1.answer`).
    /// The window sends ONLY `card_id`, `button_id`, `tick_checked`, and `words`; the daemon owns
    /// every security-sensitive fact (open card, live work, button meaning, private values).
    BlocksV1Answer {
        card_id: String,
        button_id: String,
        #[serde(default)]
        tick_checked: bool,
        #[serde(default)]
        words: Option<String>,
    },
    /// Sends a message to an open `blocks.v1` run (`blocks_v1.message`).
    BlocksV1Message {
        run_id: String,
        text: String,
    },
    /// Stops a `blocks.v1` run (`blocks_v1.stop`).
    BlocksV1Stop {
        run_id: String,
    },
    /// Applies late-No semantics against the daemon's record of the last answered question
    /// (`blocks_v1.late_no`).
    BlocksV1LateNo {
        run_id: String,
    },
    /// Fetches exact cleaned check text for `(run_id, step_id, version)` (`blocks_v1.check_text`).
    BlocksV1CheckText {
        run_id: String,
        step_id: String,
        version: u32,
    },
    /// Reads the single active daemon-owned open card for `run_id` (`blocks_v1.open_card`).
    BlocksV1OpenCard {
        run_id: String,
    },
    /// Lists `blocks.v1` runs and open cards belonging to the signed-in account (`blocks_v1.list`).
    BlocksV1List {},
    /// Reads the local end-report payload for `run_id` (`blocks_v1.report`).
    BlocksV1Report {
        run_id: String,
    },
    /// Marks the end report for `run_id` as seen by the person (`blocks_v1.report_seen`).
    BlocksV1ReportSeen {
        run_id: String,
    },
    /// Reads the explicit project-level setting for letting the same model check in a fresh start
    /// (`blocks_v1.project_who_checks_get`).
    BlocksV1ProjectWhoChecksGet {
        project_id: String,
    },
    /// Sets or revokes the explicit project-level setting for letting the same model check in a
    /// fresh start (`blocks_v1.project_who_checks_set`).
    BlocksV1ProjectWhoChecksSet {
        project_id: String,
        allow_same_model_fresh: bool,
    },
    WorkflowResume {
        workflow_id: String,
        #[serde(default)]
        force_retest: bool,
        #[serde(default)]
        wait: Option<bool>,
    },
    OrcChat {
        command_id: Option<String>,
        project_id: String,
        #[serde(default)]
        text: String,
        #[serde(default)]
        attachments: Vec<ChatAttachment>,
        /// The account and model chosen in the message box for this one turn.
        #[serde(default)]
        model: Option<ChatModelPick>,
        #[serde(default)]
        options: Option<ChatTurnOptions>,
    },
    /// A chat message stored in the project's queue at once; Tamma reads it next.
    OrcQueueEnqueue {
        command_id: Option<String>,
        project_id: String,
        #[serde(default)]
        text: String,
        #[serde(default)]
        attachments: Vec<ChatAttachment>,
        #[serde(default)]
        model: Option<ChatModelPick>,
        #[serde(default)]
        options: Option<ChatTurnOptions>,
    },
    OrcQueueEdit {
        project_id: String,
        queue_id: String,
        #[serde(default)]
        text: String,
        /// What the queue's list said there was to see when the edit box opened.
        #[serde(default)]
        seen: Option<String>,
    },
    OrcQueueRemove {
        project_id: String,
        queue_id: String,
    },
    OrcQueueSendAgain {
        project_id: String,
        queue_id: String,
    },
    /// The person has a paused queue read on now.
    OrcQueueResume {
        project_id: String,
    },
    OrcQueueList {
        project_id: String,
    },
    OrcPeerSend {
        message_id: Option<String>,
        from_project_id: String,
        to_project_id: String,
        to_device_id: Option<String>,
        to_computer: Option<String>,
        text: String,
        metadata: Option<Value>,
        timeout_ms: Option<u64>,
        wake: Option<bool>,
    },
    OrcPeerStatus {
        project_id: String,
        message_id: String,
    },
    OrcPeerMessages {
        project_id: String,
        limit: Option<u32>,
    },
    OrcPeerWake {
        project_id: String,
        message_id: Option<String>,
    },
    OrcPeerReply {
        project_id: String,
        message_id: String,
        text: String,
        metadata: Option<Value>,
    },
    OrcPeerRetryOffline {
        force: Option<bool>,
    },
    ThreadSend {
        thread_id: String,
        text: String,
    },
    OrcSteerMirror {
        project_id: String,
        sub_thread_id: String,
        text: String,
        source_message_id: Option<String>,
    },
    ProviderTurnList,
    ContextSearch {
        #[serde(default)]
        project_id: Option<String>,
        query: String,
        #[serde(default)]
        all_projects: bool,
        #[serde(default)]
        limit: Option<u32>,
    },
    ContextRecall {
        project_id: String,
        #[serde(default)]
        thread_key: Option<String>,
        #[serde(default = "default_true")]
        include_parent: bool,
        #[serde(default)]
        format: Option<String>,
    },
    ContextReindex {
        #[serde(default)]
        project_id: Option<String>,
    },
    /// `daemon.health.check` (never `deep`, always `quiet`): Desktop reads
    /// `APPROVAL_RECORDS_PENDING` from it.
    DaemonHealthCheck,
    ActivityList {
        project_id: String,
        #[serde(default)]
        run_id: Option<String>,
        #[serde(default)]
        agent: Option<String>,
        #[serde(default)]
        kind: Option<String>,
        #[serde(default)]
        only_tamma: bool,
        #[serde(default)]
        before_seq: Option<String>,
        #[serde(default)]
        limit: Option<u32>,
    },
    ActivityUpdates {
        project_id: String,
        #[serde(default)]
        run_id: Option<String>,
        #[serde(default)]
        agent: Option<String>,
        #[serde(default)]
        kind: Option<String>,
        #[serde(default)]
        only_tamma: bool,
        after_seq: String,
        #[serde(default)]
        limit: Option<u32>,
    },
    ActivityReplay {
        project_id: String,
        run_id: String,
        #[serde(default)]
        through_seq: Option<String>,
    },
    ActivityReplayState {
        project_id: String,
        run_id: String,
        seq: String,
    },
    // -- D5-4 turn-scoped diffs, checkpoints, PR / CI / stacks -----------------
    WorktreeList {
        #[serde(default)]
        repo_path: Option<String>,
        #[serde(default)]
        include_status: Option<bool>,
    },
    WorktreeDepsRetry {
        worktree_id: String,
        #[serde(default)]
        allow_hosts: Option<Vec<WorktreeRetryAllowHost>>,
    },
    DiffPage {
        #[serde(default)]
        checkpoint_id: Option<String>,
        #[serde(default)]
        worktree_id: Option<String>,
        #[serde(default)]
        turn_id: Option<String>,
        #[serde(default)]
        cursor: Option<DiffCursor>,
        #[serde(default)]
        max_rows: Option<u32>,
    },
    CheckpointRestore {
        checkpoint_id: String,
        expected_generation: u64,
    },
    PrRead {
        repo: String,
        number: u64,
        #[serde(default)]
        account_id: Option<String>,
    },
    CiChecks {
        repo: String,
        number: u64,
        #[serde(default)]
        account_id: Option<String>,
    },
    PrReview {
        repo: String,
        number: u64,
        /// The head SHA the reviewer actually read (revision-bound review).
        commit_sha: String,
        body: String,
        #[serde(default)]
        comments: Vec<ReviewComment>,
        #[serde(default)]
        account_id: Option<String>,
        #[serde(default)]
        confirmed: bool,
    },
    StackStatus {
        stack_id: String,
    },
    // -- D5-5 PTY terminals ----------------------------------------------------
    PtyList {},
    PtySpawn {
        #[serde(default)]
        worktree_id: Option<String>,
        #[serde(default)]
        cwd: Option<String>,
        #[serde(default)]
        rows: Option<u16>,
        #[serde(default)]
        cols: Option<u16>,
    },
    PtyRead {
        terminal_id: String,
        #[serde(default)]
        cursor: Option<PtyCursor>,
        #[serde(default)]
        max_bytes: Option<u32>,
    },
    PtyWrite {
        terminal_id: String,
        fence: u64,
        frame: u64,
        data: String,
    },
    PtyResize {
        terminal_id: String,
        fence: u64,
        frame: u64,
        rows: u16,
        cols: u16,
    },
    PtyLeaseAcquire {
        terminal_id: String,
        #[serde(default)]
        takeover: bool,
    },
    PtyLeaseRelease {
        terminal_id: String,
    },
    PtyKill {
        terminal_id: String,
    },
    // -- Usage & Limits ------------------------------------------------------------
    QuotaSnapshot {
        #[serde(default)]
        instance_id: Option<String>,
    },
    #[serde(alias = "provider_quota_probe")]
    QuotaProbe {
        instance_id: String,
        #[serde(default)]
        person: bool,
    },
    /// Try again: is this out-of-usage account back? (One quiet read, or one small request.)
    #[serde(alias = "provider_limits_try_again")]
    LimitsTryAgain {
        instance_id: String,
    },
    // -- Wave 13D provider setup / sign-in / streaming turns ---------------------------
    // Only instance / turn / request ids and operator text cross the webview: sign-in runs
    // the provider's official flow inside the daemon, so no credential is ever sent here.
    ProviderAccountList {
        #[serde(default)]
        include_removed: bool,
    },
    ProviderAccountRegister {
        #[serde(default)]
        account_home: Option<tamma_core::protocol::AccountHome>,
        instance_id: String,
        driver: String,
        #[serde(default)]
        display_name: Option<String>,
        #[serde(default)]
        account: Option<String>,
        #[serde(default)]
        plan: Option<String>,
        #[serde(default)]
        billing: Option<String>,
        #[serde(default)]
        accent_color: Option<String>,
        #[serde(default)]
        enabled: Option<bool>,
        #[serde(default)]
        binary: Option<String>,
        #[serde(default)]
        models: Vec<String>,
        #[serde(default)]
        base_url: Option<String>,
        #[serde(default)]
        credential: Option<ProviderCredentialInput>,
    },
    ProviderAccountUpdate {
        #[serde(default)]
        account_home: Option<tamma_core::protocol::AccountHome>,
        instance_id: String,
        #[serde(default)]
        expected_generation: Option<u64>,
        #[serde(default)]
        display_name: Option<String>,
        #[serde(default)]
        enabled: Option<bool>,
        #[serde(default)]
        accent_color: Option<String>,
        #[serde(default)]
        binary: Option<String>,
        #[serde(default)]
        models: Option<Vec<String>>,
        #[serde(default)]
        default_model: Option<String>,
        /// The context window Tamma assumes for this account's models; 0 clears it.
        #[serde(default)]
        context_tokens: Option<u64>,
    },
    ProviderAcpVerify {
        instance_id: String,
    },
    ProviderAcpAgents,
    ProviderDetect {
        #[serde(default)]
        instance_id: Option<String>,
        #[serde(default)]
        driver: Option<String>,
        #[serde(default)]
        binary: Option<String>,
    },
    /// Reads the tool PATH again ("Check again", or the window coming back to the front).
    ProviderToolsRefresh {
        #[serde(default)]
        force: bool,
    },
    ProviderLoginTerminalStart {
        instance_id: String,
        #[serde(default)]
        rows: Option<u16>,
        #[serde(default)]
        cols: Option<u16>,
    },
    ProviderAccountRemove {
        instance_id: String,
        #[serde(default)]
        expected_generation: Option<u64>,
    },
    ProviderAccountCredentialSet {
        instance_id: String,
        #[serde(default)]
        expected_generation: Option<u64>,
        credential: ProviderCredentialInput,
    },
    /// One of an account's agent variables. A secret value goes to the system keychain.
    ProviderAccountEnvSet {
        instance_id: String,
        #[serde(default)]
        expected_generation: Option<u64>,
        name: String,
        value: AccountEnvValue,
        #[serde(default)]
        secret: bool,
    },
    ProviderAccountEnvRemove {
        instance_id: String,
        #[serde(default)]
        expected_generation: Option<u64>,
        name: String,
    },
    /// Sign-ins already on this computer that an account can use (Settings only).
    ProviderSigninsDetect,
    ProviderAccountSignout {
        instance_id: String,
        #[serde(default)]
        expected_generation: Option<u64>,
    },
    ProviderSetupCheck {
        instance_id: String,
    },
    ProviderLoginStart {
        instance_id: String,
    },
    ProviderLoginStatus {
        #[serde(default)]
        login_id: Option<String>,
        #[serde(default)]
        instance_id: Option<String>,
    },
    ProviderLoginCancel {
        login_id: String,
    },
    /// The code from the Google page, for a pending sign-in that waits for one.
    ProviderLoginSubmitCode {
        login_id: String,
        code: SignInCode,
    },
    /// The installed `agy` version and the newest one listed.
    ProviderAgyVersion {
        instance_id: String,
    },
    /// The installed `agy` version and the newest one listed, read when needed.
    ProviderAgyHint {
        instance_id: String,
    },
    /// Runs `agy update`, because the person pressed **Update agy**.
    ProviderAgyUpdate {
        instance_id: String,
    },
    /// The provider's official install command for its CLI on this computer (shown first).
    ProviderCliInstallPlan {
        driver: String,
    },
    /// Runs that command in a terminal, because the person pressed **Install**.
    ProviderCliInstall {
        driver: String,
        #[serde(default)]
        confirmed: bool,
        #[serde(default)]
        allow_elevation: bool,
        #[serde(default)]
        rows: Option<u16>,
        #[serde(default)]
        cols: Option<u16>,
    },
    /// Downloads, verifies checksum, and installs the official Antigravity or Codex CLI directly.
    ProviderCliInstallDirect {
        driver: String,
        #[serde(default)]
        confirmed: bool,
        #[serde(default)]
        allow_elevation: bool,
    },
    ProviderModelsRefresh {
        instance_id: String,
    },
    ProviderTurnStart {
        workflow_id: String,
        input: String,
        #[serde(default)]
        project_id: Option<String>,
        #[serde(default)]
        role: Option<String>,
        #[serde(default)]
        task: Option<String>,
        #[serde(default)]
        max_output_tokens: Option<u64>,
        #[serde(default)]
        interactive: Option<bool>,
        #[serde(default)]
        approval_timeout_ms: Option<u64>,
    },
    ProviderTurnSteer {
        turn_id: String,
        input: String,
    },
    ProviderTurnCancel {
        turn_id: String,
    },
    ProviderApprovalRespond {
        turn_id: String,
        request_id: String,
        decision: ApprovalDecisionChoice,
        #[serde(default)]
        reason: Option<String>,
    },
    ProviderTurnEvents {
        turn_id: String,
        #[serde(default)]
        after_seq: u64,
        #[serde(default)]
        limit: Option<u32>,
    },
    QuotaRedeem {
        instance_id: String,
        credit_id: String,
        #[serde(default)]
        window_id: Option<String>,
    },
    BudgetStatus {
        #[serde(default)]
        scope: Option<String>,
    },
    /// Per-turn usage and API-equivalent cost totals (`provider.usage.totals`).
    UsageTotals {
        #[serde(default)]
        project_id: Option<String>,
        #[serde(default)]
        run_id: Option<String>,
        #[serde(default)]
        account_id: Option<String>,
        #[serde(default)]
        since_ms: Option<i64>,
        #[serde(default)]
        until_ms: Option<i64>,
        #[serde(default)]
        group_by: Vec<String>,
    },
    /// Compact content-free widget snapshot (`provider.usage.widget`).
    UsageWidget {
        #[serde(default)]
        refresh: bool,
    },
    /// D6-4 manual switch: plan a `ContextHandoff` to the target account (receipted).
    HandoffPlan {
        workflow_id: String,
        target_instance_id: String,
    },
    GovernanceDialGet,
    /// Known targets (connector accounts, SSH hosts, kube contexts, databases) and their
    /// environment labels.
    GovernanceEnvironmentsList,
    /// Replaces every environment label (Desktop only; agents are refused by tammad).
    GovernanceEnvironmentsSet {
        targets: Vec<EnvironmentLabel>,
    },
    GovernanceDialSet {
        value: u8,
        surface: Option<String>,
    },
    /// Active per-account action level overrides.
    GovernanceActionOverrideList,
    /// Set or clear a per-account action level override (Desktop only; tammad refuses agents).
    GovernanceActionOverrideSet {
        action_id: String,
        #[serde(default)]
        level: Option<u8>,
        #[serde(default)]
        acknowledged: Option<String>,
    },
    /// The secret scan's hosts for a project (H6): approved hosts and the caller-info warn and
    /// block lists. Desktop only (tammad refuses agents and the CLI).
    GovernanceHostsList {
        project_id: String,
    },
    /// The person approves a host for the project, from the approval card or Settings.
    GovernanceHostsGrant {
        project_id: String,
        #[serde(default)]
        kind: Option<String>,
        host: String,
        #[serde(default)]
        port: Option<u16>,
        #[serde(default)]
        source_request_id: Option<String>,
    },
    /// The person revokes an approved host.
    GovernanceHostsRevoke {
        project_id: String,
        entry_id: String,
    },
    /// The person takes a site off the warn or block list.
    GovernanceHostsClear {
        project_id: String,
        entry_id: String,
    },
    /// Approved package install sites (TAM-174): defaults + person-added hosts. Desktop only.
    GovernanceInstallHostsList {
        #[serde(default)]
        project_id: Option<String>,
    },
    /// Adds a person-approved package install site (`project` or `computer` scope). Desktop only.
    GovernanceInstallHostsAdd {
        host: String,
        #[serde(default)]
        port: Option<u16>,
        #[serde(default)]
        scope: Option<String>,
        #[serde(default)]
        project_id: Option<String>,
        #[serde(default)]
        allow_private: Option<bool>,
    },
    /// Removes a person-approved package install site. Desktop only.
    GovernanceInstallHostsRemove {
        entry_id: String,
    },
    /// Remembered approval decisions (a project's, or every project's). Desktop only.
    GovernanceMemoryList {
        #[serde(default)]
        project_id: Option<String>,
    },
    /// The person removes a remembered decision; Tamma asks again for that shape.
    GovernanceMemoryRemove {
        entry_id: String,
    },
    /// Settings → Automation → Juice budget: the project's monthly budget, used and remaining.
    GovernanceDesignBudgetGet {
        project_id: String,
    },
    /// The person sets the project's monthly Juice budget in US dollars; 0 turns it off.
    GovernanceDesignBudgetSet {
        project_id: String,
        usd: f64,
    },
    /// Settings → Storage: the last measured sizes (measured in the background).
    StorageReport,
    /// Measure the sizes again, in the background.
    StorageRefresh,
    /// What clearing one row would remove, shown before the person confirms.
    StorageClearPreview {
        section: String,
        row: String,
    },
    /// The person clears one expendable row after seeing its preview: `token` names that
    /// preview, so only what it listed may go.
    StorageClear {
        section: String,
        row: String,
        token: String,
    },
    /// Whether the automation tutorial is finished (nothing runs by itself until it is).
    GovernanceTutorialStatus,
    /// The action levels the tutorial builds its lists from.
    GovernanceTutorialLevels,
    /// The person finished the automation tutorial: the ticks, the tutorial version and the
    /// starting level they chose.
    GovernanceTutorialComplete {
        version: u32,
        level: u8,
        ticks: Vec<TutorialTick>,
    },
    RoutingOrderGet {
        role: String,
        /// The effective order for this project (its own choice, else the global one).
        #[serde(default)]
        project_id: Option<String>,
    },
    /// One project's own Tamma chat model order (a provider chain scoped to the project and
    /// the `orchestrator` role, which outranks the global order for that project only).
    ProjectTammaModelSet {
        project_id: String,
        entries: Vec<SettingsEntry>,
        #[serde(default)]
        expected_revision: Option<u64>,
    },
    /// Each kind of work (role) with its ranked accounts and models, and the suggested order
    /// for roles without one.
    RolesGet {
        #[serde(default)]
        project_id: Option<String>,
    },
    /// Saves one or more roles' rankings.
    RolesSet {
        roles: Vec<RoleRanking>,
        #[serde(default)]
        expected_revision: Option<u64>,
    },
    /// "When one runs out": switching settings only. Never sends rankings, so Roles stays the
    /// only place that orders accounts and models.
    RoutingSwitchingSet {
        threshold: u8,
        within_tier: bool,
        switch_back: bool,
        #[serde(default)]
        expected_revision: Option<u64>,
    },
    /// Whether agent commands may run local servers (on by default, never asked), and what this
    /// computer's sandbox gives them.
    SandboxLocalServerGet,
    /// The person turns local servers on or off (off restores the plain sandbox).
    SandboxLocalServerSet {
        enabled: bool,
    },
    /// Drops a project's own Tamma chat model so it follows the global order again.
    ProjectTammaModelClear {
        project_id: String,
    },
    /// Per-project Tamma state: one project, or every project that has used Tamma.
    TammaStatus {
        #[serde(default)]
        project_id: Option<String>,
    },
    /// The person takes the account Tamma's chat offered when its account ran out of usage
    /// (`provider.routing.switch.accept`; the daemon allows it from Desktop only).
    RoutingSwitchAccept {
        workflow_id: String,
        /// The offer's id: only the offer the person saw is taken.
        offer_id: String,
        instance_id: String,
        #[serde(default)]
        model: Option<String>,
    },
    RoutingSimulate {
        #[serde(default)]
        role: Option<String>,
        /// The project whose own order to dry-run (its own model choice, else the global one).
        #[serde(default)]
        project_id: Option<String>,
        #[serde(default)]
        task_type: Option<String>,
        #[serde(default)]
        phase: Option<String>,
        #[serde(default)]
        estimated_input_tokens: Option<u64>,
    },
    // -- D9-4 thread tree, config studio, legacy import -------------------------
    ProjectAdd {
        drop_token: Option<String>,
        /// A folder path the person typed or pasted, used instead of the dialog.
        #[serde(default)]
        path: Option<TypedFolderPath>,
    },
    ProjectRename {
        project_id: String,
        name: String,
    },
    ProjectRemove {
        project_id: String,
    },
    /// Whether a project's folder has Git now, and its branch.
    ProjectGitStatus {
        project_id: String,
    },
    /// The programs a project's own Git settings name, and the person's answer about them.
    ProjectGitProgramsGet {
        project_id: String,
    },
    /// The person's answer to exactly the question shown (its fingerprint).
    ProjectGitProgramsAnswer {
        project_id: String,
        fingerprint: String,
        #[serde(rename = "use")]
        uses: bool,
    },
    /// A project's repository Claude MCP servers and plugins, and the person's approval state.
    ProjectClaudeExtensionsGet {
        project_id: String,
    },
    /// The person's computer-only approval decision for one exact project MCP server or plugin.
    ProjectClaudeExtensionsAnswer {
        project_id: String,
        entry_id: String,
        digest: String,
        allow: bool,
    },
    /// "Make this a Git repo": `git init` in the project's own folder (`git.init`), the
    /// person's own request.
    ProjectGitInit {
        project_id: String,
    },
    /// A project's recorded repositories, with their folders (local only).
    ProjectReposList {
        project_id: String,
    },
    /// The person adds a repository inside the project folder.
    ProjectReposAdd {
        project_id: String,
        path: String,
    },
    /// The person takes a repository out of the project's list.
    ProjectReposRemove {
        project_id: String,
        name: String,
    },
    /// Looks for the project's repositories again (the shared flow `project.repos.discover`);
    /// the flow decides which triggers start it and when one is skipped.
    ProjectReposDiscover {
        project_id: String,
        trigger: String,
    },
    /// Cancels a start kept until its flow arrives (`held_id` of a `workflow.shared.run`
    /// answer); it never runs. Only a kept start's id is taken: no run is cancelled this way.
    HeldFlowStartCancel {
        workflow_id: String,
    },
    /// Whether a project's Tamma may ask Jev while it reasons (`project.jev_reasoning`).
    ProjectJevReasoningGet {
        project_id: String,
    },
    ProjectJevReasoningSet {
        project_id: String,
        enabled: bool,
    },
    /// The pre-commit secret check: the global switch and each project's state (codes only).
    SecretHookStatus,
    /// "Block secret files in my own commits" for every project.
    SecretHookSet {
        enabled: bool,
    },
    /// One project's own switch; `None` follows the global one again.
    ProjectSecretHookSet {
        project_id: String,
        enabled: Option<bool>,
    },
    /// The latest repository check for a project (enums and counts only).
    RepoHygieneStatus {
        project_id: String,
    },
    /// Runs the repository check (`project-opened` is skipped after a recent run).
    RepoHygieneRun {
        project_id: String,
        trigger: String,
    },
    /// The files behind a check's proposal (local only: never on the remote allowlist).
    RepoHygieneProposal {
        workflow_id: String,
    },
    /// "Keep tracked" for one file of a check.
    RepoHygieneKeep {
        workflow_id: String,
        path: String,
    },
    /// The person replaced the secrets that were in git.
    RepoHygieneReplaced {
        project_id: String,
    },
    ThreadList {
        #[serde(default)]
        project_id: Option<String>,
        #[serde(default)]
        limit: Option<u32>,
    },
    ThreadTree {
        thread_id: String,
    },
    ThreadFork {
        parent_thread_id: String,
        role: String,
        task: String,
    },
    ThreadCancel {
        thread_id: String,
        #[serde(default)]
        reason: Option<String>,
    },
    ThreadMergeBack {
        thread_id: String,
    },
    ConfigResolve {
        #[serde(default)]
        repo_path: Option<String>,
        #[serde(default)]
        toml: bool,
    },
    ConfigLayers {
        #[serde(default)]
        repo_path: Option<String>,
    },
    ConfigValidate {
        content: String,
        #[serde(default)]
        json: bool,
        #[serde(default)]
        repo_path: Option<String>,
    },
    ConfigProvenance {
        path: String,
        #[serde(default)]
        repo_path: Option<String>,
    },
    /// Settings → Automation → Prompts: one page of the SaaS role+action prompts and where each
    /// comes from, without their text; `after` is the page before's `next_after`.
    ConfigPrompts {
        #[serde(default)]
        repo_path: Option<String>,
        #[serde(default)]
        after: Option<String>,
    },
    /// One role+action prompt with its text, for the editor.
    ConfigPrompt {
        role: String,
        action: String,
        #[serde(default)]
        repo_path: Option<String>,
    },
    /// Writes a role+action prompt override: `scope` `user` (default, this computer) or
    /// `project` (with `repo_path`; kept in Tamma's own state, never in the repository).
    ConfigPromptSet {
        role: String,
        action: String,
        body: String,
        #[serde(default)]
        repo_path: Option<String>,
        #[serde(default)]
        scope: Option<String>,
    },
    /// Removes the role+action prompt override at `scope` (same meaning as for set).
    ConfigPromptReset {
        role: String,
        action: String,
        #[serde(default)]
        repo_path: Option<String>,
        #[serde(default)]
        scope: Option<String>,
    },
    ConfigSetLocal {
        path: String,
        value: Value,
        #[serde(default)]
        repo_path: Option<String>,
        #[serde(default)]
        scope: Option<String>,
        #[serde(default)]
        expected_generation: Option<i64>,
    },
    ImportLegacy {
        archive_path: String,
        #[serde(default)]
        dry_run: bool,
    },
    ImportStatus {
        #[serde(default)]
        import_id: Option<String>,
    },
    ImportReauthComplete {
        requirement_id: String,
    },
    // -- D6-3 document lineage / D8-6 connectors, stacks and doc publishing ------
    DocumentGet {
        document_id: String,
    },
    DocumentList {
        #[serde(default)]
        issue_id: Option<String>,
        #[serde(default)]
        workflow_id: Option<String>,
        #[serde(default)]
        document_type: Option<String>,
        #[serde(default)]
        limit: Option<u32>,
    },
    DocumentLineage {
        #[serde(default)]
        document_id: Option<String>,
        #[serde(default)]
        issue_id: Option<String>,
    },
    TaskInbox {
        #[serde(default)]
        state: Option<String>,
        #[serde(default)]
        workflow_id: Option<String>,
        #[serde(default)]
        limit: Option<u32>,
    },
    TaskRespond {
        task_id: String,
        expected_revision: i64,
        #[serde(default)]
        command_id: Option<String>,
        response: String,
        #[serde(default)]
        feedback: Option<String>,
        #[serde(default)]
        reason: Option<String>,
        #[serde(default)]
        wait: Option<bool>,
        /// An agent question's chosen option (`option_{n}`), only with `accept`.
        #[serde(default)]
        choice: Option<String>,
        /// A clarity check's answers (`[{questionId, answer}]`), only with `accept`.
        #[serde(default)]
        answers: Option<Vec<ClarificationAnswer>>,
        /// The test command card: the lint command confirmed with the test command, only
        /// with `accept` or `request_revision`.
        #[serde(default)]
        lint_command: Option<String>,
        /// The pre-start repository confirmation card: `confirm`, `other`, or `local_only`.
        #[serde(default)]
        repo_choice: Option<String>,
        /// The chosen `owner/repo` when `repo_choice == "other"`.
        #[serde(default)]
        repo: Option<String>,
        /// Whether "Work only on this computer" should be remembered for this project.
        #[serde(default)]
        remember_local_only: Option<bool>,
        /// Blocked-host card (`deps_install_blocked`): sites chosen to allow before retrying.
        #[serde(default)]
        allow_install_hosts: Option<Vec<AllowInstallHostInput>>,
        /// Blocked-host card (`deps_install_blocked`): run this one install without protection.
        #[serde(default)]
        run_unconfined: Option<bool>,
    },
    ConnectorAccountList {
        #[serde(default)]
        kind: Option<String>,
    },
    ConnectorAccountBind {
        #[serde(default)]
        account_id: Option<String>,
        kind: String,
        #[serde(default)]
        host: Option<String>,
        #[serde(default)]
        label: Option<String>,
        #[serde(default)]
        credential_kind: Option<String>,
        secret: ConnectorSecretInput,
        #[serde(default)]
        username: Option<String>,
        #[serde(default)]
        scopes: Vec<String>,
        #[serde(default)]
        expected_generation: Option<u64>,
    },
    ConnectorAccountRemove {
        account_id: String,
        #[serde(default)]
        expected_generation: Option<u64>,
    },
    ConnectorAccountResources {
        account_id: String,
    },
    ConnectorProjectRepoConfirm {
        project_id: String,
        #[serde(default)]
        host: Option<String>,
        repo: String,
        #[serde(default)]
        repo_id: Option<u64>,
    },
    ConnectorProjectRepoGet {
        project_id: String,
    },
    ConnectorProjectRepoList,
    ConnectorProjectRepoRemove {
        project_id: String,
    },
    ConnectorProjectLocalOnlySet {
        project_id: String,
        local_only: bool,
    },
    ConnectorProjectLocalOnlyList,
    ConnectorRepoConsentRecord {
        run_id: String,
        #[serde(default)]
        host: Option<String>,
        repo: String,
        action: String,
        access: String,
        decision: String,
    },
    ConnectorAccountStatus {
        account_id: String,
        #[serde(default)]
        probe: bool,
    },
    ConnectorSyncRun {
        resource: String,
        #[serde(default)]
        account_id: Option<String>,
        #[serde(default)]
        project_id: Option<String>,
    },
    ConnectorSyncRemove {
        account_id: String,
        resource: String,
    },
    StackList {
        #[serde(default)]
        repo_path: Option<String>,
    },
    StackMerge {
        stack_id: String,
        #[serde(default)]
        confirmed: bool,
    },
    LinearDocPublish {
        linear_project_id: String,
        document_id: String,
        #[serde(default)]
        account_id: Option<String>,
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        confirmed: bool,
    },
    LinearDocReconcile {
        publication_id: String,
    },
    LawhPublishDocument {
        document: PublishedDocument,
        #[serde(default)]
        project: Option<String>,
    },
    LawhDecisions {
        #[serde(default)]
        workspace: Option<String>,
        #[serde(default)]
        project: Option<String>,
        #[serde(default)]
        page: Option<String>,
        #[serde(default)]
        status: Option<String>,
    },
    LawhInbox {
        #[serde(default)]
        workspace: Option<String>,
    },
    LawhDecisionAnswer {
        decision_id: String,
        revision: i64,
        #[serde(default)]
        option_id: Option<String>,
        #[serde(default)]
        notes: Option<String>,
        expected_seq: i64,
        #[serde(default)]
        idempotency_key: Option<String>,
        #[serde(default)]
        workspace: Option<String>,
    },
    /// Hosted Lawh (Tamma account only): mirror state, the in-app view of a hosted page,
    /// a one-time browser sign-in link, a sync now, and in-app comments.
    LawhHostedStatus {},
    LawhHostedView {
        page: String,
        #[serde(default)]
        project: Option<String>,
        #[serde(default)]
        workspace: Option<String>,
    },
    LawhHostedOpen {
        #[serde(default)]
        page: Option<String>,
        #[serde(default)]
        project: Option<String>,
    },
    LawhHostedSync {},
    /// The account's hosted Lawh opt-in (default off).
    LawhHostedConsent {
        enabled: bool,
    },
    /// Saves everything the hosted workspace holds to the Downloads folder.
    LawhHostedExport {},
    /// Hard-deletes the hosted workspace (or the person's data in it): the UI confirms first.
    LawhHostedDeleteWorkspace {
        #[serde(default)]
        confirmed: bool,
    },
    LawhHostedDeleteAccount {
        #[serde(default)]
        confirmed: bool,
    },
    LawhCommentPost {
        page: String,
        body: String,
        #[serde(default)]
        project: Option<String>,
        #[serde(default)]
        workspace: Option<String>,
        #[serde(default)]
        client_id: Option<String>,
    },
    // -- D11 native consent (kernel-verified; see `native_consent`) --------------
    // Each of these is consent-gated in tammad. The host attaches the consent attestation
    // only when the UI's confirmation flow set `human_confirmed`; otherwise it refuses the
    // call before reading the attestation or touching the daemon.
    ComputerUseLeaseAcquire {
        thread_id: String,
        window_id: u64,
        allowed_actions: Vec<String>,
        #[serde(default)]
        ttl_ms: Option<u64>,
        #[serde(default)]
        human_confirmed: bool,
    },
    ComputerUseModeSet {
        mode: String,
        #[serde(default)]
        human_confirmed: bool,
    },
    ComputerUseHumanInput {
        signal: HumanSignal,
        #[serde(default)]
        human_confirmed: bool,
    },
    ComputerUseReconcile {
        action_id: String,
        #[serde(default)]
        human_confirmed: bool,
    },
    DeviceSessionResume {
        thread_id: String,
        session_id: String,
        #[serde(default)]
        human_confirmed: bool,
    },
    BrowserProfileDelete {
        profile_id: String,
        #[serde(default)]
        human_confirmed: bool,
    },
    // -- Wave 14C Tamma AI (remote workflow Brain) -------------------------------
    // Deliberately no session op: the seat credential never crosses the WebView. Sign-in is
    // the browser device flow below (or `tamma ai login`), run entirely inside tammad.
    // Nor can the WebView re-point the Brain origin (that would aim the daemon's stored seat
    // value at a host of the page's choosing): the URL is set via the CLI or TAMMA_BRAIN_URL.
    BrainStatus {},
    BrainWorkflowConsent {},
    BrainConfigure {
        #[serde(default)]
        tamma_ai_enabled: Option<bool>,
        /// A paid seat's Tamma AI engine: `full` or `lite`.
        #[serde(default)]
        engine: Option<String>,
    },
    BrainDeviceRegister {
        #[serde(default)]
        label: Option<String>,
    },
    BrainDeviceRevoke {
        #[serde(default)]
        device_id: Option<String>,
    },
    /// A server-side playbook id plus issue context — never a workflow definition.
    BrainRunStart {
        workflow_id: String,
        title: String,
        #[serde(default)]
        summary: Option<String>,
        #[serde(default)]
        labels: Option<Vec<String>>,
        #[serde(default)]
        language: Option<String>,
    },
    BrainRunStatus {
        run_id: String,
    },
    BrainRunList {
        #[serde(default)]
        limit: Option<u32>,
    },
    BrainRunCancel {
        run_id: String,
    },
    /// Questions and approvals paused Tamma AI runs wait on (one run, or all when omitted).
    BrainRunPending {
        #[serde(default)]
        run_id: Option<String>,
    },
    /// Answers one wait: ids plus optional answer text, sent to Tamma AI's respond only.
    BrainRunRespond {
        run_id: String,
        wait_id: String,
        choice: String,
        #[serde(default)]
        answer: Option<BrainAnswerInput>,
    },
    // -- Requirements: the stage before planning --------------------------------------
    // Questions in the thread, the person's answers and the requirements document. Answer
    // text goes to tammad only (it never leaves this computer).
    /// Ongoing requirements runs across projects (or one project or thread).
    RequirementsList {
        #[serde(default)]
        project_id: Option<String>,
        #[serde(default)]
        thread_id: Option<String>,
        #[serde(default)]
        open_only: Option<bool>,
    },
    /// One run with its questions, answers, document and held messages.
    RequirementsGet {
        run_id: String,
    },
    /// At startup and when a thread opens: picks open runs up where they stopped.
    RequirementsResume {
        #[serde(default)]
        project_id: Option<String>,
        #[serde(default)]
        thread_id: Option<String>,
        #[serde(default)]
        run_id: Option<String>,
    },
    /// The person's answer at a wait: `answer` (answers and/or a note), `proceed`,
    /// `escalate`, `approve`, or `change` (with the change).
    RequirementsRespond {
        run_id: String,
        wait_id: String,
        choice: String,
        #[serde(default)]
        answers: Vec<RequirementsAnswerInput>,
        #[serde(default)]
        note: Option<BrainAnswerInput>,
        #[serde(default)]
        change: Option<BrainAnswerInput>,
        #[serde(default)]
        command_id: Option<String>,
    },
    /// Where a held chat message goes: `answer` or `new_request`.
    RequirementsRoute {
        run_id: String,
        message_id: String,
        route: String,
    },
    RequirementsCancel {
        run_id: String,
    },
    // -- Debugging and test-first coding (`desktop-debug`, `desktop-coding`) --------------
    // The hunt and the coding run in the thread. Answer text goes to tammad only.
    /// Debug and coding runs across projects (or one project or thread).
    DevrunsList {
        #[serde(default)]
        project_id: Option<String>,
        #[serde(default)]
        thread_id: Option<String>,
        #[serde(default)]
        open_only: Option<bool>,
        #[serde(default)]
        limit: Option<u32>,
    },
    /// One run with its hypotheses, experiments, questions, documents and hand-offs.
    DevrunsGet {
        run_id: String,
    },
    /// At startup and when a thread opens: picks open runs up at the step they were at.
    DevrunsResume {
        #[serde(default)]
        project_id: Option<String>,
        #[serde(default)]
        thread_id: Option<String>,
        #[serde(default)]
        run_id: Option<String>,
    },
    /// The person's answer at a wait: `answer`, `proceed`, `more_info`, `no_repro`,
    /// `escalate` or `abort` (a coding run's `retry` comes only from its finished debug run).
    DevrunsRespond {
        run_id: String,
        wait_id: String,
        choice: String,
        #[serde(default)]
        answers: Vec<RequirementsAnswerInput>,
        #[serde(default)]
        note: Option<BrainAnswerInput>,
        #[serde(default)]
        command_id: Option<String>,
    },
    DevrunsCancel {
        run_id: String,
    },
    /// Runs a held step again once the person has checked the workspace.
    DevrunsRetry {
        run_id: String,
        #[serde(default)]
        command_id: Option<String>,
    },
    // -- Wave 16B one-click browser sign-in --------------------------------------
    // Only an optional label / login id crosses the WebView. tammad holds the device code,
    // seat value and refresh value; responses carry the user code and verification link only.
    BrainLoginStart {
        #[serde(default)]
        label: Option<String>,
    },
    BrainLoginStatus {
        #[serde(default)]
        login_id: Option<String>,
    },
    BrainLoginCancel {
        #[serde(default)]
        login_id: Option<String>,
    },
    BrainLogout {},
    // -- Tamma Desktop GitHub App ---------------------------------------------------
    // The install ticket comes back to tammad's own loopback port; only a typed fallback code
    // crosses the WebView. Answers carry ids, repo names of this computer's projects and
    // plain-English problems, never a ticket or token.
    BrainGithubStatus {},
    BrainGithubConnectStart {},
    BrainGithubConnectCode {
        code: String,
    },
    BrainGithubConnectCancel {},
    BrainGithubDisconnect {},
    BrainGithubSync {},
    // -- Epic D7 mobile companion pairing & device management (tamma-saqr) ------
    SaqrStatus {},
    SaqrHostBundle {},
    RemoteStatus {},
    RemoteConfigGet {},
    RemoteConfigSet {
        lan_enabled: bool,
        #[serde(default)]
        lan_bind: Option<String>,
        #[serde(default)]
        lan_port: Option<u16>,
        relay_enabled: bool,
        #[serde(default)]
        relay_url: Option<String>,
    },
    DevicePairStart {
        #[serde(default)]
        ttl_ms: Option<u64>,
    },
    DevicePairPending {},
    DevicePairApprove {
        request_id: String,
        #[serde(default)]
        sas: Option<String>,
    },
    DevicePairReject {
        request_id: String,
    },
    DeviceList {},
    DeviceRevoke {
        device_id: String,
    },
    DevicePeerConnect {
        uri: String,
        #[serde(default)]
        route: Option<String>,
    },
    DevicePeerComplete {
        pairing_id: String,
        sas: String,
        #[serde(default)]
        label: Option<String>,
    },
    // -- Epic D12 fast structured decisions (TypeSafe Jev keychain RPCs) ---------
    // Write/delete/presence/verify only; there is deliberately no key readback op.
    DecisionKeySet {
        key: DecisionKeyInput,
    },
    DecisionKeyClear {},
    DecisionKeyCheck {},
    DecisionKeyVerify {},
    /// Points the Fast decisions key at a secret kept elsewhere (e.g. 1Password).
    DecisionKeyReference {
        provider: String,
        reference: String,
    },
    // -- Secret references, providers and agent secret requests -------------------
    SecretProvidersList {},
    SecretRequestList {},
    /// Answers a private secret card. The value goes to Tamma and never comes back.
    SecretRequestAnswer {
        request_id: String,
        #[serde(default)]
        value: Option<SecretFieldInput>,
        #[serde(default)]
        provider: Option<String>,
        #[serde(default)]
        reference: Option<String>,
        #[serde(default)]
        approve: bool,
        #[serde(default)]
        decline: bool,
        #[serde(default)]
        add_to_gitignore: bool,
    },
    /// Settings: an account's credential variables ("set" and last 4 only).
    ProviderSecretEnvList {
        instance_id: String,
    },
    ProviderSecretEnvSet {
        instance_id: String,
        name: String,
        #[serde(default)]
        value: Option<SecretFieldInput>,
        #[serde(default)]
        provider: Option<String>,
        #[serde(default)]
        reference: Option<String>,
    },
    ProviderSecretEnvRemove {
        instance_id: String,
        name: String,
    },
    // -- Juice design connector: the person's sign-in only. Design calls are made by the
    // designer role through governed tools, never from the page. There is no key readback op.
    ConnectorJuiceStatus {},
    ConnectorJuiceSignInStart {},
    ConnectorJuiceSignInCancel {},
    ConnectorJuiceKeySet {
        key: JuiceKeyInput,
    },
    ConnectorJuiceSignOut {},
    // -- MCP servers the person adds to Tamma (Settings → Connectors → MCP servers). Secret
    // values go to the daemon, which keeps them as secret references; none is read back.
    McpServersList {},
    McpServerAdd {
        server: McpServerInput,
    },
    McpServerUpdate {
        server: McpServerInput,
    },
    McpServerRemove {
        name: String,
    },
    McpServerSetEnabled {
        name: String,
        enabled: bool,
    },
    /// Adds the servers of a pasted `mcpServers` JSON. Its text may hold keys, so it is
    /// redacted in `Debug` like a typed secret.
    McpServersImport {
        json: SecretFieldInput,
    },
    /// Connects to a server and lists its tools (Settings' Test button).
    McpServerTest {
        name: String,
    },
    McpServerOauthStart {
        name: String,
    },
    McpServerOauthCancel {
        name: String,
    },
    McpServerOauthDisconnect {
        name: String,
    },
}

/// One added MCP server as Settings describes it.
#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct McpServerInput {
    name: String,
    kind: String,
    #[serde(default)]
    enabled: Option<bool>,
    #[serde(default)]
    command: Option<String>,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    env: Vec<McpSlotInput>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    headers: Vec<McpSlotInput>,
    #[serde(default)]
    oauth: bool,
}

/// One environment variable or header: a plain value; a secret typed here; a reference to
/// the person's own keychain item or 1Password item; or (`keep`) the secret already saved.
#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct McpSlotInput {
    name: String,
    #[serde(default)]
    value: Option<SecretFieldInput>,
    #[serde(default)]
    secret: bool,
    #[serde(default)]
    provider: Option<String>,
    #[serde(default)]
    reference: Option<String>,
    #[serde(default)]
    keep: bool,
}

/// The most variables or headers one server may have (the daemon's own caps are lower).
const MAX_MCP_SLOTS: usize = 64;

/// `{NAME: value}` for the daemon: a plain value as text; a secret as `{"value", "secret"}`;
/// a reference as `{"reference": {...}}`; a kept secret as `{"secret": true}`.
fn mcp_slots(field: &str, slots: &[McpSlotInput]) -> Result<Value, CommandError> {
    if slots.len() > MAX_MCP_SLOTS {
        return Err(bad(format!("at most {MAX_MCP_SLOTS} {field}")));
    }
    let mut out = Map::new();
    for slot in slots {
        let name = id(field, &slot.name)?;
        if out.contains_key(&name) {
            return Err(bad(format!("{name} is listed twice")));
        }
        let value = match (&slot.provider, &slot.reference) {
            (Some(_), Some(_)) => json!({
                "reference": secret_input(&None, &slot.provider, &slot.reference)?
            }),
            (None, None) if slot.keep => json!({"secret": true}),
            (None, None) if slot.secret => {
                json!({"value": secret_input(&slot.value, &None, &None)?, "secret": true})
            }
            (None, None) => {
                let v = slot
                    .value
                    .as_ref()
                    .map(|v| v.0.as_str())
                    .unwrap_or_default();
                json!({"value": text(field, v, 8192)?, "secret": false})
            }
            _ => return Err(bad("choose where the secret is kept")),
        };
        out.insert(name, value);
    }
    Ok(Value::Object(out))
}

fn mcp_server(server: &McpServerInput) -> Result<Value, CommandError> {
    let mut m = Map::new();
    m.insert("name".into(), json!(id("name", &server.name)?));
    let kind = server.kind.as_str();
    if !["stdio", "http", "sse"].contains(&kind) {
        return Err(bad("kind must be stdio, http or sse"));
    }
    m.insert("kind".into(), json!(kind));
    if let Some(enabled) = server.enabled {
        m.insert("enabled".into(), json!(enabled));
    }
    if kind == "stdio" {
        let command = server.command.as_deref().unwrap_or_default();
        m.insert(
            "command".into(),
            json!(text("command", command.trim(), 4096)?),
        );
        if server.args.len() > 128 {
            return Err(bad("at most 128 arguments"));
        }
        let args = server
            .args
            .iter()
            .map(|a| text("argument", a, 8192))
            .collect::<Result<Vec<_>, _>>()?;
        m.insert("args".into(), json!(args));
        m.insert(
            "env".into(),
            mcp_slots("environment variables", &server.env)?,
        );
    } else {
        let url = server.url.as_deref().unwrap_or_default();
        m.insert("url".into(), json!(text("url", url.trim(), 2048)?));
        m.insert("headers".into(), mcp_slots("headers", &server.headers)?);
        m.insert("oauth".into(), json!(server.oauth));
    }
    Ok(Value::Object(m))
}

/// A secret typed into a private field. `Debug` never prints it.
#[derive(Clone, Deserialize, PartialEq, Eq)]
#[serde(transparent)]
pub struct SecretFieldInput(String);

impl std::fmt::Debug for SecretFieldInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret([REDACTED])")
    }
}

/// `{provider, reference}`, or the typed value, as the daemon's `SecretInput`.
fn secret_input(
    value: &Option<SecretFieldInput>,
    provider: &Option<String>,
    reference: &Option<String>,
) -> Result<Value, CommandError> {
    match (value, provider, reference) {
        (Some(v), None, None) => {
            if v.0.trim().is_empty() || v.0.len() > 64 * 1024 || v.0.contains('\0') {
                return Err(bad("enter the secret"));
            }
            Ok(json!(v.0))
        }
        (None, Some(p), Some(r)) => Ok(json!({
            "provider": id("provider", p)?,
            "reference": text("reference", r, 1024)?,
        })),
        _ => Err(bad("enter the secret, or choose where it is kept")),
    }
}

/// Redacted wrapper for a Juice API key so Debug logs never leak it.
#[derive(Clone, Deserialize, PartialEq, Eq)]
#[serde(transparent)]
pub struct JuiceKeyInput(String);

impl std::fmt::Debug for JuiceKeyInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("JuiceKey([REDACTED])")
    }
}

/// Redacted wrapper for a TypeSafe decision API key so Debug logs never leak it.
#[derive(Clone, Deserialize, PartialEq, Eq)]
#[serde(transparent)]
pub struct DecisionKeyInput(String);

impl std::fmt::Debug for DecisionKeyInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("DecisionKey([REDACTED])")
    }
}

/// The person's answer to a paused Tamma AI run. `Debug` never prints it.
#[derive(Clone, Deserialize, PartialEq, Eq)]
#[serde(transparent)]
pub struct BrainAnswerInput(String);

impl std::fmt::Debug for BrainAnswerInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("BrainAnswer([REDACTED])")
    }
}

/// One answer to one requirements question. `Debug` never prints the answer.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RequirementsAnswerInput {
    question_id: String,
    answer: BrainAnswerInput,
}

/// Longest answer, note or change to a requirements question (characters).
const MAX_REQUIREMENTS_ANSWER: usize = 8_000;
/// Most answers in one reply.
const MAX_REQUIREMENTS_ANSWERS: usize = 8;

fn requirements_text(field: &str, v: &BrainAnswerInput) -> Result<Option<String>, CommandError> {
    let t = v.0.trim();
    if t.chars().count() > MAX_REQUIREMENTS_ANSWER || t.contains('\0') {
        return Err(bad(format!(
            "{field} must be at most {MAX_REQUIREMENTS_ANSWER} characters"
        )));
    }
    Ok((!t.is_empty()).then(|| t.to_owned()))
}

/// Redacted wrapper for a connector credential so Debug logs and errors never leak it.
#[derive(Clone, Deserialize, PartialEq, Eq)]
#[serde(transparent)]
pub struct ConnectorSecretInput(pub(crate) String);

impl ConnectorSecretInput {
    pub(crate) fn new(secret: String) -> Self {
        Self(secret)
    }
}

impl std::fmt::Debug for ConnectorSecretInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ConnectorSecret([REDACTED])")
    }
}

/// An account variable's value from Settings. `Debug` never prints it (it may be an API key).
#[derive(Clone, Deserialize, PartialEq, Eq)]
#[serde(transparent)]
pub struct AccountEnvValue(pub(crate) String);

impl std::fmt::Debug for AccountEnvValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AccountEnvValue([REDACTED])")
    }
}

/// A folder path typed or pasted in Add project. `Debug` never prints it.
#[derive(Clone, Deserialize, PartialEq, Eq)]
#[serde(transparent)]
pub struct TypedFolderPath(pub(crate) String);

impl std::fmt::Debug for TypedFolderPath {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TypedFolderPath([REDACTED])")
    }
}

/// Turns a typed or pasted folder path into the path the folder dialog would have returned:
/// surrounding whitespace and one pair of quotes are dropped and a leading `~` is the home
/// folder. A relative path is refused. The daemon then checks it exactly as a picked folder.
/// No error repeats the path.
pub fn typed_folder(
    raw: &str,
    home: Option<&std::path::Path>,
) -> Result<std::path::PathBuf, CommandError> {
    let fail = |code: &str, message: &str| CommandError {
        code: code.into(),
        message: message.into(),
        details: None,
    };
    let mut p = raw.trim();
    for q in ['"', '\'', '`'] {
        if p.len() >= 2 && p.starts_with(q) && p.ends_with(q) {
            p = p[1..p.len() - 1].trim();
            break;
        }
    }
    if p.is_empty() {
        return Err(fail("PROJECT.PATH_EMPTY", "Type or paste a folder path"));
    }
    if p.len() > MAX_PATH || p.chars().any(char::is_control) {
        return Err(fail("PROJECT.PATH_INVALID", "That folder path isn't valid"));
    }
    let path = match p.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with(['/', '\\']) => {
            let home = home.ok_or_else(|| {
                fail(
                    "PROJECT.PATH_INVALID",
                    "Tamma couldn't find your home folder",
                )
            })?;
            home.join(rest.trim_start_matches(['/', '\\']))
        }
        _ => std::path::PathBuf::from(p),
    };
    if !path.is_absolute() {
        return Err(fail(
            "PROJECT.PATH_RELATIVE",
            "Type the folder's full path, starting from / or ~, not a relative path",
        ));
    }
    Ok(path)
}

/// A sign-in code pasted in Settings. `Debug` never prints it, and no error repeats it.
#[derive(Clone, Deserialize, PartialEq, Eq)]
#[serde(transparent)]
pub struct SignInCode(pub(crate) String);

impl std::fmt::Debug for SignInCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SignInCode([REDACTED])")
    }
}

/// The longest sign-in code (or code page address) Settings sends.
const MAX_SIGN_IN_CODE: usize = 16 * 1024;

/// An environment variable name: letters, digits and underscores, not starting with a digit.
fn env_name(v: &str) -> Result<String, CommandError> {
    let t = v.trim();
    let valid = !t.is_empty()
        && t.len() <= 128
        && !t.as_bytes()[0].is_ascii_digit()
        && t.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    if !valid {
        return Err(bad(
            "Use letters, digits and underscores for the variable name, starting with a letter or underscore.",
        ));
    }
    Ok(t.to_owned())
}

/// Human / environment signals the Desktop observes (`tamma_computer_use::HumanSignal`).
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(tag = "signal", rename_all = "snake_case", deny_unknown_fields)]
pub enum HumanSignal {
    MouseMoved { x: i32, y: i32 },
    KeyPressed,
    KillSwitch,
    AppRestarted { pid: u32 },
    ScreenLocked,
    ObserverLost,
}

impl HumanSignal {
    fn wire(&self) -> Value {
        match self {
            HumanSignal::MouseMoved { x, y } => json!({"signal": "mouse_moved", "x": x, "y": y}),
            HumanSignal::KeyPressed => json!({"signal": "key_pressed"}),
            HumanSignal::KillSwitch => json!({"signal": "kill_switch"}),
            HumanSignal::AppRestarted { pid } => json!({"signal": "app_restarted", "pid": pid}),
            HumanSignal::ScreenLocked => json!({"signal": "screen_locked"}),
            HumanSignal::ObserverLost => json!({"signal": "observer_lost"}),
        }
    }
}

/// `tamma_computer_use::ActionKind` wire names.
const ACTION_KINDS: [&str; 7] = [
    "inspect",
    "capture",
    "press",
    "set_value",
    "pointer",
    "key",
    "scroll",
];

/// `tamma_computer_use::SafetyMode` wire names.
const SAFETY_MODES: [&str; 3] = [
    "scoped_leases",
    "confirm_each_mutation",
    "isolated_desktop_only",
];

/// Whether an op needs the kernel-verified human consent surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Consent {
    /// Background / agent / ordinary UI op: never reads or carries the attestation.
    NotRequired,
    /// A native-consent op the person explicitly confirmed in the Desktop UI.
    Confirmed,
    /// A native-consent op without `human_confirmed`: refused host-side.
    Unconfirmed,
}

pub fn consent_of(op: &DaemonOp) -> Consent {
    let confirmed = match op {
        DaemonOp::ComputerUseLeaseAcquire {
            human_confirmed, ..
        }
        | DaemonOp::ComputerUseModeSet {
            human_confirmed, ..
        }
        | DaemonOp::ComputerUseHumanInput {
            human_confirmed, ..
        }
        | DaemonOp::ComputerUseReconcile {
            human_confirmed, ..
        }
        | DaemonOp::DeviceSessionResume {
            human_confirmed, ..
        }
        | DaemonOp::BrowserProfileDelete {
            human_confirmed, ..
        } => *human_confirmed,
        _ => return Consent::NotRequired,
    };
    if confirmed {
        Consent::Confirmed
    } else {
        Consent::Unconfirmed
    }
}

/// A typed document handed to the local Reading Room publisher (`lawh.publish_document`).
/// Mirrors `tamma_lawh::publishers::TypedDocument`; the body is bounded, never raw files.
#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PublishedDocument {
    pub document_id: String,
    pub document_type: String,
    #[serde(default = "one")]
    pub schema_version: u32,
    #[serde(default = "one")]
    pub revision: u32,
    pub digest: String,
    #[serde(default)]
    pub title: Option<String>,
    pub body: Value,
}

#[derive(Clone, Deserialize, PartialEq, Eq)]
#[serde(tag = "source", rename_all = "snake_case", deny_unknown_fields)]
pub enum ProviderCredentialInput {
    Inline { value: String },
    Env { var: String },
}

impl std::fmt::Debug for ProviderCredentialInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ProviderCredentialInput::Inline { .. } => f.write_str("Inline([REDACTED])"),
            ProviderCredentialInput::Env { var } => write!(f, "Env({var})"),
        }
    }
}

fn validate_credential(c: &ProviderCredentialInput) -> Result<Value, CommandError> {
    match c {
        ProviderCredentialInput::Inline { value } => {
            let trimmed = value.trim();
            if trimmed.is_empty() || trimmed.len() > 2_048 || trimmed.chars().any(char::is_control)
            {
                return Err(bad("credential value must be 1-2048 printable characters"));
            }
            Ok(json!({ "source": "inline", "value": trimmed }))
        }
        ProviderCredentialInput::Env { var } => {
            let trimmed = var.trim();
            let valid = !trimmed.is_empty()
                && trimmed.len() <= 128
                && trimmed.as_bytes()[0].is_ascii_alphabetic()
                && trimmed
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_');
            if !valid {
                return Err(bad(
                    "credential env var must be a valid environment variable name",
                ));
            }
            Ok(json!({ "source": "env", "var": trimmed }))
        }
    }
}

fn validate_base_url(v: &str) -> Result<String, CommandError> {
    let t = v.trim();
    if t.is_empty()
        || t.len() > 512
        || t.chars().any(|c| c.is_control() || c.is_whitespace())
        || !(t.starts_with("http://") || t.starts_with("https://"))
    {
        return Err(bad("base_url must be a plain http:// or https:// URL"));
    }
    Ok(t.to_owned())
}

fn one() -> u32 {
    1
}

// The values tammad takes for these fields. A contract test in tammad's own workspace
// (`crates/tamma-workflows/tests/shell_contract.rs`) reads these lists from this file and checks
// them against tammad's, so the two can't drift apart again (v0.1.43 refused `dismiss` here).
/// `requirements.route`: where a held chat message goes.
const REQUIREMENTS_ROUTES: &[&str] = &["answer", "new_request", "dismiss"];
/// `requirements.respond`: the choices a requirements wait offers.
const REQUIREMENTS_CHOICES: &[&str] = &["answer", "proceed", "escalate", "approve", "change"];
/// `devruns.respond`: the choices a debug or coding run's wait offers.
const DEVRUNS_CHOICES: &[&str] = &[
    "answer",
    "proceed",
    "more_info",
    "no_repro",
    "escalate",
    "retry",
    "abort",
    "known_issue",
    "known_issue_fix_next",
    "tech_debt",
    "tech_debt_fix_next",
    "restore_red_tests",
    "approve_red_edit",
    "back_to_coding",
    "approve",
    "skip",
    "accept",
    "revise",
];

fn bad(message: impl Into<String>) -> CommandError {
    CommandError {
        code: "DAEMON_OP.INVALID".into(),
        message: message.into(),
        details: None,
    }
}

fn id(field: &str, v: &str) -> Result<String, CommandError> {
    let t = v.trim();
    if t.is_empty() || t.len() > MAX_ID || t.chars().any(char::is_control) {
        return Err(bad(format!(
            "{field} must be 1-{MAX_ID} printable characters"
        )));
    }
    Ok(t.to_owned())
}

/// The provider chain id holding one project's own Tamma chat model.
fn project_tamma_chain(project: &str) -> Result<String, CommandError> {
    let chain = format!("desktop-orchestrator@{project}");
    if chain.len() > 128 {
        return Err(bad("project_id is too long for its own model choice"));
    }
    Ok(chain)
}

fn opt_id(field: &str, v: &Option<String>) -> Result<Option<String>, CommandError> {
    v.as_deref().map(|s| id(field, s)).transpose()
}

fn seq(field: &str, v: &str) -> Result<String, CommandError> {
    let value = id(field, v)?;
    value
        .parse::<tamma_core::Seq>()
        .map_err(|_| bad(format!("{field} must be a valid event sequence")))?;
    Ok(value)
}

fn opt_seq(field: &str, v: &Option<String>) -> Result<Option<String>, CommandError> {
    v.as_deref().map(|s| seq(field, s)).transpose()
}

fn activity_filters(
    m: &mut Map<String, Value>,
    project_id: &str,
    run_id: &Option<String>,
    agent: &Option<String>,
    kind: &Option<String>,
    only_tamma: bool,
) -> Result<(), CommandError> {
    m.insert("project_id".into(), json!(id("project_id", project_id)?));
    put(m, "run_id", opt_id("run_id", run_id)?);
    put(m, "agent", opt_id("agent", agent)?);
    if let Some(kind) = kind.as_deref() {
        if !["all", "decisions", "approvals", "changes", "errors"].contains(&kind) {
            return Err(bad("invalid Activity kind filter"));
        }
        m.insert("kind".into(), json!(kind));
    }
    if only_tamma {
        m.insert("only_tamma".into(), json!(true));
    }
    Ok(())
}

fn device_label(label: &Option<String>) -> Result<Option<String>, CommandError> {
    match label.as_deref().map(str::trim) {
        Some(l) if l.is_empty() || l.chars().count() > 64 || l.chars().any(char::is_control) => {
            Err(bad("label must be 1-64 printable characters"))
        }
        other => Ok(other.map(str::to_owned)),
    }
}

/// Response keys that must never reach the WebView from a `brain.*` method. tammad never
/// sends them; the host strips them anyway (defence in depth).
const BRAIN_SECRET_KEYS: [&str; 4] = ["device_code", "seat_jwt", "refresh_token", "ticket"];

fn scrub_brain_secrets(method: &str, mut v: Value) -> Value {
    fn walk(v: &mut Value) {
        match v {
            Value::Object(m) => {
                m.retain(|k, _| !BRAIN_SECRET_KEYS.contains(&k.as_str()));
                m.values_mut().for_each(walk);
            }
            Value::Array(a) => a.iter_mut().for_each(walk),
            _ => {}
        }
    }
    if method.starts_with("brain.") {
        walk(&mut v);
    }
    v
}

fn text(field: &str, v: &str, max: usize) -> Result<String, CommandError> {
    if v.len() > max || v.contains('\0') {
        return Err(bad(format!("{field} must be at most {max} bytes")));
    }
    Ok(v.to_owned())
}

/// Generous transport-safety cap for chat text; the daemon owns the character limit and
/// returns `CHAT.TEXT.TOO_LONG` with its authoritative `limit` so the UI never disagrees.
const MAX_CHAT_TEXT_TRANSPORT_BYTES: usize = 1 << 20;

/// A chat message's text (`orc.chat`, `orc.queue.enqueue`, `orc.queue.edit`): no NUL, empty
/// only when `allow_empty` is true, and bounded only by a transport ceiling so the daemon can
/// enforce its own character floor and send `CHAT.TEXT.TOO_LONG` with `limit`.
fn chat_text(input: &str, allow_empty: bool) -> Result<String, CommandError> {
    let trimmed = input.trim();
    if (!allow_empty && trimmed.is_empty()) || trimmed.contains('\0') {
        return Err(bad("Message must be non-empty text without NUL bytes"));
    }
    if trimmed.len() > MAX_CHAT_TEXT_TRANSPORT_BYTES {
        return Err(bad(format!(
            "Message exceeds transport limit ({MAX_CHAT_TEXT_TRANSPORT_BYTES} bytes)"
        )));
    }
    Ok(trimmed.to_owned())
}

/// The fields of one chat message (`orc.chat`, `orc.queue.enqueue`): text (which may be
/// empty only beside files), files, command id, and the person's pick for its turn.
fn chat_message(
    m: &mut Map<String, Value>,
    project_id: &str,
    text: &str,
    attachments: &[ChatAttachment],
    command_id: &Option<String>,
    model: &Option<ChatModelPick>,
    options: &Option<ChatTurnOptions>,
) -> Result<(), CommandError> {
    m.insert("project_id".into(), json!(id("project_id", project_id)?));
    let validated_attachments = chat_attachments(attachments)?;
    m.insert(
        "text".into(),
        json!(chat_text(text, validated_attachments.is_some())?),
    );
    put(m, "attachments", validated_attachments);
    m.insert(
        "command_id".into(),
        json!(opt_id("command_id", command_id)?.unwrap_or_else(new_command_id)),
    );
    put(m, "model", chat_pick(model)?);
    put(m, "options", chat_options(options)?);
    Ok(())
}

fn message(input: &str) -> Result<Value, CommandError> {
    let input = input.trim();
    if input.is_empty() || input.chars().count() > 8000 || input.contains('\0') {
        return Err(bad("Message must contain 1 to 8000 characters"));
    }
    Ok(json!(input))
}

fn chat_attachments(items: &[ChatAttachment]) -> Result<Option<Value>, CommandError> {
    if items.is_empty() {
        return Ok(None);
    }
    if items.len() > MAX_CHAT_ATTACHMENTS {
        return Err(bad(format!(
            "At most {MAX_CHAT_ATTACHMENTS} attachments are allowed"
        )));
    }
    let mut total_bytes = 0usize;
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let name = item.name.trim();
        if name.is_empty() || name.chars().count() > MAX_CHAT_ATTACHMENT_NAME || name.contains('\0')
        {
            return Err(bad("Attachment name must contain 1 to 120 characters"));
        }
        if item.content.is_empty() || item.content.contains('\0') {
            return Err(bad("Attachment content must not be empty or contain NUL"));
        }
        if item.content.len() > MAX_CHAT_ATTACHMENT_BYTES {
            return Err(bad(format!(
                "Attachment exceeds {MAX_CHAT_ATTACHMENT_BYTES} bytes"
            )));
        }
        total_bytes = total_bytes.saturating_add(item.content.len());
        if total_bytes > MAX_CHAT_ATTACHMENTS_TOTAL_BYTES {
            return Err(bad(format!(
                "Combined attachments exceed {MAX_CHAT_ATTACHMENTS_TOTAL_BYTES} bytes"
            )));
        }
        let mut entry = json!({
            "name": name,
            "content": item.content,
        });
        if let Some(mime) = item
            .mime_type
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if mime.len() > 100 || mime.contains('\0') {
                return Err(bad("Invalid attachment mime_type"));
            }
            entry["mime_type"] = json!(mime);
        }
        out.push(entry);
    }
    Ok(Some(Value::Array(out)))
}

fn abs_path(field: &str, v: &str) -> Result<String, CommandError> {
    let p = text(field, v.trim(), MAX_PATH)?;
    let absolute = p.starts_with('/') || (p.len() > 2 && p.as_bytes()[1] == b':');
    if !absolute || p.split(['/', '\\']).any(|seg| seg == "..") {
        return Err(bad(format!(
            "{field} must be an absolute path without `..`"
        )));
    }
    Ok(p)
}

/// Where a prompt edit is kept: `user` (this computer) or `project` (needs a project).
fn prompt_scope(
    scope: &Option<String>,
    repo_path: &Option<String>,
) -> Result<Option<&'static str>, CommandError> {
    match scope.as_deref().map(str::trim) {
        None => Ok(None),
        Some("user") => Ok(Some("user")),
        Some("project") if repo_path.is_some() => Ok(Some("project")),
        Some("project") => Err(bad("scope `project` needs repo_path")),
        Some(_) => Err(bad("scope must be `user` or `project`")),
    }
}

/// A `config.prompts` page cursor is a prompt key: `roles/<role>/<action>`, names of at most
/// 64 bytes each.
const MAX_PROMPT_CURSOR: usize = 256;

/// A SaaS prompt role or action name (`senior_developer`, `code-review`, `_system`).
fn prompt_name(field: &str, v: &str) -> Result<String, CommandError> {
    let t = v.trim();
    let ok = !t.is_empty()
        && t.len() <= 64
        && !t.starts_with('-')
        && t.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_');
    if !ok {
        return Err(bad(format!(
            "{field} must be a lower-case prompt name (letters, digits, `-`, `_`)"
        )));
    }
    Ok(t.to_owned())
}

fn opt_path(field: &str, v: &Option<String>) -> Result<Option<String>, CommandError> {
    v.as_deref().map(|s| abs_path(field, s)).transpose()
}

fn repo(v: &str) -> Result<String, CommandError> {
    let t = v.trim();
    let ok = t.split('/').count() == 2
        && t.split('/').all(|s| {
            !s.is_empty()
                && s.len() <= 100
                && s.chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
        });
    if !ok {
        return Err(bad("repo must be `owner/name`"));
    }
    Ok(t.to_owned())
}

fn sha(v: &str) -> Result<String, CommandError> {
    let t = v.trim();
    if !(7..=64).contains(&t.len()) || !t.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(bad("commit_sha must be a 7-64 character hex SHA"));
    }
    Ok(t.to_ascii_lowercase())
}

/// Inserts `key` only when the value is present (tammad params deny unknown/null noise).
fn put<T: serde::Serialize>(m: &mut Map<String, Value>, key: &str, v: Option<T>) {
    if let Some(v) = v {
        m.insert(key.to_owned(), json!(v));
    }
}

/// The 18 typed document kinds (`@tamma/document-contracts` registry + local `work-brief`).
pub const DOCUMENT_TYPES: [&str; 18] = [
    "findings",
    "ambiguity-assessment",
    "clarification",
    "decomposition",
    "plan",
    "design",
    "review",
    "triage-decision",
    "diagnosis",
    "test-spec",
    "acceptance-criteria",
    "backlog-ordering",
    "sprint-plan",
    "test-plan",
    "threat-model",
    "ux-spec",
    "prose",
    "work-brief",
];

const CONNECTOR_KINDS: [&str; 6] = [
    "github",
    "gitlab",
    "gitea",
    "linear",
    "jira",
    "github_projects",
];

const CONNECTOR_BIND_KINDS: [&str; 5] = ["github", "gitlab", "gitea", "linear", "jira"];
const MAX_CONNECTOR_SECRET: usize = 16 * 1024;
const MAX_CONNECTOR_SCOPES: usize = 32;

fn document_type(v: &str) -> Result<String, CommandError> {
    let t = v.trim();
    if !DOCUMENT_TYPES.contains(&t) {
        return Err(bad(
            "document_type must be one of the 18 typed document kinds",
        ));
    }
    Ok(t.to_owned())
}

fn digest(v: &str) -> Result<String, CommandError> {
    let t = v.trim().strip_prefix("sha256:").unwrap_or(v.trim());
    if t.len() != 64 || !t.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(bad("digest must be a SHA-256 hex digest"));
    }
    Ok(v.trim().to_ascii_lowercase())
}

/// Forge resources carry a slash-delimited repository path, including GitLab subgroups.
fn resource(v: &str) -> Result<String, CommandError> {
    let t = v.trim();
    if let Some(path) = t.strip_prefix("repo:") {
        let valid = path.len() <= 256
            && path.contains('/')
            && path.split('/').all(|part| {
                !matches!(part, "" | "." | "..")
                    && part
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
            });
        return if valid {
            Ok(t.to_owned())
        } else {
            Err(bad("invalid repository sync selector"))
        };
    }
    let ok = !t.is_empty()
        && t.len() <= MAX_ID
        && t.chars()
            .all(|c| c.is_ascii_alphanumeric() || ":_-.".contains(c));
    if !ok {
        return Err(bad("resource must be a connector sync selector"));
    }
    Ok(t.to_owned())
}

/// Maps one op to its fixed tammad method and validated params.
pub fn plan(op: &DaemonOp) -> Result<(&'static str, Value), CommandError> {
    let mut m = Map::new();
    let method = match op {
        DaemonOp::WorkflowStatus { workflow_id } => {
            m.insert("workflow_id".into(), json!(id("workflow_id", workflow_id)?));
            "workflow.status"
        }
        DaemonOp::WorkflowNestedChanges { workflow_id } => {
            m.insert("workflow_id".into(), json!(id("workflow_id", workflow_id)?));
            "workflow.nested_changes"
        }
        DaemonOp::WorkflowStatusAnswer { project_id } => {
            m.insert("project_id".into(), json!(id("project_id", project_id)?));
            "workflow.status_answer"
        }
        DaemonOp::WorkflowTiming { workflow_id } => {
            m.insert("workflow_id".into(), json!(id("workflow_id", workflow_id)?));
            "workflow.timing"
        }
        DaemonOp::WorkflowCancel { workflow_id } => {
            m.insert("workflow_id".into(), json!(id("workflow_id", workflow_id)?));
            "workflow.cancel"
        }
        DaemonOp::BlocksV1Status {} => "blocks_v1.status",
        DaemonOp::BlocksV1Start {
            flow,
            work_key,
            computer,
            run_id,
            inputs,
            project_id,
            run_folder,
        } => {
            m.insert("flow".into(), json!(id("flow", flow)?));
            m.insert("work_key".into(), json!(id("work_key", work_key)?));
            if let Some(c) = computer {
                m.insert("computer".into(), json!(id("computer", c)?));
            }
            if let Some(r) = run_id {
                m.insert("run_id".into(), json!(id("run_id", r)?));
            }
            if let Some(inp) = inputs {
                m.insert("inputs".into(), inp.clone());
            }
            if let Some(pid) = project_id {
                m.insert("project_id".into(), json!(id("project_id", pid)?));
            }
            if let Some(rf) = run_folder {
                m.insert(
                    "run_folder".into(),
                    json!(text("run_folder", rf, MAX_PATH)?),
                );
            }
            "blocks_v1.start"
        }
        DaemonOp::BlocksV1Answer {
            card_id,
            button_id,
            tick_checked,
            words,
        } => {
            m.insert("card_id".into(), json!(id("card_id", card_id)?));
            m.insert("button_id".into(), json!(id("button_id", button_id)?));
            m.insert("tick_checked".into(), json!(tick_checked));
            if let Some(w) = words {
                m.insert("words".into(), json!(w));
            }
            "blocks_v1.answer"
        }
        DaemonOp::BlocksV1Message { run_id, text: msg } => {
            m.insert("run_id".into(), json!(id("run_id", run_id)?));
            m.insert("text".into(), json!(text("text", msg, MAX_BODY)?));
            "blocks_v1.message"
        }
        DaemonOp::BlocksV1Stop { run_id } => {
            m.insert("run_id".into(), json!(id("run_id", run_id)?));
            "blocks_v1.stop"
        }
        DaemonOp::BlocksV1LateNo { run_id } => {
            m.insert("run_id".into(), json!(id("run_id", run_id)?));
            "blocks_v1.late_no"
        }
        DaemonOp::BlocksV1CheckText {
            run_id,
            step_id,
            version,
        } => {
            m.insert("run_id".into(), json!(id("run_id", run_id)?));
            m.insert("step_id".into(), json!(id("step_id", step_id)?));
            m.insert("version".into(), json!(version));
            "blocks_v1.check_text"
        }
        DaemonOp::BlocksV1OpenCard { run_id } => {
            m.insert("run_id".into(), json!(id("run_id", run_id)?));
            "blocks_v1.open_card"
        }
        DaemonOp::BlocksV1List {} => "blocks_v1.list",
        DaemonOp::BlocksV1Report { run_id } => {
            m.insert("run_id".into(), json!(id("run_id", run_id)?));
            "blocks_v1.report"
        }
        DaemonOp::BlocksV1ReportSeen { run_id } => {
            m.insert("run_id".into(), json!(id("run_id", run_id)?));
            "blocks_v1.report_seen"
        }
        DaemonOp::BlocksV1ProjectWhoChecksGet { project_id } => {
            m.insert("project_id".into(), json!(id("project_id", project_id)?));
            "blocks_v1.project_who_checks_get"
        }
        DaemonOp::BlocksV1ProjectWhoChecksSet {
            project_id,
            allow_same_model_fresh,
        } => {
            m.insert("project_id".into(), json!(id("project_id", project_id)?));
            m.insert(
                "allow_same_model_fresh".into(),
                json!(*allow_same_model_fresh),
            );
            "blocks_v1.project_who_checks_set"
        }
        DaemonOp::WorkflowResume {
            workflow_id,
            force_retest,
            wait,
        } => {
            m.insert("workflow_id".into(), json!(id("workflow_id", workflow_id)?));
            if *force_retest {
                m.insert("force_retest".into(), json!(true));
            }
            put(&mut m, "wait", *wait);
            "workflow.resume"
        }
        DaemonOp::OrcApproveStart {
            project_id,
            proposal_id,
            test_command,
            lint_command,
        } => {
            m.insert("project_id".into(), json!(id("project_id", project_id)?));
            m.insert("proposal_id".into(), json!(id("proposal_id", proposal_id)?));
            for (key, command) in [
                ("test_command", test_command),
                ("lint_command", lint_command),
            ] {
                if let Some(command) = command {
                    m.insert(key.into(), json!(text(key, command, MAX_BODY)?));
                }
            }
            "orc.approve_start"
        }
        DaemonOp::OrcDismissStart {
            project_id,
            proposal_id,
        } => {
            m.insert("project_id".into(), json!(id("project_id", project_id)?));
            m.insert("proposal_id".into(), json!(id("proposal_id", proposal_id)?));
            "orc.dismiss_start"
        }
        DaemonOp::OrcStartProposal {
            project_id,
            proposal_id,
        } => {
            m.insert("project_id".into(), json!(id("project_id", project_id)?));
            m.insert("proposal_id".into(), json!(id("proposal_id", proposal_id)?));
            "orc.start_proposal"
        }
        DaemonOp::OrcChat {
            project_id,
            text,
            attachments,
            command_id,
            model,
            options,
        } => {
            chat_message(
                &mut m,
                project_id,
                text,
                attachments,
                command_id,
                model,
                options,
            )?;
            "orc.chat"
        }
        DaemonOp::OrcQueueEnqueue {
            project_id,
            text,
            attachments,
            command_id,
            model,
            options,
        } => {
            chat_message(
                &mut m,
                project_id,
                text,
                attachments,
                command_id,
                model,
                options,
            )?;
            "orc.queue.enqueue"
        }
        DaemonOp::OrcQueueEdit {
            project_id,
            queue_id,
            text,
            seen,
        } => {
            m.insert("project_id".into(), json!(id("project_id", project_id)?));
            m.insert("queue_id".into(), json!(id("queue_id", queue_id)?));
            // A message with files may be left without text; the daemon checks which it is.
            m.insert("text".into(), json!(chat_text(text, true)?));
            if let Some(seen) = seen {
                m.insert("seen".into(), json!(seen));
            }
            "orc.queue.edit"
        }
        DaemonOp::OrcQueueRemove {
            project_id,
            queue_id,
        } => {
            m.insert("project_id".into(), json!(id("project_id", project_id)?));
            m.insert("queue_id".into(), json!(id("queue_id", queue_id)?));
            "orc.queue.remove"
        }
        DaemonOp::OrcQueueSendAgain {
            project_id,
            queue_id,
        } => {
            m.insert("project_id".into(), json!(id("project_id", project_id)?));
            m.insert("queue_id".into(), json!(id("queue_id", queue_id)?));
            "orc.queue.send_again"
        }
        DaemonOp::OrcQueueResume { project_id } => {
            m.insert("project_id".into(), json!(id("project_id", project_id)?));
            "orc.queue.resume"
        }
        DaemonOp::OrcQueueList { project_id } => {
            m.insert("project_id".into(), json!(id("project_id", project_id)?));
            "orc.queue.list"
        }
        DaemonOp::OrcPeerSend {
            message_id,
            from_project_id,
            to_project_id,
            to_device_id,
            to_computer,
            text,
            metadata,
            timeout_ms,
            wake,
        } => {
            m.insert(
                "message_id".into(),
                json!(opt_id("message_id", message_id)?.unwrap_or_else(new_command_id)),
            );
            m.insert(
                "from_project_id".into(),
                json!(id("from_project_id", from_project_id)?),
            );
            m.insert(
                "to_project_id".into(),
                json!(id("to_project_id", to_project_id)?),
            );
            put(
                &mut m,
                "to_device_id",
                opt_id("to_device_id", to_device_id)?,
            );
            if let Some(comp) = to_computer
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                m.insert(
                    "to_computer".into(),
                    json!(comp.chars().take(128).collect::<String>()),
                );
            }
            m.insert("text".into(), message(text)?);
            if let Some(meta) = metadata {
                if !meta.is_object() {
                    return Err(bad("metadata must be a JSON object"));
                }
                m.insert("metadata".into(), meta.clone());
            }
            put(&mut m, "timeout_ms", *timeout_ms);
            put(&mut m, "wake", *wake);
            "orc.peer.send"
        }
        DaemonOp::OrcPeerStatus {
            project_id,
            message_id,
        } => {
            m.insert("project_id".into(), json!(id("project_id", project_id)?));
            m.insert("message_id".into(), json!(id("message_id", message_id)?));
            "orc.peer.status"
        }
        DaemonOp::OrcPeerMessages { project_id, limit } => {
            m.insert("project_id".into(), json!(id("project_id", project_id)?));
            put(&mut m, "limit", limit.map(|l| l.clamp(1, 500)));
            "orc.peer.messages"
        }
        DaemonOp::OrcPeerWake {
            project_id,
            message_id,
        } => {
            m.insert("project_id".into(), json!(id("project_id", project_id)?));
            put(&mut m, "message_id", opt_id("message_id", message_id)?);
            "orc.peer.wake"
        }
        DaemonOp::OrcPeerReply {
            project_id,
            message_id,
            text,
            metadata,
        } => {
            m.insert("project_id".into(), json!(id("project_id", project_id)?));
            m.insert("message_id".into(), json!(id("message_id", message_id)?));
            m.insert("text".into(), message(text)?);
            if let Some(meta) = metadata {
                if !meta.is_object() {
                    return Err(bad("metadata must be a JSON object"));
                }
                m.insert("metadata".into(), meta.clone());
            }
            "orc.peer.reply"
        }
        DaemonOp::OrcPeerRetryOffline { force } => {
            put(&mut m, "force", *force);
            "orc.peer.retry_offline"
        }
        DaemonOp::ThreadSend { thread_id, text } => {
            m.insert("thread_id".into(), json!(id("thread_id", thread_id)?));
            m.insert("text".into(), message(text)?);
            "thread.send"
        }
        DaemonOp::OrcSteerMirror {
            project_id,
            sub_thread_id,
            text,
            source_message_id,
        } => {
            m.insert("project_id".into(), json!(id("project_id", project_id)?));
            m.insert(
                "sub_thread_id".into(),
                json!(id("sub_thread_id", sub_thread_id)?),
            );
            put(
                &mut m,
                "source_message_id",
                opt_id("source_message_id", source_message_id)?,
            );
            m.insert("text".into(), message(text)?);
            m.insert("command_id".into(), json!(new_command_id()));
            "orc.steer_mirror"
        }
        DaemonOp::ProviderTurnList => "provider.turn.list",
        DaemonOp::ContextSearch {
            project_id,
            query,
            all_projects,
            limit,
        } => {
            if query.contains('\0') || query.chars().any(|c| c.is_control() && c != '\t') {
                return Err(bad("query must not contain control characters"));
            }
            put(&mut m, "project_id", opt_id("project_id", project_id)?);
            m.insert(
                "query".into(),
                json!(query.trim().chars().take(500).collect::<String>()),
            );
            m.insert("all_projects".into(), json!(*all_projects));
            put(&mut m, "limit", limit.map(|n| n.clamp(1, 100)));
            "context.search"
        }
        DaemonOp::ContextRecall {
            project_id,
            thread_key,
            include_parent,
            format,
        } => {
            m.insert("project_id".into(), json!(id("project_id", project_id)?));
            if let Some(tk) = thread_key
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if tk.contains('\0') || tk.chars().any(char::is_control) {
                    return Err(bad("thread_key must not contain control characters"));
                }
                m.insert(
                    "thread_key".into(),
                    json!(tk.chars().take(256).collect::<String>()),
                );
            }
            m.insert("include_parent".into(), json!(*include_parent));
            if let Some(fmt) = format
                .as_deref()
                .filter(|f| matches!(*f, "markdown" | "json"))
            {
                m.insert("format".into(), json!(fmt));
            }
            "context.recall"
        }
        DaemonOp::ContextReindex { project_id } => {
            put(&mut m, "project_id", opt_id("project_id", project_id)?);
            "context.reindex"
        }
        DaemonOp::DaemonHealthCheck => {
            // Desktop polls it: report only, never recorded as `DAEMON.HEALTH.DEGRADED`.
            m.insert("quiet".into(), json!(true));
            "daemon.health.check"
        }
        DaemonOp::ActivityList {
            project_id,
            run_id,
            agent,
            kind,
            only_tamma,
            before_seq,
            limit,
        } => {
            activity_filters(&mut m, project_id, run_id, agent, kind, *only_tamma)?;
            put(&mut m, "before_seq", opt_seq("before_seq", before_seq)?);
            put(&mut m, "limit", limit.map(|n| n.clamp(1, 100)));
            "activity.list"
        }
        DaemonOp::ActivityUpdates {
            project_id,
            run_id,
            agent,
            kind,
            only_tamma,
            after_seq,
            limit,
        } => {
            activity_filters(&mut m, project_id, run_id, agent, kind, *only_tamma)?;
            m.insert("after_seq".into(), json!(seq("after_seq", after_seq)?));
            put(&mut m, "limit", limit.map(|n| n.clamp(1, 100)));
            "activity.updates"
        }
        DaemonOp::ActivityReplay {
            project_id,
            run_id,
            through_seq,
        } => {
            m.insert("project_id".into(), json!(id("project_id", project_id)?));
            m.insert("run_id".into(), json!(id("run_id", run_id)?));
            put(&mut m, "through_seq", opt_seq("through_seq", through_seq)?);
            "activity.replay"
        }
        DaemonOp::ActivityReplayState {
            project_id,
            run_id,
            seq: at,
        } => {
            m.insert("project_id".into(), json!(id("project_id", project_id)?));
            m.insert("run_id".into(), json!(id("run_id", run_id)?));
            m.insert("seq".into(), json!(seq("seq", at)?));
            "activity.replay_state"
        }
        DaemonOp::WorktreeList {
            repo_path,
            include_status,
        } => {
            put(&mut m, "repo_path", opt_path("repo_path", repo_path)?);
            put(&mut m, "include_status", *include_status);
            "worktree.list"
        }
        DaemonOp::WorktreeDepsRetry {
            worktree_id,
            allow_hosts,
        } => {
            m.insert("worktree_id".into(), json!(id("worktree_id", worktree_id)?));
            if let Some(hosts) = allow_hosts {
                if hosts.len() > 20 {
                    return Err(bad("allow_hosts may contain at most 20 entries"));
                }
                let mut out = Vec::with_capacity(hosts.len());
                for h in hosts {
                    let host = h.host.trim();
                    if host.is_empty()
                        || host.len() > 260
                        || host
                            .bytes()
                            .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
                    {
                        return Err(bad("allow_hosts entry has an invalid host"));
                    }
                    if h.port == 0 {
                        return Err(bad("allow_hosts entry port must be 1..=65535"));
                    }
                    out.push(json!({"host": host, "port": h.port}));
                }
                m.insert("allow_hosts".into(), Value::Array(out));
            }
            "worktree.deps_retry"
        }
        DaemonOp::DiffPage {
            checkpoint_id,
            worktree_id,
            turn_id,
            cursor,
            max_rows,
        } => {
            let cp = opt_id("checkpoint_id", checkpoint_id)?;
            let wt = opt_id("worktree_id", worktree_id)?;
            let turn = opt_id("turn_id", turn_id)?;
            if cp.is_none() && (wt.is_none() || turn.is_none()) {
                return Err(bad("pass checkpoint_id, or worktree_id and turn_id"));
            }
            put(&mut m, "checkpoint_id", cp);
            put(&mut m, "worktree_id", wt);
            put(&mut m, "turn_id", turn);
            put(
                &mut m,
                "cursor",
                cursor.map(|c| json!({"file": c.file, "hunk": c.hunk, "row": c.row})),
            );
            put(&mut m, "max_rows", max_rows.map(|n| n.clamp(1, 2000)));
            "worktree.diff"
        }
        DaemonOp::CheckpointRestore {
            checkpoint_id,
            expected_generation,
        } => {
            m.insert(
                "checkpoint_id".into(),
                json!(id("checkpoint_id", checkpoint_id)?),
            );
            m.insert("expected_generation".into(), json!(expected_generation));
            "worktree.restore"
        }
        DaemonOp::PrRead {
            repo: r,
            number,
            account_id,
        } => {
            m.insert("repo".into(), json!(repo(r)?));
            m.insert("number".into(), json!(number));
            put(&mut m, "account_id", opt_id("account_id", account_id)?);
            "forge.pr.read"
        }
        DaemonOp::CiChecks {
            repo: r,
            number,
            account_id,
        } => {
            m.insert("repo".into(), json!(repo(r)?));
            m.insert("number".into(), json!(number));
            put(&mut m, "account_id", opt_id("account_id", account_id)?);
            "forge.ci.checks"
        }
        DaemonOp::PrReview {
            repo: r,
            number,
            commit_sha,
            body,
            comments,
            account_id,
            confirmed,
        } => {
            if comments.len() > MAX_COMMENTS {
                return Err(bad(format!("at most {MAX_COMMENTS} inline comments")));
            }
            let comments = comments
                .iter()
                .map(|c| {
                    Ok(json!({
                        "path": text("comment path", c.path.trim(), 1024)?,
                        "line": c.line.max(1),
                        "body": text("comment body", &c.body, MAX_BODY)?,
                    }))
                })
                .collect::<Result<Vec<_>, CommandError>>()?;
            m.insert("repo".into(), json!(repo(r)?));
            m.insert("number".into(), json!(number));
            m.insert("event".into(), json!("comment"));
            m.insert("commit_sha".into(), json!(sha(commit_sha)?));
            m.insert("body".into(), json!(text("body", body, MAX_BODY)?));
            m.insert("comments".into(), json!(comments));
            m.insert("confirmed".into(), json!(confirmed));
            m.insert("command_id".into(), json!(new_command_id()));
            put(&mut m, "account_id", opt_id("account_id", account_id)?);
            "forge.pr.review"
        }
        DaemonOp::StackStatus { stack_id } => {
            m.insert("stack_id".into(), json!(id("stack_id", stack_id)?));
            "stack.status"
        }
        DaemonOp::PtyList {} => "pty.list",
        DaemonOp::PtySpawn {
            worktree_id,
            cwd,
            rows,
            cols,
        } => {
            let wt = opt_id("worktree_id", worktree_id)?;
            let cwd = opt_path("cwd", cwd)?;
            if wt.is_none() && cwd.is_none() {
                return Err(bad("pass worktree_id or cwd"));
            }
            put(&mut m, "worktree_id", wt);
            put(&mut m, "cwd", cwd);
            put(&mut m, "rows", rows.map(|r| r.clamp(2, 500)));
            put(&mut m, "cols", cols.map(|c| c.clamp(2, 1000)));
            "pty.spawn"
        }
        DaemonOp::PtyRead {
            terminal_id,
            cursor,
            max_bytes,
        } => {
            m.insert("terminal_id".into(), json!(id("terminal_id", terminal_id)?));
            if let Some(c) = cursor {
                m.insert(
                    "cursor".into(),
                    json!({"epoch": id("epoch", &c.epoch)?, "offset": c.offset}),
                );
            }
            put(
                &mut m,
                "max_bytes",
                max_bytes.map(|b| b.clamp(1, 256 * 1024)),
            );
            "pty.read"
        }
        DaemonOp::PtyWrite {
            terminal_id,
            fence,
            frame,
            data,
        } => {
            if data.is_empty() {
                return Err(bad("data must not be empty"));
            }
            m.insert("terminal_id".into(), json!(id("terminal_id", terminal_id)?));
            m.insert("fence".into(), json!(fence));
            m.insert("frame".into(), json!(frame));
            m.insert("data".into(), json!(text("data", data, MAX_PTY_WRITE)?));
            "pty.write"
        }
        DaemonOp::PtyResize {
            terminal_id,
            fence,
            frame,
            rows,
            cols,
        } => {
            m.insert("terminal_id".into(), json!(id("terminal_id", terminal_id)?));
            m.insert("fence".into(), json!(fence));
            m.insert("frame".into(), json!(frame));
            m.insert("rows".into(), json!((*rows).clamp(2, 500)));
            m.insert("cols".into(), json!((*cols).clamp(2, 1000)));
            "pty.resize"
        }
        DaemonOp::PtyLeaseAcquire {
            terminal_id,
            takeover,
        } => {
            m.insert("terminal_id".into(), json!(id("terminal_id", terminal_id)?));
            m.insert("takeover".into(), json!(takeover));
            "pty.lease.acquire"
        }
        DaemonOp::PtyLeaseRelease { terminal_id } => {
            m.insert("terminal_id".into(), json!(id("terminal_id", terminal_id)?));
            "pty.lease.release"
        }
        DaemonOp::PtyKill { terminal_id } => {
            m.insert("terminal_id".into(), json!(id("terminal_id", terminal_id)?));
            "pty.kill"
        }
        DaemonOp::QuotaSnapshot { instance_id } => {
            put(&mut m, "instance_id", opt_id("instance_id", instance_id)?);
            "provider.quota.snapshot"
        }
        DaemonOp::QuotaProbe {
            instance_id,
            person,
        } => {
            m.insert("instance_id".into(), json!(id("instance_id", instance_id)?));
            if *person {
                m.insert("person".into(), json!(true));
            }
            "provider.quota.probe"
        }
        DaemonOp::LimitsTryAgain { instance_id } => {
            m.insert("instance_id".into(), json!(id("instance_id", instance_id)?));
            "provider.limits.try_again"
        }
        DaemonOp::ProviderAccountList { include_removed } => {
            if *include_removed {
                m.insert("include_removed".into(), json!(true));
            }
            "provider.account.list"
        }
        DaemonOp::ProviderAccountRegister {
            account_home,
            instance_id,
            driver,
            display_name,
            account,
            plan,
            billing,
            accent_color,
            enabled,
            binary,
            models,
            base_url,
            credential,
        } => {
            m.insert("instance_id".into(), json!(id("instance_id", instance_id)?));
            m.insert("driver".into(), json!(id("driver", driver)?));
            if let Some(mode) = account_home {
                m.insert("account_home".into(), json!(mode));
            }
            put(
                &mut m,
                "display_name",
                display_name
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|s| text("display_name", s, 128))
                    .transpose()?,
            );
            put(
                &mut m,
                "account",
                account
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|s| text("account", s, 128))
                    .transpose()?,
            );
            put(
                &mut m,
                "plan",
                plan.as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|s| text("plan", s, 64))
                    .transpose()?,
            );
            if let Some(b) = billing.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                if !matches!(b, "subscription" | "api" | "local") {
                    return Err(bad("billing must be subscription, api, or local"));
                }
                m.insert("billing".into(), json!(b));
            }
            if let Some(color) = accent_color
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let valid = color.len() == 7
                    && color.starts_with('#')
                    && color.as_bytes()[1..].iter().all(u8::is_ascii_hexdigit);
                if !valid {
                    return Err(bad("accent_color must be `#rrggbb`"));
                }
                m.insert("accent_color".into(), json!(color.to_ascii_lowercase()));
            }
            put(&mut m, "enabled", *enabled);
            if !models.is_empty() {
                if models.len() > 64 {
                    return Err(bad("at most 64 models may be specified"));
                }
                let mut clean = Vec::with_capacity(models.len());
                for model in models {
                    clean.push(id("model", model)?);
                }
                m.insert("models".into(), json!(clean));
            }
            let mut cfg = Map::new();
            if let Some(url) = base_url.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                cfg.insert("base_url".into(), json!(validate_base_url(url)?));
            }
            if let Some(bin) = binary.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                if bin.split(['/', '\\']).any(|seg| seg == "..") {
                    return Err(bad("binary must not contain `..`"));
                }
                cfg.insert("binary".into(), json!(text("binary", bin, 1024)?));
            }
            if !cfg.is_empty() {
                m.insert("config".into(), Value::Object(cfg));
            }
            if let Some(cred) = credential {
                m.insert("credential".into(), validate_credential(cred)?);
            }
            "provider.account.register"
        }
        DaemonOp::ProviderAccountUpdate {
            account_home,
            instance_id,
            expected_generation,
            display_name,
            enabled,
            accent_color,
            binary,
            models,
            default_model,
            context_tokens,
        } => {
            if context_tokens.is_some_and(|w| w > 10_000_000) {
                return Err(bad("context_tokens must be at most 10000000"));
            }
            put(&mut m, "context_tokens", *context_tokens);
            if let Some(mode) = account_home {
                m.insert("account_home".into(), json!(mode));
            }
            m.insert("instance_id".into(), json!(id("instance_id", instance_id)?));
            put(&mut m, "expected_generation", *expected_generation);
            if let Some(model) = default_model {
                m.insert("default_model".into(), json!(model));
            }
            if let Some(name) = display_name {
                m.insert(
                    "display_name".into(),
                    json!(text("display_name", name.trim(), 128)?),
                );
            }
            put(&mut m, "enabled", *enabled);
            if let Some(color) = accent_color {
                let trimmed = color.trim();
                if !trimmed.is_empty() {
                    let valid = trimmed.len() == 7
                        && trimmed.starts_with('#')
                        && trimmed.as_bytes()[1..].iter().all(u8::is_ascii_hexdigit);
                    if !valid {
                        return Err(bad("accent_color must be `#rrggbb` or empty"));
                    }
                }
                m.insert("accent_color".into(), json!(trimmed.to_ascii_lowercase()));
            }
            if let Some(bin) = binary {
                let trimmed = bin.trim();
                if !trimmed.is_empty() {
                    if trimmed.split(['/', '\\']).any(|seg| seg == "..") {
                        return Err(bad("binary must not contain `..`"));
                    }
                    let _ = text("binary", trimmed, 1024)?;
                }
                m.insert("binary".into(), json!(trimmed));
            }
            if let Some(list) = models {
                if list.len() > 256 {
                    return Err(bad("at most 256 models may be specified"));
                }
                let mut clean = Vec::with_capacity(list.len());
                for model in list {
                    clean.push(text("model", model.trim(), 128)?);
                }
                m.insert("models".into(), json!(clean));
            }
            "provider.account.update"
        }
        DaemonOp::ProviderAcpVerify { instance_id } => {
            m.insert("instance_id".into(), json!(id("instance_id", instance_id)?));
            "provider.acp.verify"
        }
        DaemonOp::ProviderAcpAgents => "provider.acp.agents",
        DaemonOp::ProviderDetect {
            instance_id,
            driver,
            binary,
        } => {
            if instance_id.is_none() && driver.is_none() {
                return Err(bad("pass instance_id or driver"));
            }
            put(&mut m, "instance_id", opt_id("instance_id", instance_id)?);
            put(&mut m, "driver", opt_id("driver", driver)?);
            if let Some(bin) = binary.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                if bin.split(['/', '\\']).any(|seg| seg == "..") {
                    return Err(bad("binary must not contain `..`"));
                }
                m.insert("binary".into(), json!(text("binary", bin, 1024)?));
            }
            "provider.detect"
        }
        DaemonOp::ProviderToolsRefresh { force } => {
            m.insert("force".into(), json!(force));
            "provider.tools.refresh"
        }
        DaemonOp::ProviderLoginTerminalStart {
            instance_id,
            rows,
            cols,
        } => {
            m.insert("instance_id".into(), json!(id("instance_id", instance_id)?));
            put(&mut m, "rows", rows.map(|r| r.clamp(4, 200)));
            put(&mut m, "cols", cols.map(|c| c.clamp(20, 500)));
            "provider.account.login.terminal"
        }
        DaemonOp::ProviderAccountRemove {
            instance_id,
            expected_generation,
        } => {
            m.insert("instance_id".into(), json!(id("instance_id", instance_id)?));
            put(&mut m, "expected_generation", *expected_generation);
            "provider.account.remove"
        }
        DaemonOp::ProviderAccountCredentialSet {
            instance_id,
            expected_generation,
            credential,
        } => {
            m.insert("instance_id".into(), json!(id("instance_id", instance_id)?));
            put(&mut m, "expected_generation", *expected_generation);
            m.insert("credential".into(), validate_credential(credential)?);
            "provider.account.credential.set"
        }
        DaemonOp::ProviderAccountEnvSet {
            instance_id,
            expected_generation,
            name,
            value,
            secret,
        } => {
            m.insert("instance_id".into(), json!(id("instance_id", instance_id)?));
            put(&mut m, "expected_generation", *expected_generation);
            m.insert("name".into(), json!(env_name(name)?));
            let max = if *secret { 16 * 1024 } else { 4096 };
            if value.0.len() > max || value.0.contains('\0') {
                return Err(bad(format!(
                    "The value must be at most {max} bytes without NUL characters."
                )));
            }
            m.insert("value".into(), json!(value.0));
            m.insert("secret".into(), json!(secret));
            "provider.account.env.set"
        }
        DaemonOp::ProviderAccountEnvRemove {
            instance_id,
            expected_generation,
            name,
        } => {
            m.insert("instance_id".into(), json!(id("instance_id", instance_id)?));
            put(&mut m, "expected_generation", *expected_generation);
            m.insert("name".into(), json!(env_name(name)?));
            "provider.account.env.remove"
        }
        DaemonOp::ProviderSigninsDetect => {
            // The tool folder variables this app was started with: Tamma never passes them on,
            // but a folder set there is one of the person's sign-ins.
            m.insert(
                "inherited".into(),
                json!(crate::account_env::inherited_tool_folders(
                    &std::env::vars_os().collect::<Vec<_>>()
                )),
            );
            "provider.signins.detect"
        }
        DaemonOp::ProviderAccountSignout {
            instance_id,
            expected_generation,
        } => {
            m.insert("instance_id".into(), json!(id("instance_id", instance_id)?));
            put(&mut m, "expected_generation", *expected_generation);
            "provider.account.signout"
        }
        DaemonOp::ProviderSetupCheck { instance_id } => {
            m.insert("instance_id".into(), json!(id("instance_id", instance_id)?));
            "provider.account.setup.check"
        }
        DaemonOp::ProviderLoginStart { instance_id } => {
            m.insert("instance_id".into(), json!(id("instance_id", instance_id)?));
            "provider.account.login.start"
        }
        DaemonOp::ProviderLoginStatus {
            login_id,
            instance_id,
        } => {
            if login_id.is_none() == instance_id.is_none() {
                return Err(bad("exactly one of login_id or instance_id is required"));
            }
            put(&mut m, "login_id", opt_id("login_id", login_id)?);
            put(&mut m, "instance_id", opt_id("instance_id", instance_id)?);
            "provider.account.login.status"
        }
        DaemonOp::ProviderLoginCancel { login_id } => {
            m.insert("login_id".into(), json!(id("login_id", login_id)?));
            "provider.account.login.cancel"
        }
        DaemonOp::ProviderLoginSubmitCode { login_id, code } => {
            let code = code.0.trim();
            if code.is_empty()
                || code.len() > MAX_SIGN_IN_CODE
                || code.chars().any(char::is_control)
            {
                return Err(bad("Paste the code from the Google page."));
            }
            m.insert("login_id".into(), json!(id("login_id", login_id)?));
            m.insert("code".into(), json!(code));
            "provider.account.login.submit_code"
        }
        DaemonOp::ProviderAgyVersion { instance_id } => {
            m.insert("instance_id".into(), json!(id("instance_id", instance_id)?));
            "provider.account.agy.version"
        }
        DaemonOp::ProviderAgyHint { instance_id } => {
            m.insert("instance_id".into(), json!(id("instance_id", instance_id)?));
            "provider.account.agy.hint"
        }
        DaemonOp::ProviderAgyUpdate { instance_id } => {
            m.insert("instance_id".into(), json!(id("instance_id", instance_id)?));
            "provider.account.agy.update"
        }
        DaemonOp::ProviderCliInstallPlan { driver } => {
            m.insert("driver".into(), json!(id("driver", driver)?));
            "provider.cli.install.plan"
        }
        DaemonOp::ProviderCliInstall {
            driver,
            confirmed,
            allow_elevation,
            rows,
            cols,
        } => {
            m.insert("driver".into(), json!(id("driver", driver)?));
            m.insert("confirmed".into(), json!(confirmed));
            m.insert("allow_elevation".into(), json!(allow_elevation));
            put(&mut m, "rows", rows.map(|r| r.clamp(4, 200)));
            put(&mut m, "cols", cols.map(|c| c.clamp(20, 500)));
            "provider.cli.install"
        }
        DaemonOp::ProviderCliInstallDirect {
            driver,
            confirmed,
            allow_elevation,
        } => {
            m.insert("driver".into(), json!(id("driver", driver)?));
            m.insert("confirmed".into(), json!(confirmed));
            m.insert("allow_elevation".into(), json!(allow_elevation));
            "provider.cli.install.direct"
        }
        DaemonOp::ProviderModelsRefresh { instance_id } => {
            m.insert("instance_id".into(), json!(id("instance_id", instance_id)?));
            "provider.account.models.refresh"
        }
        DaemonOp::ProviderTurnStart {
            workflow_id,
            input,
            project_id,
            role,
            task,
            max_output_tokens,
            interactive,
            approval_timeout_ms,
        } => {
            if input.trim().is_empty() {
                return Err(bad("input must not be empty"));
            }
            m.insert("workflow_id".into(), json!(id("workflow_id", workflow_id)?));
            m.insert("input".into(), json!(text("input", input, MAX_TURN_INPUT)?));
            put(&mut m, "project_id", opt_id("project_id", project_id)?);
            put(&mut m, "role", opt_id("role", role)?);
            put(
                &mut m,
                "task",
                task.as_deref()
                    .map(|t| text("task", t, MAX_BODY))
                    .transpose()?,
            );
            put(&mut m, "max_output_tokens", *max_output_tokens);
            put(&mut m, "interactive", *interactive);
            if let Some(ms) = approval_timeout_ms {
                if !(1_000..=3_600_000).contains(ms) {
                    return Err(bad("approval_timeout_ms must be 1000-3600000"));
                }
                m.insert("approval_timeout_ms".into(), json!(ms));
            }
            "provider.turn.start"
        }
        DaemonOp::ProviderTurnSteer { turn_id, input } => {
            if input.trim().is_empty() {
                return Err(bad("input must not be empty"));
            }
            m.insert("turn_id".into(), json!(id("turn_id", turn_id)?));
            m.insert("input".into(), json!(text("input", input, MAX_STEER)?));
            "provider.turn.steer"
        }
        DaemonOp::ProviderTurnCancel { turn_id } => {
            m.insert("turn_id".into(), json!(id("turn_id", turn_id)?));
            "provider.turn.cancel"
        }
        DaemonOp::ProviderApprovalRespond {
            turn_id,
            request_id,
            decision,
            reason,
        } => {
            m.insert("turn_id".into(), json!(id("turn_id", turn_id)?));
            m.insert("request_id".into(), json!(id("request_id", request_id)?));
            m.insert("decision".into(), json!(decision.wire()));
            put(
                &mut m,
                "reason",
                reason
                    .as_deref()
                    .map(|r| text("reason", r, MAX_DENY_REASON))
                    .transpose()?,
            );
            "provider.turn.approval.respond"
        }
        DaemonOp::ProviderTurnEvents {
            turn_id,
            after_seq,
            limit,
        } => {
            m.insert("turn_id".into(), json!(id("turn_id", turn_id)?));
            m.insert("after_seq".into(), json!(after_seq));
            // No `wait_ms`: the shared daemon link must never park on a long-poll.
            put(&mut m, "limit", limit.map(|l| l.clamp(1, 1_000)));
            "provider.turn.events"
        }
        DaemonOp::QuotaRedeem {
            instance_id,
            credit_id,
            window_id,
        } => {
            m.insert("command_id".into(), json!(new_command_id()));
            m.insert("instance_id".into(), json!(id("instance_id", instance_id)?));
            m.insert("credit_id".into(), json!(id("credit_id", credit_id)?));
            put(&mut m, "window_id", opt_id("window_id", window_id)?);
            "provider.quota.redeem"
        }
        DaemonOp::BudgetStatus { scope } => {
            put(&mut m, "scope", opt_id("scope", scope)?);
            "provider.budget.status"
        }
        DaemonOp::UsageTotals {
            project_id,
            run_id,
            account_id,
            since_ms,
            until_ms,
            group_by,
        } => {
            put(&mut m, "project_id", opt_id("project_id", project_id)?);
            put(&mut m, "run_id", opt_id("run_id", run_id)?);
            put(&mut m, "account_id", opt_id("account_id", account_id)?);
            put(&mut m, "since_ms", *since_ms);
            put(&mut m, "until_ms", *until_ms);
            const DIMENSIONS: &[&str] = &[
                "run", "role", "agent", "account", "project", "model", "day", "week",
            ];
            if group_by.len() > DIMENSIONS.len()
                || group_by.iter().any(|g| !DIMENSIONS.contains(&g.as_str()))
            {
                return Err(bad(
                    "group_by takes run, role, agent, account, project, model, day or week",
                ));
            }
            if !group_by.is_empty() {
                m.insert("group_by".into(), json!(group_by));
            }
            "provider.usage.totals"
        }
        DaemonOp::UsageWidget { refresh } => {
            if *refresh {
                m.insert("refresh".into(), json!(true));
            }
            "provider.usage.widget"
        }
        DaemonOp::HandoffPlan {
            workflow_id,
            target_instance_id,
        } => {
            m.insert("workflow_id".into(), json!(id("workflow_id", workflow_id)?));
            m.insert(
                "target_instance_id".into(),
                json!(id("target_instance_id", target_instance_id)?),
            );
            "provider.handoff.plan"
        }
        DaemonOp::GovernanceDialGet => "governance.dial.get",
        DaemonOp::GovernanceEnvironmentsList => "governance.environments.list",
        DaemonOp::GovernanceEnvironmentsSet { targets } => {
            m.insert("targets".into(), environment_labels(targets)?);
            "governance.environments.set"
        }
        DaemonOp::StorageReport => "storage.report",
        DaemonOp::StorageRefresh => "storage.refresh",
        DaemonOp::StorageClearPreview { section, row } => {
            m.insert("section".into(), json!(id("section", section)?));
            m.insert("row".into(), json!(id("row", row)?));
            "storage.clear.preview"
        }
        DaemonOp::StorageClear {
            section,
            row,
            token,
        } => {
            m.insert("section".into(), json!(id("section", section)?));
            m.insert("row".into(), json!(id("row", row)?));
            m.insert("token".into(), json!(id("token", token)?));
            "storage.clear"
        }
        DaemonOp::GovernanceHostsList { project_id } => {
            m.insert("project_id".into(), json!(id("project_id", project_id)?));
            "governance.hosts.list"
        }
        DaemonOp::GovernanceHostsGrant {
            project_id,
            kind,
            host,
            port,
            source_request_id,
        } => {
            let kind = kind.as_deref().unwrap_or("secret");
            if !matches!(kind, "secret" | "lan") {
                return Err(bad("kind must be secret or lan"));
            }
            let host = host.trim();
            if host.is_empty()
                || host.len() > 253
                || !host
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
            {
                return Err(bad("host must be a host name"));
            }
            if port == &Some(0) {
                return Err(bad("port must be 1-65535"));
            }
            m.insert("project_id".into(), json!(id("project_id", project_id)?));
            m.insert("kind".into(), json!(kind));
            m.insert("host".into(), json!(host.to_ascii_lowercase()));
            put(&mut m, "port", port.map(|p| json!(p)));
            put(
                &mut m,
                "source_request_id",
                opt_id("source_request_id", source_request_id)?,
            );
            "governance.hosts.grant"
        }
        DaemonOp::GovernanceHostsRevoke {
            project_id,
            entry_id,
        } => {
            m.insert("project_id".into(), json!(id("project_id", project_id)?));
            m.insert("entry_id".into(), json!(id("entry_id", entry_id)?));
            "governance.hosts.revoke"
        }
        DaemonOp::GovernanceHostsClear {
            project_id,
            entry_id,
        } => {
            m.insert("project_id".into(), json!(id("project_id", project_id)?));
            m.insert("entry_id".into(), json!(id("entry_id", entry_id)?));
            "governance.hosts.clear"
        }
        DaemonOp::GovernanceInstallHostsList { project_id } => {
            put(&mut m, "project_id", opt_id("project_id", project_id)?);
            "governance.install_hosts.list"
        }
        DaemonOp::GovernanceInstallHostsAdd {
            host,
            port,
            scope,
            project_id,
            allow_private,
        } => {
            let host = host.trim();
            if host.is_empty()
                || host.len() > 260
                || host
                    .bytes()
                    .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
            {
                return Err(bad("host must be 1-260 visible characters"));
            }
            if port == &Some(0) {
                return Err(bad("port must be 1-65535"));
            }
            if let Some(s) = scope.as_deref() {
                if !matches!(s, "project" | "computer") {
                    return Err(bad("scope must be project or computer"));
                }
                m.insert("scope".into(), json!(s));
            }
            m.insert("host".into(), json!(host));
            put(&mut m, "port", port.map(|p| json!(p)));
            put(&mut m, "project_id", opt_id("project_id", project_id)?);
            put(&mut m, "allow_private", allow_private.map(|b| json!(b)));
            "governance.install_hosts.add"
        }
        DaemonOp::GovernanceInstallHostsRemove { entry_id } => {
            m.insert("entry_id".into(), json!(id("entry_id", entry_id)?));
            "governance.install_hosts.remove"
        }
        DaemonOp::GovernanceMemoryList { project_id } => {
            put(&mut m, "project_id", opt_id("project_id", project_id)?);
            "governance.memory.list"
        }
        DaemonOp::GovernanceMemoryRemove { entry_id } => {
            m.insert("entry_id".into(), json!(id("entry_id", entry_id)?));
            "governance.memory.remove"
        }
        DaemonOp::GovernanceDesignBudgetGet { project_id } => {
            m.insert("project_id".into(), json!(id("project_id", project_id)?));
            "governance.design_budget.get"
        }
        DaemonOp::GovernanceDesignBudgetSet { project_id, usd } => {
            if !(0.0..=10_000.0).contains(usd) {
                return Err(bad("usd must be 0 to 10000"));
            }
            m.insert("project_id".into(), json!(id("project_id", project_id)?));
            m.insert("usd".into(), json!(usd));
            "governance.design_budget.set"
        }
        DaemonOp::GovernanceDialSet { value, surface } => {
            if !(0..=100).contains(value) {
                return Err(bad("autonomy must be between 0 and 100"));
            }
            m.insert("value".into(), json!(value));
            put(&mut m, "surface", opt_id("surface", surface)?);
            "governance.dial.set"
        }
        DaemonOp::GovernanceActionOverrideList => "governance.action_override.list",
        DaemonOp::GovernanceActionOverrideSet {
            action_id,
            level,
            acknowledged,
        } => {
            m.insert("action_id".into(), json!(id("action_id", action_id)?));
            if let Some(lvl) = level {
                if !(1..=101).contains(lvl) {
                    return Err(bad("level must be between 1 and 101"));
                }
                m.insert("level".into(), json!(lvl));
            } else {
                m.insert("level".into(), Value::Null);
            }
            if let Some(ack) = acknowledged {
                let trimmed = ack.trim();
                if !trimmed.is_empty() {
                    if trimmed.len() > 64 {
                        return Err(bad("acknowledged token too long"));
                    }
                    m.insert("acknowledged".into(), json!(trimmed));
                }
            }
            "governance.action_override.set"
        }
        DaemonOp::GovernanceTutorialStatus => "governance.tutorial.status",
        DaemonOp::GovernanceTutorialLevels => "governance.tutorial.levels",
        DaemonOp::GovernanceTutorialComplete {
            version,
            level,
            ticks,
        } => {
            if !(0..=100).contains(level) {
                return Err(bad("the starting level must be between 0 and 100"));
            }
            if ticks.is_empty() || ticks.len() > 8 {
                return Err(bad("the tutorial needs its ticked statements"));
            }
            let mut checked = Vec::with_capacity(ticks.len());
            for t in ticks {
                checked.push(json!({
                    "screen": t.screen,
                    "statement": id("statement", &t.statement)?,
                    "at": id("at", &t.at)?,
                }));
            }
            m.insert("version".into(), json!(version));
            m.insert("level".into(), json!(level));
            m.insert("ticks".into(), Value::Array(checked));
            "governance.tutorial.complete"
        }
        DaemonOp::RoutingOrderGet { role, project_id } => {
            m.insert("role".into(), json!(id("role", role)?));
            put(&mut m, "project_id", opt_id("project_id", project_id)?);
            "provider.routing.chain.get"
        }
        DaemonOp::ProjectTammaModelSet {
            project_id,
            entries,
            expected_revision,
        } => {
            let project = id("project_id", project_id)?;
            if entries.is_empty() || entries.len() > 64 {
                return Err(bad("choose 1–64 models"));
            }
            m.insert(
                "chain".into(),
                json!({"id": project_tamma_chain(&project)?, "scope": {"role": "orchestrator", "project": project}, "entries": entries}),
            );
            put(&mut m, "expected_revision", *expected_revision);
            "provider.routing.chain.set"
        }
        DaemonOp::RolesGet { project_id } => {
            put(&mut m, "project_id", opt_id("project_id", project_id)?);
            "provider.roles.get"
        }
        DaemonOp::RolesSet {
            roles,
            expected_revision,
        } => {
            // The 15 canonical roles (D15-1); an older name (`chat`, `lead`, `triager`) is refused.
            if roles.is_empty() || roles.len() > CanonicalRole::ALL.len() {
                return Err(bad("choose a ranking for 1-15 roles"));
            }
            for ranking in roles {
                if CanonicalRole::parse(&ranking.role).is_none() {
                    return Err(bad("unknown role"));
                }
                if ranking.entries.is_empty() || ranking.entries.len() > 64 {
                    return Err(bad("choose 1–64 models per role"));
                }
                for entry in &ranking.entries {
                    id("instance_id", &entry.instance_id)?;
                }
                if let Some(rules) = &ranking.rules {
                    if rules.allow.len() + rules.deny.len() > 64
                        || rules
                            .allow
                            .iter()
                            .chain(&rules.deny)
                            .any(|r| r.trim().is_empty() || r.len() > 200)
                    {
                        return Err(bad("invalid allow / deny rules"));
                    }
                }
            }
            m.insert("roles".into(), json!(roles));
            put(&mut m, "expected_revision", *expected_revision);
            "provider.roles.set"
        }
        DaemonOp::RoutingSwitchingSet {
            threshold,
            within_tier,
            switch_back,
            expected_revision,
        } => {
            if !(50..=100).contains(threshold) {
                return Err(bad("invalid threshold"));
            }
            m.insert(
                "mode".into(),
                json!(if *within_tier {
                    "auto_within_tier"
                } else {
                    "auto_any_in_chain"
                }),
            );
            m.insert("preemptive_threshold_pct".into(), json!(threshold));
            m.insert("auto_return_on_recovery".into(), json!(switch_back));
            put(&mut m, "expected_revision", *expected_revision);
            "provider.routing.switching.set"
        }
        DaemonOp::SandboxLocalServerGet => "provider.sandbox.local_server",
        DaemonOp::SandboxLocalServerSet { enabled } => {
            m.insert("enabled".into(), json!(enabled));
            "provider.sandbox.local_server.set"
        }
        DaemonOp::ProjectTammaModelClear { project_id } => {
            let project = id("project_id", project_id)?;
            m.insert("chain_id".into(), json!(project_tamma_chain(&project)?));
            "provider.routing.chain.remove"
        }
        DaemonOp::TammaStatus { project_id } => {
            put(&mut m, "project_id", opt_id("project_id", project_id)?);
            "orc.status"
        }
        DaemonOp::RoutingSwitchAccept {
            workflow_id,
            offer_id,
            instance_id,
            model,
        } => {
            m.insert("workflow_id".into(), json!(id("workflow_id", workflow_id)?));
            m.insert("offer_id".into(), json!(id("offer_id", offer_id)?));
            m.insert("instance_id".into(), json!(id("instance_id", instance_id)?));
            if let Some(model) = model.as_deref().filter(|m| !m.is_empty()) {
                m.insert("model".into(), json!(model_id("model", model)?));
            }
            "provider.routing.switch.accept"
        }
        DaemonOp::RoutingSimulate {
            role,
            project_id,
            task_type,
            phase,
            estimated_input_tokens,
        } => {
            put(&mut m, "role", opt_id("role", role)?);
            put(&mut m, "project_id", opt_id("project_id", project_id)?);
            put(&mut m, "task_type", opt_id("task_type", task_type)?);
            put(&mut m, "phase", opt_id("phase", phase)?);
            put(&mut m, "estimated_input_tokens", *estimated_input_tokens);
            "provider.routing.simulate"
        }
        DaemonOp::ProjectAdd { drop_token, path } => {
            if drop_token.is_some() && path.is_some() {
                return Err(bad(
                    "Add a project from a dropped folder or a typed path, not both",
                ));
            }
            "project.add"
        }
        DaemonOp::ProjectRename { project_id, name } => {
            m.insert("project_id".into(), json!(id("project_id", project_id)?));
            m.insert("name".into(), json!(text("name", name, 200)?));
            "project.rename"
        }
        DaemonOp::ProjectRemove { project_id } => {
            m.insert("project_id".into(), json!(id("project_id", project_id)?));
            "project.remove"
        }
        DaemonOp::ProjectGitStatus { project_id } => {
            m.insert("project_id".into(), json!(id("project_id", project_id)?));
            "project.git_status"
        }
        DaemonOp::ProjectGitProgramsGet { project_id } => {
            m.insert("project_id".into(), json!(id("project_id", project_id)?));
            "project.git_programs.get"
        }
        DaemonOp::ProjectGitProgramsAnswer {
            project_id,
            fingerprint,
            uses,
        } => {
            m.insert("project_id".into(), json!(id("project_id", project_id)?));
            m.insert("fingerprint".into(), json!(id("fingerprint", fingerprint)?));
            m.insert("use".into(), json!(uses));
            "project.git_programs.answer"
        }
        DaemonOp::ProjectClaudeExtensionsGet { project_id } => {
            m.insert("project_id".into(), json!(id("project_id", project_id)?));
            "project.claude_extensions.get"
        }
        DaemonOp::ProjectClaudeExtensionsAnswer {
            project_id,
            entry_id,
            digest,
            allow,
        } => {
            let entry_id = text("entry_id", entry_id, 1024)?;
            if entry_id.trim().is_empty() {
                return Err(bad("entry_id is required"));
            }
            m.insert("project_id".into(), json!(id("project_id", project_id)?));
            m.insert("entry_id".into(), json!(entry_id));
            m.insert("digest".into(), json!(id("digest", digest)?));
            m.insert("allow".into(), json!(allow));
            "project.claude_extensions.answer"
        }
        DaemonOp::ProjectGitInit { project_id } => {
            m.insert("project_id".into(), json!(id("project_id", project_id)?));
            "project.git_init"
        }
        DaemonOp::ProjectReposList { project_id } => {
            m.insert("project_id".into(), json!(id("project_id", project_id)?));
            "project.repos.list"
        }
        DaemonOp::ProjectReposAdd { project_id, path } => {
            m.insert("project_id".into(), json!(id("project_id", project_id)?));
            m.insert("path".into(), json!(text("path", path, 4096)?));
            "project.repos.add"
        }
        DaemonOp::ProjectReposRemove { project_id, name } => {
            m.insert("project_id".into(), json!(id("project_id", project_id)?));
            m.insert("name".into(), json!(text("name", name, 200)?));
            "project.repos.remove"
        }
        DaemonOp::ProjectReposDiscover {
            project_id,
            trigger,
        } => {
            m.insert("project_id".into(), json!(id("project_id", project_id)?));
            if !REPOS_DISCOVER_TRIGGERS.contains(&trigger.as_str()) {
                return Err(bad("trigger must be project-opened or person-request"));
            }
            // The same ask each time for the project and trigger: asked again while the flow
            // downloads, it is the one start kept, never another.
            m.insert(
                "command_id".into(),
                json!(format!("{REPOS_DISCOVER_FLOW}:{trigger}")),
            );
            m.insert("trigger".into(), json!(trigger));
            m.insert("flow_id".into(), json!(REPOS_DISCOVER_FLOW));
            m.insert("wait".into(), json!(true));
            "workflow.shared.run"
        }
        DaemonOp::HeldFlowStartCancel { workflow_id } => {
            if !workflow_id.starts_with(HELD_PREFIX) {
                return Err(bad("workflow_id must name a kept flow start"));
            }
            m.insert("workflow_id".into(), json!(id("workflow_id", workflow_id)?));
            "workflow.cancel"
        }
        DaemonOp::ProjectJevReasoningGet { project_id } => {
            m.insert("project_id".into(), json!(id("project_id", project_id)?));
            "project.jev_reasoning.get"
        }
        DaemonOp::ProjectJevReasoningSet {
            project_id,
            enabled,
        } => {
            m.insert("project_id".into(), json!(id("project_id", project_id)?));
            m.insert("enabled".into(), json!(enabled));
            "project.jev_reasoning.set"
        }
        DaemonOp::SecretHookStatus => "secret_hook.status",
        DaemonOp::SecretHookSet { enabled } => {
            m.insert("enabled".into(), json!(enabled));
            "secret_hook.set"
        }
        DaemonOp::ProjectSecretHookSet {
            project_id,
            enabled,
        } => {
            m.insert("project_id".into(), json!(id("project_id", project_id)?));
            m.insert("enabled".into(), json!(enabled));
            "project.secret_hook.set"
        }
        DaemonOp::RepoHygieneStatus { project_id } => {
            m.insert("project_id".into(), json!(id("project_id", project_id)?));
            "repo.hygiene.status"
        }
        DaemonOp::RepoHygieneRun {
            project_id,
            trigger,
        } => {
            if !matches!(trigger.as_str(), "project-opened" | "chat-request") {
                return Err(bad("trigger must be project-opened or chat-request"));
            }
            m.insert("project_id".into(), json!(id("project_id", project_id)?));
            m.insert("trigger".into(), json!(trigger));
            "repo.hygiene.run"
        }
        DaemonOp::RepoHygieneProposal { workflow_id } => {
            m.insert("workflow_id".into(), json!(id("workflow_id", workflow_id)?));
            "repo.hygiene.proposal"
        }
        DaemonOp::RepoHygieneKeep { workflow_id, path } => {
            m.insert("workflow_id".into(), json!(id("workflow_id", workflow_id)?));
            m.insert("path".into(), json!(text("path", path, 4096)?));
            "repo.hygiene.keep"
        }
        DaemonOp::RepoHygieneReplaced { project_id } => {
            m.insert("project_id".into(), json!(id("project_id", project_id)?));
            "repo.hygiene.replaced"
        }
        DaemonOp::ThreadList { project_id, limit } => {
            put(&mut m, "project_id", opt_id("project_id", project_id)?);
            put(&mut m, "limit", limit.map(|l| l.clamp(1, 500)));
            "thread.list"
        }
        DaemonOp::ThreadTree { thread_id } => {
            m.insert("thread_id".into(), json!(id("thread_id", thread_id)?));
            "thread.tree"
        }
        DaemonOp::ThreadFork {
            parent_thread_id,
            role,
            task,
        } => {
            m.insert(
                "parent_thread_id".into(),
                json!(id("parent_thread_id", parent_thread_id)?),
            );
            m.insert("confirmed".into(), json!(true));
            m.insert("role".into(), json!(id("role", role)?));
            m.insert("task".into(), json!(text("task", task.trim(), MAX_BODY)?));
            m.insert(
                "fork_from".into(),
                json!(id("parent_thread_id", parent_thread_id)?),
            );
            m.insert("command_id".into(), json!(new_command_id()));
            // A fork names a role; the role's ranking picks the account.
            "thread.delegate"
        }
        DaemonOp::ThreadCancel { thread_id, reason } => {
            m.insert("thread_id".into(), json!(id("thread_id", thread_id)?));
            put(
                &mut m,
                "reason",
                reason
                    .as_deref()
                    .map(|r| text("reason", r, 1000))
                    .transpose()?,
            );
            "thread.cancel"
        }
        DaemonOp::ThreadMergeBack { thread_id } => {
            m.insert("thread_id".into(), json!(id("thread_id", thread_id)?));
            "thread.merge_back"
        }
        DaemonOp::ConfigResolve { repo_path, toml } => {
            put(&mut m, "repo_path", opt_path("repo_path", repo_path)?);
            if *toml {
                m.insert("format".into(), json!("toml"));
            }
            "config.resolve"
        }
        DaemonOp::ConfigLayers { repo_path } => {
            put(&mut m, "repo_path", opt_path("repo_path", repo_path)?);
            "config.layers"
        }
        DaemonOp::ConfigValidate {
            content,
            repo_path,
            json,
        } => {
            m.insert(
                "content".into(),
                json!(text("content", content, MAX_CONFIG)?),
            );
            m.insert("format".into(), json!(if *json { "json" } else { "toml" }));
            put(&mut m, "repo_path", opt_path("repo_path", repo_path)?);
            "config.validate"
        }
        DaemonOp::ConfigProvenance { path, repo_path } => {
            let p = path.trim();
            if p.is_empty()
                || p.len() > 256
                || !p
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
            {
                return Err(bad("path must be a dotted config key"));
            }
            m.insert("path".into(), json!(p));
            put(&mut m, "repo_path", opt_path("repo_path", repo_path)?);
            "config.provenance"
        }
        DaemonOp::ConfigPrompts { repo_path, after } => {
            put(&mut m, "repo_path", opt_path("repo_path", repo_path)?);
            put(
                &mut m,
                "after",
                after
                    .as_deref()
                    .map(|a| text("after", a, MAX_PROMPT_CURSOR))
                    .transpose()?,
            );
            "config.prompts"
        }
        DaemonOp::ConfigPrompt {
            role,
            action,
            repo_path,
        } => {
            m.insert("role".into(), json!(prompt_name("role", role)?));
            m.insert("action".into(), json!(prompt_name("action", action)?));
            put(&mut m, "repo_path", opt_path("repo_path", repo_path)?);
            "config.prompt"
        }
        DaemonOp::ConfigPromptSet {
            role,
            action,
            body,
            repo_path,
            scope,
        } => {
            m.insert("role".into(), json!(prompt_name("role", role)?));
            m.insert("action".into(), json!(prompt_name("action", action)?));
            m.insert("body".into(), json!(text("body", body, MAX_CONFIG)?));
            put(&mut m, "repo_path", opt_path("repo_path", repo_path)?);
            put(
                &mut m,
                "scope",
                prompt_scope(scope, repo_path)?.map(str::to_owned),
            );
            "config.prompt_set"
        }
        DaemonOp::ConfigPromptReset {
            role,
            action,
            repo_path,
            scope,
        } => {
            m.insert("role".into(), json!(prompt_name("role", role)?));
            m.insert("action".into(), json!(prompt_name("action", action)?));
            put(&mut m, "repo_path", opt_path("repo_path", repo_path)?);
            put(
                &mut m,
                "scope",
                prompt_scope(scope, repo_path)?.map(str::to_owned),
            );
            "config.prompt_reset"
        }
        DaemonOp::ConfigSetLocal {
            path,
            value,
            repo_path,
            scope,
            expected_generation,
        } => {
            let p = path.trim();
            if p.is_empty()
                || p.len() > 256
                || !p
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
            {
                return Err(bad("path must be a dotted config key"));
            }
            if value.is_null() {
                return Err(bad("value must not be null"));
            }
            m.insert("path".into(), json!(p));
            m.insert("value".into(), value.clone());
            put(&mut m, "repo_path", opt_path("repo_path", repo_path)?);
            if let Some(sc) = scope.as_deref() {
                if sc != "local" && sc != "runtime" {
                    return Err(bad("scope must be `local` or `runtime`"));
                }
                m.insert("scope".into(), json!(sc));
            }
            put(&mut m, "expected_generation", *expected_generation);
            "config.set_local"
        }
        DaemonOp::ImportLegacy {
            archive_path,
            dry_run,
        } => {
            m.insert(
                "archive_path".into(),
                json!(abs_path("archive_path", archive_path)?),
            );
            m.insert("dry_run".into(), json!(dry_run));
            "import.legacy_v1"
        }
        DaemonOp::ImportStatus { import_id } => {
            put(&mut m, "import_id", opt_id("import_id", import_id)?);
            "import.status"
        }
        DaemonOp::ImportReauthComplete { requirement_id } => {
            m.insert(
                "requirement_id".into(),
                json!(id("requirement_id", requirement_id)?),
            );
            "import.reauth.complete"
        }
        DaemonOp::DocumentGet { document_id } => {
            m.insert("document_id".into(), json!(id("document_id", document_id)?));
            "document.get"
        }
        DaemonOp::DocumentList {
            issue_id,
            workflow_id,
            document_type: kind,
            limit,
        } => {
            put(&mut m, "issue_id", opt_id("issue_id", issue_id)?);
            put(&mut m, "workflow_id", opt_id("workflow_id", workflow_id)?);
            put(
                &mut m,
                "document_type",
                kind.as_deref().map(document_type).transpose()?,
            );
            put(&mut m, "limit", limit.map(|l| l.clamp(1, 100)));
            "document.list"
        }
        DaemonOp::DocumentLineage {
            document_id,
            issue_id,
        } => {
            let doc = opt_id("document_id", document_id)?;
            let issue = opt_id("issue_id", issue_id)?;
            if doc.is_some() == issue.is_some() {
                return Err(bad("pass exactly one of document_id or issue_id"));
            }
            put(&mut m, "document_id", doc);
            put(&mut m, "issue_id", issue);
            "document.lineage"
        }
        DaemonOp::TaskInbox {
            state,
            workflow_id,
            limit,
        } => {
            if let Some(st) = state.as_deref().map(str::trim) {
                if !["pending", "resolved", "cancelled", "all"].contains(&st) {
                    return Err(bad("state must be pending, resolved, cancelled, or all"));
                }
                m.insert("state".into(), json!(st));
            }
            put(&mut m, "workflow_id", opt_id("workflow_id", workflow_id)?);
            put(&mut m, "limit", limit.map(|l| l.clamp(1, 200)));
            "task.inbox"
        }
        DaemonOp::TaskRespond {
            task_id,
            expected_revision,
            command_id,
            response,
            feedback,
            reason,
            wait,
            choice,
            answers,
            lint_command,
            repo_choice,
            repo: chosen_repo,
            remember_local_only,
            allow_install_hosts,
            run_unconfined,
        } => {
            if *expected_revision < 1 {
                return Err(bad("expected_revision must be >= 1"));
            }
            let resp = response.trim();
            if !["accept", "request_revision", "reject", "escalate", "retry"].contains(&resp) {
                return Err(bad(
                    "response must be accept, request_revision, reject, escalate, or retry",
                ));
            }
            let fb = match feedback {
                Some(f) => {
                    if f.chars().count() > 4000 {
                        return Err(bad("feedback must be at most 4000 characters"));
                    }
                    let validated = text("feedback", f, MAX_BODY)?;
                    if validated.trim().is_empty() {
                        None
                    } else {
                        Some(validated)
                    }
                }
                None => None,
            };
            let rs = match reason {
                Some(r) => {
                    if r.chars().count() > 4000 {
                        return Err(bad("reason must be at most 4000 characters"));
                    }
                    Some(text("reason", r, MAX_BODY)?)
                }
                None => None,
            };
            // `not_done` tasks allow `request_revision` ("Check again" / "Address N review
            // comments") without feedback; `tammad` enforces non-empty feedback for all other
            // task kinds where it can inspect the task's subject.
            m.insert("task_id".into(), json!(id("task_id", task_id)?));
            m.insert("expected_revision".into(), json!(expected_revision));
            m.insert(
                "command_id".into(),
                json!(opt_id("command_id", command_id)?.unwrap_or_else(new_command_id)),
            );
            m.insert("response".into(), json!(resp));
            put(&mut m, "feedback", fb);
            put(&mut m, "reason", rs);
            // Desktop answers cards without waiting for the resumed workflow drive to settle, so
            // a follow-up inline approval card cannot block the UI's `task_respond` call; the UI
            // tracks run progress from daemon events.
            m.insert("wait".into(), json!(wait.unwrap_or(false)));
            if let Some(c) = choice {
                let c = c.trim();
                let numbered = c.strip_prefix("option_").is_some_and(|n| {
                    !n.is_empty() && n.len() <= 2 && n.bytes().all(|b| b.is_ascii_digit())
                });
                if !numbered || resp != "accept" {
                    return Err(bad("choice must be option_<n> and only with accept"));
                }
                m.insert("choice".into(), json!(c));
            }
            if let Some(answers) = answers {
                if resp != "accept" || answers.is_empty() || answers.len() > 128 {
                    return Err(bad("answers must be 1 to 128 answers, only with accept"));
                }
                // Well inside the daemon's 1 MiB frame, with room for the rest of the request.
                const MAX_ANSWERS_BYTES: usize = 512 * 1024;
                if answers.iter().map(|a| a.answer.len()).sum::<usize>() > MAX_ANSWERS_BYTES {
                    return Err(bad("the answers are too long together; shorten some"));
                }
                let mut out = Vec::with_capacity(answers.len());
                for a in answers {
                    if a.answer.chars().count() > 4000 {
                        return Err(bad("an answer must be at most 4000 characters"));
                    }
                    out.push(json!({
                        "questionId": id("questionId", &a.question_id)?,
                        "answer": text("answer", &a.answer, MAX_BODY)?,
                    }));
                }
                m.insert("answers".into(), json!(out));
            }
            if let Some(lint) = lint_command {
                if !["accept", "request_revision"].contains(&resp) || lint.chars().count() > 4000 {
                    return Err(bad(
                        "lint_command must be at most 4000 characters, only with accept or request_revision",
                    ));
                }
                m.insert(
                    "lint_command".into(),
                    json!(text("lint_command", lint, MAX_BODY)?),
                );
            }
            if let Some(rc) = repo_choice {
                let rc = rc.trim();
                if resp != "accept" || !["confirm", "other", "local_only"].contains(&rc) {
                    return Err(bad(
                        "repo_choice must be confirm, other, or local_only, only with accept",
                    ));
                }
                m.insert("repo_choice".into(), json!(rc));
            }
            if let Some(r) = chosen_repo {
                if resp != "accept" {
                    return Err(bad("repo applies only with accept"));
                }
                m.insert("repo".into(), json!(repo(r)?));
            }
            if let Some(rem) = remember_local_only {
                if resp != "accept" {
                    return Err(bad("remember_local_only applies only with accept"));
                }
                m.insert("remember_local_only".into(), json!(rem));
            }
            if let Some(hosts) = allow_install_hosts {
                if resp != "accept" || hosts.is_empty() || hosts.len() > 20 {
                    return Err(bad(
                        "allow_install_hosts must be 1 to 20 entries, only with accept",
                    ));
                }
                let mut out = Vec::with_capacity(hosts.len());
                for h in hosts {
                    let host = h.host.trim();
                    if host.is_empty()
                        || host.len() > 260
                        || host
                            .bytes()
                            .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
                    {
                        return Err(bad("each allowed host must be 1-260 visible characters"));
                    }
                    if h.port == Some(0) {
                        return Err(bad("port must be 1-65535"));
                    }
                    let mut entry = Map::new();
                    entry.insert("host".into(), json!(host));
                    if let Some(p) = h.port {
                        entry.insert("port".into(), json!(p));
                    }
                    if let Some(s) = h.scope.as_deref() {
                        if !matches!(s, "project" | "computer") {
                            return Err(bad("scope must be project or computer"));
                        }
                        entry.insert("scope".into(), json!(s));
                    }
                    out.push(Value::Object(entry));
                }
                m.insert("allow_install_hosts".into(), Value::Array(out));
            }
            if let Some(unconfined) = run_unconfined {
                if resp != "accept" {
                    return Err(bad("run_unconfined applies only with accept"));
                }
                m.insert("run_unconfined".into(), json!(unconfined));
            }
            "task.respond"
        }
        DaemonOp::ConnectorAccountList { kind } => {
            if let Some(k) = kind.as_deref() {
                if !CONNECTOR_KINDS.contains(&k.trim()) {
                    return Err(bad("kind must be a supported connector kind"));
                }
                m.insert("kind".into(), json!(k.trim()));
            }
            "connector.account.list"
        }
        DaemonOp::ConnectorAccountBind {
            account_id,
            kind,
            host,
            label,
            credential_kind,
            secret,
            username,
            scopes,
            expected_generation,
        } => {
            let k = kind.trim();
            if !CONNECTOR_BIND_KINDS.contains(&k) {
                return Err(bad("kind must be github, gitlab, gitea, linear or jira"));
            }
            let raw_secret = secret.0.trim();
            if raw_secret.is_empty()
                || raw_secret.len() > MAX_CONNECTOR_SECRET
                || raw_secret.chars().any(|c| c == '\r' || c == '\n')
            {
                return Err(bad(
                    "credential must be 1-16384 characters with no line breaks",
                ));
            }
            let cred_kind = credential_kind.as_deref().map(str::trim).unwrap_or("pat");
            if !matches!(cred_kind, "pat" | "oauth" | "app") {
                return Err(bad("credential_kind must be pat, oauth or app"));
            }
            let clean_host = host
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|h| text("host", h, 253))
                .transpose()?;
            if matches!(k, "gitea" | "jira") && clean_host.is_none() {
                return Err(bad("server host is required for this connector"));
            }
            let clean_user = username
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|u| text("username", u, 256))
                .transpose()?;
            if k == "jira" && clean_user.is_none() {
                return Err(bad("email address is required for Jira"));
            }
            if scopes.len() > MAX_CONNECTOR_SCOPES {
                return Err(bad("too many connector scopes"));
            }
            let mut clean_scopes = Vec::with_capacity(scopes.len());
            for s in scopes {
                let s = s.trim();
                let ok = !s.is_empty()
                    && s.len() <= 128
                    && s.bytes().all(|b| {
                        b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':' | b'/')
                    });
                if !ok {
                    return Err(bad("invalid connector scope"));
                }
                clean_scopes.push(s.to_owned());
            }
            put(&mut m, "account_id", opt_id("account_id", account_id)?);
            m.insert("kind".into(), json!(k));
            put(&mut m, "host", clean_host);
            put(
                &mut m,
                "label",
                label
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|l| text("label", l, 128))
                    .transpose()?,
            );
            let mut cred = Map::new();
            cred.insert("kind".into(), json!(cred_kind));
            cred.insert("secret".into(), json!(raw_secret));
            if let Some(u) = clean_user {
                cred.insert("username".into(), json!(u));
            }
            m.insert("credential".into(), Value::Object(cred));
            if !clean_scopes.is_empty() {
                m.insert("scopes".into(), json!(clean_scopes));
            }
            put(&mut m, "expected_generation", *expected_generation);
            "connector.account.bind"
        }
        DaemonOp::ConnectorAccountRemove {
            account_id,
            expected_generation,
        } => {
            m.insert("account_id".into(), json!(id("account_id", account_id)?));
            put(&mut m, "expected_generation", *expected_generation);
            "connector.account.remove"
        }
        DaemonOp::ConnectorAccountResources { account_id } => {
            m.insert("account_id".into(), json!(id("account_id", account_id)?));
            "connector.account.resources"
        }
        DaemonOp::ConnectorProjectRepoConfirm {
            project_id,
            host,
            repo: r,
            repo_id,
        } => {
            m.insert("project_id".into(), json!(id("project_id", project_id)?));
            put(&mut m, "host", opt_id("host", host)?);
            m.insert("repo".into(), json!(repo(r)?));
            if let Some(rid) = repo_id {
                m.insert("repo_id".into(), json!(rid));
            }
            "connector.project_repo.confirm"
        }
        DaemonOp::ConnectorProjectRepoGet { project_id } => {
            m.insert("project_id".into(), json!(id("project_id", project_id)?));
            "connector.project_repo.get"
        }
        DaemonOp::ConnectorProjectRepoList => "connector.project_repo.list",
        DaemonOp::ConnectorProjectRepoRemove { project_id } => {
            m.insert("project_id".into(), json!(id("project_id", project_id)?));
            "connector.project_repo.remove"
        }
        DaemonOp::ConnectorProjectLocalOnlySet {
            project_id,
            local_only,
        } => {
            m.insert("project_id".into(), json!(id("project_id", project_id)?));
            m.insert("local_only".into(), json!(local_only));
            "connector.project_local_only.set"
        }
        DaemonOp::ConnectorProjectLocalOnlyList => "connector.project_local_only.list",
        DaemonOp::ConnectorRepoConsentRecord {
            run_id,
            host,
            repo: r,
            action,
            access,
            decision,
        } => {
            m.insert("run_id".into(), json!(id("run_id", run_id)?));
            put(&mut m, "host", opt_id("host", host)?);
            m.insert("repo".into(), json!(repo(r)?));
            m.insert("action".into(), json!(id("action", action)?));
            m.insert("access".into(), json!(id("access", access)?));
            m.insert("decision".into(), json!(id("decision", decision)?));
            "connector.repo_consent.record"
        }
        DaemonOp::ConnectorAccountStatus { account_id, probe } => {
            m.insert("account_id".into(), json!(id("account_id", account_id)?));
            m.insert("probe".into(), json!(probe));
            "connector.account.status"
        }
        DaemonOp::ConnectorSyncRun {
            resource: r,
            account_id,
            project_id,
        } => {
            m.insert("resource".into(), json!(resource(r)?));
            put(&mut m, "account_id", opt_id("account_id", account_id)?);
            put(&mut m, "project_id", opt_id("project_id", project_id)?);
            "connector.sync.run"
        }
        DaemonOp::ConnectorSyncRemove {
            account_id,
            resource: r,
        } => {
            m.insert("account_id".into(), json!(id("account_id", account_id)?));
            m.insert("resource".into(), json!(resource(r)?));
            "connector.sync.remove"
        }
        DaemonOp::StackList { repo_path } => {
            put(&mut m, "repo_path", opt_path("repo_path", repo_path)?);
            "stack.list"
        }
        DaemonOp::StackMerge {
            stack_id,
            confirmed,
        } => {
            m.insert("stack_id".into(), json!(id("stack_id", stack_id)?));
            m.insert("confirmed".into(), json!(confirmed));
            m.insert("command_id".into(), json!(new_command_id()));
            "stack.merge"
        }
        DaemonOp::LinearDocPublish {
            linear_project_id,
            document_id,
            account_id,
            title,
            confirmed,
        } => {
            m.insert(
                "linear_project_id".into(),
                json!(id("linear_project_id", linear_project_id)?),
            );
            m.insert("document_id".into(), json!(id("document_id", document_id)?));
            put(&mut m, "account_id", opt_id("account_id", account_id)?);
            put(
                &mut m,
                "title",
                title
                    .as_deref()
                    .map(|t| text("title", t.trim(), 256))
                    .transpose()?,
            );
            m.insert("confirmed".into(), json!(confirmed));
            m.insert("command_id".into(), json!(new_command_id()));
            "tracker.linear.doc.publish"
        }
        DaemonOp::LinearDocReconcile { publication_id } => {
            m.insert(
                "publication_id".into(),
                json!(id("publication_id", publication_id)?),
            );
            "tracker.linear.doc.reconcile"
        }
        DaemonOp::LawhPublishDocument { document, project } => {
            let body = document.body.to_string();
            if body.len() > MAX_CONFIG || !document.body.is_object() {
                return Err(bad(format!(
                    "document body must be a JSON object of at most {MAX_CONFIG} bytes"
                )));
            }
            let doc_id = id("document_id", &document.document_id)?;
            let mut d = Map::new();
            d.insert("document_id".into(), json!(doc_id));
            d.insert(
                "document_type".into(),
                json!(document_type(&document.document_type)?),
            );
            d.insert(
                "schema_version".into(),
                json!(document.schema_version.max(1)),
            );
            d.insert("revision".into(), json!(document.revision.max(1)));
            d.insert("digest".into(), json!(digest(&document.digest)?));
            put(
                &mut d,
                "title",
                document
                    .title
                    .as_deref()
                    .map(|t| text("title", t.trim(), 256))
                    .transpose()?,
            );
            d.insert("body".into(), document.body.clone());
            m.insert("document".into(), Value::Object(d));
            m.insert("destination".into(), json!("local"));
            m.insert(
                "idempotency_key".into(),
                json!(format!("desktop:{doc_id}:{}", document.revision.max(1))),
            );
            put(&mut m, "project", opt_id("project", project)?);
            "lawh.publish_document"
        }
        DaemonOp::LawhDecisions {
            workspace,
            project,
            page,
            status,
        } => {
            put(&mut m, "workspace", opt_id("workspace", workspace)?);
            put(&mut m, "project", opt_id("project", project)?);
            put(&mut m, "page", opt_id("page", page)?);
            if let Some(st) = status.as_deref().map(str::trim) {
                if !["open", "answered", "stale", "withdrawn"].contains(&st) {
                    return Err(bad(
                        "status must be one of open, answered, stale, withdrawn",
                    ));
                }
                m.insert("status".into(), json!(st));
            }
            "lawh.decisions"
        }
        DaemonOp::LawhInbox { workspace } => {
            put(&mut m, "workspace", opt_id("workspace", workspace)?);
            "lawh.inbox"
        }
        DaemonOp::LawhDecisionAnswer {
            decision_id,
            revision,
            option_id,
            notes,
            expected_seq,
            idempotency_key,
            workspace,
        } => {
            if *revision < 1 {
                return Err(bad("revision must be >= 1"));
            }
            if *expected_seq < 0 {
                return Err(bad("expected_seq must be >= 0"));
            }
            let opt = opt_id("option_id", option_id)?;
            let note = match notes {
                Some(n) => {
                    if n.chars().count() > 4000 {
                        return Err(bad("notes must be at most 4000 characters"));
                    }
                    Some(text("notes", n, MAX_BODY)?)
                }
                None => None,
            };
            if opt.is_none() && !note.as_deref().is_some_and(|n| !n.trim().is_empty()) {
                return Err(bad(
                    "decision answer requires an option_id or non-empty notes",
                ));
            }
            m.insert("decision_id".into(), json!(id("decision_id", decision_id)?));
            m.insert("revision".into(), json!(revision));
            m.insert("expected_seq".into(), json!(expected_seq));
            put(&mut m, "option_id", opt);
            put(&mut m, "notes", note);
            m.insert(
                "idempotency_key".into(),
                json!(opt_id("idempotency_key", idempotency_key)?.unwrap_or_else(new_command_id)),
            );
            put(&mut m, "workspace", opt_id("workspace", workspace)?);
            "lawh.decision_answer"
        }
        DaemonOp::LawhHostedStatus {} => "lawh.hosted_status",
        DaemonOp::LawhHostedSync {} => "lawh.hosted_sync",
        DaemonOp::LawhHostedConsent { enabled } => {
            m.insert("enabled".into(), json!(enabled));
            "lawh.hosted_consent"
        }
        DaemonOp::LawhHostedExport {} => "lawh.hosted_export",
        DaemonOp::LawhHostedDeleteWorkspace { confirmed } => {
            if !confirmed {
                return Err(bad("deleting hosted Lawh data needs confirmation"));
            }
            "lawh.hosted_delete_workspace"
        }
        DaemonOp::LawhHostedDeleteAccount { confirmed } => {
            if !confirmed {
                return Err(bad("deleting hosted Lawh data needs confirmation"));
            }
            "lawh.hosted_delete_account"
        }
        DaemonOp::LawhHostedView {
            page,
            project,
            workspace,
        } => {
            m.insert("page".into(), json!(id("page", page)?));
            put(&mut m, "project", opt_id("project", project)?);
            put(&mut m, "workspace", opt_id("workspace", workspace)?);
            "lawh.hosted_view"
        }
        DaemonOp::LawhHostedOpen { page, project } => {
            put(&mut m, "page", opt_id("page", page)?);
            put(&mut m, "project", opt_id("project", project)?);
            "lawh.hosted_open"
        }
        DaemonOp::LawhCommentPost {
            page,
            body,
            project,
            workspace,
            client_id,
        } => {
            if body.trim().is_empty() || body.chars().count() > 4000 {
                return Err(bad("comment must be 1 to 4000 characters"));
            }
            m.insert("page".into(), json!(id("page", page)?));
            m.insert("body".into(), json!(text("body", body, MAX_BODY)?));
            put(&mut m, "project", opt_id("project", project)?);
            put(&mut m, "workspace", opt_id("workspace", workspace)?);
            m.insert(
                "client_id".into(),
                json!(opt_id("client_id", client_id)?.unwrap_or_else(new_command_id)),
            );
            "lawh.comment_post"
        }
        DaemonOp::ComputerUseLeaseAcquire {
            thread_id,
            window_id,
            allowed_actions,
            ttl_ms,
            human_confirmed,
        } => {
            if allowed_actions.is_empty() || allowed_actions.len() > ACTION_KINDS.len() {
                return Err(bad("allowed_actions must list 1-7 action kinds"));
            }
            let actions = allowed_actions
                .iter()
                .map(|a| {
                    let a = a.trim();
                    ACTION_KINDS
                        .contains(&a)
                        .then(|| a.to_owned())
                        .ok_or_else(|| bad("allowed_actions holds an unknown action kind"))
                })
                .collect::<Result<Vec<_>, CommandError>>()?;
            m.insert("thread_id".into(), json!(id("thread_id", thread_id)?));
            m.insert("window_id".into(), json!(window_id));
            m.insert("allowed_actions".into(), json!(actions));
            put(&mut m, "ttl_ms", ttl_ms.map(|t| t.clamp(1_000, 3_600_000)));
            // Human approval is asserted only for a confirmed op; tammad still refuses it
            // unless the attestation and the kernel-verified peer executable both check out.
            if *human_confirmed {
                m.insert("approved_by_human".into(), json!(true));
                m.insert("entry_point".into(), json!("desktop"));
            }
            "computer_use.lease.acquire"
        }
        DaemonOp::ComputerUseModeSet { mode, .. } => {
            let mode = mode.trim();
            if !SAFETY_MODES.contains(&mode) {
                return Err(bad("mode must be a computer-use safety mode"));
            }
            m.insert("mode".into(), json!(mode));
            "computer_use.mode.set"
        }
        DaemonOp::ComputerUseHumanInput { signal, .. } => {
            if let Value::Object(w) = signal.wire() {
                m.extend(w);
            }
            "computer_use.human_input"
        }
        DaemonOp::ComputerUseReconcile {
            action_id,
            human_confirmed,
        } => {
            m.insert("action_id".into(), json!(id("action_id", action_id)?));
            if *human_confirmed {
                m.insert("by_human".into(), json!(true));
            }
            "computer_use.reconcile"
        }
        DaemonOp::DeviceSessionResume {
            thread_id,
            session_id,
            ..
        } => {
            m.insert("thread_id".into(), json!(id("thread_id", thread_id)?));
            m.insert("session_id".into(), json!(id("session_id", session_id)?));
            "device.session.resume"
        }
        DaemonOp::BrowserProfileDelete { profile_id, .. } => {
            m.insert("profile_id".into(), json!(id("profile_id", profile_id)?));
            "browser.profile.delete"
        }
        DaemonOp::BrainWorkflowConsent {} => "brain.workflow_consent",
        DaemonOp::BrainStatus {} => "brain.status",
        DaemonOp::BrainConfigure {
            tamma_ai_enabled,
            engine,
        } => {
            put(&mut m, "tamma_ai_enabled", *tamma_ai_enabled);
            match engine.as_deref() {
                None => {}
                Some(e @ ("full" | "lite")) => {
                    m.insert("engine".into(), json!(e));
                }
                Some(_) => return Err(bad("engine must be full or lite")),
            }
            "brain.configure"
        }
        DaemonOp::BrainDeviceRegister { label } => {
            put(&mut m, "label", device_label(label)?);
            "brain.device.register"
        }
        DaemonOp::BrainLoginStart { label } => {
            put(&mut m, "label", device_label(label)?);
            "brain.login.start"
        }
        DaemonOp::BrainLoginStatus { login_id } => {
            put(&mut m, "login_id", opt_id("login_id", login_id)?);
            "brain.login.status"
        }
        DaemonOp::BrainLoginCancel { login_id } => {
            put(&mut m, "login_id", opt_id("login_id", login_id)?);
            "brain.login.cancel"
        }
        DaemonOp::BrainLogout {} => "brain.logout",
        DaemonOp::BrainGithubStatus {} => "brain.github.status",
        DaemonOp::BrainGithubConnectStart {} => "brain.github.connect.start",
        DaemonOp::BrainGithubConnectCode { code } => {
            let code = code.trim();
            if code.is_empty()
                || code.chars().count() > 32
                || !code
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == ' ')
            {
                return Err(bad("code must look like ABCDE-12345"));
            }
            m.insert("code".into(), json!(code));
            "brain.github.connect.code"
        }
        DaemonOp::BrainGithubConnectCancel {} => "brain.github.connect.cancel",
        DaemonOp::BrainGithubDisconnect {} => "brain.github.disconnect",
        DaemonOp::BrainGithubSync {} => "brain.github.sync",
        DaemonOp::BrainDeviceRevoke { device_id } => {
            put(&mut m, "device_id", opt_id("device_id", device_id)?);
            "brain.device.revoke"
        }
        DaemonOp::BrainRunStart {
            workflow_id,
            title,
            summary,
            labels,
            language,
        } => {
            let wf = id("workflow_id", workflow_id)?;
            if !wf
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_.:".contains(c))
            {
                return Err(bad("workflow_id must be a server-side playbook id"));
            }
            let t = title.trim();
            if t.is_empty() || t.chars().count() > 256 {
                return Err(bad("title must be 1-256 characters"));
            }
            let mut issue = Map::new();
            issue.insert("title".into(), json!(text("title", t, 1024)?));
            if let Some(sm) = summary {
                if sm.chars().count() > 4000 {
                    return Err(bad("summary must be at most 4000 characters"));
                }
                issue.insert("summary".into(), json!(text("summary", sm, MAX_BODY)?));
            }
            if let Some(ls) = labels {
                if ls.len() > 16
                    || ls
                        .iter()
                        .any(|l| l.trim().is_empty() || l.chars().count() > 64)
                {
                    return Err(bad("at most 16 labels of 1-64 characters"));
                }
                let ls: Vec<&str> = ls.iter().map(|l| l.trim()).collect();
                issue.insert("labels".into(), json!(ls));
            }
            if let Some(lang) = language {
                let lang = lang.trim();
                if lang.is_empty() || lang.len() > 32 {
                    return Err(bad("language must be 1-32 characters"));
                }
                // Accepted for older clients. Repository language stays local.
            }
            m.insert("workflow_id".into(), json!(wf));
            m.insert("issue".into(), Value::Object(issue));
            m.insert("client_request_id".into(), json!(new_command_id()));
            m.insert("wait".into(), json!(false));
            "brain.run.start"
        }
        DaemonOp::BrainRunStatus { run_id } => {
            m.insert("run_id".into(), json!(id("run_id", run_id)?));
            "brain.run.status"
        }
        DaemonOp::BrainRunList { limit } => {
            put(&mut m, "limit", limit.map(|l| l.clamp(1, 200)));
            "brain.run.list"
        }
        DaemonOp::BrainRunCancel { run_id } => {
            m.insert("run_id".into(), json!(id("run_id", run_id)?));
            "brain.run.cancel"
        }
        DaemonOp::BrainRunPending { run_id } => {
            put(&mut m, "run_id", opt_id("run_id", run_id)?);
            "brain.run.pending"
        }
        DaemonOp::BrainRunRespond {
            run_id,
            wait_id,
            choice,
            answer,
        } => {
            m.insert("run_id".into(), json!(id("run_id", run_id)?));
            m.insert("wait_id".into(), json!(id("wait_id", wait_id)?));
            m.insert("choice".into(), json!(id("choice", choice)?));
            if let Some(a) = answer
                .as_ref()
                .map(|a| a.0.trim())
                .filter(|a| !a.is_empty())
            {
                if a.chars().count() > 4_000 || a.contains('\0') {
                    return Err(bad("answer must be at most 4000 characters"));
                }
                m.insert("answer".into(), json!(a));
            }
            m.insert("answered_by".into(), json!("user"));
            "brain.run.respond"
        }
        DaemonOp::RequirementsList {
            project_id,
            thread_id,
            open_only,
        } => {
            put(&mut m, "project_id", opt_id("project_id", project_id)?);
            put(&mut m, "thread_id", opt_id("thread_id", thread_id)?);
            put(&mut m, "open_only", *open_only);
            "requirements.list"
        }
        DaemonOp::RequirementsGet { run_id } => {
            m.insert("run_id".into(), json!(id("run_id", run_id)?));
            "requirements.get"
        }
        DaemonOp::RequirementsResume {
            project_id,
            thread_id,
            run_id,
        } => {
            put(&mut m, "project_id", opt_id("project_id", project_id)?);
            put(&mut m, "thread_id", opt_id("thread_id", thread_id)?);
            put(&mut m, "run_id", opt_id("run_id", run_id)?);
            "requirements.resume"
        }
        DaemonOp::RequirementsRespond {
            run_id,
            wait_id,
            choice,
            answers,
            note,
            change,
            command_id,
        } => {
            m.insert("run_id".into(), json!(id("run_id", run_id)?));
            m.insert("wait_id".into(), json!(id("wait_id", wait_id)?));
            let choice = id("choice", choice)?;
            if !REQUIREMENTS_CHOICES.contains(&choice.as_str()) {
                return Err(bad(format!(
                    "choice must be one of {}",
                    REQUIREMENTS_CHOICES.join(", ")
                )));
            }
            m.insert("choice".into(), json!(choice));
            if answers.len() > MAX_REQUIREMENTS_ANSWERS {
                return Err(bad(format!(
                    "at most {MAX_REQUIREMENTS_ANSWERS} answers at a time"
                )));
            }
            let mut list = Vec::new();
            for a in answers {
                if let Some(text) = requirements_text("answer", &a.answer)? {
                    list.push(
                        json!({"question_id": id("question_id", &a.question_id)?, "answer": text}),
                    );
                }
            }
            if !list.is_empty() {
                m.insert("answers".into(), Value::Array(list));
            }
            if let Some(n) = note.as_ref() {
                put(&mut m, "note", requirements_text("note", n)?);
            }
            if let Some(c) = change.as_ref() {
                put(&mut m, "change", requirements_text("change", c)?);
            }
            put(&mut m, "command_id", opt_id("command_id", command_id)?);
            "requirements.respond"
        }
        DaemonOp::RequirementsRoute {
            run_id,
            message_id,
            route,
        } => {
            m.insert("run_id".into(), json!(id("run_id", run_id)?));
            m.insert("message_id".into(), json!(id("message_id", message_id)?));
            if !REQUIREMENTS_ROUTES.contains(&route.as_str()) {
                return Err(bad(format!(
                    "route must be one of {}",
                    REQUIREMENTS_ROUTES.join(", ")
                )));
            }
            m.insert("route".into(), json!(route));
            "requirements.route"
        }
        DaemonOp::RequirementsCancel { run_id } => {
            m.insert("run_id".into(), json!(id("run_id", run_id)?));
            "requirements.cancel"
        }
        DaemonOp::DevrunsList {
            project_id,
            thread_id,
            open_only,
            limit,
        } => {
            put(&mut m, "project_id", opt_id("project_id", project_id)?);
            put(&mut m, "thread_id", opt_id("thread_id", thread_id)?);
            put(&mut m, "open_only", *open_only);
            put(&mut m, "limit", limit.map(|l| l.clamp(1, 200)));
            "devruns.list"
        }
        DaemonOp::DevrunsGet { run_id } => {
            m.insert("run_id".into(), json!(id("run_id", run_id)?));
            "devruns.get"
        }
        DaemonOp::DevrunsResume {
            project_id,
            thread_id,
            run_id,
        } => {
            put(&mut m, "project_id", opt_id("project_id", project_id)?);
            put(&mut m, "thread_id", opt_id("thread_id", thread_id)?);
            put(&mut m, "run_id", opt_id("run_id", run_id)?);
            "devruns.resume"
        }
        DaemonOp::DevrunsRespond {
            run_id,
            wait_id,
            choice,
            answers,
            note,
            command_id,
        } => {
            m.insert("run_id".into(), json!(id("run_id", run_id)?));
            m.insert("wait_id".into(), json!(id("wait_id", wait_id)?));
            let choice = id("choice", choice)?;
            // `retry` tries a step again after the agent's broken shell was fixed; the daemon
            // takes it only at a wait that offers it, never at a coding run's hand-off (whose
            // retry comes from its debug run).
            if !DEVRUNS_CHOICES.contains(&choice.as_str()) {
                return Err(bad(format!(
                    "choice must be one of {}",
                    DEVRUNS_CHOICES.join(", ")
                )));
            }
            m.insert("choice".into(), json!(choice));
            if answers.len() > MAX_REQUIREMENTS_ANSWERS {
                return Err(bad(format!(
                    "at most {MAX_REQUIREMENTS_ANSWERS} answers at a time"
                )));
            }
            let mut list = Vec::new();
            for a in answers {
                if let Some(text) = requirements_text("answer", &a.answer)? {
                    list.push(
                        json!({"question_id": id("question_id", &a.question_id)?, "answer": text}),
                    );
                }
            }
            if !list.is_empty() {
                m.insert("answers".into(), Value::Array(list));
            }
            if let Some(n) = note.as_ref() {
                put(&mut m, "note", requirements_text("note", n)?);
            }
            put(&mut m, "command_id", opt_id("command_id", command_id)?);
            "devruns.respond"
        }
        DaemonOp::DevrunsCancel { run_id } => {
            m.insert("run_id".into(), json!(id("run_id", run_id)?));
            "devruns.cancel"
        }
        DaemonOp::DevrunsRetry { run_id, command_id } => {
            m.insert("run_id".into(), json!(id("run_id", run_id)?));
            put(&mut m, "command_id", opt_id("command_id", command_id)?);
            "devruns.retry"
        }
        DaemonOp::SaqrStatus {} => "saqr.status",
        DaemonOp::SaqrHostBundle {} => "saqr.host.bundle",
        DaemonOp::RemoteStatus {} => "remote.status",
        DaemonOp::RemoteConfigGet {} => "remote.config.get",
        DaemonOp::RemoteConfigSet {
            lan_enabled,
            lan_bind,
            lan_port,
            relay_enabled,
            relay_url,
        } => {
            let mut lan = Map::new();
            lan.insert("enabled".into(), json!(lan_enabled));
            if let Some(bind) = lan_bind.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                if bind.parse::<std::net::IpAddr>().is_err() {
                    return Err(bad("lan_bind must be a valid IP address"));
                }
                lan.insert("bind".into(), json!(bind));
            }
            if let Some(port) = *lan_port {
                lan.insert("port".into(), json!(port));
            }
            let mut relay = Map::new();
            relay.insert("enabled".into(), json!(relay_enabled));
            if let Some(url) = relay_url
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if url.len() > 512
                    || url.chars().any(|c| c.is_control() || c.is_whitespace())
                    || !(url.starts_with("https://") || url.starts_with("wss://"))
                {
                    return Err(bad("relay_url must be an https:// or wss:// URL"));
                }
                relay.insert("url".into(), json!(url));
            }
            m.insert("lan".into(), Value::Object(lan));
            m.insert("relay".into(), Value::Object(relay));
            "remote.config.set"
        }
        DaemonOp::DevicePairStart { ttl_ms } => {
            put(&mut m, "ttlMs", ttl_ms.map(|t| t.clamp(10_000, 300_000)));
            "device.pair.start"
        }
        DaemonOp::DevicePairPending {} => "device.pair.pending",
        DaemonOp::DevicePairApprove { request_id, sas } => {
            m.insert("requestId".into(), json!(id("request_id", request_id)?));
            if let Some(code) = sas.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                if code.len() > 16 || code.chars().any(char::is_control) {
                    return Err(bad("sas must be a short verification code"));
                }
                m.insert("sas".into(), json!(code));
            }
            "device.pair.approve"
        }
        DaemonOp::DevicePairReject { request_id } => {
            m.insert("requestId".into(), json!(id("request_id", request_id)?));
            "device.pair.reject"
        }
        DaemonOp::DeviceList {} => "device.list",
        DaemonOp::DeviceRevoke { device_id } => {
            m.insert("deviceId".into(), json!(id("device_id", device_id)?));
            "device.revoke"
        }
        DaemonOp::DevicePeerConnect { uri, route } => {
            let trimmed = uri.trim();
            if trimmed.is_empty()
                || trimmed.len() > 2_048
                || trimmed.chars().any(char::is_control)
                || !trimmed.starts_with("tamma://pair?")
            {
                return Err(bad("paste a valid pairing link from your other computer"));
            }
            m.insert("uri".into(), json!(trimmed));
            if let Some(r) = route.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                if r.len() > 256
                    || r.chars().any(|c| c.is_control() || c.is_whitespace())
                    || !(r.starts_with("ws://") || r.starts_with("wss://"))
                {
                    return Err(bad("route must be a ws:// or wss:// address"));
                }
                m.insert("route".into(), json!(r));
            }
            "device.peer.connect"
        }
        DaemonOp::DevicePeerComplete {
            pairing_id,
            sas,
            label,
        } => {
            m.insert("pairingId".into(), json!(id("pairing_id", pairing_id)?));
            let trimmed_sas = sas.trim();
            if trimmed_sas.len() < 4
                || trimmed_sas.len() > 16
                || trimmed_sas.chars().any(char::is_control)
            {
                return Err(bad("confirm the 4-character verification code first"));
            }
            m.insert("sas".into(), json!(trimmed_sas));
            if let Some(lbl) = label.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                if lbl.chars().count() > 64 || lbl.chars().any(char::is_control) {
                    return Err(bad("computer name must be 1-64 printable characters"));
                }
                m.insert("label".into(), json!(lbl));
            }
            "device.peer.complete"
        }
        DaemonOp::DecisionKeySet { key } => {
            let trimmed = key.0.trim();
            if trimmed.is_empty() || trimmed.len() > 2_048 || trimmed.chars().any(char::is_control)
            {
                return Err(bad("decision key must be 1-2048 printable characters"));
            }
            m.insert("key".into(), json!(trimmed));
            "decision.key.set"
        }
        DaemonOp::DecisionKeyReference {
            provider,
            reference,
        } => {
            m.insert(
                "key".into(),
                secret_input(&None, &Some(provider.clone()), &Some(reference.clone()))?,
            );
            "decision.key.set"
        }
        DaemonOp::SecretProvidersList {} => "secret.providers.list",
        DaemonOp::SecretRequestList {} => "secret.request.list",
        DaemonOp::SecretRequestAnswer {
            request_id,
            value,
            provider,
            reference,
            approve,
            decline,
            add_to_gitignore,
        } => {
            m.insert("request_id".into(), json!(id("request_id", request_id)?));
            if *decline {
                m.insert("decline".into(), json!(true));
            } else if *approve && value.is_none() && provider.is_none() {
                m.insert("approve".into(), json!(true));
            } else {
                m.insert("value".into(), secret_input(value, provider, reference)?);
            }
            if *add_to_gitignore {
                m.insert("add_to_gitignore".into(), json!(true));
            }
            "secret.request.answer"
        }
        DaemonOp::ProviderSecretEnvList { instance_id } => {
            m.insert("instance_id".into(), json!(id("instance_id", instance_id)?));
            "provider.account.secret_env.list"
        }
        DaemonOp::ProviderSecretEnvSet {
            instance_id,
            name,
            value,
            provider,
            reference,
        } => {
            m.insert("instance_id".into(), json!(id("instance_id", instance_id)?));
            m.insert("name".into(), json!(id("name", name)?));
            m.insert("value".into(), secret_input(value, provider, reference)?);
            "provider.account.secret_env.set"
        }
        DaemonOp::ProviderSecretEnvRemove { instance_id, name } => {
            m.insert("instance_id".into(), json!(id("instance_id", instance_id)?));
            m.insert("name".into(), json!(id("name", name)?));
            "provider.account.secret_env.remove"
        }
        DaemonOp::DecisionKeyClear {} => "decision.key.clear",
        DaemonOp::DecisionKeyCheck {} => "decision.key.check",
        DaemonOp::DecisionKeyVerify {} => "decision.key.verify",
        DaemonOp::ConnectorJuiceStatus {} => "connector.juice.status",
        DaemonOp::ConnectorJuiceSignInStart {} => "connector.juice.sign_in.start",
        DaemonOp::ConnectorJuiceSignInCancel {} => "connector.juice.sign_in.cancel",
        DaemonOp::ConnectorJuiceKeySet { key } => {
            let trimmed = key.0.trim();
            if trimmed.is_empty() || trimmed.len() > 512 || trimmed.chars().any(char::is_control) {
                return Err(bad("Juice key must be 1-512 printable characters"));
            }
            m.insert("key".into(), json!(trimmed));
            "connector.juice.key.set"
        }
        DaemonOp::ConnectorJuiceSignOut {} => "connector.juice.sign_out",
        DaemonOp::McpServersList {} => "mcp.servers.list",
        DaemonOp::McpServerAdd { server } | DaemonOp::McpServerUpdate { server } => {
            if let Value::Object(fields) = mcp_server(server)? {
                m.extend(fields);
            }
            if matches!(op, DaemonOp::McpServerAdd { .. }) {
                "mcp.servers.add"
            } else {
                "mcp.servers.update"
            }
        }
        DaemonOp::McpServerRemove { name } => {
            m.insert("name".into(), json!(id("name", name)?));
            "mcp.servers.remove"
        }
        DaemonOp::McpServerSetEnabled { name, enabled } => {
            m.insert("name".into(), json!(id("name", name)?));
            m.insert("enabled".into(), json!(enabled));
            "mcp.servers.set_enabled"
        }
        DaemonOp::McpServersImport { json } => {
            if json.0.trim().is_empty() || json.0.len() > 1024 * 1024 || json.0.contains('\0') {
                return Err(bad("paste the JSON that lists the servers"));
            }
            m.insert("json".into(), Value::String(json.0.clone()));
            "mcp.servers.import"
        }
        DaemonOp::McpServerTest { name } => {
            m.insert("server".into(), json!(id("name", name)?));
            "mcp.list_tools"
        }
        DaemonOp::McpServerOauthStart { name } => {
            m.insert("name".into(), json!(id("name", name)?));
            "mcp.servers.oauth.start"
        }
        DaemonOp::McpServerOauthCancel { name } => {
            m.insert("name".into(), json!(id("name", name)?));
            "mcp.servers.oauth.cancel"
        }
        DaemonOp::McpServerOauthDisconnect { name } => {
            m.insert("name".into(), json!(id("name", name)?));
            "mcp.servers.oauth.disconnect"
        }
    };
    Ok((method, Value::Object(m)))
}

fn consent_error(e: ConsentError) -> CommandError {
    CommandError {
        code: e.code().to_owned(),
        message: e.message().to_owned(),
        details: None,
    }
}

/// Plans an op and, **only** for a human-confirmed native-consent op, reads the attestation
/// (via `read`) and attaches it. `read` is never called for any other op, and an unconfirmed
/// consent op is refused before it is called.
pub fn prepare<F>(op: &DaemonOp, read: F) -> Result<(&'static str, Value), CommandError>
where
    F: FnOnce() -> Result<Attestation, ConsentError>,
{
    let consent = consent_of(op);
    if consent == Consent::Unconfirmed {
        return Err(consent_error(ConsentError::NotConfirmed));
    }
    let (method, mut params) = plan(op)?;
    if consent == Consent::Confirmed {
        let attestation = read().map_err(consent_error)?;
        if let Value::Object(m) = &mut params {
            m.insert(ATTESTATION_PARAM.into(), attestation.into_param());
        }
    }
    Ok((method, params))
}

/// Daemon error families surfaced to the UI for account, connector, governance, pairing and
/// role-ranking guidance.
const SURFACED_CODE_FAMILIES: [&str; 19] = [
    // A folder's refusal (inside a repository, a hidden folder, …), shown in the UI's language.
    "PROJECT.",
    "ROLES.",
    "ENTITLEMENT.",
    "WORKFLOW.",
    "CELL.",
    "BRAIN.",
    // Why a chat message, or a change to a waiting one, was refused, shown in the UI's language.
    "CHAT.",
    "CONNECTOR.",
    "GOVERNANCE.",
    "PAIRING.",
    "DEVICE.",
    "REMOTE.",
    "SAQR.",
    // The test command card's refusals (a lint command that isn't one), shown in the UI's
    // language.
    "TEST_COMMAND.",
    // Settings → Storage: a clear refused because the thing is in use or kept for good.
    "STORAGE.",
    // Settings → Decisions on the web: export / delete outcomes (e.g. nothing on the web yet).
    "LAWH.HOSTED.",
    // The Overview's status check did not finish: it keeps its last answer and offers a retry.
    "STATUS_ANSWER.",
    // Settings → Prompts: a prompt too large to send, said in the UI's language.
    "PROMPT.",
    // Standalone thread dependency install retry refusals, shown in the UI's language.
    "DEPS.",
];

fn surfaced_code(e: &ClientError) -> Option<String> {
    let ClientError::Rpc(rpc) = e else {
        return None;
    };
    let code = rpc.data.as_ref()?.get("code")?.as_str()?;
    if code == "PROJECT.GIT_IDENTITY_MISSING" {
        return Some(code.to_owned());
    }
    let well_formed = code.len() <= 64
        && code
            .chars()
            .all(|c| c.is_ascii_uppercase() || c == '.' || c == '_');
    (well_formed && SURFACED_CODE_FAMILIES.iter().any(|f| code.starts_with(f)))
        .then(|| code.to_owned())
}

#[cfg(test)]
pub(crate) fn client_error_for_test(e: ClientError) -> CommandError {
    client_error(e)
}

fn client_error(e: ClientError) -> CommandError {
    let code = surfaced_code(&e).unwrap_or_else(|| e.code().to_owned());
    let message = match &e {
        ClientError::Rpc(rpc)
            if code == "PROJECT.GIT_IDENTITY_MISSING"
                || code.starts_with("CONNECTOR.")
                || code.starts_with("ROLES.") =>
        {
            rpc.message.clone()
        }
        _ => e.to_string(),
    };
    let details = error_details(&code, &e);
    CommandError {
        code,
        message,
        details,
    }
}

/// The largest limit a chat refusal may name. A safety floor on what reaches the webview, far
/// above the daemon's real limits (50 waiting messages, 8,000 characters).
const MAX_REFUSAL_LIMIT: u64 = 10_000_000;

/// The daemon's error `data` keys the webview may see, per surfaced code.
/// Everything else in `data` stays on this side: it can carry paths,
/// account names or other text the webview has no use for.
fn error_details(code: &str, e: &ClientError) -> Option<Value> {
    let ClientError::Rpc(rpc) = e else {
        return None;
    };
    let data = rpc.data.as_ref()?.as_object()?;
    if matches!(code, "CHAT.QUEUE.FULL" | "CHAT.TEXT.TOO_LONG") {
        // The limit the message broke, for the app to say in the person's language.
        let limit = data
            .get("limit")
            .and_then(Value::as_u64)
            .filter(|n| (1..=MAX_REFUSAL_LIMIT).contains(n))?;
        return Some(json!({ "limit": limit }));
    }
    if code.starts_with("DEPS.") {
        let mut out = Map::new();
        if let Some(saved) = data.get("hosts_saved").and_then(Value::as_bool) {
            out.insert("hosts_saved".into(), Value::Bool(saved));
        }
        if let Some(action_id) = data.get("action_id").and_then(Value::as_str) {
            if matches!(
                action_id,
                "deps.install.locked" | "deps.install.scripts" | "deps.change"
            ) {
                out.insert("action_id".into(), Value::String(action_id.to_owned()));
            }
        }
        return (!out.is_empty()).then_some(Value::Object(out));
    }
    if code != "STATUS_ANSWER.INCOMPLETE" {
        return None;
    }
    let mut out = Map::new();
    if let Some(id) = data.get("workflow_id").and_then(Value::as_str) {
        if stable_id(id) {
            out.insert("workflow_id".into(), Value::String(id.to_owned()));
        }
    }
    if let Some(status) = data.get("status").and_then(Value::as_str) {
        if status.len() <= 32 && status.bytes().all(|b| b.is_ascii_lowercase() || b == b'_') {
            out.insert("status".into(), Value::String(status.to_owned()));
        }
    }
    (!out.is_empty()).then_some(Value::Object(out))
}

fn stable_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
        && !id.contains("..")
}

fn scrub_op_error(op: &DaemonOp, mut err: CommandError) -> CommandError {
    let raw = match op {
        DaemonOp::ConnectorAccountBind { secret, .. } => secret.0.trim(),
        DaemonOp::ProviderLoginSubmitCode { code, .. } => code.0.trim(),
        DaemonOp::ConnectorJuiceKeySet { key } => key.0.trim(),
        DaemonOp::ProviderAccountEnvSet {
            value,
            secret: true,
            ..
        } => value.0.trim(),
        DaemonOp::SecretRequestAnswer { value: Some(v), .. }
        | DaemonOp::ProviderSecretEnvSet { value: Some(v), .. } => v.0.trim(),
        DaemonOp::McpServerAdd { server } | DaemonOp::McpServerUpdate { server } => {
            // Every value typed for the server: a plain one can still be a key.
            for slot in server.env.iter().chain(&server.headers) {
                if let Some(v) = &slot.value {
                    let v = v.0.trim();
                    if v.len() >= 4 && err.message.contains(v) {
                        err.message = err.message.replace(v, "[redacted]");
                    }
                }
            }
            ""
        }
        DaemonOp::McpServersImport { json } => {
            // The pasted file is full of values; any of them echoed back is redacted, and so
            // is anything shaped like a key.
            err.message = tamma_core::redact::redact(&err.message);
            for line in json.0.lines() {
                for piece in line.split('"') {
                    let piece = piece.trim();
                    if piece.len() >= 12 && err.message.contains(piece) {
                        err.message = err.message.replace(piece, "[redacted]");
                    }
                }
            }
            ""
        }
        _ => "",
    };
    if !raw.is_empty() && err.message.contains(raw) {
        err.message = err.message.replace(raw, "[redacted]");
    }
    err
}

/// Executes one validated op over an open `DaemonClient` using the exact host path.
pub async fn execute_with_client(
    client: &DaemonClient,
    op: &DaemonOp,
) -> Result<Value, CommandError> {
    let (method, params) =
        prepare(op, native_consent::read_current).map_err(|e| scrub_op_error(op, e))?;
    client
        .call(method, params)
        .await
        .map(|v| scrub_brain_secrets(method, v))
        .map_err(|e| scrub_op_error(op, client_error(e)))
}

#[tauri::command]
pub async fn pick_account_folder<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
) -> Result<Option<std::path::PathBuf>, CommandError> {
    let options = crate::account_env::picker_options(&std::env::vars_os().collect::<Vec<_>>());
    // The native panel can list hidden folders such as `~/.claude-work`; the dialog plugin cannot.
    #[cfg(target_os = "macos")]
    {
        pick_on_main_thread(
            |task| app.run_on_main_thread(task),
            move || crate::account_env::pick_folder_macos(&options),
        )
        .await
    }
    #[cfg(not(target_os = "macos"))]
    {
        pick_folder_with_plugin(&app, options.start).await
    }
}

/// "Choose the file…" for a tool Tamma didn't find: the person picks the program. Only a path
/// comes back; it is saved through `provider_account_update` like a typed one (Desktop only).
#[tauri::command]
pub async fn pick_tool_binary<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
) -> Result<Option<std::path::PathBuf>, CommandError> {
    let options = crate::account_env::picker_options(&std::env::vars_os().collect::<Vec<_>>());
    // The native panel can show hidden folders such as `~/.local/bin`; the dialog plugin cannot.
    #[cfg(target_os = "macos")]
    {
        pick_on_main_thread(
            |task| app.run_on_main_thread(task),
            move || crate::account_env::pick_file_macos(&options),
        )
        .await
    }
    #[cfg(not(target_os = "macos"))]
    {
        use tauri_plugin_dialog::DialogExt;
        let (send, recv) = tokio::sync::oneshot::channel();
        let mut dialog = app.dialog().file();
        if let Some(start) = options.start {
            dialog = dialog.set_directory(start);
        }
        dialog.pick_file(move |file| {
            let _ = send.send(file);
        });
        picked_path(recv).await
    }
}

#[cfg(any(target_os = "macos", test))]
async fn pick_on_main_thread(
    queue: impl FnOnce(Box<dyn FnOnce() + Send>) -> tauri::Result<()>,
    pick: impl FnOnce() -> Option<std::path::PathBuf> + Send + 'static,
) -> Result<Option<std::path::PathBuf>, CommandError> {
    let (send, recv) = tokio::sync::oneshot::channel();
    queue(Box::new(move || {
        let _ = send.send(pick());
    }))
    .map_err(|e| CommandError {
        code: "DIALOG.OPEN".into(),
        message: e.to_string(),
        details: None,
    })?;
    recv.await.map_err(|_| picker_closed())
}

fn picker_closed() -> CommandError {
    CommandError {
        code: "DIALOG.CLOSED".into(),
        message: "Folder picker closed".into(),
        details: None,
    }
}

/// The plain folder picker (projects, and account folders off macOS).
async fn pick_folder_with_plugin<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    start: Option<std::path::PathBuf>,
) -> Result<Option<std::path::PathBuf>, CommandError> {
    use tauri_plugin_dialog::DialogExt;
    let (send, recv) = tokio::sync::oneshot::channel();
    let mut dialog = app.dialog().file();
    if let Some(start) = start {
        dialog = dialog.set_directory(start);
    }
    dialog.pick_folder(move |folder| {
        let _ = send.send(folder);
    });
    picked_path(recv).await
}

async fn picked_path(
    recv: tokio::sync::oneshot::Receiver<Option<tauri_plugin_dialog::FilePath>>,
) -> Result<Option<std::path::PathBuf>, CommandError> {
    let folder = recv.await.map_err(|_| picker_closed())?;
    folder
        .map(|f| {
            f.into_path().map_err(|e| CommandError {
                code: "DIALOG.PATH".into(),
                message: e.to_string(),
                details: None,
            })
        })
        .transpose()
}

/// Executes one validated op using an injectable folder picker (for `ProjectAdd`) and call runner.
pub async fn run_daemon_op<Pick, PickFut, Run, RunFut>(
    op: &DaemonOp,
    pick_folder: Pick,
    run_call: Run,
) -> Result<Value, CommandError>
where
    Pick: FnOnce() -> PickFut,
    PickFut: std::future::Future<Output = Result<Option<std::path::PathBuf>, CommandError>>,
    Run: FnOnce(&'static str, Value) -> RunFut,
    RunFut: std::future::Future<Output = Result<Value, CommandError>>,
{
    // The attestation never crosses into the WebView: it is read here, moved into the
    // outbound params, and the daemon strips it before anything is echoed back.
    let (method, mut params) = prepare(op, native_consent::read_current)?;
    if matches!(op, DaemonOp::ProjectAdd { .. }) {
        let Some(folder) = pick_folder().await? else {
            return Ok(Value::Null);
        };
        params["path"] = json!(folder);
    }
    run_call(method, params)
        .await
        .map(|v| scrub_brain_secrets(method, v))
        .map_err(|e| scrub_op_error(op, e))
}

/// Runs one typed op against the attached tammad.
#[tauri::command]
pub async fn daemon_call<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    link: Link<'_>,
    op: DaemonOp,
) -> Result<Value, CommandError> {
    run_daemon_op(
        &op,
        || async {
            use tauri::Manager;
            if let DaemonOp::ProjectAdd {
                drop_token: Some(token),
                ..
            } = &op
            {
                Ok(app
                    .state::<crate::ipc::BridgeState>()
                    .take_dropped_folder(token))
            } else if let DaemonOp::ProjectAdd {
                path: Some(typed), ..
            } = &op
            {
                typed_folder(&typed.0, app.path().home_dir().ok().as_deref()).map(Some)
            } else {
                pick_folder_with_plugin(&app, None).await
            }
        },
        |method, params| async move {
            let client = link.client().await.ok_or_else(|| CommandError {
                code: "DAEMON.NOT_CONNECTED".into(),
                message: "Tamma isn't connected".into(),
                details: None,
            })?;
            // `call` waits as long as the method needs (a chat turn can take minutes).
            client.call(method, params).await.map_err(client_error)
        },
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Desktop names the discovery flow by the id the daemon starts it under.
    #[test]
    fn the_discovery_flow_id_is_the_daemons() {
        assert_eq!(
            REPOS_DISCOVER_FLOW,
            tamma_workflows::shared_flows::REPOS_DISCOVER
        );
    }

    #[test]
    fn desktop_fires_the_discovery_flow_only_with_its_own_triggers() {
        use tamma_workflows::shared_flows::trigger;
        assert_eq!(
            REPOS_DISCOVER_TRIGGERS,
            [trigger::PROJECT_OPENED, trigger::PERSON_REQUEST]
        );
        let ask = |trigger: &str| {
            plan(
                &op(json!({"op":"project_repos_discover","project_id":"p1","trigger":trigger}))
                    .unwrap(),
            )
        };
        for trigger in REPOS_DISCOVER_TRIGGERS {
            assert!(ask(trigger).is_ok(), "{trigger}");
        }
        // `project-added` is the daemon's own.
        for trigger in ["project-added", "project-opend", ""] {
            assert!(ask(trigger).is_err(), "{trigger}");
        }
    }

    /// Desktop cancels only kept flow starts with this op, by the daemon's own prefix.
    #[test]
    fn a_kept_start_cancel_takes_only_a_kept_starts_id() {
        assert_eq!(HELD_PREFIX, tamma_workflows::prompt_wait::HELD_PREFIX);
        let ask = |id: &str| {
            plan(&op(json!({"op": "held_flow_start_cancel", "workflow_id": id})).unwrap())
        };
        let (method, params) = ask("held-1").unwrap();
        assert_eq!(method, "workflow.cancel");
        assert_eq!(params, json!({"workflow_id": "held-1"}));
        for id in ["wf-1", "req-1", "", "held"] {
            assert!(ask(id).is_err(), "{id}");
        }
    }

    fn op(v: Value) -> Result<DaemonOp, serde_json::Error> {
        serde_json::from_value(v)
    }

    #[test]
    fn settings_requests_match_real_daemon_integration_inputs() {
        let cases: Value = serde_json::from_str(include_str!(
            "../../../../crates/tammad/tests/fixtures/desktop-settings.json"
        ))
        .unwrap();
        for case in cases.as_object().unwrap().values() {
            let (method, params) = plan(&op(case["op"].clone()).unwrap()).unwrap();
            assert_eq!(method, case["method"]);
            assert_eq!(params, case["params"]);
        }
    }

    #[test]
    fn dial_op_refuses_per_action_custom_levels() {
        // Per-action custom levels were removed: only the dial value (and surface) passes.
        for extra in [
            json!({"document_overrides": [{"documentType": "plan", "acceptor": "human"}]}),
            json!({"document_type": "plan"}),
            json!({"action_assignments": []}),
            json!({"group_assignments": []}),
        ] {
            let mut raw = json!({"op": "governance_dial_set", "value": 80});
            raw.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            assert!(op(raw.clone()).is_err(), "{raw}");
        }
        assert!(
            op(json!({"op": "governance_dial_set", "value": 80, "surface": "settings"})).is_ok()
        );
    }

    #[test]
    fn repo_hygiene_run_accepts_only_desktop_triggers() {
        for trigger in ["project-added", "schedule", "bogus"] {
            let bad = op(json!({"op":"repo_hygiene_run","project_id":"p1","trigger":trigger}));
            assert!(plan(&bad.unwrap()).is_err(), "{trigger}");
        }
    }

    #[test]
    fn requirements_answers_reach_tammad_as_typed_and_bad_shapes_are_refused() {
        let respond = op(
            json!({"op": "requirements_respond", "run_id": "req-1", "wait_id": "w1",
            "choice": "answer", "note": "  NOTE-CANARY  ",
            "answers": [{"question_id": "r1q1", "answer": "ANSWER-CANARY"},
                        {"question_id": "r1q2", "answer": "   "}]}),
        )
        .unwrap();
        assert!(!format!("{respond:?}").contains("CANARY"));
        let (method, params) = plan(&respond).unwrap();
        assert_eq!(method, "requirements.respond");
        assert_eq!(
            params["answers"],
            json!([{"question_id": "r1q1", "answer": "ANSWER-CANARY"}])
        );
        assert_eq!(params["note"], "NOTE-CANARY");
        let bad_choice = op(
            json!({"op": "requirements_respond", "run_id": "r", "wait_id": "w",
            "choice": "delete"}),
        )
        .unwrap();
        assert!(plan(&bad_choice).is_err());
        let long = op(
            json!({"op": "requirements_respond", "run_id": "r", "wait_id": "w",
            "choice": "change", "change": "x".repeat(8_001)}),
        )
        .unwrap();
        assert!(plan(&long).is_err());
        let bad_route = op(
            json!({"op": "requirements_route", "run_id": "r", "message_id": "m",
            "route": "drop"}),
        )
        .unwrap();
        assert!(plan(&bad_route).is_err());
        // Every route tammad takes passes, Dismiss included: a saved message can be cleared.
        for route in ["answer", "new_request", "dismiss"] {
            let routed = op(json!({"op": "requirements_route", "run_id": "r",
                "message_id": "m", "route": route}))
            .unwrap();
            let (method, params) = plan(&routed).unwrap();
            assert_eq!(method, "requirements.route");
            assert_eq!(params["route"], route);
        }
        assert!(op(
            json!({"op": "requirements_respond", "run_id": "r", "wait_id": "w",
            "choice": "answer", "answered_by": "automation"})
        )
        .is_err());
    }

    #[test]
    fn devrun_answers_reach_tammad_as_typed_and_bad_shapes_are_refused() {
        let respond = op(
            json!({"op": "devruns_respond", "run_id": "dbg-1", "wait_id": "w1",
            "choice": "answer", "note": "  NOTE-CANARY  ", "command_id": "c-1",
            "answers": [{"question_id": "s1q1", "answer": "ANSWER-CANARY"},
                        {"question_id": "s1q2", "answer": "   "}]}),
        )
        .unwrap();
        assert!(!format!("{respond:?}").contains("CANARY"));
        let (method, params) = plan(&respond).unwrap();
        assert_eq!(method, "devruns.respond");
        assert_eq!(
            params["answers"],
            json!([{"question_id": "s1q1", "answer": "ANSWER-CANARY"}])
        );
        assert_eq!(params["note"], "NOTE-CANARY");
        assert_eq!(params["command_id"], "c-1");
        for choice in [
            "proceed",
            "more_info",
            "no_repro",
            "escalate",
            "retry",
            "abort",
            "known_issue",
            "known_issue_fix_next",
            "tech_debt",
            "tech_debt_fix_next",
            "approve",
            "skip",
            "accept",
            "revise",
        ] {
            let ok = op(
                json!({"op": "devruns_respond", "run_id": "r", "wait_id": "w", "choice": choice}),
            )
            .unwrap();
            assert!(plan(&ok).is_ok(), "{choice}");
        }
        // Closed choices only (the daemon refuses a person's `retry` at a coding hand-off).
        for choice in ["expired", "grant", "delete"] {
            let bad = op(
                json!({"op": "devruns_respond", "run_id": "r", "wait_id": "w", "choice": choice}),
            )
            .unwrap();
            assert!(plan(&bad).is_err(), "{choice}");
        }
        let long = op(
            json!({"op": "devruns_respond", "run_id": "r", "wait_id": "w",
            "choice": "more_info", "note": "x".repeat(8_001)}),
        )
        .unwrap();
        assert!(plan(&long).is_err());
        let bad_id = op(json!({"op": "devruns_get", "run_id": "  "})).unwrap();
        assert!(plan(&bad_id).is_err());
        // Nobody but the person answers from here.
        assert!(op(
            json!({"op": "devruns_respond", "run_id": "r", "wait_id": "w",
            "choice": "answer", "answered_by": "automation"})
        )
        .is_err());
        let (_, params) =
            plan(&op(json!({"op": "devruns_list", "limit": 100_000})).unwrap()).unwrap();
        assert_eq!(params["limit"], 200);
    }

    #[test]
    fn every_op_maps_to_one_fixed_method() {
        let cases = [
            (json!({"op":"governance_dial_get"}), "governance.dial.get"),
            (json!({"op":"requirements_list"}), "requirements.list"),
            (
                json!({"op":"requirements_get","run_id":"req-1"}),
                "requirements.get",
            ),
            (
                json!({"op":"requirements_resume","project_id":"p1","thread_id":"orc:p1"}),
                "requirements.resume",
            ),
            (
                json!({"op":"requirements_respond","run_id":"req-1","wait_id":"w1","choice":"answer",
                    "answers":[{"question_id":"r1q1","answer":"Admins"}]}),
                "requirements.respond",
            ),
            (
                json!({"op":"requirements_route","run_id":"req-1","message_id":"m1","route":"new_request"}),
                "requirements.route",
            ),
            (
                json!({"op":"requirements_cancel","run_id":"req-1"}),
                "requirements.cancel",
            ),
            (
                json!({"op":"devruns_list","open_only":false,"limit":50}),
                "devruns.list",
            ),
            (json!({"op":"devruns_get","run_id":"dbg-1"}), "devruns.get"),
            (
                json!({"op":"devruns_resume","project_id":"p1","thread_id":"orc:p1"}),
                "devruns.resume",
            ),
            (
                json!({"op":"devruns_respond","run_id":"dbg-1","wait_id":"w1","choice":"no_repro"}),
                "devruns.respond",
            ),
            (
                json!({"op":"devruns_cancel","run_id":"dbg-1"}),
                "devruns.cancel",
            ),
            (
                json!({"op":"devruns_retry","run_id":"dbg-1","command_id":"c1"}),
                "devruns.retry",
            ),
            (
                json!({"op":"governance_environments_list"}),
                "governance.environments.list",
            ),
            (
                json!({"op":"governance_environments_set","targets":[
                    {"kind":"ssh","name":"web-1","environment":"dev","read_only_role":true}
                ]}),
                "governance.environments.set",
            ),
            (
                json!({"op":"governance_hosts_list","project_id":"p1"}),
                "governance.hosts.list",
            ),
            (json!({"op":"storage_report"}), "storage.report"),
            (json!({"op":"storage_refresh"}), "storage.refresh"),
            (
                json!({"op":"storage_clear_preview","section":"logs","row":"old_logs"}),
                "storage.clear.preview",
            ),
            (
                json!({"op":"storage_clear","section":"worktrees","row":"worktree:wt-1","token":"0a1b2c"}),
                "storage.clear",
            ),
            (
                json!({"op":"governance_hosts_grant","project_id":"p1","host":"api.vendor.example",
                       "port":8443,"source_request_id":"r1"}),
                "governance.hosts.grant",
            ),
            (
                json!({"op":"governance_hosts_revoke","project_id":"p1","entry_id":"ah-1"}),
                "governance.hosts.revoke",
            ),
            (
                json!({"op":"governance_hosts_clear","project_id":"p1","entry_id":"ci-1"}),
                "governance.hosts.clear",
            ),
            (
                json!({"op":"governance_install_hosts_list","project_id":"p1"}),
                "governance.install_hosts.list",
            ),
            (
                json!({"op":"governance_install_hosts_add","host":"npm.corp.internal","port":8443,"scope":"project","project_id":"p1"}),
                "governance.install_hosts.add",
            ),
            (
                json!({"op":"governance_install_hosts_remove","entry_id":"ih-1"}),
                "governance.install_hosts.remove",
            ),
            (
                json!({"op":"governance_design_budget_get","project_id":"p1"}),
                "governance.design_budget.get",
            ),
            (
                json!({"op":"governance_design_budget_set","project_id":"p1","usd":20.0}),
                "governance.design_budget.set",
            ),
            (
                json!({"op":"repo_hygiene_status","project_id":"p1"}),
                "repo.hygiene.status",
            ),
            (
                json!({"op":"repo_hygiene_run","project_id":"p1","trigger":"project-opened"}),
                "repo.hygiene.run",
            ),
            (
                json!({"op":"repo_hygiene_proposal","workflow_id":"wf-1"}),
                "repo.hygiene.proposal",
            ),
            (
                json!({"op":"orc_start_proposal","project_id":"p1","proposal_id":"prop-1"}),
                "orc.start_proposal",
            ),
            (
                json!({"op":"repo_hygiene_keep","workflow_id":"wf-1","path":"a b/.env"}),
                "repo.hygiene.keep",
            ),
            (
                json!({"op":"repo_hygiene_replaced","project_id":"p1"}),
                "repo.hygiene.replaced",
            ),
            (
                json!({"op":"governance_tutorial_status"}),
                "governance.tutorial.status",
            ),
            (
                json!({"op":"governance_tutorial_levels"}),
                "governance.tutorial.levels",
            ),
            (
                json!({"op":"governance_dial_set","value":0}),
                "governance.dial.set",
            ),
            (
                json!({"op":"governance_dial_set","value":80}),
                "governance.dial.set",
            ),
            (
                json!({"op":"routing_order_get","role":"implementer"}),
                "provider.routing.chain.get",
            ),
            (
                json!({"op":"routing_switching_set","threshold":90,"within_tier":true,"switch_back":true,"expected_revision":0}),
                "provider.routing.switching.set",
            ),
            (
                json!({"op":"orc_chat","project_id":"p","text":"hi"}),
                "orc.chat",
            ),
            (
                json!({"op":"orc_peer_send","from_project_id":"p1","to_project_id":"p2","text":"hi"}),
                "orc.peer.send",
            ),
            (
                json!({"op":"orc_peer_status","project_id":"p1","message_id":"m1"}),
                "orc.peer.status",
            ),
            (
                json!({"op":"orc_peer_messages","project_id":"p1"}),
                "orc.peer.messages",
            ),
            (
                json!({"op":"orc_peer_wake","project_id":"p2"}),
                "orc.peer.wake",
            ),
            (
                json!({"op":"orc_peer_reply","project_id":"p2","message_id":"m1","text":"ok"}),
                "orc.peer.reply",
            ),
            (
                json!({"op":"orc_peer_retry_offline","force":true}),
                "orc.peer.retry_offline",
            ),
            (
                json!({"op":"routing_order_get","role":"orchestrator","project_id":"p"}),
                "provider.routing.chain.get",
            ),
            (
                json!({"op":"project_tamma_model_set","project_id":"p","entries":[{"instance_id":"a","model":"m"}]}),
                "provider.routing.chain.set",
            ),
            (
                json!({"op":"project_tamma_model_clear","project_id":"p"}),
                "provider.routing.chain.remove",
            ),
            (
                json!({"op":"project_git_status","project_id":"p"}),
                "project.git_status",
            ),
            (
                json!({"op":"project_git_programs_get","project_id":"p"}),
                "project.git_programs.get",
            ),
            (
                json!({"op":"project_git_programs_answer","project_id":"p","fingerprint":"f1","use":true}),
                "project.git_programs.answer",
            ),
            (
                json!({"op":"project_claude_extensions_get","project_id":"p"}),
                "project.claude_extensions.get",
            ),
            (
                json!({"op":"project_claude_extensions_answer","project_id":"p","entry_id":"mcp:.mcp.json:srv","digest":"d1","allow":true}),
                "project.claude_extensions.answer",
            ),
            (
                json!({"op":"project_git_init","project_id":"p"}),
                "project.git_init",
            ),
            (
                json!({"op":"project_jev_reasoning_get","project_id":"p"}),
                "project.jev_reasoning.get",
            ),
            (
                json!({"op":"project_jev_reasoning_set","project_id":"p","enabled":true}),
                "project.jev_reasoning.set",
            ),
            (json!({"op":"secret_hook_status"}), "secret_hook.status"),
            (
                json!({"op":"secret_hook_set","enabled":false}),
                "secret_hook.set",
            ),
            (
                json!({"op":"project_secret_hook_set","project_id":"p","enabled":null}),
                "project.secret_hook.set",
            ),
            (json!({"op":"roles_get"}), "provider.roles.get"),
            (
                json!({"op":"roles_set","roles":[{"role":"developer","entries":[{"instance_id":"a","model":"m"}]}],"expected_revision":3}),
                "provider.roles.set",
            ),
            (json!({"op":"tamma_status"}), "orc.status"),
            (json!({"op":"tamma_status","project_id":"p"}), "orc.status"),
            (
                json!({"op":"thread_send","thread_id":"t","text":"hi"}),
                "thread.send",
            ),
            (
                json!({"op":"orc_steer_mirror","project_id":"p","sub_thread_id":"t","text":"hi"}),
                "orc.steer_mirror",
            ),
            (json!({"op":"provider_turn_list"}), "provider.turn.list"),
            (
                json!({"op":"activity_list","project_id":"p"}),
                "activity.list",
            ),
            (
                json!({"op":"activity_updates","project_id":"p","after_seq":"0"}),
                "activity.updates",
            ),
            (
                json!({"op":"activity_replay","project_id":"p","run_id":"r"}),
                "activity.replay",
            ),
            (
                json!({"op":"activity_replay_state","project_id":"p","run_id":"r","seq":"1"}),
                "activity.replay_state",
            ),
            (
                json!({"op":"workflow_resume","workflow_id":"wf-1","force_retest":true,"wait":false}),
                "workflow.resume",
            ),
            (json!({"op": "pty_list"}), "pty.list"),
            (json!({"op": "worktree_list"}), "worktree.list"),
            (
                json!({"op": "worktree_deps_retry", "worktree_id": "wt-1", "allow_hosts": [{"host": "packages.example", "port": 443}]}),
                "worktree.deps_retry",
            ),
            (
                json!({"op": "diff_page", "checkpoint_id": "cp-1"}),
                "worktree.diff",
            ),
            (
                json!({"op": "checkpoint_restore", "checkpoint_id": "cp-1", "expected_generation": 3}),
                "worktree.restore",
            ),
            (
                json!({"op": "pr_read", "repo": "acme/app", "number": 7}),
                "forge.pr.read",
            ),
            (
                json!({"op": "ci_checks", "repo": "acme/app", "number": 7}),
                "forge.ci.checks",
            ),
            (
                json!({"op": "stack_status", "stack_id": "s1"}),
                "stack.status",
            ),
            (
                json!({"op": "pty_lease_acquire", "terminal_id": "t1", "takeover": true}),
                "pty.lease.acquire",
            ),
            (
                json!({"op": "pty_lease_release", "terminal_id": "t1"}),
                "pty.lease.release",
            ),
            (json!({"op": "pty_kill", "terminal_id": "t1"}), "pty.kill"),
            (json!({"op": "quota_snapshot"}), "provider.quota.snapshot"),
            (
                json!({"op": "provider_quota_probe", "instance_id": "a"}),
                "provider.quota.probe",
            ),
            (
                json!({"op": "limits_try_again", "instance_id": "a"}),
                "provider.limits.try_again",
            ),
            (
                json!({"op": "provider_account_list"}),
                "provider.account.list",
            ),
            (
                json!({"op": "provider_account_register", "instance_id": "claude-main", "driver": "claudeAgent", "display_name": "Claude", "accent_color": "#2563eb", "binary": "/usr/local/bin/claude"}),
                "provider.account.register",
            ),
            (
                json!({"op": "provider_account_update", "instance_id": "claude-main", "display_name": "Claude Work", "enabled": false, "accent_color": "#10b981", "binary": ""}),
                "provider.account.update",
            ),
            (
                json!({"op": "provider_detect", "driver": "claudeAgent"}),
                "provider.detect",
            ),
            (
                json!({"op": "provider_tools_refresh", "force": true}),
                "provider.tools.refresh",
            ),
            (
                json!({"op": "provider_login_terminal_start", "instance_id": "claude-main", "rows": 24, "cols": 80}),
                "provider.account.login.terminal",
            ),
            (
                json!({"op": "provider_account_remove", "instance_id": "claude-main"}),
                "provider.account.remove",
            ),
            (
                json!({"op": "provider_account_credential_set", "instance_id": "openai-api", "credential": {"source": "env", "var": "OPENAI_API_KEY"}}),
                "provider.account.credential.set",
            ),
            (
                json!({"op": "provider_account_signout", "instance_id": "claude-main"}),
                "provider.account.signout",
            ),
            (
                json!({"op": "provider_account_env_set", "instance_id": "glm", "name": "Z_AI_API_KEY", "value": "k", "secret": true}),
                "provider.account.env.set",
            ),
            (
                json!({"op": "provider_account_env_remove", "instance_id": "glm", "name": "Z_AI_API_KEY"}),
                "provider.account.env.remove",
            ),
            (
                json!({"op": "provider_setup_check", "instance_id": "a"}),
                "provider.account.setup.check",
            ),
            (
                json!({"op": "provider_login_start", "instance_id": "a"}),
                "provider.account.login.start",
            ),
            (
                json!({"op": "provider_login_status", "login_id": "l1"}),
                "provider.account.login.status",
            ),
            (
                json!({"op": "provider_login_cancel", "login_id": "l1"}),
                "provider.account.login.cancel",
            ),
            (
                json!({"op": "provider_login_submit_code", "login_id": "l1", "code": "4/abc"}),
                "provider.account.login.submit_code",
            ),
            (
                json!({"op": "provider_agy_version", "instance_id": "a"}),
                "provider.account.agy.version",
            ),
            (
                json!({"op": "provider_agy_hint", "instance_id": "a"}),
                "provider.account.agy.hint",
            ),
            (
                json!({"op": "provider_agy_update", "instance_id": "a"}),
                "provider.account.agy.update",
            ),
            (
                json!({"op": "provider_cli_install_plan", "driver": "acpRegistry:kimi-code"}),
                "provider.cli.install.plan",
            ),
            (
                json!({"op": "provider_cli_install", "driver": "claudeAgent", "confirmed": true, "rows": 24, "cols": 88}),
                "provider.cli.install",
            ),
            (
                json!({"op": "provider_cli_install_direct", "driver": "antigravity", "confirmed": true}),
                "provider.cli.install.direct",
            ),
            (
                json!({"op": "provider_models_refresh", "instance_id": "a"}),
                "provider.account.models.refresh",
            ),
            (
                json!({"op": "provider_turn_start", "workflow_id": "wf", "input": "go"}),
                "provider.turn.start",
            ),
            (
                json!({"op": "provider_turn_steer", "turn_id": "t", "input": "faster"}),
                "provider.turn.steer",
            ),
            (
                json!({"op": "provider_turn_cancel", "turn_id": "t"}),
                "provider.turn.cancel",
            ),
            (
                json!({"op": "provider_approval_respond", "turn_id": "t", "request_id": "r", "decision": "allow_once"}),
                "provider.turn.approval.respond",
            ),
            (
                json!({"op": "provider_turn_events", "turn_id": "t", "after_seq": 4}),
                "provider.turn.events",
            ),
            (json!({"op": "budget_status"}), "provider.budget.status"),
            (
                json!({"op": "usage_totals", "run_id": "wf-1", "group_by": ["role", "account"]}),
                "provider.usage.totals",
            ),
            (
                json!({"op": "routing_simulate", "role": "coder"}),
                "provider.routing.simulate",
            ),
            (
                json!({"op": "routing_switch_accept", "workflow_id": "orc-shop", "offer_id": "o-1", "instance_id": "claude-msd", "model": "opus"}),
                "provider.routing.switch.accept",
            ),
            (
                json!({"op": "thread_tree", "thread_id": "th-1"}),
                "thread.tree",
            ),
            (
                json!({"op": "thread_merge_back", "thread_id": "th-1"}),
                "thread.merge_back",
            ),
            (
                json!({"op": "config_resolve", "toml": true}),
                "config.resolve",
            ),
            (
                json!({"op": "config_validate", "content": "autonomy = 80"}),
                "config.validate",
            ),
            (
                json!({"op": "config_provenance", "path": "routing.default"}),
                "config.provenance",
            ),
            (
                json!({"op": "config_set_local", "path": "agents.messaging.enabled", "value": false}),
                "config.set_local",
            ),
            (json!({"op": "config_prompts"}), "config.prompts"),
            (
                json!({"op": "config_prompt", "role": "tester", "action": "write-tests"}),
                "config.prompt",
            ),
            (
                json!({"op": "config_prompt_set", "role": "senior_developer", "action": "code-review", "body": "Review it."}),
                "config.prompt_set",
            ),
            (
                json!({"op": "config_prompt_reset", "role": "tester", "action": "_system"}),
                "config.prompt_reset",
            ),
            (
                json!({"op": "import_legacy", "archive_path": "/tmp/export.tar", "dry_run": true}),
                "import.legacy_v1",
            ),
            (
                json!({"op": "import_reauth_complete", "requirement_id": "rq-1"}),
                "import.reauth.complete",
            ),
            (
                json!({"op": "document_list", "document_type": "plan"}),
                "document.list",
            ),
            (
                json!({"op": "document_lineage", "document_id": "doc-1"}),
                "document.lineage",
            ),
            (
                json!({"op": "connector_account_list"}),
                "connector.account.list",
            ),
            (
                json!({"op": "connector_account_status", "account_id": "gh-work", "probe": true}),
                "connector.account.status",
            ),
            (
                json!({"op": "connector_sync_run", "resource": "github_project:PVT_demo"}),
                "connector.sync.run",
            ),
            (json!({"op": "stack_list"}), "stack.list"),
            (
                json!({"op": "handoff_plan", "workflow_id": "wf-1", "target_instance_id": "claude-max"}),
                "provider.handoff.plan",
            ),
            (
                json!({"op": "stack_merge", "stack_id": "s1", "confirmed": true}),
                "stack.merge",
            ),
            (
                json!({"op": "linear_doc_publish", "linear_project_id": "p1", "document_id": "doc-1"}),
                "tracker.linear.doc.publish",
            ),
            (
                json!({"op": "linear_doc_reconcile", "publication_id": "pub-1"}),
                "tracker.linear.doc.reconcile",
            ),
            (
                json!({"op": "provider_signins_detect"}),
                "provider.signins.detect",
            ),
        ];
        for (raw, method) in cases {
            let parsed = op(raw.clone()).unwrap_or_else(|e| panic!("{raw}: {e}"));
            assert_eq!(plan(&parsed).expect("valid op").0, method, "{raw}");
        }
        // Decision 15: "allow_session" is removed and must be rejected at the host boundary.
        assert!(
            op(json!({"op": "provider_approval_respond", "turn_id": "t", "request_id": "r", "decision": "allow_session"})).is_err(),
            "allow_session must be rejected"
        );
    }

    #[test]
    fn provider_setup_and_turn_ops_are_closed_and_secret_free() {
        // No op accepts a credential: sign-in is the provider's official flow in the daemon.
        for raw in [
            json!({"op": "provider_login_start", "instance_id": "a", "credential": {"source": "inline"}}),
            json!({"op": "provider_setup_check", "instance_id": "a", "value": "x"}),
            json!({"op": "provider_turn_events", "turn_id": "t", "wait_ms": 30000}),
            json!({"op": "provider_approval_respond", "turn_id": "t", "request_id": "r", "decision": "always"}),
        ] {
            assert!(op(raw.clone()).is_err(), "{raw}");
        }
        let both = op(json!({"op": "provider_login_status", "login_id": "l", "instance_id": "a"}))
            .unwrap();
        assert!(plan(&both).is_err());
        let neither = op(json!({"op": "provider_login_status"})).unwrap();
        assert!(plan(&neither).is_err());
        let empty =
            op(json!({"op": "provider_turn_start", "workflow_id": "wf", "input": "  "})).unwrap();
        assert!(plan(&empty).is_err());
        let fast = op(json!({"op": "provider_turn_start", "workflow_id": "wf", "input": "x", "approval_timeout_ms": 10})).unwrap();
        assert!(plan(&fast).is_err());
        let big = op(json!({"op": "provider_turn_steer", "turn_id": "t", "input": "x".repeat(MAX_STEER + 1)})).unwrap();
        assert!(plan(&big).is_err());

        let start = op(
            json!({"op": "provider_turn_start", "workflow_id": "wf", "input": "go",
                              "interactive": true, "approval_timeout_ms": 60000}),
        )
        .unwrap();
        let (_, params) = plan(&start).unwrap();
        assert_eq!(
            params,
            json!({"workflow_id": "wf", "input": "go", "interactive": true, "approval_timeout_ms": 60000})
        );
        let respond = op(json!({"op": "provider_approval_respond", "turn_id": "t", "request_id": "r", "decision": "deny", "reason": "no"})).unwrap();
        assert_eq!(plan(&respond).unwrap().1["decision"], "deny");
        assert_eq!(
            MAX_DENY_REASON,
            tamma_providers::turns::DENY_REASON_MAX_BYTES
        );
        let arabic = "ل".repeat(MAX_DENY_REASON / 2);
        let deny_with = |reason: &str| {
            let o = op(json!({"op": "provider_approval_respond", "turn_id": "t", "request_id": "r", "decision": "deny", "reason": reason})).unwrap();
            plan(&o).map(|(_, params)| params)
        };
        assert_eq!(deny_with(&arabic).unwrap()["reason"], arabic);
        assert!(deny_with(&format!("{arabic}x")).is_err());
        let events =
            op(json!({"op": "provider_turn_events", "turn_id": "t", "limit": 5000})).unwrap();
        let (_, params) = plan(&events).unwrap();
        assert_eq!(
            params,
            json!({"turn_id": "t", "after_seq": 0, "limit": 1000})
        );
        assert_eq!(consent_of(&events), Consent::NotRequired);
    }

    #[test]
    fn brain_ops_are_closed_and_carry_no_credentials() {
        let cases = [
            (json!({"op": "brain_status"}), "brain.status"),
            (
                json!({"op": "brain_configure", "tamma_ai_enabled": true}),
                "brain.configure",
            ),
            (
                json!({"op": "brain_configure", "engine": "lite"}),
                "brain.configure",
            ),
            (
                json!({"op": "brain_device_register", "label": "Laptop"}),
                "brain.device.register",
            ),
            (json!({"op": "brain_device_revoke"}), "brain.device.revoke"),
            (
                json!({"op": "brain_run_start", "workflow_id": "feature.v1", "title": "Fix", "labels": ["bug"]}),
                "brain.run.start",
            ),
            (
                json!({"op": "brain_run_status", "run_id": "run-1"}),
                "brain.run.status",
            ),
            (
                json!({"op": "brain_run_list", "limit": 9999}),
                "brain.run.list",
            ),
            (
                json!({"op": "brain_run_cancel", "run_id": "run-1"}),
                "brain.run.cancel",
            ),
            (json!({"op": "brain_run_pending"}), "brain.run.pending"),
            (
                json!({"op": "brain_run_respond", "run_id": "run-1", "wait_id": "wait-1", "choice": "approve"}),
                "brain.run.respond",
            ),
        ];
        for (raw, method) in cases {
            let parsed = op(raw.clone()).unwrap();
            assert_eq!(consent_of(&parsed), Consent::NotRequired);
            let (m, params) = plan(&parsed).unwrap();
            assert_eq!(m, method, "{raw}");
            if method == "brain.run.list" {
                assert_eq!(params["limit"], json!(200));
            }
            if method == "brain.run.start" {
                assert_eq!(params["issue"]["title"], json!("Fix"));
                assert_eq!(params["wait"], json!(false));
                assert!(params.get("definition").is_none());
            }
        }
        // No credential-carrying op exists, and credentials / custom workflows are refused by
        // shape.
        assert!(op(json!({"op": "brain_auth_set_session", "seat_jwt": "x"})).is_err());
        // An answer reaches tammad as typed and is never printed by `Debug`.
        let answer = "ANSWER-CANARY ship it";
        let respond = op(
            json!({"op": "brain_run_respond", "run_id": "run-1", "wait_id": "wait-1",
            "choice": "approve", "answer": answer}),
        )
        .unwrap();
        assert!(!format!("{respond:?}").contains("ANSWER-CANARY"));
        let (_, params) = plan(&respond).unwrap();
        assert_eq!(params["answer"], answer);
        assert_eq!(params["answered_by"], "user");
        let long = op(
            json!({"op": "brain_run_respond", "run_id": "r", "wait_id": "w",
            "choice": "c", "answer": "x".repeat(4_001)}),
        )
        .unwrap();
        assert!(plan(&long).is_err());
        assert!(op(json!({"op": "brain_configure", "seat_jwt": "x"})).is_err());
        let fast = op(json!({"op": "brain_configure", "engine": "fast"})).unwrap();
        assert!(plan(&fast).is_err());
        let (_, params) =
            plan(&op(json!({"op": "brain_configure", "engine": "full"})).unwrap()).unwrap();
        assert_eq!(params, json!({"engine": "full"}));
        assert!(op(
            json!({"op": "brain_run_start", "workflow_id": "w", "title": "t", "definition": {}})
        )
        .is_err());
        assert!(op(
            json!({"op": "brain_run_start", "workflow_id": "w", "title": "t", "steps": []})
        )
        .is_err());
        // The WebView cannot re-point the Brain origin.
        assert!(
            op(json!({"op": "brain_configure", "brain_url": "https://elsewhere.example"})).is_err()
        );
        let bad_wf =
            op(json!({"op": "brain_run_start", "workflow_id": "a b", "title": "t"})).unwrap();
        assert!(plan(&bad_wf).is_err());
        let empty_title =
            op(json!({"op": "brain_run_start", "workflow_id": "w", "title": "  "})).unwrap();
        assert!(plan(&empty_title).is_err());
    }

    #[test]
    fn a_check_says_when_the_person_asked_for_it() {
        for person in [true, false] {
            let raw = json!({"op": "quota_probe", "instance_id": "a", "person": person});
            let (_, params) = plan(&op(raw).unwrap()).unwrap();
            assert_eq!(params.get("person").is_some(), person);
        }
    }

    #[test]
    fn brain_sign_in_ops_are_closed_and_carry_no_credentials() {
        let cases = [
            (json!({"op": "brain_login_start"}), "brain.login.start"),
            (
                json!({"op": "brain_login_start", "label": " Laptop "}),
                "brain.login.start",
            ),
            (json!({"op": "brain_login_status"}), "brain.login.status"),
            (
                json!({"op": "brain_login_status", "login_id": "login-1"}),
                "brain.login.status",
            ),
            (
                json!({"op": "brain_login_cancel", "login_id": "login-1"}),
                "brain.login.cancel",
            ),
            (json!({"op": "brain_logout"}), "brain.logout"),
        ];
        for (raw, method) in cases {
            let parsed = op(raw.clone()).unwrap();
            assert_eq!(consent_of(&parsed), Consent::NotRequired);
            let (m, params) = plan(&parsed).unwrap();
            assert_eq!(m, method, "{raw}");
            let keys: Vec<&String> = params.as_object().unwrap().keys().collect();
            assert!(
                keys.iter().all(|k| *k == "label" || *k == "login_id"),
                "{keys:?}"
            );
            if raw.get("label").is_some() {
                assert_eq!(params["label"], json!("Laptop"));
            }
        }
        for raw in [
            json!({"op": "brain_login_start", "device_code": "x"}),
            json!({"op": "brain_login_start", "auth_url": "https://elsewhere.example"}),
            json!({"op": "brain_login_status", "seat_jwt": "x"}),
            json!({"op": "brain_login_cancel", "refresh_token": "x"}),
            json!({"op": "brain_logout", "refresh_token": "x"}),
        ] {
            assert!(op(raw.clone()).is_err(), "{raw}");
        }
        let blank = op(json!({"op": "brain_login_start", "label": "  "})).unwrap();
        assert!(plan(&blank).is_err());
        let bad_id = op(json!({"op": "brain_login_status", "login_id": "a\u{7}"})).unwrap();
        assert!(plan(&bad_id).is_err());
    }

    #[test]
    fn github_app_ops_are_closed_and_carry_only_a_typed_code() {
        let cases = [
            (json!({"op": "brain_github_status"}), "brain.github.status"),
            (
                json!({"op": "brain_github_connect_start"}),
                "brain.github.connect.start",
            ),
            (
                json!({"op": "brain_github_connect_code", "code": " abcde-12345 "}),
                "brain.github.connect.code",
            ),
            (
                json!({"op": "brain_github_connect_cancel"}),
                "brain.github.connect.cancel",
            ),
            (
                json!({"op": "brain_github_disconnect"}),
                "brain.github.disconnect",
            ),
            (json!({"op": "brain_github_sync"}), "brain.github.sync"),
        ];
        for (raw, method) in cases {
            let parsed = op(raw.clone()).unwrap();
            assert_eq!(consent_of(&parsed), Consent::NotRequired);
            let (m, params) = plan(&parsed).unwrap();
            assert_eq!(m, method, "{raw}");
            let keys: Vec<&String> = params.as_object().unwrap().keys().collect();
            assert!(keys.iter().all(|k| *k == "code"), "{keys:?}");
            if raw.get("code").is_some() {
                assert_eq!(params["code"], json!("abcde-12345"));
            }
        }
        for raw in [
            json!({"op": "brain_github_connect_start", "port": 8080}),
            json!({"op": "brain_github_connect_start", "brain_url": "https://elsewhere.example"}),
            json!({"op": "brain_github_status", "installation_id": 1}),
            json!({"op": "brain_github_connect_code"}),
            json!({"op": "brain_github_disconnect", "repo_id": 5}),
        ] {
            assert!(op(raw.clone()).is_err(), "{raw}");
        }
        for code in ["", "   ", "abc<script>", "x".repeat(40).as_str()] {
            let parsed = op(json!({"op": "brain_github_connect_code", "code": code})).unwrap();
            assert!(plan(&parsed).is_err(), "{code}");
        }
    }

    #[test]
    fn brain_responses_are_scrubbed_of_secret_keys() {
        let v = json!({
            "status": "completed",
            "device_code": "dc",
            "nested": {"seat_jwt": "s", "keep": 1, "list": [{"refresh_token": "r", "ok": true}]},
            "ticket": "t",
        });
        let out = scrub_brain_secrets("brain.login.status", v.clone());
        assert_eq!(
            out,
            json!({"status": "completed", "nested": {"keep": 1, "list": [{"ok": true}]}})
        );
        // Other methods are untouched.
        assert_eq!(scrub_brain_secrets("pty.list", v.clone()), v);
    }

    #[test]
    fn brain_error_codes_surface_verbatim_and_others_stay_generic() {
        use crate::daemon_client::RpcError;
        let rpc = |data: Value| {
            ClientError::Rpc(RpcError {
                code: -32600,
                message: "x".into(),
                data: Some(data),
            })
        };
        assert_eq!(
            client_error(rpc(json!({"code": "ENTITLEMENT.TAMMA_AI_REQUIRED"}))).code,
            "ENTITLEMENT.TAMMA_AI_REQUIRED"
        );
        assert_eq!(
            client_error(rpc(json!({"code": "WORKFLOW.VERSION_RETIRED"}))).code,
            "WORKFLOW.VERSION_RETIRED"
        );
        assert_eq!(
            client_error(rpc(json!({"code": "WORKFLOW.NOT_AVAILABLE"}))).code,
            "WORKFLOW.NOT_AVAILABLE"
        );
        // A held message already routed: Desktop says "already handled" in the person's words.
        assert_eq!(
            client_error(rpc(json!({"code": "WORKFLOW.HELD_MESSAGE_GONE"}))).code,
            "WORKFLOW.HELD_MESSAGE_GONE"
        );
        assert_eq!(
            client_error(rpc(json!({"code": "PROMPT.TOO_LARGE"}))).code,
            "PROMPT.TOO_LARGE"
        );
        assert_eq!(
            client_error(rpc(json!({"code": "LAWH.NOT_FOUND"}))).code,
            "DAEMON.RPC_ERROR"
        );
        assert_eq!(
            client_error(rpc(json!({"code": "BRAIN.<script>"}))).code,
            "DAEMON.RPC_ERROR"
        );
    }

    #[test]
    fn unknown_ops_and_fields_are_rejected() {
        assert!(op(json!({"op": "daemon_shutdown"})).is_err());
        assert!(op(json!({"op": "raw", "method": "daemon.shutdown"})).is_err());
        assert!(op(json!({"op": "pty_list", "method": "daemon.shutdown"})).is_err());
    }

    #[test]
    fn params_are_validated_and_bounded() {
        for bad_label in [
            json!({"kind":"vpn","name":"a","environment":"dev"}),
            json!({"kind":"ssh","name":"a","environment":"production"}),
            json!({"kind":"ssh","name":" ","environment":"dev"}),
            json!({"kind":"ssh","name":"a\nb","environment":"dev"}),
        ] {
            let o =
                op(json!({"op": "governance_environments_set", "targets": [bad_label]})).unwrap();
            assert!(plan(&o).is_err());
        }
        for bad_host in [
            json!({"op": "governance_hosts_grant", "project_id": "p", "host": ""}),
            json!({"op": "governance_hosts_grant", "project_id": "p", "host": "a b.example"}),
            json!({"op": "governance_hosts_grant", "project_id": "p", "host": "https://a.example"}),
            json!({"op": "governance_hosts_grant", "project_id": "p", "host": "a.example", "port": 0}),
            json!({"op": "governance_hosts_grant", "project_id": "p", "host": "a.example", "kind": "any"}),
            json!({"op": "governance_hosts_grant", "project_id": "", "host": "a.example"}),
            json!({"op": "governance_hosts_revoke", "project_id": "p", "entry_id": ""}),
            json!({"op": "governance_design_budget_set", "project_id": "p", "usd": 10_000.01}),
            json!({"op": "governance_design_budget_set", "project_id": "p", "usd": -0.5}),
            json!({"op": "governance_design_budget_set", "project_id": "", "usd": 5}),
            json!({"op": "governance_design_budget_get", "project_id": ""}),
        ] {
            let o = op(bad_host.clone()).unwrap();
            assert!(plan(&o).is_err(), "{bad_host}");
        }
        let diff = op(json!({"op": "diff_page", "worktree_id": "w"})).unwrap();
        assert!(plan(&diff).is_err(), "needs checkpoint_id or worktree+turn");
        let rel = op(json!({"op": "import_legacy", "archive_path": "../etc/passwd"})).unwrap();
        assert!(plan(&rel).is_err());
        let traversal = op(json!({"op": "import_legacy", "archive_path": "/a/../b"})).unwrap();
        assert!(plan(&traversal).is_err());
        let bad_repo = op(json!({"op": "pr_read", "repo": "acme", "number": 1})).unwrap();
        assert!(plan(&bad_repo).is_err());
        let bad_sha = op(
            json!({"op": "pr_review", "repo": "a/b", "number": 1, "commit_sha": "zz", "body": "x"}),
        )
        .unwrap();
        assert!(plan(&bad_sha).is_err());
        let rows =
            op(json!({"op": "diff_page", "checkpoint_id": "c", "max_rows": 999999})).unwrap();
        assert_eq!(plan(&rows).unwrap().1["max_rows"], json!(2000));
        for bad_prompt in [
            json!({"op": "config_prompt_set", "role": "../x", "action": "code-review", "body": "b"}),
            json!({"op": "config_prompt_set", "role": "Tester", "action": "write-tests", "body": "b"}),
            json!({"op": "config_prompt_set", "role": "tester", "action": "a/b", "body": "b"}),
            json!({"op": "config_prompt_reset", "role": "tester", "action": ""}),
            json!({"op": "config_prompt_set", "role": "tester", "action": "write-tests", "body": "a\u{0}b"}),
            json!({"op": "config_prompt_set", "role": "tester", "action": "write-tests", "body": "b", "scope": "repo", "repo_path": "/work/app"}),
            json!({"op": "config_prompt_set", "role": "tester", "action": "write-tests", "body": "b", "scope": "project"}),
            json!({"op": "config_prompt_reset", "role": "tester", "action": "write-tests", "scope": "project"}),
            json!({"op": "config_prompt", "role": "../x", "action": "write-tests"}),
            json!({"op": "config_prompts", "after": "x".repeat(257)}),
            json!({"op": "config_prompts", "after": "roles/tester/a\u{0}b"}),
        ] {
            let o = op(bad_prompt.clone()).unwrap();
            assert!(plan(&o).is_err(), "{bad_prompt}");
        }
        let project = op(json!({"op": "config_prompt_reset", "role": "tester", "action": "write-tests", "scope": "project", "repo_path": "/work/app"})).unwrap();
        let (method, params) = plan(&project).unwrap();
        assert_eq!(method, "config.prompt_reset");
        assert_eq!(params["scope"], json!("project"));
        assert_eq!(params["repo_path"], json!("/work/app"));
        let user = op(json!({"op": "config_prompt_set", "role": "tester", "action": "write-tests", "body": "b"})).unwrap();
        assert!(
            plan(&user).unwrap().1.get("scope").is_none(),
            "user scope is the default"
        );
    }

    #[test]
    fn connector_and_document_ops_are_validated() {
        let both =
            op(json!({"op": "document_lineage", "document_id": "d", "issue_id": "i"})).unwrap();
        assert!(plan(&both).is_err(), "exactly one lineage anchor");
        let none = op(json!({"op": "document_lineage"})).unwrap();
        assert!(plan(&none).is_err());
        let kind = op(json!({"op": "document_list", "document_type": "novel"})).unwrap();
        assert!(plan(&kind).is_err(), "only the 17 typed kinds");
        assert_eq!(
            resource("repo:group/sub/repo").unwrap(),
            "repo:group/sub/repo"
        );
        assert!(resource("repo:group/../repo").is_err());
        let sel = op(json!({"op": "connector_sync_run", "resource": "linear; rm -rf"})).unwrap();
        assert!(plan(&sel).is_err());
        let conn = op(json!({"op": "connector_account_list", "kind": "svn"})).unwrap();
        assert!(plan(&conn).is_err());
        let merge = op(json!({"op": "stack_merge", "stack_id": "s1"})).unwrap();
        let (_, params) = plan(&merge).unwrap();
        assert_eq!(
            params["confirmed"],
            json!(false),
            "never implicitly confirmed"
        );
        assert!(params["command_id"].as_str().is_some_and(|s| !s.is_empty()));
        assert_eq!(DOCUMENT_TYPES.len(), 18);
    }

    #[test]
    fn reading_room_publish_is_local_and_idempotent() {
        let digest_hex = "a".repeat(64);
        let publish = op(json!({
            "op": "lawh_publish_document",
            "document": {"document_id": "doc-7", "document_type": "plan", "revision": 3,
                         "digest": format!("sha256:{digest_hex}"), "body": {"summary": "x"}}
        }))
        .unwrap();
        let (method, params) = plan(&publish).unwrap();
        assert_eq!(method, "lawh.publish_document");
        assert_eq!(params["destination"], json!("local"));
        assert_eq!(params["idempotency_key"], json!("desktop:doc-7:3"));
        let raw_body = op(json!({
            "op": "lawh_publish_document",
            "document": {"document_id": "d", "document_type": "plan", "digest": digest_hex, "body": "text"}
        }))
        .unwrap();
        assert!(plan(&raw_body).is_err(), "body must be an object");
        let bad_digest = op(json!({
            "op": "lawh_publish_document",
            "document": {"document_id": "d", "document_type": "plan", "digest": "zz", "body": {}}
        }))
        .unwrap();
        assert!(plan(&bad_digest).is_err());
    }

    #[test]
    fn review_is_revision_bound_and_receipted() {
        let review = op(json!({
            "op": "pr_review", "repo": "acme/app", "number": 4,
            "commit_sha": "ABCDEF1234", "body": "lgtm",
            "comments": [{"path": "src/a.rs", "line": 3, "body": "nit"}]
        }))
        .unwrap();
        let (method, params) = plan(&review).unwrap();
        assert_eq!(method, "forge.pr.review");
        assert_eq!(params["commit_sha"], json!("abcdef1234"));
        assert_eq!(params["event"], json!("comment"));
        assert!(params["command_id"].as_str().is_some_and(|s| !s.is_empty()));
    }

    // -- D11 native consent ------------------------------------------------------

    const FAKE_ATTESTATION: &str =
        "feedfacecafebeef00112233445566778899aabbccddeeff0011223344556677";

    /// Every consent-gated op, confirmed, with the method it must map to.
    fn consent_ops() -> Vec<(Value, &'static str)> {
        vec![
            (
                json!({"op": "computer_use_lease_acquire", "thread_id": "t", "window_id": 1,
                       "allowed_actions": ["inspect", "press"], "human_confirmed": true}),
                "computer_use.lease.acquire",
            ),
            (
                json!({"op": "computer_use_mode_set", "mode": "confirm_each_mutation", "human_confirmed": true}),
                "computer_use.mode.set",
            ),
            (
                json!({"op": "computer_use_human_input", "signal": {"signal": "mouse_moved", "x": 3, "y": 4}, "human_confirmed": true}),
                "computer_use.human_input",
            ),
            (
                json!({"op": "computer_use_reconcile", "action_id": "ca_1", "human_confirmed": true}),
                "computer_use.reconcile",
            ),
            (
                json!({"op": "device_session_resume", "thread_id": "t", "session_id": "ds_1", "human_confirmed": true}),
                "device.session.resume",
            ),
            (
                json!({"op": "browser_profile_delete", "profile_id": "default", "human_confirmed": true}),
                "browser.profile.delete",
            ),
        ]
    }

    #[test]
    fn attestation_is_attached_only_to_human_confirmed_native_ops() {
        for (raw, method) in consent_ops() {
            let parsed = op(raw.clone()).unwrap_or_else(|e| panic!("{raw}: {e}"));
            assert_eq!(consent_of(&parsed), Consent::Confirmed, "{raw}");
            let mut reads = 0;
            let (m, params) = prepare(&parsed, || {
                reads += 1;
                Ok(Attestation::for_test(FAKE_ATTESTATION))
            })
            .unwrap_or_else(|e| panic!("{raw}: {}", e.code));
            assert_eq!(m, method, "{raw}");
            assert_eq!(
                reads, 1,
                "read exactly once, freshly, per confirmed call: {raw}"
            );
            assert!(
                params[ATTESTATION_PARAM].as_str() == Some(FAKE_ATTESTATION),
                "confirmed op carries the attestation: {raw}"
            );
        }
        let lease = op(consent_ops()[0].0.clone()).unwrap();
        let (_, params) = prepare(&lease, || Ok(Attestation::for_test(FAKE_ATTESTATION))).unwrap();
        assert_eq!(params["approved_by_human"], json!(true));
        assert_eq!(params["entry_point"], json!("desktop"));
    }

    #[test]
    fn unconfirmed_native_ops_never_read_or_attach_the_attestation() {
        for (mut raw, _) in consent_ops() {
            for confirmation in [None, Some(false)] {
                match confirmation {
                    None => raw.as_object_mut().unwrap().remove("human_confirmed"),
                    Some(v) => raw
                        .as_object_mut()
                        .unwrap()
                        .insert("human_confirmed".into(), json!(v)),
                };
                let parsed = op(raw.clone()).unwrap();
                assert_eq!(consent_of(&parsed), Consent::Unconfirmed, "{raw}");
                let mut reads = 0;
                let err = prepare(&parsed, || {
                    reads += 1;
                    Ok(Attestation::for_test(FAKE_ATTESTATION))
                })
                .expect_err("unconfirmed consent op is refused host-side");
                assert_eq!(err.code, "CONSENT.NOT_CONFIRMED");
                assert_eq!(reads, 0, "the attestation is never read: {raw}");
                // Even the bare plan never asserts human approval without confirmation.
                let (_, params) = plan(&parsed).unwrap();
                assert!(params.get(ATTESTATION_PARAM).is_none());
                assert!(params.get("approved_by_human").is_none());
                assert!(params.get("by_human").is_none());
                assert!(params.get("entry_point").is_none());
            }
        }
    }

    #[test]
    fn non_consent_ops_never_read_or_attach_the_attestation() {
        let ordinary = [
            json!({"op": "pty_list"}),
            json!({"op": "quota_snapshot"}),
            json!({"op": "stack_merge", "stack_id": "s1", "confirmed": true}),
            json!({"op": "thread_tree", "thread_id": "th-1"}),
            json!({"op": "connector_account_status", "account_id": "gh-work", "probe": true}),
        ];
        for raw in ordinary {
            let parsed = op(raw.clone()).unwrap();
            assert_eq!(consent_of(&parsed), Consent::NotRequired, "{raw}");
            let mut reads = 0;
            let (_, params) = prepare(&parsed, || {
                reads += 1;
                Ok(Attestation::for_test(FAKE_ATTESTATION))
            })
            .unwrap();
            assert_eq!(reads, 0, "background / agent ops never read it: {raw}");
            assert!(params.get(ATTESTATION_PARAM).is_none(), "{raw}");
        }
    }

    #[test]
    fn the_webview_cannot_supply_or_smuggle_consent() {
        // The attestation and human-claim params are host-owned: the WebView cannot pass them.
        for smuggled in [
            json!({"op": "browser_profile_delete", "profile_id": "p", "human_confirmed": true, "consent_attestation": "x"}),
            json!({"op": "computer_use_lease_acquire", "thread_id": "t", "window_id": 1, "allowed_actions": ["press"], "approved_by_human": true}),
            json!({"op": "pty_list", "consent_attestation": "x"}),
            json!({"op": "computer_use_reconcile", "action_id": "a", "by_human": true}),
        ] {
            assert!(
                op(smuggled).is_err(),
                "host-owned consent fields are rejected"
            );
        }
        let bad_kind = op(
            json!({"op": "computer_use_lease_acquire", "thread_id": "t", "window_id": 1,
                                 "allowed_actions": ["rm"], "human_confirmed": true}),
        )
        .unwrap();
        let mut reads = 0;
        assert!(prepare(&bad_kind, || {
            reads += 1;
            Ok(Attestation::for_test(FAKE_ATTESTATION))
        })
        .is_err());
        assert_eq!(
            reads, 0,
            "invalid params are refused before the attestation is read"
        );
        let bad_mode =
            op(json!({"op": "computer_use_mode_set", "mode": "yolo", "human_confirmed": true}))
                .unwrap();
        assert!(plan(&bad_mode).is_err());
    }

    #[test]
    fn lawh_decision_ops_map_and_validate_inputs() {
        let list = op(json!({
            "op": "lawh_decisions",
            "workspace": "acme",
            "project": "default",
            "page": "design",
            "status": "open"
        }))
        .unwrap();
        let (method, params) = plan(&list).unwrap();
        assert_eq!(method, "lawh.decisions");
        assert_eq!(params["workspace"], "acme");
        assert_eq!(params["project"], "default");
        assert_eq!(params["page"], "design");
        assert_eq!(params["status"], "open");

        let inbox = op(json!({"op": "lawh_inbox", "workspace": "acme"})).unwrap();
        let (method, params) = plan(&inbox).unwrap();
        assert_eq!(method, "lawh.inbox");
        assert_eq!(params["workspace"], "acme");

        let ans = op(json!({
            "op": "lawh_decision_answer",
            "decision_id": "dc_01",
            "revision": 2,
            "option_id": "accept",
            "expected_seq": 3
        }))
        .unwrap();
        let (method, params) = plan(&ans).unwrap();
        assert_eq!(method, "lawh.decision_answer");
        assert_eq!(params["decision_id"], "dc_01");
        assert_eq!(params["revision"], 2);
        assert_eq!(params["option_id"], "accept");
        assert_eq!(params["expected_seq"], 3);
        assert!(params["idempotency_key"]
            .as_str()
            .is_some_and(|k| !k.is_empty()));

        // Notes-only answer is allowed; explicit idempotency_key is preserved.
        let notes_only = op(json!({
            "op": "lawh_decision_answer",
            "decision_id": "dc_01",
            "revision": 1,
            "notes": "Looks good",
            "expected_seq": 0,
            "idempotency_key": "k-1"
        }))
        .unwrap();
        let (method, params) = plan(&notes_only).unwrap();
        assert_eq!(method, "lawh.decision_answer");
        assert_eq!(params["idempotency_key"], "k-1");
        assert_eq!(params["notes"], "Looks good");
        assert!(params.get("option_id").is_none());

        // Invalid inputs are rejected host-side.
        for bad_case in [
            json!({"op": "lawh_decisions", "status": "bogus"}),
            json!({"op": "lawh_decision_answer", "decision_id": "dc_01", "revision": 0, "option_id": "accept", "expected_seq": 0}),
            json!({"op": "lawh_decision_answer", "decision_id": "dc_01", "revision": 1, "option_id": "accept", "expected_seq": -1}),
            json!({"op": "lawh_decision_answer", "decision_id": "dc_01", "revision": 1, "expected_seq": 0}),
            json!({"op": "lawh_decision_answer", "decision_id": "dc_01", "revision": 1, "notes": "   ", "expected_seq": 0}),
            json!({"op": "lawh_decision_answer", "decision_id": "dc_01", "revision": 1, "notes": "x".repeat(4001), "expected_seq": 0}),
        ] {
            let parsed = op(bad_case.clone()).unwrap();
            assert!(plan(&parsed).is_err(), "must reject: {bad_case}");
        }
        // Unknown fields are denied by serde.
        assert!(op(json!({"op": "lawh_decision_answer", "decision_id": "dc_01", "revision": 1, "option_id": "accept", "expected_seq": 0, "extra": true})).is_err());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn lawh_decision_ops_round_trip_through_host_execute_path() {
        use std::time::Duration;
        let daemon = crate::daemon_client::tests::mock::spawn("lawh-ops").await;
        let endpoint = crate::daemon_client::discover_endpoint(&daemon.root).unwrap();
        let (client, _notes) = DaemonClient::connect(&endpoint, "0.1.0", Duration::from_secs(2))
            .await
            .unwrap();

        let listed = execute_with_client(&client, &op(json!({"op": "lawh_decisions"})).unwrap())
            .await
            .unwrap();
        assert_eq!(listed["decisions"][0]["decisionId"], "dc_mock_1");

        let answered = execute_with_client(
            &client,
            &op(json!({
                "op": "lawh_decision_answer",
                "decision_id": "dc_mock_1",
                "revision": 1,
                "option_id": "accept",
                "expected_seq": 0
            }))
            .unwrap(),
        )
        .await
        .unwrap();
        assert_eq!(answered["settled"], true);
        assert_eq!(answered["effectiveOption"], "accept");

        let conflict = execute_with_client(
            &client,
            &op(json!({
                "op": "lawh_decision_answer",
                "decision_id": "dc_mock_1",
                "revision": 1,
                "option_id": "accept",
                "expected_seq": 99
            }))
            .unwrap(),
        )
        .await
        .unwrap_err();
        assert_eq!(conflict.code, "DAEMON.CONFLICT");

        let _ = std::fs::remove_dir_all(&daemon.root);
    }

    #[test]
    fn consent_failures_never_leak_the_attestation() {
        let parsed = op(consent_ops()[5].0.clone()).unwrap();
        for e in [
            ConsentError::Unavailable,
            ConsentError::Insecure,
            ConsentError::Malformed,
        ] {
            let err = prepare(&parsed, || Err(e)).expect_err("read failure refuses the call");
            assert_eq!(err.code, e.code());
            assert!(!err.message.contains(FAKE_ATTESTATION));
        }
        let (_, params) = prepare(&parsed, || Ok(Attestation::for_test(FAKE_ATTESTATION))).unwrap();
        // The op itself (what the WebView sent) never holds the value, and its Debug is clean.
        assert!(!format!("{parsed:?}").contains(FAKE_ATTESTATION));
        assert!(params.get(ATTESTATION_PARAM).is_some());
    }

    #[test]
    fn saqr_and_device_ops_map_and_validate() {
        let cases = [
            (json!({"op": "saqr_status"}), "saqr.status"),
            (json!({"op": "saqr_host_bundle"}), "saqr.host.bundle"),
            (json!({"op": "remote_status"}), "remote.status"),
            (json!({"op": "remote_config_get"}), "remote.config.get"),
            (
                json!({
                    "op": "remote_config_set",
                    "lan_enabled": true,
                    "relay_enabled": true,
                    "relay_url": "https://tamma-relay.tamma.workers.dev"
                }),
                "remote.config.set",
            ),
            (json!({"op": "device_pair_start"}), "device.pair.start"),
            (
                json!({"op": "device_pair_start", "ttl_ms": 999_999}),
                "device.pair.start",
            ),
            (json!({"op": "device_pair_pending"}), "device.pair.pending"),
            (
                json!({"op": "device_pair_approve", "request_id": "req-1", "sas": "7K2M"}),
                "device.pair.approve",
            ),
            (
                json!({"op": "device_pair_reject", "request_id": "req-1"}),
                "device.pair.reject",
            ),
            (json!({"op": "device_list"}), "device.list"),
            (
                json!({"op": "device_revoke", "device_id": "dev-1"}),
                "device.revoke",
            ),
            (
                json!({"op": "device_peer_connect", "uri": "tamma://pair?v=1&host=h1&sfp=a&nfp=b&inv=c&exp=1"}),
                "device.peer.connect",
            ),
            (
                json!({"op": "device_peer_complete", "pairing_id": "pair-1", "sas": "7K2M", "label": "Mac Studio"}),
                "device.peer.complete",
            ),
        ];
        for (raw, expected_method) in cases {
            let parsed = op(raw.clone()).unwrap_or_else(|e| panic!("{raw}: {e}"));
            assert_eq!(consent_of(&parsed), Consent::NotRequired);
            let (method, params) = plan(&parsed).expect("valid saqr op");
            assert_eq!(method, expected_method, "{raw}");
            if raw.get("ttl_ms").is_some() {
                assert_eq!(params["ttlMs"], json!(300_000));
            }
            if method == "device.pair.approve" {
                assert_eq!(params["requestId"], json!("req-1"));
                assert_eq!(params["sas"], json!("7K2M"));
            }
            if method == "device.pair.reject" {
                assert_eq!(params["requestId"], json!("req-1"));
            }
            if method == "device.revoke" {
                assert_eq!(params["deviceId"], json!("dev-1"));
            }
        }
        // Invalid SAS or unknown fields are rejected.
        let bad_sas = op(json!({
            "op": "device_pair_approve",
            "request_id": "req-1",
            "sas": "way-too-long-verification-code"
        }))
        .unwrap();
        assert!(plan(&bad_sas).is_err());
        assert!(op(json!({"op": "device_revoke", "device_id": "d1", "extra": true})).is_err());

        // Saqr error codes surface verbatim.
        use crate::daemon_client::RpcError;
        let err = client_error(ClientError::Rpc(RpcError {
            code: -32600,
            message: "codes did not match".into(),
            data: Some(json!({"code": "PAIRING.SAS_MISMATCH"})),
        }));
        assert_eq!(err.code, "PAIRING.SAS_MISMATCH");
    }

    #[test]
    fn an_unfinished_status_check_keeps_its_code() {
        use crate::daemon_client::RpcError;
        let err = client_error(ClientError::Rpc(RpcError {
            code: -32603,
            message: "the run is running".into(),
            data: Some(
                json!({"code": "STATUS_ANSWER.INCOMPLETE", "workflow_id": "wf-1", "status": "running", "other": "dropped"}),
            ),
        }));
        assert_eq!(err.code, "STATUS_ANSWER.INCOMPLETE");
        // Only the allow-listed keys reach the webview: the run to open and its state.
        assert_eq!(
            serde_json::to_value(&err).unwrap(),
            json!({"code": "STATUS_ANSWER.INCOMPLETE", "message": err.message, "details": {"workflow_id": "wf-1", "status": "running"}})
        );
        // A workflow id that is not a stable id is dropped, not passed on.
        let err = client_error(ClientError::Rpc(RpcError {
            code: -32603,
            message: "x".into(),
            data: Some(
                json!({"code": "STATUS_ANSWER.INCOMPLETE", "workflow_id": "../../etc", "status": "running"}),
            ),
        }));
        assert_eq!(err.details, Some(json!({"status": "running"})));
        // Any other error carries no details.
        let err = client_error(ClientError::Rpc(RpcError {
            code: -32009,
            message: "x".into(),
            data: Some(json!({"code": "STORAGE.ACTIVE", "workflow_id": "wf-1"})),
        }));
        assert_eq!(err.details, None);
        assert!(serde_json::to_value(&err).unwrap().get("details").is_none());
    }

    #[test]
    fn a_refused_chat_message_keeps_the_limit_it_broke() {
        use crate::daemon_client::RpcError;
        let refused = |data: Value| {
            client_error(ClientError::Rpc(RpcError {
                code: -32602,
                message: "daemon words".into(),
                data: Some(data),
            }))
        };
        for code in ["CHAT.QUEUE.FULL", "CHAT.TEXT.TOO_LONG"] {
            let err = refused(json!({"code": code, "limit": 50, "other": "dropped"}));
            assert_eq!(err.details, Some(json!({"limit": 50})), "{code}");
            // Only a whole number of a sane size is a limit.
            for bad in [json!("50"), json!(-1), json!(1.5), json!(10_000_001)] {
                let err = refused(json!({"code": code, "limit": bad}));
                assert_eq!(err.details, None, "{code}: {bad}");
            }
        }
        let err = refused(json!({"code": "CHAT.QUEUE.READ", "limit": 50}));
        assert_eq!(err.details, None);
    }

    #[test]
    fn chat_ops_forward_over_limit_text_to_daemon_for_coded_refusal() {
        let over_limit = "a".repeat(8001);
        for payload in [
            json!({"op": "orc_chat", "project_id": "p", "text": over_limit}),
            json!({"op": "orc_queue_enqueue", "project_id": "p", "text": over_limit}),
            json!({"op": "orc_queue_edit", "project_id": "p", "queue_id": "q1", "text": over_limit}),
        ] {
            let (_method, params) = plan(&op(payload).unwrap()).expect(
                "daemon_ops must forward >8000-char chat text so tammad returns CHAT.TEXT.TOO_LONG",
            );
            assert_eq!(params["text"].as_str().unwrap().len(), 8001);
        }
        assert!(
            plan(&op(json!({"op": "orc_chat", "project_id": "p", "text": "   "})).unwrap())
                .is_err()
        );
        assert!(plan(&op(json!({"op": "orc_queue_edit", "project_id": "p", "queue_id": "q1", "text": "ok\0bad"})).unwrap()).is_err());
    }

    #[test]
    fn a_refused_storage_clear_keeps_its_reason() {
        use crate::daemon_client::RpcError;
        let err = client_error(ClientError::Rpc(RpcError {
            code: -32009,
            message: "the run is still going".into(),
            data: Some(json!({"code": "STORAGE.ACTIVE"})),
        }));
        assert_eq!(err.code, "STORAGE.ACTIVE");
    }

    #[test]
    fn validates_task_inbox_task_respond_and_document_get_ops() {
        let (m, p) = plan(&op(json!({"op": "document_get", "document_id": "doc-1"})).unwrap())
            .expect("document_get valid");
        assert_eq!(m, "document.get");
        assert_eq!(p["document_id"], "doc-1");

        let (m, p) =
            plan(&op(json!({"op": "task_inbox", "state": "pending", "limit": 500})).unwrap())
                .expect("task_inbox valid");
        assert_eq!(m, "task.inbox");
        assert_eq!(p["state"], "pending");
        assert_eq!(p["limit"], 200);
        assert!(plan(&op(json!({"op": "task_inbox", "state": "bogus"})).unwrap()).is_err());

        let (m, p) = plan(
            &op(json!({
                "op": "task_respond",
                "task_id": "task-123",
                "expected_revision": 1,
                "response": "accept"
            }))
            .unwrap(),
        )
        .expect("task_respond accept valid");
        assert_eq!(m, "task.respond");
        assert_eq!(p["task_id"], "task-123");
        assert_eq!(p["expected_revision"], 1);
        assert_eq!(p["response"], "accept");
        assert_eq!(p["wait"], false);
        assert!(p["command_id"].as_str().is_some_and(|s| !s.is_empty()));

        let (_, p_wait) = plan(
            &op(json!({
                "op": "task_respond",
                "task_id": "task-123",
                "expected_revision": 1,
                "response": "accept",
                "wait": true
            }))
            .unwrap(),
        )
        .expect("task_respond explicit wait=true valid");
        assert_eq!(p_wait["wait"], true);

        // "Try again" answers the no-independent-reviewer question.
        assert!(plan(
            &op(json!({
                "op": "task_respond",
                "task_id": "task-123",
                "expected_revision": 1,
                "response": "retry"
            }))
            .unwrap()
        )
        .is_ok());
        // request_revision without feedback is allowed through host planning for `not_done`
        // tasks (the daemon enforces non-empty feedback for other task kinds); revision < 1
        // and oversized feedback are still rejected by the host.
        let (m, p) = plan(
            &op(json!({
                "op": "task_respond",
                "task_id": "task-123",
                "expected_revision": 1,
                "response": "request_revision"
            }))
            .unwrap(),
        )
        .expect("task_respond request_revision without feedback valid for not_done");
        assert_eq!(m, "task.respond");
        assert_eq!(p["response"], "request_revision");
        assert!(p.get("feedback").is_none());
        assert!(plan(
            &op(json!({
                "op": "task_respond",
                "task_id": "task-123",
                "expected_revision": 1,
                "response": "request_revision",
                "feedback": "x".repeat(4001)
            }))
            .unwrap()
        )
        .is_err());
        assert!(plan(
            &op(json!({
                "op": "task_respond",
                "task_id": "task-123",
                "expected_revision": 0,
                "response": "accept"
            }))
            .unwrap()
        )
        .is_err());
    }

    #[test]
    fn task_respond_carries_clarification_answers_only_with_accept() {
        let (m, p) = plan(
            &op(json!({"op": "task_respond", "task_id": "task-1", "expected_revision": 1, "response": "accept",
                       "answers": [{"questionId": "a1", "answer": "Per account."}]}))
            .unwrap(),
        )
        .expect("answers with accept are valid");
        assert_eq!(m, "task.respond");
        assert_eq!(
            p["answers"],
            json!([{"questionId": "a1", "answer": "Per account."}])
        );
        for bad in [
            json!({"op": "task_respond", "task_id": "task-1", "expected_revision": 1, "response": "reject",
                   "answers": [{"questionId": "a1", "answer": "x"}]}),
            json!({"op": "task_respond", "task_id": "task-1", "expected_revision": 1, "response": "accept", "answers": []}),
        ] {
            assert!(plan(&op(bad).unwrap()).is_err());
        }
        // As many answers as a clarity check may have questions (128), and no more.
        let answers = |n: usize| -> Vec<Value> {
            (0..n)
                .map(|i| json!({"questionId": format!("q{i}"), "answer": "yes"}))
                .collect()
        };
        let respond = |n: usize| {
            op(
                json!({"op": "task_respond", "task_id": "task-1", "expected_revision": 1,
                      "response": "accept", "answers": answers(n)}),
            )
            .unwrap()
        };
        assert!(plan(&respond(128)).is_ok());
        assert!(plan(&respond(129)).is_err());
        // Answers that pass one by one but together would not fit the daemon's frame.
        let big: Vec<Value> = (0..128)
            .map(|i| json!({"questionId": format!("q{i}"), "answer": "\u{1F600}".repeat(3000)}))
            .collect();
        let req = op(
            json!({"op": "task_respond", "task_id": "task-1", "expected_revision": 1,
                            "response": "accept", "answers": big}),
        )
        .unwrap();
        assert!(plan(&req).is_err());
    }

    #[test]
    fn a_refused_lint_command_keeps_its_code_for_the_card() {
        let refused = ClientError::Rpc(crate::daemon_client::RpcError {
            code: -32600,
            message: "The lint command isn't a command Tamma can run.".into(),
            data: Some(json!({"code": "TEST_COMMAND.LINT_INVALID"})),
        });
        assert_eq!(client_error(refused).code, "TEST_COMMAND.LINT_INVALID");

        let deps_refused = ClientError::Rpc(crate::daemon_client::RpcError {
            code: -32009,
            message: "dependency install requires approval".into(),
            data: Some(json!({
                "code": "DEPS.APPROVAL_REQUIRED",
                "hosts_saved": true,
                "action_id": "deps.install.scripts",
                "secret_ignored": "never-forwarded",
            })),
        });
        let surfaced = client_error(deps_refused);
        assert_eq!(surfaced.code, "DEPS.APPROVAL_REQUIRED");
        assert_eq!(
            surfaced.details,
            Some(json!({"hosts_saved": true, "action_id": "deps.install.scripts"}))
        );
    }

    #[test]
    fn task_respond_carries_a_lint_command_only_with_a_confirm_or_an_edit() {
        for response in ["accept", "request_revision"] {
            let (m, p) = plan(
                &op(json!({"op": "task_respond", "task_id": "task-1", "expected_revision": 1,
                           "response": response, "feedback": "npm run test", "lint_command": "npm run lint"}))
                .unwrap(),
            )
            .expect("a lint command with a confirm or an edit is valid");
            assert_eq!(m, "task.respond");
            assert_eq!(p["lint_command"], "npm run lint");
        }
        for bad in [
            json!({"op": "task_respond", "task_id": "task-1", "expected_revision": 1, "response": "reject",
                   "lint_command": "npm run lint"}),
            json!({"op": "task_respond", "task_id": "task-1", "expected_revision": 1, "response": "accept",
                   "feedback": "npm test", "lint_command": "x".repeat(4001)}),
        ] {
            assert!(plan(&op(bad).unwrap()).is_err());
        }
    }

    #[test]
    fn task_respond_carries_an_agent_option_only_with_accept() {
        let (m, p) = plan(
            &op(json!({"op": "task_respond", "task_id": "task-1", "expected_revision": 1, "response": "accept", "choice": "option_2"}))
                .unwrap(),
        )
        .expect("an agent option with accept is valid");
        assert_eq!(m, "task.respond");
        assert_eq!(p["choice"], "option_2");
        for bad in [
            json!({"op": "task_respond", "task_id": "task-1", "expected_revision": 1, "response": "reject", "choice": "option_2"}),
            json!({"op": "task_respond", "task_id": "task-1", "expected_revision": 1, "response": "accept", "choice": "anything"}),
        ] {
            assert!(plan(&op(bad).unwrap()).is_err());
        }
    }

    #[tokio::test]
    async fn project_add_registers_path_from_picker_seam() {
        let picked = std::path::PathBuf::from("demo-repo");
        let picked_for_closure = picked.clone();
        let mut called_with: Option<(&'static str, Value)> = None;

        let result = run_daemon_op(
            &DaemonOp::ProjectAdd {
                drop_token: None,
                path: None,
            },
            || async move { Ok(Some(picked_for_closure)) },
            |method, params| {
                called_with = Some((method, params.clone()));
                async move {
                    Ok(json!({
                        "project_id": "proj-demo",
                        "name": "demo-repo",
                        "path": params["path"],
                    }))
                }
            },
        )
        .await
        .expect("picker path registers project");

        let (method, params) = called_with.expect("daemon call must be invoked");
        assert_eq!(method, "project.add");
        assert_eq!(params["path"], json!(picked));
        assert_eq!(result["project_id"], "proj-demo");
    }

    #[tokio::test]
    async fn project_add_cancel_returns_null_without_calling_daemon() {
        let mut called = false;

        let result = run_daemon_op(
            &DaemonOp::ProjectAdd {
                drop_token: None,
                path: None,
            },
            || async { Ok(None) },
            |_method, _params| {
                called = true;
                async { Ok(json!({"unexpected": true})) }
            },
        )
        .await
        .expect("cancelled picker returns Ok(null)");

        assert!(!called, "cancel must not call project.add");
        assert_eq!(result, Value::Null);
    }

    #[tokio::test]
    async fn project_add_picker_error_propagates_without_calling_daemon() {
        let mut called = false;

        let err = run_daemon_op(
            &DaemonOp::ProjectAdd {
                drop_token: None,
                path: None,
            },
            || async {
                Err(CommandError {
                    code: "DIALOG.CLOSED".into(),
                    message: "Folder picker closed".into(),
                    details: None,
                })
            },
            |_method, _params| {
                called = true;
                async { Ok(json!({})) }
            },
        )
        .await
        .expect_err("picker error must propagate");

        assert!(!called, "picker error must not call project.add");
        assert_eq!(err.code, "DIALOG.CLOSED");
    }

    #[test]
    fn typed_folder_trims_quotes_expands_home_and_refuses_relative_paths() {
        let home = std::env::temp_dir().join("home-for-typed-folder");
        let abs = std::env::temp_dir().join("my repo");
        let abs_s = abs.to_str().unwrap();
        // A pasted path keeps working with whitespace and quotes around it.
        for raw in [
            abs_s.to_owned(),
            format!("  {abs_s}\n"),
            format!("\"{abs_s}\""),
            format!(" '{abs_s}' "),
        ] {
            assert_eq!(typed_folder(&raw, Some(&home)).unwrap(), abs, "{raw:?}");
        }
        assert_eq!(typed_folder("~", Some(&home)).unwrap(), home);
        assert_eq!(
            typed_folder("\"~/code/app\"", Some(&home)).unwrap(),
            home.join("code/app")
        );
        for (raw, code) in [
            ("code/app", "PROJECT.PATH_RELATIVE"),
            ("./app", "PROJECT.PATH_RELATIVE"),
            ("~someone/app", "PROJECT.PATH_RELATIVE"),
            ("  \"\"  ", "PROJECT.PATH_EMPTY"),
            ("/a\u{7}b", "PROJECT.PATH_INVALID"),
        ] {
            let err = typed_folder(raw, Some(&home)).unwrap_err();
            assert_eq!(err.code, code, "{raw:?}");
            assert!(
                !err.message.contains("app"),
                "an error never repeats the path"
            );
        }
        assert_eq!(
            typed_folder("~/app", None).unwrap_err().code,
            "PROJECT.PATH_INVALID"
        );
        assert_eq!(
            format!("{:?}", TypedFolderPath("/secret/place".into())),
            "TypedFolderPath([REDACTED])"
        );
    }

    #[test]
    fn project_add_takes_a_dropped_folder_or_a_typed_path_not_both() {
        let typed = op(json!({"op":"project_add","path":"/tmp/repo"})).unwrap();
        assert_eq!(plan(&typed).unwrap().0, "project.add");
        let both = op(json!({"op":"project_add","path":"/tmp/repo","drop_token":"t"})).unwrap();
        assert!(plan(&both).is_err());
    }

    #[tokio::test]
    async fn project_add_sends_a_typed_path_like_a_picked_one() {
        let repo = std::env::temp_dir().join("demo-repo");
        let typed = DaemonOp::ProjectAdd {
            drop_token: None,
            path: Some(TypedFolderPath(format!("'{}'", repo.display()))),
        };
        let mut sent = Value::Null;
        run_daemon_op(
            &typed,
            || async {
                let DaemonOp::ProjectAdd {
                    path: Some(raw), ..
                } = &typed
                else {
                    unreachable!()
                };
                typed_folder(&raw.0, None).map(Some)
            },
            |method, params| {
                assert_eq!(method, "project.add");
                sent = params.clone();
                async { Ok(json!({"project_id":"p"})) }
            },
        )
        .await
        .unwrap();
        assert_eq!(sent["path"], json!(repo));
    }

    #[test]
    fn routing_simulation_dry_runs_the_project_own_order() {
        let (method, params) = plan(
            &op(json!({"op":"routing_simulate","role":"orchestrator","project_id":"shop"}))
                .unwrap(),
        )
        .unwrap();
        assert_eq!(method, "provider.routing.simulate");
        assert_eq!(
            params,
            json!({"role": "orchestrator", "project_id": "shop"})
        );
        let (_, params) =
            plan(&op(json!({"op":"routing_simulate","role":"reviewer"})).unwrap()).unwrap();
        assert_eq!(params, json!({"role": "reviewer"}));
        assert!(plan(&op(json!({"op":"routing_simulate","project_id":""})).unwrap()).is_err());
    }

    #[test]
    fn accepting_the_chat_switch_names_the_offered_account_only() {
        let (method, params) = plan(
            &op(json!({"op":"routing_switch_accept","workflow_id":"orc-shop","offer_id":"o-1","instance_id":"claude-msd","model":"opus"}))
                .unwrap(),
        )
        .unwrap();
        assert_eq!(method, "provider.routing.switch.accept");
        assert_eq!(
            params,
            json!({"workflow_id": "orc-shop", "offer_id": "o-1", "instance_id": "claude-msd", "model": "opus"})
        );
        let (_, params) = plan(
            &op(json!({"op":"routing_switch_accept","workflow_id":"orc-shop","offer_id":"o-1","instance_id":"b","model":""}))
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            params,
            json!({"workflow_id": "orc-shop", "offer_id": "o-1", "instance_id": "b"})
        );
        assert!(plan(
            &op(json!({"op":"routing_switch_accept","workflow_id":"","offer_id":"o-1","instance_id":"b"})).unwrap()
        )
        .is_err());
        // Without the offer's id there is nothing to accept.
        assert!(op(
            json!({"op":"routing_switch_accept","workflow_id":"orc-shop","instance_id":"b"})
        )
        .is_err());
        assert!(plan(
            &op(json!({"op":"routing_switch_accept","workflow_id":"orc-shop","offer_id":"","instance_id":"b"})).unwrap()
        )
        .is_err());
    }

    #[test]
    fn orc_chat_carries_the_model_pick_and_its_options() {
        let (method, params) = plan(
            &op(json!({"op":"orc_chat","project_id":"shop","text":"hi","model":{"instance_id":"claude-1","model":"opus"},
                "options":{"reasoning_effort":"high","fast_mode":true}}))
            .unwrap(),
        )
        .unwrap();
        assert_eq!(method, "orc.chat");
        assert_eq!(
            params["model"],
            json!({"instance_id": "claude-1", "model": "opus"})
        );
        assert_eq!(
            params["options"],
            json!({"reasoning_effort": "high", "fast_mode": true})
        );
        // The account's own default model, and no options at all.
        let (_, params) = plan(
            &op(json!({"op":"orc_chat","project_id":"shop","text":"hi","model":{"instance_id":"claude-1"}}))
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            params["model"],
            json!({"instance_id": "claude-1", "model": ""})
        );
        assert!(params.get("options").is_none());
        // Only printable tokens reach the daemon, and an empty options object is refused.
        let refused = |v: Value| plan(&op(v).unwrap()).is_err();
        assert!(refused(
            json!({"op":"orc_chat","project_id":"shop","text":"hi","model":{"instance_id":"claude-1","model":"--effort high"}})
        ));
        assert!(refused(
            json!({"op":"orc_chat","project_id":"shop","text":"hi","options":{"reasoning_effort":"hi\ngh"}})
        ));
        assert!(refused(
            json!({"op":"orc_chat","project_id":"shop","text":"hi","options":{"reasoning_effort":null,"fast_mode":null}})
        ));
        assert!(op(
            json!({"op":"orc_chat","project_id":"shop","text":"hi","options":{"speed":"fast"}})
        )
        .is_err());
    }

    #[test]
    fn orc_chat_carries_pasted_attachments_and_validates_limits() {
        let (method, params) = plan(
            &op(json!({
                "op": "orc_chat",
                "project_id": "shop",
                "text": "",
                "attachments": [{"name": "pasted-1.txt", "content": "hello\nworld", "mime_type": "text/plain"}]
            }))
            .unwrap(),
        )
        .unwrap();
        assert_eq!(method, "orc.chat");
        assert_eq!(params["text"], json!(""));
        assert_eq!(
            params["attachments"],
            json!([{"name": "pasted-1.txt", "content": "hello\nworld", "mime_type": "text/plain"}])
        );

        let refused = |v: Value| plan(&op(v).unwrap()).is_err();
        assert!(refused(json!({
            "op": "orc_chat",
            "project_id": "shop",
            "text": "",
            "attachments": [{"name": "pasted-1.txt", "content": ""}]
        })));
        assert!(refused(json!({
            "op": "orc_chat",
            "project_id": "shop",
            "text": "",
            "attachments": [{"name": "pasted-1.txt", "content": "a\0b"}]
        })));
        assert!(refused(json!({
            "op": "orc_chat",
            "project_id": "shop",
            "text": "",
            "attachments": [{"name": "pasted-1.txt", "content": "x".repeat(MAX_CHAT_ATTACHMENT_BYTES + 1)}]
        })));
    }

    #[test]
    fn project_tamma_model_is_a_project_scoped_chat_chain() {
        let (method, params) = plan(
            &op(json!({"op":"project_tamma_model_set","project_id":"shop","entries":[{"instance_id":"claude-1","model":"haiku"}],"expected_revision":4}))
                .unwrap(),
        )
        .unwrap();
        assert_eq!(method, "provider.routing.chain.set");
        assert_eq!(
            params,
            json!({"chain": {"id": "desktop-orchestrator@shop", "scope": {"role": "orchestrator", "project": "shop"},
                "entries": [{"instance_id": "claude-1", "model": "haiku"}]}, "expected_revision": 4})
        );
        let (method, params) =
            plan(&op(json!({"op":"project_tamma_model_clear","project_id":"shop"})).unwrap())
                .unwrap();
        assert_eq!(method, "provider.routing.chain.remove");
        assert_eq!(params, json!({"chain_id": "desktop-orchestrator@shop"}));
        assert!(plan(
            &op(json!({"op":"project_tamma_model_set","project_id":"shop","entries":[]})).unwrap()
        )
        .is_err());
    }

    #[test]
    fn settings_can_no_longer_rewrite_role_rankings() {
        // Rankings are saved only from the Roles page; the old per-task order op is gone.
        assert!(op(json!({
            "op": "routing_order_set", "threshold": 90, "within_tier": true, "switch_back": true,
            "expected_revision": 0,
            "orders": [{"role": "implementer", "entries": [{"instance_id": "a", "model": "m"}]}]
        }))
        .is_err());
        // A threshold save names no account at all, and has its own method.
        let (method, params) = plan(
            &op(json!({"op": "routing_switching_set", "threshold": 90, "within_tier": false, "switch_back": true}))
                .unwrap(),
        )
        .unwrap();
        assert_eq!(method, "provider.routing.switching.set");
        assert_eq!(
            params,
            json!({"mode": "auto_any_in_chain", "preemptive_threshold_pct": 90, "auto_return_on_recovery": true})
        );
        // Rankings cannot ride along, and roles_set no longer carries switching.
        assert!(op(json!({"op": "routing_switching_set", "threshold": 90, "within_tier": true, "switch_back": true, "orders": []})).is_err());
        assert!(op(json!({"op": "roles_set", "roles": [], "switching": {"threshold": 70, "within_tier": false, "switch_back": true}})).is_err());
        for bad in [
            json!({"op": "routing_switching_set", "threshold": 10, "within_tier": true, "switch_back": true}),
            json!({"op": "roles_set", "roles": []}),
            json!({"op": "roles_set", "roles": [{"role": "reviewer", "entries": [{"instance_id": "a", "model": ""}], "rules": {"allow": [" "], "deny": []}}]}),
        ] {
            assert!(plan(&op(bad.clone()).unwrap()).is_err(), "{bad}");
        }
        // Rules travel with their role.
        let (_, params) = plan(
            &op(json!({"op": "roles_set", "roles": [{"role": "reviewer",
                "entries": [{"instance_id": "a", "model": ""}], "rules": {"allow": ["claude"], "deny": []}}]}))
            .unwrap(),
        )
        .unwrap();
        assert_eq!(params["roles"][0]["rules"]["allow"], json!(["claude"]));
    }

    #[test]
    fn roles_set_names_roles_never_unknown_ones_and_forks_name_no_account() {
        let set = op(json!({"op": "roles_set", "roles": [
            {"role": "reviewer", "entries": [{"instance_id": "codex-1", "model": ""}]},
            {"role": "orchestrator", "entries": [{"instance_id": "claude-1", "model": "opus"}]}
        ]}))
        .unwrap();
        let (method, params) = plan(&set).unwrap();
        assert_eq!(method, "provider.roles.set");
        assert_eq!(params["roles"][0]["role"], "reviewer");
        assert_eq!(params["roles"][1]["entries"][0]["model"], "opus");
        assert!(params.get("expected_revision").is_none());
        for bad in [
            json!({"op": "roles_set", "roles": []}),
            json!({"op": "roles_set", "roles": [{"role": "pilot", "entries": [{"instance_id": "a", "model": ""}]}]}),
            // Older names are not roles any more (D15-1).
            json!({"op": "roles_set", "roles": [{"role": "chat", "entries": [{"instance_id": "a", "model": ""}]}]}),
            json!({"op": "roles_set", "roles": [{"role": "triager", "entries": [{"instance_id": "a", "model": ""}]}]}),
            json!({"op": "roles_set", "roles": [{"role": "lead", "entries": [{"instance_id": "a", "model": ""}]}]}),
            json!({"op": "roles_set", "roles": [{"role": "tester", "entries": []}]}),
        ] {
            assert!(plan(&op(bad.clone()).unwrap()).is_err(), "{bad}");
        }
        // A fork follows the role's ranking: an account cannot be named.
        assert!(op(
            json!({"op": "thread_fork", "parent_thread_id": "t", "role": "tester",
            "task": "x", "target_instance_id": "codex-1"})
        )
        .is_err());
    }

    #[test]
    fn secret_ops_map_and_never_echo_values() {
        let marker = "fixture-typed-field-0099";
        let answer =
            op(json!({"op": "secret_request_answer", "request_id": "sr_1", "value": marker}))
                .expect("answer parses");
        assert!(!format!("{answer:?}").contains(marker));
        let (method, params) = plan(&answer).unwrap();
        assert_eq!(method, "secret.request.answer");
        assert!(
            params == json!({"request_id": "sr_1", "value": marker}),
            "the typed value is passed through once"
        );
        let (_, params) = plan(
            &op(json!({"op": "secret_request_answer", "request_id": "sr_1", "provider": "one_password", "reference": "op://v/i/f", "add_to_gitignore": true}))
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            params["value"],
            json!({"provider": "one_password", "reference": "op://v/i/f"})
        );
        assert_eq!(params["add_to_gitignore"], true);
        let (_, params) = plan(
            &op(json!({"op": "secret_request_answer", "request_id": "sr_1", "decline": true}))
                .unwrap(),
        )
        .unwrap();
        assert_eq!(params, json!({"request_id": "sr_1", "decline": true}));
        let (_, params) = plan(
            &op(json!({"op": "secret_request_answer", "request_id": "sr_1", "approve": true}))
                .unwrap(),
        )
        .unwrap();
        assert_eq!(params, json!({"request_id": "sr_1", "approve": true}));
        assert!(
            plan(&op(json!({"op": "secret_request_answer", "request_id": "sr_1"})).unwrap())
                .is_err()
        );

        let set = op(json!({"op": "provider_secret_env_set", "instance_id": "glm", "name": "GLM_API_KEY", "value": marker}))
            .unwrap();
        assert!(!format!("{set:?}").contains(marker));
        let (method, params) = plan(&set).unwrap();
        assert_eq!(method, "provider.account.secret_env.set");
        assert!(params["value"] == marker, "the value is passed through");
        let err = scrub_op_error(
            &set,
            CommandError {
                code: "X".into(),
                message: format!("bad {marker}"),
                details: None,
            },
        );
        assert!(!err.message.contains(marker));
        assert_eq!(
            plan(&op(json!({"op": "provider_secret_env_list", "instance_id": "glm"})).unwrap())
                .unwrap()
                .0,
            "provider.account.secret_env.list"
        );
        let (method, params) = plan(
            &op(json!({"op": "decision_key_reference", "provider": "one_password", "reference": "op://v/i/f"})).unwrap(),
        )
        .unwrap();
        assert_eq!(method, "decision.key.set");
        assert_eq!(params["key"]["provider"], "one_password");
        assert_eq!(
            plan(&op(json!({"op": "secret_request_list"})).unwrap())
                .unwrap()
                .0,
            "secret.request.list"
        );
    }

    #[test]
    fn account_env_ops_map_and_never_echo_a_secret_value() {
        let secret = "fixture-zai-not-a-real-key";
        let set = op(
            json!({"op": "provider_account_env_set", "instance_id": "glm", "expected_generation": 3,
            "name": " Z_AI_API_KEY ", "value": secret, "secret": true}),
        )
        .unwrap();
        assert!(!format!("{set:?}").contains(secret));
        let (method, params) = plan(&set).unwrap();
        assert_eq!(method, "provider.account.env.set");
        assert_eq!(
            params,
            json!({"instance_id": "glm", "expected_generation": 3, "name": "Z_AI_API_KEY", "value": secret, "secret": true})
        );
        // A plain value defaults to not secret.
        let (_, plain) = plan(
            &op(json!({"op": "provider_account_env_set", "instance_id": "glm", "name": "ACP_GLM_BASE_URL", "value": "https://api.z.ai"}))
                .unwrap(),
        )
        .unwrap();
        assert_eq!(plain["secret"], false);
        for name in ["", "1ABC", "A-B", "A B", "PATH=x"] {
            let bad = op(json!({"op": "provider_account_env_set", "instance_id": "glm", "name": name, "value": secret, "secret": true}))
                .unwrap();
            let err = plan(&bad).unwrap_err();
            assert!(!err.message.contains(secret));
        }
        let long = op(
            json!({"op": "provider_account_env_set", "instance_id": "glm", "name": "K",
            "value": format!("{secret}{}", "x".repeat(17_000)), "secret": true}),
        )
        .unwrap();
        assert!(!plan(&long).unwrap_err().message.contains(secret));
        // An error that somehow repeats the value is scrubbed before the WebView sees it.
        let scrubbed = scrub_op_error(
            &set,
            CommandError {
                code: "X".into(),
                message: format!("refused {secret}"),
                details: None,
            },
        );
        assert!(!scrubbed.message.contains(secret));
        assert!(
            op(json!({"op": "provider_account_env_set", "instance_id": "glm", "name": "K", "value": "v", "extra": 1}))
                .is_err()
        );
    }

    #[test]
    fn a_pasted_sign_in_code_is_never_echoed() {
        let code = "4/sign-in-canary-code";
        let submit = op(json!({"op": "provider_login_submit_code", "login_id": "l1", "code": format!("  {code}  ")}))
            .expect("provider_login_submit_code must parse");
        let debug_repr = format!("{submit:?}");
        assert!(!debug_repr.contains(code), "{debug_repr}");
        assert!(debug_repr.contains("[REDACTED]"));
        let (method, params) = plan(&submit).expect("a code plans");
        assert_eq!(method, "provider.account.login.submit_code");
        assert_eq!(params["code"], code);

        for invalid in ["   ", "4/canary\nmore", &"y".repeat(16 * 1024 + 1)] {
            let parsed =
                op(json!({"op": "provider_login_submit_code", "login_id": "l1", "code": invalid}))
                    .unwrap();
            let err = plan(&parsed).expect_err("an invalid code is refused");
            assert!(
                !err.message.contains("canary") && !err.message.contains("yyyy"),
                "{}",
                err.message
            );
        }
        // A daemon error that repeats the code has it removed.
        let err = scrub_op_error(
            &submit,
            CommandError {
                code: "invalid".into(),
                message: format!("bad code {code}"),
                details: None,
            },
        );
        assert!(!err.message.contains(code), "{}", err.message);
    }

    #[test]
    fn juice_ops_map_validate_and_redact_the_key() {
        let secret = "fixture-not-a-real-juice-key";
        let set_op = op(json!({ "op": "connector_juice_key_set", "key": format!("  {secret}  ") }))
            .expect("connector_juice_key_set must parse");
        let debug_repr = format!("{set_op:?}");
        assert!(!debug_repr.contains(secret), "{debug_repr}");
        assert!(debug_repr.contains("JuiceKey([REDACTED])"));

        let (method, params) = plan(&set_op).expect("valid key must plan");
        assert_eq!(method, "connector.juice.key.set");
        assert_eq!(params, json!({ "key": secret }));

        for invalid in ["   ", "bad\nsecret_value_123", &"x".repeat(513)] {
            let parsed = op(json!({ "op": "connector_juice_key_set", "key": invalid })).unwrap();
            let err = plan(&parsed).expect_err("invalid Juice key must be rejected");
            assert!(
                !err.message.contains("secret_value_123") && !err.message.contains(invalid),
                "validation error must never echo the key"
            );
        }

        // A daemon error that repeats the key is scrubbed before it reaches the page.
        let scrubbed = scrub_op_error(
            &set_op,
            CommandError {
                code: "CONNECTOR.JUICE.SIGN_IN".into(),
                message: format!("rejected {secret}"),
                details: None,
            },
        );
        assert_eq!(scrubbed.message, "rejected [redacted]");

        for (name, method) in [
            ("connector_juice_status", "connector.juice.status"),
            (
                "connector_juice_sign_in_start",
                "connector.juice.sign_in.start",
            ),
            (
                "connector_juice_sign_in_cancel",
                "connector.juice.sign_in.cancel",
            ),
            ("connector_juice_sign_out", "connector.juice.sign_out"),
        ] {
            let (out, params) = plan(&op(json!({ "op": name })).unwrap()).unwrap();
            assert_eq!(out, method);
            assert_eq!(params, json!({}));
            assert!(op(json!({ "op": name, "key": "x" })).is_err(), "{name}");
        }
    }

    #[test]
    fn an_mcp_import_error_never_repeats_a_pasted_value_or_a_key() {
        let value = "pasted-value-not-a-key-0042";
        let token = ["ghp", "fixtureFixtureFixture0123456789ab"].join("_");
        let doc = json!({"mcpServers": {"x": {"command": "srv",
                         "env": {"A": value, "B": token}}}})
        .to_string();
        let import = op(json!({ "op": "mcp_servers_import", "json": doc })).unwrap();
        let scrubbed = scrub_op_error(
            &import,
            CommandError {
                code: "MCP.INVALID".into(),
                message: format!("x: bad value {value} or {token}"),
                details: None,
            },
        );
        assert!(!scrubbed.message.contains(value), "{}", scrubbed.message);
        assert!(!scrubbed.message.contains(&token), "{}", scrubbed.message);
        assert!(scrubbed.message.starts_with("x: bad value"));
    }

    #[test]
    fn decision_key_ops_map_validate_and_redact_secrets() {
        let secret = "fixture-not-a-real-key-one";
        let set_op = op(json!({ "op": "decision_key_set", "key": format!("  {secret}  ") }))
            .expect("decision_key_set must parse");
        let debug_repr = format!("{set_op:?}");
        assert!(
            !debug_repr.contains(secret),
            "Debug formatting must never echo the decision key: {debug_repr}"
        );
        assert!(debug_repr.contains("[REDACTED]"));

        let (method, params) = plan(&set_op).expect("valid key must plan");
        assert_eq!(method, "decision.key.set");
        assert_eq!(params["key"], secret);

        for invalid in ["   ", "bad\nsecret_value_123", &"x".repeat(2_049)] {
            let parsed = op(json!({ "op": "decision_key_set", "key": invalid })).unwrap();
            let err = plan(&parsed).expect_err("invalid decision key must be rejected");
            assert!(
                !err.message.contains("secret_value_123") && !err.message.contains(invalid),
                "validation error must never echo secret input"
            );
        }

        let (check_method, check_params) =
            plan(&op(json!({ "op": "decision_key_check" })).unwrap()).unwrap();
        assert_eq!(check_method, "decision.key.check");
        assert_eq!(check_params, json!({}));

        let (clear_method, clear_params) =
            plan(&op(json!({ "op": "decision_key_clear" })).unwrap()).unwrap();
        assert_eq!(clear_method, "decision.key.clear");
        assert_eq!(clear_params, json!({}));

        let (verify_method, verify_params) =
            plan(&op(json!({ "op": "decision_key_verify" })).unwrap()).unwrap();
        assert_eq!(verify_method, "decision.key.verify");
        assert_eq!(verify_params, json!({}));

        let consent = op(json!({
            "op": "config_set_local",
            "path": "decisions.consent",
            "value": true,
        }))
        .unwrap();
        let (cm, cp) = plan(&consent).unwrap();
        assert_eq!(cm, "config.set_local");
        assert_eq!(cp["path"], "decisions.consent");
        assert_eq!(cp["value"], json!(true));
        assert!(cp.get("repo_path").is_none());

        let policy = op(json!({
            "op": "config_set_local",
            "path": "decisions.P3",
            "value": {
                "mode": "observe",
                "thresholds": {},
                "deadline_ms": 1500,
                "retry_budget": 1,
                "role_models": {
                    "implementer": { "small": "claude-haiku", "large": "claude-sonnet" }
                }
            },
        }))
        .unwrap();
        let (pm, pp) = plan(&policy).unwrap();
        assert_eq!(pm, "config.set_local");
        assert_eq!(pp["path"], "decisions.P3");
        assert_eq!(pp["value"]["mode"], "observe");
        assert!(pp.get("repo_path").is_none());
    }

    #[test]
    fn context_ops_map_to_tammad_methods() {
        let (sm, sp) = plan(
            &op(json!({
                "op": "context_search",
                "query": "provider switch",
                "all_projects": true,
                "limit": 200,
            }))
            .unwrap(),
        )
        .unwrap();
        assert_eq!(sm, "context.search");
        assert_eq!(sp["query"], "provider switch");
        assert_eq!(sp["all_projects"], true);
        assert_eq!(sp["limit"], 100);

        let (rm, rp) = plan(
            &op(json!({
                "op": "context_recall",
                "project_id": "proj-a",
                "thread_key": "t:sub-1",
                "format": "json",
            }))
            .unwrap(),
        )
        .unwrap();
        assert_eq!(rm, "context.recall");
        assert_eq!(rp["project_id"], "proj-a");
        assert_eq!(rp["thread_key"], "t:sub-1");
        assert_eq!(rp["include_parent"], true);
        assert_eq!(rp["format"], "json");

        let (im, ip) =
            plan(&op(json!({ "op": "context_reindex", "project_id": "proj-a" })).unwrap()).unwrap();
        assert_eq!(im, "context.reindex");
        assert_eq!(ip["project_id"], "proj-a");
    }
}

#[cfg(test)]
#[path = "daemon_controls_test.rs"]
mod daemon_controls_test;

#[cfg(test)]
#[path = "daemon_op_cases.rs"]
pub(crate) mod daemon_op_cases;
