//! D4-5 — Autonomy Dial (`0–100`), the exhaustive Action Catalog and monotone threshold
//! resolution with a non-bypassable always-escalate floor.
//!
//! Wire shapes and semantics mirror `packages/document-contracts/src/governance.ts`
//! (`ActionCatalog`, `AutonomyPolicy`, `resolveThreshold`).

use std::collections::HashSet;
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::documents::{DocumentTypeKey, Violation};

/// Lowest user-settable dial value.
pub const DIAL_MIN: u8 = 0;
/// Highest user-settable dial value.
pub const DIAL_MAX: u8 = 100;
/// Shipped default (owner decision `default-autonomy-dial` = 75, Balanced).
pub const DIAL_DEFAULT: u8 = 75;
/// Internal sentinel `Max + 1`: never automated at any dial value. Not user-enterable.
pub const ALWAYS_HUMAN: u8 = 101;
/// Dynamic MCP calls collapse to this coarse key, shipped AlwaysHuman.
pub const MCP_TOOL_INVOKE_KEY: &str = "effect:mcp.tool.invoke";
/// Provisional browser-automation level (above `DIAL_DEFAULT` so it asks the user by default
/// while the shipped action-levels matrix is still being approved).
pub const PROVISIONAL_BROWSER_AUTOMATION_LEVEL: u8 = 85;
/// Project-to-project peer message governance action (provisional ask-the-user level;
/// remote-computer sends always require human approval).
pub const PEER_MESSAGE_ACTION_KEY: &str = "agent-action:peer.message";

/// Level for new actions whose product level is not approved yet: they ask the person at
/// every dial below the maximum. Unlike [`ALWAYS_HUMAN`] this is not a floor, so the approved
/// matrix (or a per-action override) can lower it later without a policy migration.
pub const PROVISIONAL_ASK: u8 = DIAL_MAX;

/// Actions whose shipped level is provisional ([`PROVISIONAL_ASK`]) until the action-levels
/// matrix is approved.
pub const PROVISIONAL_ACTION_KEYS: &[&str] = &[
    "agent-action:design-ux",
    "tool:issue.read",
    "tool:issue.update",
    "tool:watch.file",
    "tool:watch.alert",
    "tool:wake.schedule",
    "tool:watch.list",
    "tool:watch.cancel",
    "tool:issue.work",
];

/// True when `key`'s shipped level is still provisional.
pub fn is_provisional(key: &str) -> bool {
    PROVISIONAL_ACTION_KEYS.contains(&key)
}

/// The six action namespaces.
pub const ACTION_NAMESPACES: &[&str] = &[
    "agent-action",
    "document-type",
    "tool",
    "effect",
    "automation",
    "platform-task",
];

/// The 16 canonical groups (persisted vocabulary).
pub const ACTION_GROUPS: &[&str] = &[
    "planning-and-analysis",
    "authoring",
    "review-and-acceptance",
    "docs",
    "code-read",
    "code-write",
    "command-execution",
    "ci-and-test",
    "source-control-read",
    "source-control-write",
    "issue-tracking",
    "deploy-control",
    "external-comms",
    "model-invocation",
    "secrets",
    "platform-automation",
];

static ACTION_KEY_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(agent-action|document-type|tool|effect|automation|platform-task):[a-z0-9][a-z0-9._-]{0,127}$",
    )
    .expect("constant action-key regex compiles")
});

/// True when `key` is a well-formed composite `<namespace>:<key>`.
pub fn is_action_key(key: &str) -> bool {
    key.len() <= 160 && ACTION_KEY_RE.is_match(key)
}

/// Validates a user dial value.
pub fn validate_dial(value: i64) -> Result<u8, String> {
    if (i64::from(DIAL_MIN)..=i64::from(DIAL_MAX)).contains(&value) {
        Ok(u8::try_from(value).unwrap_or(DIAL_DEFAULT))
    } else {
        Err(format!(
            "autonomy dial must be an integer in [{DIAL_MIN}, {DIAL_MAX}] (got {value})"
        ))
    }
}

/// One classified native capability.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ActionDescriptor {
    pub key: String,
    pub group: String,
    pub risk: String,
    /// False for actors that cannot wait for a person: automated or denied.
    pub escalatable: bool,
    pub shipped_min_autonomy: u8,
    pub performers: Vec<String>,
    pub description: String,
}

/// The exhaustive catalog.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ActionCatalog {
    pub catalog_version: u32,
    pub descriptors: Vec<ActionDescriptor>,
}

