//! D4-5 / Action Levels v2 — Autonomy Dial (`0–100`), the v2 Action Matrix catalog,
//! monotone threshold resolution, v1 alias migration, and `effective_level` hook.
//!
//! Shipped levels come directly from `action-matrix-v2.toml` (loaded and validated by
//! [`tamma_decide::matrix::shipped_matrix`]). Stored v1 action keys (in events, policies,
//! and saved settings) resolve to their canonical v2 action via `aliases`.

use std::collections::HashSet;
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

pub use tamma_decide::matrix::{
    classify_call, classify_step, effective_level, evaluate_env_facts,
    evaluate_env_facts_with_decision, is_r3_fallback_action, log_fallback_hit, shipped_matrix,
    ActionAffects, ActionCost, ActionMatrix, ActionScope, ActionUndo, Classification, EnvFactEntry,
    EnvFacts, EnvFactsContext, FactSet, FallbackHit, LevelResolver, LevelSource, MatchContext,
    MatchedBy, MatrixAction, MatrixError, MatrixFlag, MatrixLookup, MatrixTraits, PlumbingEntry,
    ShippedLevels, ToolCall, ACTION_MATRIX_V2_TOML, DIAL_DEFAULT_V2, EXPECTED_SCHEMA,
    R3_FALLBACK_ACTIONS,
};

use crate::documents::{DocumentTypeKey, Violation};

/// Lowest user-settable dial value.
pub const DIAL_MIN: u8 = 0;
/// Highest user-settable dial value.
pub const DIAL_MAX: u8 = 100;
/// Shipped default for new users (owner answer v2-2 = 75). Existing users keep their dial value.
pub const DIAL_DEFAULT: u8 = DIAL_DEFAULT_V2;
/// Internal sentinel `Max + 1`: never automated at any dial value. Not user-enterable.
pub const ALWAYS_HUMAN: u8 = 101;
/// Unclassified dynamic MCP call action ID (shipped always-ask, 101).
pub const MCP_TOOL_INVOKE_KEY: &str = "mcp.unclassified";
/// Cross-project peer message on this computer (v2 level 80).
pub const PEER_MESSAGE_ACTION_KEY: &str = "thread.message.cross_project";
/// Peer message to another computer (v2 level 95).
pub const PEER_MESSAGE_REMOTE_ACTION_KEY: &str = "peer.message.remote";

/// Actions whose shipped level is still provisional (empty now that action levels v2 is approved).
pub const PROVISIONAL_ACTION_KEYS: &[&str] = &[];

/// True when `key`'s shipped level is provisional (always false under the approved v2 matrix).
pub fn is_provisional(_key: &str) -> bool {
    false
}

/// The six legacy v1 action namespaces (retained for alias migration and policy validation).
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

static LEGACY_ACTION_KEY_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(agent-action|document-type|tool|effect|automation|platform-task):[a-z0-9][a-z0-9._-]{0,127}$",
    )
    .expect("constant legacy action-key regex compiles")
});

static V2_ACTION_ID_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[a-z][a-z0-9_]*(\.[a-z0-9_]+)+$").expect("constant v2 action-id regex compiles")
});

/// True when `key` is a valid v2 dotted action ID (e.g. `git.push`) or a well-formed
/// legacy v1 `<namespace>:<key>` alias.
pub fn is_action_key(key: &str) -> bool {
    key.len() <= 160 && (V2_ACTION_ID_RE.is_match(key) || LEGACY_ACTION_KEY_RE.is_match(key))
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

/// Resolves any v2 action ID or legacy v1 alias to its canonical v2 action ID (when it maps to an action).
pub fn canonical_action_id(key: &str) -> Option<&'static str> {
    shipped_matrix().canonical_action_id(key)
}

/// Resolves any v2 ID or legacy v1 alias to its canonical v2 ID (action or plumbing).
pub fn canonical_id(key: &str) -> Option<&'static str> {
    shipped_matrix().canonical_id(key)
}

/// One classified capability in the shipped v2 catalog.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ActionDescriptor {
    pub key: String,
    pub group: String,
    pub risk: String,
    /// False for off-the-dial plumbing that cannot wait for a person.
    pub escalatable: bool,
    pub shipped_min_autonomy: u8,
    pub performers: Vec<String>,
    pub description: String,
}