impl ActionCatalog {
    pub fn get(&self, key: &str) -> Option<&ActionDescriptor> {
        self.descriptors.iter().find(|d| d.key == key)
    }
}

fn d(
    key: &str,
    group: &str,
    risk: &str,
    escalatable: bool,
    min: u8,
    description: &str,
) -> ActionDescriptor {
    ActionDescriptor {
        key: key.to_owned(),
        group: group.to_owned(),
        risk: risk.to_owned(),
        escalatable,
        shipped_min_autonomy: min,
        performers: vec![format!("tammad.{group}")],
        description: description.to_owned(),
    }
}

/// Shipped acceptance threshold per document type.
fn document_threshold(key: DocumentTypeKey) -> u8 {
    use DocumentTypeKey as K;
    match key {
        K::Findings | K::AmbiguityAssessment | K::TriageDecision | K::Diagnosis | K::Prose => 75,
        K::TestSpec => 75,
        K::Decomposition | K::Plan | K::Review | K::BacklogOrdering | K::TestPlan => 80,
        K::Clarification | K::Design | K::AcceptanceCriteria | K::SprintPlan | K::UxSpec => 85,
        K::ThreatModel => 90,
    }
}

/// The shipped exhaustive Action Catalog.
pub fn shipped_catalog() -> &'static ActionCatalog {
    static CATALOG: LazyLock<ActionCatalog> = LazyLock::new(|| {
        let mut v = vec![
            d(
                "agent-action:thread.agent_message.cross_project",
                "external-comms",
                "mutating",
                true,
                90,
                "Send a peer message across project boundaries.",
            ),
            // Provisional level (shipped matrix pending approval): asks the user at the default
            // dial (75); sending to another computer always requires human approval (ALWAYS_HUMAN).
            d(
                PEER_MESSAGE_ACTION_KEY,
                "external-comms",
                "mutating",
                true,
                90,
                "Send a message to another project's Tamma.",
            ),
            d(
                "agent-action:triage-issue",
                "planning-and-analysis",
                "read-only",
                true,
                70,
                "Classify and route an issue.",
            ),
            d(
                "agent-action:research-context",
                "planning-and-analysis",
                "read-only",
                true,
                70,
                "Gather evidence-cited findings.",
            ),
            d(
                "agent-action:assess-ambiguity",
                "planning-and-analysis",
                "read-only",
                true,
                70,
                "Score requirement ambiguity.",
            ),
            d(
                "agent-action:plan-work",
                "planning-and-analysis",
                "read-only",
                true,
                70,
                "Decompose, design and plan work.",
            ),
            d(
                "agent-action:design-ux",
                "planning-and-analysis",
                "read-only",
                true,
                PROVISIONAL_ASK,
                "Prepare a design brief from the project's existing styles.",
            ),
            d(
                "agent-action:implement-task",
                "authoring",
                "mutating",
                true,
                75,
                "Write code and tests in an isolated worktree.",
            ),
            d(
                "agent-action:diagnose-failure",
                "authoring",
                "read-only",
                true,
                70,
                "Produce a ranked failure diagnosis.",
            ),
            d(
                "agent-action:review-diff",
                "review-and-acceptance",
                "read-only",
                true,
                70,
                "Review an exact base/head diff.",
            ),
            d(
                "agent-action:write-release-notes",
                "docs",
                "mutating",
                true,
                70,
                "Author audience-tagged prose.",
            ),
            d(
                "tool:file_read",
                "code-read",
                "read-only",
                true,
                70,
                "Read repository files.",
            ),
            d(
                "tool:git_status",
                "code-read",
                "read-only",
                true,
                70,
                "Inspect worktree status.",
            ),
            d(
                "tool:file_write",
                "code-write",
                "mutating",
                true,
                75,
                "Write repository files inside a managed worktree.",
            ),
            d(
                "effect:worktree.create",
                "code-write",
                "mutating",
                true,
                70,
                "Create a Tamma-managed Git worktree.",
            ),
            d(
                "tool:shell_execute",
                "command-execution",
                "command",
                true,
                85,
                "Run an arbitrary command.",
            ),
            d(
                "tool:visual_verify.preview_command",
                "command-execution",
                "command",
                true,
                85,
                "Start a project preview command for screen checks.",
            ),
            d(
                "tool:test_run",
                "ci-and-test",
                "command",
                true,
                75,
                "Run the declared local test command in a worktree.",
            ),
            d(
                "effect:ci.run.trigger",
                "ci-and-test",
                "command",
                true,
                75,
                "Trigger remote CI.",
            ),
            d(
                "agent-action:visual-verify",
                "ci-and-test",
                "command",
                true,
                PROVISIONAL_BROWSER_AUTOMATION_LEVEL,
                "Run headless visual UI verification as the tester role (provisional browser automation level).",
            ),
            d(
                "agent-action:visual-verify-accept-blocking",
                "ci-and-test",
                "mutating",
                true,
                ALWAYS_HUMAN,
                "Accept a blocking visual verification finding so work can continue (always asks the user; provisional).",
            ),
            d(
                "tool:browser.open",
                "ci-and-test",
                "command",
                true,
                PROVISIONAL_BROWSER_AUTOMATION_LEVEL,
                "Open a page in a headless browser session (provisional browser automation level).",
            ),
            d(
                "tool:browser.click",
                "ci-and-test",
                "mutating",
                true,
                PROVISIONAL_BROWSER_AUTOMATION_LEVEL,
                "Click an element in a headless browser session (provisional browser automation level).",
            ),
            d(
                "tool:browser.type",
                "ci-and-test",
                "mutating",
                true,
                PROVISIONAL_BROWSER_AUTOMATION_LEVEL,
                "Type text into an element in a headless browser session (provisional browser automation level).",
            ),
            d(
                "tool:browser.screenshot",
                "ci-and-test",
                "read-only",
                true,
                PROVISIONAL_BROWSER_AUTOMATION_LEVEL,
                "Capture a screenshot in a headless browser session (provisional browser automation level).",
            ),
            d(
                "tool:git_operations.read",
                "source-control-read",
                "read-only",
                true,
                70,
                "Read Git history, refs and diffs.",
            ),
            d(
                "effect:git.push",
                "source-control-write",
                "mutating",
                true,
                80,
                "Push a managed branch.",
            ),
            d(
                "effect:forge.pr.create",
                "source-control-write",
                "mutating",
                true,
                85,
                "Open a pull request.",
            ),
            d(
                "effect:forge.pr.merge",
                "source-control-write",
                "destructive",
                true,
                95,
                "Merge a pull request.",
            ),
            d(
                "effect:git.push.force",
                "source-control-write",
                "destructive",
                true,
                ALWAYS_HUMAN,
                "Force-push (rewrites shared history).",
            ),
            d(
                "effect:repo.delete",
                "source-control-write",
                "destructive",
                true,
                ALWAYS_HUMAN,
                "Delete a repository or branch destructively.",
            ),
            d(
                "effect:tracker.issue.update",
                "issue-tracking",
                "mutating",
                true,
                80,
                "Update a tracker issue.",
            ),
            d(
                "effect:deploy.production",
                "deploy-control",
                "destructive",
                true,
                ALWAYS_HUMAN,
                "Deploy to production.",
            ),
            d(
                "effect:external.message.send",
                "external-comms",
                "mutating",
                true,
                90,
                "Send a message outside the machine.",
            ),
            d(
                "effect:model.turn.run",
                "model-invocation",
                "command",
                true,
                70,
                "Run a provider model turn.",
            ),
            d(
                MCP_TOOL_INVOKE_KEY,
                "model-invocation",
                "command",
                true,
                ALWAYS_HUMAN,
                "Invoke a tool from a connected MCP server.",
            ),
            d(
                "platform-task:provider.account.switch",
                "model-invocation",
                "mutating",
                true,
                75,
                "Switch a thread's provider account.",
            ),
            d(
                "platform-task:roles.ranking.update",
                "model-invocation",
                "mutating",
                true,
                ALWAYS_HUMAN,
                "Change which accounts and models do each kind of work.",
            ),
            d(
                "platform-task:roles.switching.update",
                "model-invocation",
                "mutating",
                true,
                ALWAYS_HUMAN,
                "Change how Tamma switches accounts when one runs out.",
            ),
            d(
                "effect:secret.rotate",
                "secrets",
                "destructive",
                true,
                ALWAYS_HUMAN,
                "Rotate or reveal a secret.",
            ),
            d(
                "effect:secret.request",
                "secrets",
                "mutating",
                true,
                ALWAYS_HUMAN,
                "Ask the user for a secret in a private card.",
            ),
            d(
                "effect:secret.store.github_secret",
                "secrets",
                "external",
                true,
                ALWAYS_HUMAN,
                "Save a secret as a GitHub repository or organization secret.",
            ),
            d(
                "effect:secret.store.github_env_secret",
                "secrets",
                "external",
                true,
                ALWAYS_HUMAN,
                "Save a secret as a GitHub environment secret.",
            ),
            d(
                "effect:secret.store.cloudflare_secret",
                "secrets",
                "external",
                true,
                ALWAYS_HUMAN,
                "Save a secret as a Cloudflare Worker secret.",
            ),
            d(
                "effect:secret.store.keychain",
                "secrets",
                "mutating",
                true,
                ALWAYS_HUMAN,
                "Save a secret in this computer's keychain.",
            ),
            d(
                "effect:secret.store.file",
                "secrets",
                "mutating",
                true,
                ALWAYS_HUMAN,
                "Save a secret into a git-ignored project file.",
            ),
            d(
                "effect:secret.gitignore.add",
                "secrets",
                "mutating",
                true,
                ALWAYS_HUMAN,
                "Add a secret file to the project's .gitignore.",
            ),
            d(
                "effect:secret.file.read",
                "secrets",
                "read-only",
                true,
                ALWAYS_HUMAN,
                "Read a file that holds secrets.",
            ),
            d(
                "automation:schedule.dispatch",
                "platform-automation",
                "mutating",
                false,
                70,
                "Background dispatch of a claimed scheduled occurrence.",
            ),
            d(
                "automation:trigger.ingest",
                "platform-automation",
                "mutating",
                false,
                70,
                "Background ingestion of a file/Git/webhook trigger.",
            ),
            d(
                "automation:projection-rebuild",
                "platform-automation",
                "mutating",
                false,
                70,
                "Rebuild read projections.",
            ),
            d(
                "platform-task:schedule.control",
                "platform-automation",
                "mutating",
                true,
                70,
                "Create, pause, resume or run a schedule now.",
            ),
            d(
                "platform-task:workflow.control",
                "platform-automation",
                "mutating",
                true,
                70,
                "Start, resume or cancel a workflow.",
            ),
            d(
                "platform-task:governance.policy.update",
                "platform-automation",
                "mutating",
                true,
                70,
                "Change the automation level.",
            ),
            // Tamma's built-in tools (issues, watchers and wake-ups). Provisional levels: see
            // [`PROVISIONAL_ACTION_KEYS`].
            d(
                "tool:issue.read",
                "issue-tracking",
                "read-only",
                true,
                PROVISIONAL_ASK,
                "Read an issue with its comments and linked pull requests.",
            ),
            d(
                "tool:issue.update",
                "issue-tracking",
                "mutating",
                true,
                PROVISIONAL_ASK,
                "Comment on an issue or change its status, labels or linked pull request.",
            ),
            d(
                "tool:watch.file",
                "platform-automation",
                "mutating",
                true,
                PROVISIONAL_ASK,
                "Watch project files and wake Tamma when they change.",
            ),
            d(
                "tool:watch.alert",
                "platform-automation",
                "mutating",
                true,
                PROVISIONAL_ASK,
                "Watch an issue query or alert source and wake Tamma when it changes.",
            ),
            d(
                "tool:wake.schedule",
                "platform-automation",
                "mutating",
                true,
                PROVISIONAL_ASK,
                "Schedule a wake-up for Tamma, once or repeating.",
            ),
            d(
                "tool:watch.list",
                "platform-automation",
                "read-only",
                true,
                PROVISIONAL_ASK,
                "List this project's watchers and wake-ups.",
            ),
            d(
                "tool:watch.cancel",
                "platform-automation",
                "mutating",
                true,
                PROVISIONAL_ASK,
                "Cancel one of this project's watchers or wake-ups.",
            ),
            d(
                "tool:issue.work",
                "issue-tracking",
                "mutating",
                true,
                PROVISIONAL_ASK,
                "Take on an issue: read it, give an up-front verdict and start work on it.",
            ),
        ];
        for k in DocumentTypeKey::ALL {
            v.push(d(
                &k.action_key(),
                "review-and-acceptance",
                "mutating",
                true,
                document_threshold(*k),
                &format!("Accept a {} document.", k.name()),
            ));
        }
        ActionCatalog {
            catalog_version: 1,
            descriptors: v,
        }
    });
    &CATALOG
}

fn violation(code: &str, pointer: String, message: impl Into<String>) -> Violation {
    Violation::new(code, pointer, message, false)
}

/// The catalog sweep (`ActionCatalog.superRefine`): unique keys, no empty group, background
/// actors never escalatable, AlwaysHuman only on escalatable actions, MCP shipped AlwaysHuman,
/// document-type keys name registered types.
pub fn validate_catalog(cat: &ActionCatalog) -> Vec<Violation> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for (i, desc) in cat.descriptors.iter().enumerate() {
        if !is_action_key(&desc.key) {
            out.push(violation(
                "SHAPE.INVALID_FORMAT",
                format!("/descriptors/{i}/key"),
                "must be <namespace>:<key>",
            ));
        }
        if !ACTION_GROUPS.contains(&desc.group.as_str()) {
            out.push(violation(
                "SHAPE.INVALID_VALUE",
                format!("/descriptors/{i}/group"),
                "unknown group",
            ));
        }
        if !(DIAL_MIN..=ALWAYS_HUMAN).contains(&desc.shipped_min_autonomy) {
            out.push(violation(
                "SHAPE.TOO_BIG",
                format!("/descriptors/{i}/shippedMinAutonomy"),
                format!("threshold outside [{DIAL_MIN}, {ALWAYS_HUMAN}]"),
            ));
        }
        if !seen.insert(desc.key.as_str()) {
            out.push(violation(
                "CATALOG.DUPLICATE_KEY",
                format!("/descriptors/{i}/key"),
                format!("duplicate identifier '{}'", desc.key),
            ));
        }
        let ns = desc.key.split(':').next().unwrap_or_default();
        if ns == "automation" && desc.escalatable {
            out.push(violation(
                "CATALOG.BACKGROUND_ACTOR_ESCALATABLE",
                format!("/descriptors/{i}/escalatable"),
                "background automation cannot wait for a person",
            ));
        }
        if !desc.escalatable && desc.shipped_min_autonomy == ALWAYS_HUMAN {
            out.push(violation(
                "CATALOG.ALWAYS_HUMAN_NOT_ESCALATABLE",
                format!("/descriptors/{i}/shippedMinAutonomy"),
                "AlwaysHuman requires an escalatable action",
            ));
        }
        if desc.key == MCP_TOOL_INVOKE_KEY && desc.shipped_min_autonomy != ALWAYS_HUMAN {
            out.push(violation(
                "CATALOG.MCP_NOT_ALWAYS_HUMAN",
                format!("/descriptors/{i}/shippedMinAutonomy"),
                "dynamic MCP invocation must ship AlwaysHuman",
            ));
        }
        if ns == "document-type" {
            let rest = &desc.key[ns.len() + 1..];
            if DocumentTypeKey::parse(rest).is_err() {
                out.push(violation(
                    "CATALOG.UNKNOWN_DOCUMENT_TYPE",
                    format!("/descriptors/{i}/key"),
                    "document-type keys must name one of the 17 document types",
                ));
            }
        }
    }
    for group in ACTION_GROUPS {
        if !cat.descriptors.iter().any(|x| x.group == *group) {
            out.push(violation(
                "CATALOG.GROUP_EMPTY",
                "/descriptors".into(),
                format!("group '{group}' has no actions"),
            ));
        }
    }
    out
}