/// The exhaustive shipped v2 catalog.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ActionCatalog {
    pub catalog_version: u32,
    pub descriptors: Vec<ActionDescriptor>,
}

impl ActionCatalog {
    /// Looks up a descriptor by canonical v2 ID OR any legacy v1 alias.
    pub fn get(&self, key: &str) -> Option<&ActionDescriptor> {
        if let Some(d) = self.descriptors.iter().find(|d| d.key == key) {
            return Some(d);
        }
        let canonical = shipped_matrix().canonical_action_id(key)?;
        self.descriptors.iter().find(|d| d.key == canonical)
    }
}

fn risk_from_flags(flags: &[MatrixFlag]) -> &'static str {
    if flags.contains(&MatrixFlag::Destructive) {
        "destructive"
    } else if flags.contains(&MatrixFlag::Command) {
        "command"
    } else if flags.contains(&MatrixFlag::Mutating) {
        "mutating"
    } else {
        "read-only"
    }
}

/// The shipped v2 Action Catalog, generated directly from `action-matrix-v2.toml`.
pub fn shipped_catalog() -> &'static ActionCatalog {
    static CATALOG: LazyLock<ActionCatalog> = LazyLock::new(|| {
        let matrix = shipped_matrix();
        let descriptors = matrix
            .actions
            .iter()
            .map(|a| ActionDescriptor {
                key: a.id.clone(),
                group: a.traits.group.clone(),
                risk: risk_from_flags(&a.traits.flags).to_owned(),
                escalatable: true,
                shipped_min_autonomy: a.level,
                performers: vec![format!("tammad.{}", a.traits.group)],
                description: a.about.clone(),
            })
            .collect();
        ActionCatalog {
            catalog_version: matrix.version,
            descriptors,
        }
    });
    &CATALOG
}

/// One row in `governance.dial.get.levels` exposing v2 action IDs and effective levels.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActionLevelEntry {
    pub id: String,
    pub level: u8,
    pub shipped_level: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_level: Option<u8>,
    pub source: LevelSource,
    pub group: String,
    pub about: String,
    pub locked: bool,
}

/// Replaces internal terminology (`orchestrator`) with plain-English UI copy (`Tamma`).
pub(crate) fn plain_english_about(about: &str) -> String {
    about
        .replace("The orchestrator", "Tamma")
        .replace("the orchestrator's", "Tamma's")
        .replace("the orchestrator", "Tamma")
}

/// Full list of v2 actions with their effective levels (via the `effective_level` hook).
pub fn action_levels_list() -> Vec<ActionLevelEntry> {
    action_levels_list_with(&ShippedLevels)
}

/// Full list of v2 actions with their effective levels resolved through `resolver`.
pub fn action_levels_list_with(resolver: &dyn LevelResolver) -> Vec<ActionLevelEntry> {
    let matrix = shipped_matrix();
    matrix
        .actions
        .iter()
        .map(|a| {
            let (lvl, src) = matrix
                .effective_level_with(&a.id, resolver)
                .unwrap_or((a.level, LevelSource::Shipped));
            ActionLevelEntry {
                id: a.id.clone(),
                level: lvl,
                shipped_level: a.level,
                min_level: a.min_level,
                source: src,
                group: a.traits.group.clone(),
                about: plain_english_about(&a.about),
                locked: a.locked,
            }
        })
        .collect()
}

/// Curated dial-summary entry matching the Desktop UI `ActionClassThreshold` wire shape
/// (`actionClass`, `label`, `at: number | null`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DialSummaryEntry {
    pub action_class: String,
    pub label: String,
    pub at: Option<u8>,
}