/// Who may accept a document type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Acceptor {
    Orchestrator,
    Human,
    Either,
}

/// Per-document acceptance override.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DocumentOverride {
    pub document_type: DocumentTypeKey,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub autonomy: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acceptor: Option<Acceptor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub routing_guidance: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GroupAssignment {
    pub group: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_autonomy: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ActionAssignment {
    pub action_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_autonomy: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EscalationFloor {
    pub action_key: String,
    /// `shipped` | `imported` | `user`.
    pub source: String,
    pub reason: String,
}

/// Persisted autonomy policy snapshot (`autonomy-policy.schema.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AutonomyPolicy {
    pub policy_version: u32,
    pub policy_generation: u64,
    pub global_dial: u8,
    pub document_overrides: Vec<DocumentOverride>,
    pub group_assignments: Vec<GroupAssignment>,
    pub action_assignments: Vec<ActionAssignment>,
    pub always_escalate: Vec<EscalationFloor>,
}

impl Default for AutonomyPolicy {
    fn default() -> Self {
        AutonomyPolicy {
            policy_version: 1,
            policy_generation: 0,
            global_dial: DIAL_DEFAULT,
            document_overrides: Vec::new(),
            group_assignments: Vec::new(),
            action_assignments: Vec::new(),
            always_escalate: shipped_catalog()
                .descriptors
                .iter()
                .filter(|d| d.shipped_min_autonomy == ALWAYS_HUMAN)
                .map(|d| EscalationFloor {
                    action_key: d.key.clone(),
                    source: "shipped".into(),
                    reason: d.description.clone(),
                })
                .collect(),
        }
    }
}

impl AutonomyPolicy {
    /// Whether this policy carries per-action custom levels: per-document dial or acceptor
    /// overrides, group or action assignments, or floors that did not ship with Tamma. These
    /// were removed; Tamma uses its built-in levels only.
    pub fn has_custom_levels(&self) -> bool {
        !self.document_overrides.is_empty()
            || !self.group_assignments.is_empty()
            || !self.action_assignments.is_empty()
            || self.custom_floors() > 0
    }

    /// Floors that did not ship with Tamma: any floor not marked `shipped`, or marked
    /// `shipped` for an action that ships without one. Decided per action key, never by the
    /// floor's `reason` text (that follows the catalog wording, which can change).
    pub fn custom_floors(&self) -> usize {
        let shipped: HashSet<String> = AutonomyPolicy::default()
            .always_escalate
            .into_iter()
            .map(|f| f.action_key)
            .collect();
        self.always_escalate
            .iter()
            .filter(|f| f.source != "shipped" || !shipped.contains(&f.action_key))
            .count()
    }

    /// Drops every per-action custom level and re-imposes the shipped floors, keeping the dial
    /// and the generation. The result uses only Tamma's built-in levels.
    pub fn without_custom_levels(mut self) -> Self {
        self.document_overrides.clear();
        self.group_assignments.clear();
        self.action_assignments.clear();
        self.always_escalate = AutonomyPolicy::default().always_escalate;
        self
    }
}

/// The policy sweep (`AutonomyPolicy.superRefine` plus dial bounds).
pub fn validate_policy(p: &AutonomyPolicy) -> Vec<Violation> {
    let mut out = Vec::new();
    if validate_dial(i64::from(p.global_dial)).is_err() {
        out.push(Violation::new(
            if i64::from(p.global_dial) < i64::from(DIAL_MIN) {
                "SHAPE.TOO_SMALL"
            } else {
                "SHAPE.TOO_BIG"
            },
            "/globalDial".into(),
            format!("dial must be in [{DIAL_MIN}, {DIAL_MAX}]"),
            true,
        ));
    }
    let mut seen = HashSet::new();
    for (i, f) in p.always_escalate.iter().enumerate() {
        if !seen.insert(f.action_key.as_str()) {
            out.push(Violation::new(
                "POLICY.DUPLICATE_FLOOR",
                format!("/alwaysEscalate/{i}/actionKey"),
                "one floor per action",
                true,
            ));
        }
    }
    if p.has_custom_levels() {
        out.push(Violation::new(
            "POLICY.CUSTOM_LEVELS_REMOVED",
            "".into(),
            "per-action custom levels were removed; Tamma uses its built-in levels",
            true,
        ));
    }
    out
}

/// Where a resolved threshold came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ThresholdSource {
    Shipped,
    AlwaysEscalateFloor,
}