/// Curated v2 dial summary derived directly from `shipped_matrix()` + `effective_level()`.
/// Plain-English copy with zero hardcoded levels.
pub fn dial_summary() -> Vec<DialSummaryEntry> {
    const HIGHLIGHTS: &[(&str, &str)] = &[
        ("fs.read", "Read project files and think"),
        ("fs.write", "Edit files in the run folder"),
        ("git.commit", "Commit and run tests"),
        ("doc.accept.plan", "Accept plans and reviews"),
        ("git.push", "Push branches"),
        ("forge.pr.create", "Open pull requests"),
        ("deploy.qa", "Deploy to QA and close issues"),
        (
            "forge.pr.merge.non_default",
            "Merge to non-default branches",
        ),
        ("shell.run", "Unrecognised commands"),
        ("fs.read.outside", "Read outside the project"),
        ("forge.pr.merge.default", "Merge to the main branch"),
        ("deploy.production", "Production deploys"),
        ("fs.delete.outside", "Delete outside the project"),
        ("fs.read.secrets", "Read secrets"),
        ("governance.change", "Change automation controls"),
    ];
    let matrix = shipped_matrix();
    HIGHLIGHTS
        .iter()
        .filter_map(|&(id, label)| {
            let (lvl, _) = matrix.effective_level(id)?;
            Some(DialSummaryEntry {
                action_class: id.to_owned(),
                label: label.to_owned(),
                at: (lvl < ALWAYS_HUMAN).then_some(lvl),
            })
        })
        .collect()
}

fn violation(code: &str, pointer: String, message: impl Into<String>) -> Violation {
    Violation::new(code, pointer, message, false)
}