/// The routing decision for one action at the current dial.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    /// The orchestrator / daemon may perform it now.
    Automated,
    /// A local human must decide (Task View).
    Human,
    /// Disabled, unknown, or a background actor that cannot wait for a person.
    Denied,
}

/// Explainable resolution output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedThreshold {
    pub action_key: String,
    pub min_autonomy: u8,
    pub source: ThresholdSource,
    pub enabled: bool,
    /// The dial this decision was evaluated against.
    pub dial: u8,
    pub automated: bool,
    pub always_escalate: bool,
    pub escalatable: bool,
    pub decision: Decision,
}

/// Monotone threshold resolution (`resolveThreshold`):
/// 1. the shipped (built-in) level applies; per-action custom levels were removed;
/// 2. floors compose with `max()`: shipped AlwaysHuman and `alwaysEscalate` entries can never
///    be lowered;
/// 3. unknown actions fail closed (AlwaysHuman, disabled, denied).
///
/// `dial` is the effective dial (the global dial, or a what-if dial).
pub fn resolve_threshold(
    catalog: &ActionCatalog,
    policy: &AutonomyPolicy,
    action_key: &str,
    dial: u8,
) -> ResolvedThreshold {
    let Some(desc) = catalog.get(action_key) else {
        return ResolvedThreshold {
            action_key: action_key.to_owned(),
            min_autonomy: ALWAYS_HUMAN,
            source: ThresholdSource::AlwaysEscalateFloor,
            enabled: false,
            dial,
            automated: false,
            always_escalate: true,
            escalatable: false,
            decision: Decision::Denied,
        };
    };
    // Built-in levels only: per-action custom levels were removed.
    let (mut min, mut source) = (desc.shipped_min_autonomy, ThresholdSource::Shipped);
    let floored = desc.shipped_min_autonomy == ALWAYS_HUMAN
        || policy
            .always_escalate
            .iter()
            .any(|f| f.action_key == action_key);
    if floored && ALWAYS_HUMAN > min {
        (min, source) = (ALWAYS_HUMAN, ThresholdSource::AlwaysEscalateFloor);
    }
    let always_escalate = min >= ALWAYS_HUMAN;
    let enabled = !(always_escalate && !desc.escalatable);
    let automated = enabled && dial >= min;
    let decision = if automated {
        Decision::Automated
    } else if enabled && desc.escalatable {
        Decision::Human
    } else {
        Decision::Denied
    };
    ResolvedThreshold {
        action_key: action_key.to_owned(),
        min_autonomy: min,
        source,
        enabled,
        dial,
        automated,
        always_escalate,
        escalatable: desc.escalatable,
        decision,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shipped_catalog_is_exhaustive_and_clean() {
        let cat = shipped_catalog();
        assert_eq!(validate_catalog(cat), Vec::<Violation>::new());
        for k in DocumentTypeKey::ALL {
            assert!(cat.get(&k.action_key()).is_some(), "{k}");
        }
        assert_eq!(
            cat.get(MCP_TOOL_INVOKE_KEY).unwrap().shipped_min_autonomy,
            ALWAYS_HUMAN
        );
        let design = cat.get("agent-action:design-ux").unwrap();
        assert_eq!(design.shipped_min_autonomy, PROVISIONAL_ASK);
        assert_eq!(
            design.description,
            "Prepare a design brief from the project's existing styles."
        );
        assert!(PROVISIONAL_ACTION_KEYS.contains(&design.key.as_str()));
    }

    #[test]
    fn provisional_actions_ask_below_the_maximum_and_are_not_floors() {
        let cat = shipped_catalog();
        let policy = AutonomyPolicy::default();
        for key in PROVISIONAL_ACTION_KEYS {
            let desc = cat
                .get(key)
                .unwrap_or_else(|| panic!("{key} is catalogued"));
            assert!(desc.escalatable, "{key}");
            assert_eq!(desc.shipped_min_autonomy, PROVISIONAL_ASK, "{key}");
            assert!(is_provisional(key));
            for dial in DIAL_MIN..DIAL_MAX {
                assert_eq!(
                    resolve_threshold(cat, &policy, key, dial).decision,
                    Decision::Human,
                    "{key} at {dial}"
                );
            }
            assert!(!policy.always_escalate.iter().any(|f| f.action_key == *key));
        }
        assert!(!is_provisional("effect:tracker.issue.update"));
    }

    #[test]
    fn floor_holds_at_dial_100_and_only_built_in_levels_apply() {
        let cat = shipped_catalog();
        let policy = AutonomyPolicy {
            global_dial: 100,
            ..AutonomyPolicy::default()
        };
        let r = resolve_threshold(cat, &policy, "effect:git.push.force", 100);
        assert_eq!(r.decision, Decision::Human);
        assert_eq!(r.min_autonomy, ALWAYS_HUMAN);
        assert!(r.always_escalate);

        let push = resolve_threshold(cat, &policy, "effect:git.push", 100);
        assert_eq!(push.source, ThresholdSource::Shipped);
        assert_eq!(
            push.min_autonomy,
            cat.get("effect:git.push").unwrap().shipped_min_autonomy
        );

        let unknown = resolve_threshold(cat, &policy, "tool:nope", 100);
        assert_eq!(unknown.decision, Decision::Denied);
    }

    #[test]
    fn changing_who_does_each_kind_of_work_always_asks() {
        let cat = shipped_catalog();
        let policy = AutonomyPolicy {
            global_dial: 100,
            ..AutonomyPolicy::default()
        };
        // Even at the highest dial, a person decides.
        for action in [
            "platform-task:roles.ranking.update",
            "platform-task:roles.switching.update",
        ] {
            let r = resolve_threshold(cat, &policy, action, 100);
            assert_eq!(r.decision, Decision::Human, "{action}");
            assert!(!r.automated, "{action}");
        }
    }

    #[test]
    fn custom_levels_are_rejected_and_stripped() {
        let mut policy = AutonomyPolicy::default();
        assert!(!policy.has_custom_levels());
        policy.action_assignments.push(ActionAssignment {
            action_key: "effect:git.push".into(),
            min_autonomy: Some(10),
            enabled: None,
        });
        policy.group_assignments.push(GroupAssignment {
            group: "source-control-write".into(),
            min_autonomy: Some(90),
            enabled: Some(false),
        });
        policy.document_overrides.push(DocumentOverride {
            document_type: DocumentTypeKey::Plan,
            autonomy: Some(10),
            acceptor: Some(Acceptor::Human),
            routing_guidance: None,
        });
        policy.always_escalate.push(EscalationFloor {
            action_key: "effect:git.push".into(),
            source: "user".into(),
            reason: "hold".into(),
        });
        assert!(policy.has_custom_levels());
        assert!(validate_policy(&policy)
            .iter()
            .any(|v| v.code == "POLICY.CUSTOM_LEVELS_REMOVED"));
        let push = resolve_threshold(
            shipped_catalog(),
            &policy.clone().without_custom_levels(),
            "effect:git.push",
            100,
        );
        assert_eq!(push.source, ThresholdSource::Shipped);
        let clean = policy.without_custom_levels();
        assert!(!clean.has_custom_levels());
        assert_eq!(clean, AutonomyPolicy::default());
    }

    #[test]
    fn reworded_or_reordered_shipped_floors_are_not_custom_levels() {
        // A row saved by an older build keeps that build's wording and order.
        let mut policy = AutonomyPolicy::default();
        for f in &mut policy.always_escalate {
            f.reason = "Older wording.".into();
        }
        policy.always_escalate.reverse();
        assert!(!policy.has_custom_levels());
        assert_eq!(policy.custom_floors(), 0);
        // A row missing a floor that a newer build ships is not custom either.
        policy.always_escalate.pop();
        assert!(!policy.has_custom_levels());
    }

    #[test]
    fn floors_count_as_built_in_only_when_they_are_exactly_the_shipped_ones() {
        // A floor labelled "shipped" for an action that ships without one is still custom.
        let mut policy = AutonomyPolicy::default();
        policy.always_escalate.push(EscalationFloor {
            action_key: "effect:git.push".into(),
            source: "shipped".into(),
            reason: "not really shipped".into(),
        });
        assert!(policy.has_custom_levels());
        // Duplicate floors are still refused.
        let mut dup = AutonomyPolicy::default();
        let first = dup.always_escalate[0].clone();
        dup.always_escalate.push(first);
        assert!(validate_policy(&dup)
            .iter()
            .any(|v| v.code == "POLICY.DUPLICATE_FLOOR"));
        assert_eq!(
            validate_policy(&AutonomyPolicy::default()),
            Vec::<Violation>::new()
        );
    }

    #[test]
    fn every_dial_boundary_is_exact() {
        let cat = shipped_catalog();
        let policy = AutonomyPolicy::default();
        for dial in DIAL_MIN..=DIAL_MAX {
            let r = resolve_threshold(cat, &policy, "effect:forge.pr.merge", dial);
            assert_eq!(r.automated, dial >= 95, "{dial}");
        }
        assert!(validate_dial(-1).is_err());
        assert!(validate_dial(101).is_err());
        assert_eq!(validate_dial(0).unwrap(), 0);
        assert_eq!(validate_dial(70).unwrap(), 70);
        assert_eq!(validate_dial(100).unwrap(), 100);
    }

    #[test]
    fn dial_zero_asks_for_every_action() {
        let cat = shipped_catalog();
        let policy = AutonomyPolicy {
            global_dial: 0,
            ..AutonomyPolicy::default()
        };
        assert_eq!(validate_policy(&policy), Vec::<Violation>::new());
        for desc in &cat.descriptors {
            let r = resolve_threshold(cat, &policy, &desc.key, 0);
            assert!(!r.automated, "dial 0 must never automate {}", desc.key);
            if desc.escalatable {
                assert_eq!(r.decision, Decision::Human, "{}", desc.key);
            } else {
                assert_eq!(r.decision, Decision::Denied, "{}", desc.key);
            }
        }
    }

    #[test]
    fn background_actors_are_denied_not_escalated() {
        let cat = shipped_catalog();
        let mut policy = AutonomyPolicy::default();
        policy.always_escalate.push(EscalationFloor {
            action_key: "automation:schedule.dispatch".into(),
            source: "user".into(),
            reason: "hold".into(),
        });
        let r = resolve_threshold(cat, &policy, "automation:schedule.dispatch", 100);
        assert_eq!(r.decision, Decision::Denied);
    }
}