/// The catalog sweep: unique keys, valid groups, valid thresholds, every group non-empty,
/// unclassified MCP always asks, locked actions always ask.
pub fn validate_catalog(cat: &ActionCatalog) -> Vec<Violation> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let matrix = shipped_matrix();
    for (i, desc) in cat.descriptors.iter().enumerate() {
        if !is_action_key(&desc.key) {
            out.push(violation(
                "SHAPE.INVALID_FORMAT",
                format!("/descriptors/{i}/key"),
                "must be a valid v2 action id or <namespace>:<key>",
            ));
        }
        if !ACTION_GROUPS.contains(&desc.group.as_str()) {
            out.push(violation(
                "SHAPE.INVALID_VALUE",
                format!("/descriptors/{i}/group"),
                "unknown group",
            ));
        }
        // 0 is a plain read, which runs at every dial (owner's rule: reads are level 0).
        if desc.shipped_min_autonomy > ALWAYS_HUMAN {
            out.push(violation(
                "SHAPE.TOO_BIG",
                format!("/descriptors/{i}/shippedMinAutonomy"),
                format!("threshold outside [0, {ALWAYS_HUMAN}]"),
            ));
        }
        if !seen.insert(desc.key.as_str()) {
            out.push(violation(
                "CATALOG.DUPLICATE_KEY",
                format!("/descriptors/{i}/key"),
                format!("duplicate identifier '{}'", desc.key),
            ));
        }
        if !desc.escalatable && desc.shipped_min_autonomy == ALWAYS_HUMAN {
            out.push(violation(
                "CATALOG.ALWAYS_HUMAN_NOT_ESCALATABLE",
                format!("/descriptors/{i}/shippedMinAutonomy"),
                "AlwaysHuman requires an escalatable action",
            ));
        }
        if (desc.key == MCP_TOOL_INVOKE_KEY || desc.key == "effect:mcp.tool.invoke")
            && desc.shipped_min_autonomy != ALWAYS_HUMAN
        {
            out.push(violation(
                "CATALOG.MCP_NOT_ALWAYS_HUMAN",
                format!("/descriptors/{i}/shippedMinAutonomy"),
                "unclassified MCP invocation must ship AlwaysHuman",
            ));
        }
        if matrix
            .action_by_id(&desc.key)
            .is_some_and(|a| a.locked && desc.shipped_min_autonomy != ALWAYS_HUMAN)
        {
            out.push(violation(
                "CATALOG.LOCKED_NOT_ALWAYS_HUMAN",
                format!("/descriptors/{i}/shippedMinAutonomy"),
                "locked actions must ship AlwaysHuman (101)",
            ));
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

/// Per-document acceptance override (preserved untouched on disk for PR 2 / #134 compatibility).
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
    /// `shipped` for an action that ships without one. Decided per action (a stored v1 key
    /// counts as its v2 action), never by the floor's `reason` text (that follows the catalog
    /// wording, which can change).
    pub fn custom_floors(&self) -> usize {
        let shipped: HashSet<String> = AutonomyPolicy::default()
            .always_escalate
            .into_iter()
            .map(|f| f.action_key)
            .collect();
        self.always_escalate
            .iter()
            .filter(|f| {
                let key = canonical_action_id(&f.action_key).unwrap_or(f.action_key.as_str());
                f.source != "shipped" || !shipped.contains(key)
            })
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
    /// A [`LevelResolver`] override (per-account level, matrix decision 18). Saved
    /// per-action or per-group policy levels were removed and never produce this.
    ActionOverride,
    Shipped,
    AlwaysEscalateFloor,
}

/// The routing decision for one action at the current dial.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    /// May run automatically at the current dial.
    Automated,
    /// A person must decide in Needs you.
    Human,
    /// Disabled or unknown action.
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

fn matches_action_key(stored_key: &str, canonical_v2: &str) -> bool {
    stored_key == canonical_v2 || canonical_action_id(stored_key) == Some(canonical_v2)
}

/// Monotone threshold resolution against the v2 matrix (accepting both v2 IDs and v1 aliases):
/// 1. off-the-dial plumbing runs at every dial value;
/// 2. effective level via the `effective_level` hook (shipped in PR 1; account overrides in PR 2);
///    saved per-action or per-group policy levels were removed and are never applied;
/// 3. locked actions and shipped/policy `always_escalate` floors stay at `ALWAYS_HUMAN` (101);
/// 4. unknown actions fail closed (`ALWAYS_HUMAN`, disabled, denied).
pub fn resolve_threshold(
    catalog: &ActionCatalog,
    policy: &AutonomyPolicy,
    action_key: &str,
    dial: u8,
) -> ResolvedThreshold {
    resolve_threshold_with(catalog, policy, action_key, dial, &ShippedLevels)
}

/// Like [`resolve_threshold`], resolving effective levels through a pluggable [`LevelResolver`].
pub fn resolve_threshold_with(
    catalog: &ActionCatalog,
    policy: &AutonomyPolicy,
    action_key: &str,
    dial: u8,
    resolver: &dyn LevelResolver,
) -> ResolvedThreshold {
    let matrix = shipped_matrix();

    // Off-the-dial plumbing runs the same at every dial value.
    if let Some(plumbing) = matrix.resolve_plumbing(action_key) {
        return ResolvedThreshold {
            action_key: plumbing.id.clone(),
            min_autonomy: 0,
            source: ThresholdSource::Shipped,
            enabled: true,
            dial,
            automated: true,
            always_escalate: false,
            escalatable: false,
            decision: Decision::Automated,
        };
    }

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

    let canonical = desc.key.as_str();

    let (eff_level, eff_source) = matrix
        .effective_level_with(canonical, resolver)
        .unwrap_or((desc.shipped_min_autonomy, LevelSource::Shipped));
    let (mut min, mut source) = (
        eff_level,
        match eff_source {
            LevelSource::Shipped => ThresholdSource::Shipped,
            LevelSource::Override => ThresholdSource::ActionOverride,
        },
    );
    // Built-in levels only, except for actions that explicitly declare a `min_level` override
    // floor in the shipped matrix (today only `orc.resolve.ambiguity`) or an explicit caller
    // `LevelResolver` override on non-floored actions. Shipped 101 floors are skipped only for
    // actions declaring `min_level`.
    let matrix_action = matrix.action_by_id(canonical);
    let is_locked = matrix_action.is_some_and(|a| a.locked);
    let allows_shipped_floor_override =
        !is_locked && matrix_action.is_some_and(|a| a.min_level.is_some());
    let floored = is_locked
        || (desc.shipped_min_autonomy == ALWAYS_HUMAN
            && !(eff_source == LevelSource::Override && allows_shipped_floor_override))
        || policy.always_escalate.iter().any(|f| {
            matches_action_key(&f.action_key, canonical)
                && !(eff_source == LevelSource::Override
                    && allows_shipped_floor_override
                    && f.source == "shipped")
        });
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
        action_key: canonical.to_owned(),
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

/// Evaluates factual environment capabilities from the shipped v2 action matrix for the
/// effective [`AutonomyPolicy`]'s dial (already tutorial-gated when loaded via
/// `policy::load_policy`) and the turn's `sandbox_verified`, `worktree_edits`, and
/// `confirmed_checks` state — matching the exact shipped-matrix rules enforced by
/// `tamma_providers::approvals::ReadPolicy::decide`.
pub fn environment_facts(
    policy: &AutonomyPolicy,
    sandbox_verified: bool,
    worktree_edits: bool,
    confirmed_checks: bool,
) -> EnvFacts {
    environment_facts_with(
        policy,
        sandbox_verified,
        worktree_edits,
        confirmed_checks,
        &ShippedLevels,
    )
}

/// Like [`environment_facts`], resolving matrix levels through a pluggable [`LevelResolver`].
pub fn environment_facts_with(
    policy: &AutonomyPolicy,
    sandbox_verified: bool,
    worktree_edits: bool,
    confirmed_checks: bool,
    resolver: &dyn LevelResolver,
) -> EnvFacts {
    evaluate_env_facts(
        shipped_matrix(),
        EnvFactsContext {
            dial: policy.global_dial,
            sandbox_verified,
            worktree_edits,
            confirmed_checks,
            has_checkout: true,
        },
        resolver,
    )
}

/// Renders the short, factual, matrix-driven environment note matching `ReadPolicy::decide`.
pub fn environment_facts_note(
    policy: &AutonomyPolicy,
    sandbox_verified: bool,
    worktree_edits: bool,
    confirmed_checks: bool,
) -> String {
    environment_facts(policy, sandbox_verified, worktree_edits, confirmed_checks).render()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every one of the 55 explicit Desktop v1 catalog keys (plus the 17 document types = 72).
    const DESKTOP_V1_EXPLICIT_KEYS: &[&str] = &[
        "agent-action:thread.agent_message.cross_project",
        "agent-action:peer.message",
        "agent-action:triage-issue",
        "agent-action:research-context",
        "agent-action:assess-ambiguity",
        "agent-action:plan-work",
        "agent-action:design-ux",
        "agent-action:implement-task",
        "agent-action:diagnose-failure",
        "agent-action:review-diff",
        "agent-action:write-release-notes",
        "tool:file_read",
        "tool:git_status",
        "tool:file_write",
        "effect:worktree.create",
        "tool:shell_execute",
        "tool:visual_verify.preview_command",
        "tool:test_run",
        "effect:ci.run.trigger",
        "agent-action:visual-verify",
        "agent-action:visual-verify-accept-blocking",
        "tool:browser.open",
        "tool:browser.click",
        "tool:browser.type",
        "tool:browser.screenshot",
        "tool:git_operations.read",
        "effect:git.push",
        "effect:forge.pr.create",
        "effect:forge.pr.merge",
        "effect:git.push.force",
        "effect:repo.delete",
        "effect:tracker.issue.update",
        "effect:deploy.production",
        "effect:external.message.send",
        "effect:model.turn.run",
        "effect:mcp.tool.invoke",
        "platform-task:provider.account.switch",
        "platform-task:roles.ranking.update",
        "platform-task:roles.switching.update",
        "effect:secret.rotate",
        "automation:schedule.dispatch",
        "automation:trigger.ingest",
        "automation:projection-rebuild",
        "platform-task:schedule.control",
        "platform-task:workflow.control",
        "platform-task:governance.policy.update",
        "tool:issue.read",
        "tool:issue.update",
        "tool:watch.file",
        "tool:watch.alert",
        "tool:wake.schedule",
        "tool:watch.list",
        "tool:watch.cancel",
        "tool:issue.work",
        "tool:providers.limits",
    ];

    /// Port of `gen/check.py` for Desktop: every existing Desktop catalog key (55 explicit +
    /// 20 document types = 75) must map to **exactly one** v2 entry via `aliases`.
    #[test]
    fn every_desktop_v1_key_maps_to_exactly_one_v2_entry() {
        let matrix = shipped_matrix();
        let mut all_desktop_keys: Vec<String> = DESKTOP_V1_EXPLICIT_KEYS
            .iter()
            .map(|s| (*s).to_owned())
            .collect();
        for doc in DocumentTypeKey::ALL {
            all_desktop_keys.push(doc.action_key());
        }
        assert_eq!(all_desktop_keys.len(), 75);

        for key in &all_desktop_keys {
            let mut hits: Vec<&str> = Vec::new();
            for act in &matrix.actions {
                if act.aliases.iter().any(|a| a == key) {
                    hits.push(&act.id);
                }
            }
            for pl in &matrix.plumbing {
                if pl.aliases.iter().any(|a| a == key) {
                    hits.push(&pl.id);
                }
            }
            assert_eq!(
                hits.len(),
                1,
                "Desktop v1 key `{key}` must appear in exactly one v2 `aliases` list, got {hits:?}"
            );
            assert!(
                matrix.resolve(key).is_some(),
                "matrix.resolve(`{key}`) must succeed"
            );
        }
    }

    #[test]
    fn provider_model_tools_resolve_to_level_one_data_read() {
        use tamma_decide::matrix::{classify_call, MatchContext, ToolCall};

        let matrix = shipped_matrix();
        let action = matrix
            .resolve_action("tool:providers.models")
            .expect("model tool resolves to a matrix action");
        assert_eq!(action.id, "data.read");
        assert_eq!(action.level, 1);
        assert!(action.traits.flags.contains(&MatrixFlag::ReadOnly));

        let mcp = classify_call(
            matrix,
            &MatchContext::default()
                .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known()),
            &ToolCall::Mcp {
                tool_name: "mcp__tamma__tamma_providers_models".into(),
            },
        );
        assert_eq!(mcp.action_id, "data.read");
        assert_eq!(mcp.level, 1);
    }

    #[test]
    fn shipped_catalog_is_exhaustive_and_clean() {
        let cat = shipped_catalog();
        assert_eq!(cat.catalog_version, 6);
        // One descriptor per matrix action; the matrix's own test pins how many there are.
        assert_eq!(cat.descriptors.len(), shipped_matrix().actions.len());
        assert_eq!(validate_catalog(cat), Vec::<Violation>::new());
        for a in tamma_decide::env_floor::EnvAction::ALL {
            assert!(cat.get(a.action_key()).is_some(), "{a:?}");
        }
        for k in DocumentTypeKey::ALL {
            assert!(cat.get(&k.action_key()).is_some(), "alias for {k}");
        }
        assert_eq!(
            cat.get(MCP_TOOL_INVOKE_KEY).unwrap().shipped_min_autonomy,
            ALWAYS_HUMAN
        );
        assert_eq!(
            cat.get("effect:mcp.tool.invoke")
                .unwrap()
                .shipped_min_autonomy,
            ALWAYS_HUMAN
        );
        assert_eq!(cat.get("git.push").unwrap().shipped_min_autonomy, 60);
        assert_eq!(cat.get("effect:git.push").unwrap().shipped_min_autonomy, 60);
        assert_eq!(cat.get("forge.pr.create").unwrap().shipped_min_autonomy, 65);
        assert_eq!(
            cat.get("forge.pr.merge.non_default")
                .unwrap()
                .shipped_min_autonomy,
            80
        );
        assert_eq!(
            cat.get("forge.pr.merge.default")
                .unwrap()
                .shipped_min_autonomy,
            95
        );
        assert_eq!(cat.get("fs.read").unwrap().shipped_min_autonomy, 0);
        assert_eq!(cat.get("git.read").unwrap().shipped_min_autonomy, 0);
        assert_eq!(cat.get("model.turn").unwrap().shipped_min_autonomy, 1);
        assert_eq!(cat.get("agent.design").unwrap().shipped_min_autonomy, 10);
        assert_eq!(
            cat.get("agent-action:design-ux")
                .unwrap()
                .shipped_min_autonomy,
            10
        );
    }

    #[test]
    fn floor_holds_at_dial_100_and_v1_aliases_migrate_cleanly() {
        let cat = shipped_catalog();
        let policy = AutonomyPolicy {
            global_dial: 100,
            ..AutonomyPolicy::default()
        };
        let r = resolve_threshold(cat, &policy, "effect:git.push.force", 100);
        assert_eq!(r.action_key, "git.push.force.shared");
        assert_eq!(r.decision, Decision::Human);
        assert_eq!(r.min_autonomy, ALWAYS_HUMAN);
        assert!(r.always_escalate);

        // Only built-in levels apply.
        let push = resolve_threshold(cat, &policy, "effect:git.push", 100);
        assert_eq!(push.action_key, "git.push");
        assert_eq!(push.source, ThresholdSource::Shipped);
        assert_eq!(
            push.min_autonomy,
            cat.get("effect:git.push").unwrap().shipped_min_autonomy
        );

        let unknown = resolve_threshold(cat, &policy, "tool:nope", 100);
        assert_eq!(unknown.decision, Decision::Denied);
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
    fn reworded_reordered_or_v1_keyed_shipped_floors_are_not_custom_levels() {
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
        // A shipped floor saved under its v1 key is the same built-in floor.
        let v1 = AutonomyPolicy {
            always_escalate: vec![EscalationFloor {
                action_key: "effect:git.push.force".into(),
                source: "shipped".into(),
                reason: "Force-push (rewrites shared history).".into(),
            }],
            ..AutonomyPolicy::default()
        };
        assert_eq!(v1.custom_floors(), 0);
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
    fn changing_who_does_each_kind_of_work_always_asks() {
        let cat = shipped_catalog();
        let policy = AutonomyPolicy {
            global_dial: 100,
            ..AutonomyPolicy::default()
        };
        for action in [
            "platform-task:roles.ranking.update",
            "platform-task:roles.switching.update",
            "roles.ranking.change",
            "roles.switching.change",
        ] {
            let r = resolve_threshold(cat, &policy, action, 100);
            assert_eq!(r.decision, Decision::Human, "{action}");
            assert!(!r.automated, "{action}");
        }
    }

    #[test]
    fn every_dial_boundary_is_exact() {
        let cat = shipped_catalog();
        let policy = AutonomyPolicy::default();
        for dial in DIAL_MIN..=DIAL_MAX {
            let r = resolve_threshold(cat, &policy, "effect:forge.pr.merge", dial);
            assert_eq!(r.automated, dial >= 95, "{dial}");
            let r_nondef = resolve_threshold(cat, &policy, "forge.pr.merge.non_default", dial);
            assert_eq!(r_nondef.automated, dial >= 80, "{dial}");
            let r_push = resolve_threshold(cat, &policy, "git.push", dial);
            assert_eq!(r_push.automated, dial >= 60, "{dial}");
            let r_pr = resolve_threshold(cat, &policy, "forge.pr.create", dial);
            assert_eq!(r_pr.automated, dial >= 65, "{dial}");
        }
        assert!(validate_dial(-1).is_err());
        assert!(validate_dial(101).is_err());
        assert_eq!(validate_dial(0).unwrap(), 0);
        assert_eq!(validate_dial(75).unwrap(), 75);
        assert_eq!(validate_dial(100).unwrap(), 100);
    }

    #[test]
    fn dial_zero_asks_for_every_action_and_plumbing_is_off_the_dial() {
        let cat = shipped_catalog();
        let policy = AutonomyPolicy {
            global_dial: 0,
            ..AutonomyPolicy::default()
        };
        assert_eq!(validate_policy(&policy), Vec::<Violation>::new());
        // Every action asks at dial 0 but the plain reads, which are level 0 (owner's rule:
        // reads are level 0 and never ask), and Tamma's own wrappers for the MCP servers the
        // person added (list, call, start): those are level 0 because the tool call they carry
        // is decided on its own, as `mcp__<server>__<tool>`. The repository search of the shared
        // flow `project.repos.discover` is a read, and its record is Tamma's own bookkeeping
        // (owner ruling on #947): both level 0. Finding the checkout already made for a run or a
        // thread (`worktree.status`, the worktree flow's first step) is a read too. So are the
        // list and the stop of what Tamma itself recorded (owner's dial: stopping Tamma's own
        // recorded things never asks).
        let mut reads = Vec::new();
        for desc in &cat.descriptors {
            let r = resolve_threshold(cat, &policy, &desc.key, 0);
            if desc.shipped_min_autonomy == 0 {
                assert!(r.automated, "{}", desc.key);
                reads.push(desc.key.as_str());
                continue;
            }
            assert!(!r.automated, "dial 0 must never automate {}", desc.key);
            assert_eq!(r.decision, Decision::Human, "{}", desc.key);
        }
        reads.sort_unstable();
        assert_eq!(
            reads,
            [
                "fs.read",
                "git.read",
                "machine.load.read",
                "mcp.server.start",
                "mcp.servers.call",
                "mcp.servers.read",
                "process.stop.recorded",
                "project.processes.list",
                "project.repos.find",
                "project.repos.record",
                "worktree.status"
            ]
        );
        // Off-the-dial plumbing runs even at dial 0.
        for pl in [
            "automation:trigger.ingest",
            "automation:projection-rebuild",
            "plumbing.events",
            "plumbing.triggers",
        ] {
            let r = resolve_threshold(cat, &policy, pl, 0);
            assert!(r.automated, "plumbing {pl} must stay off the dial");
            assert_eq!(r.decision, Decision::Automated, "{pl}");
        }
    }

    #[test]
    fn dial_summary_uses_v2_ids_and_plain_english() {
        let summary = dial_summary();
        assert!(!summary.is_empty());
        assert!(summary
            .iter()
            .any(|e| e.action_class == "git.push" && e.at == Some(60)));
        assert!(summary
            .iter()
            .any(|e| e.action_class == "forge.pr.create" && e.at == Some(65)));
        assert!(summary
            .iter()
            .any(|e| e.action_class == "forge.pr.merge.default" && e.at == Some(95)));
        assert!(summary
            .iter()
            .any(|e| e.action_class == "deploy.production" && e.at.is_none()));
        for entry in &summary {
            let lower = entry.label.to_ascii_lowercase();
            for banned in ["orchestrator", "tammad", "daemon", "brain"] {
                assert!(
                    !lower.contains(banned),
                    "banned word `{banned}` in dial summary label: {}",
                    entry.label
                );
            }
        }
    }

    #[test]
    fn environment_facts_match_effective_dial_sandbox_scope_and_tutorial_gate() {
        let mut policy = AutonomyPolicy {
            global_dial: 75,
            ..AutonomyPolicy::default()
        };

        // At dial 75 without verified sandbox on an editing turn with confirmed checks:
        let unsandboxed = environment_facts(&policy, false, true, true);
        assert!(unsandboxed.entry("fs.read").unwrap().automated);
        assert!(unsandboxed.entry("fs.write").unwrap().automated);
        assert!(unsandboxed.entry("test.run").unwrap().automated);
        assert!(unsandboxed.entry("git.commit").is_none());
        assert!(unsandboxed.entry("git.push").is_none());
        assert!(!unsandboxed.entry("shell.run.local").unwrap().automated);
        assert!(!unsandboxed.entry("shell.run").unwrap().automated);
        assert!(!unsandboxed.entry("fs.read.outside").unwrap().automated);
        assert!(!unsandboxed.entry("fs.write.outside").unwrap().automated);

        // Flipping sandbox_verified to true unlocks shell.run.local (40 <= 75).
        let sandboxed = environment_facts(&policy, true, true, true);
        assert!(sandboxed.entry("shell.run.local").unwrap().automated);
        assert!(!sandboxed.entry("shell.run").unwrap().automated);

        // Without confirmed checks on the turn, test.run is omitted rather than advertised.
        let no_checks = environment_facts(&policy, false, true, false);
        assert!(no_checks.entry("test.run").is_none());
        assert!(!no_checks.render().contains("confirmed project checks"));

        // Local provider approvals (`ReadPolicy::decide`) do not apply `action_assignments`
        // or `group_assignments`; `environment_facts` must stay aligned with runtime rather
        // than diverging when unused overrides exist in `AutonomyPolicy`.
        policy.action_assignments.push(ActionAssignment {
            action_key: "tool:file_write".into(),
            min_autonomy: Some(80),
            enabled: None,
        });
        let with_unused_override = environment_facts(&policy, false, true, true);
        assert_eq!(with_unused_override, unsandboxed);

        // Tutorial gate forces dial 0: every category asks but reading files in the run
        // folder, which is level 0 and never asks (owner's rule: reads are level 0).
        let gated = crate::policy::tutorial_gated(policy);
        let gated_facts = environment_facts(&gated, true, true, true);
        assert_eq!(
            gated_facts.automated_labels(),
            ["reading files in the run folder"]
        );
        assert!(gated_facts
            .render()
            .contains("Runs automatically: reading files in the run folder."));
    }
}
