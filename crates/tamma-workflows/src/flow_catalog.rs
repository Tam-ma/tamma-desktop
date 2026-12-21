//! Epic D15 Story D15-4: checked-in engineering flow catalog (`schemas/flow-catalog.v1.json`)
//! and contract validators (`CT-1a`, `CT-1b`, `CT-2`, `CT-4`).
//!
//! * [`load_shipped`] embeds and parses `schemas/flow-catalog.v1.json` (120 engineering jobs
//!   across 6 areas, 15 canonical roles, unified terminal end states and event vocabulary).
//! * [`validate_ct1a`] enforces planned tier nesting (`Local ⊂ Lite ⊂ Full`,
//!   `local_count < lite_count < full_count`), unique IDs across jobs, valid areas/reach/pools,
//!   and canonical-only AI roles (never legacy names such as `triager`, `planner`, `implementer`,
//!   `repairer`, `security`, or `analyst`).
//! * [`validate_ct1b_local`] enforces that every job listing `"local"` in `implemented_tiers`
//!   resolves to an executable definition in [`crate::engine::catalog`] and
//!   [`crate::engine::definition`] (and that no shipped local definition drifts outside the
//!   catalog).
//! * [`validate_ct2`] enforces canonical role derivation (`Union(ai_roles_by_tier[T]) ⊆ ALL_15`)
//!   and exposes [`FlowCatalog::implemented_ai_roles_for_tier`] +
//!   [`check_settings_roles_match`] for incremental `SettingsRoles(T)` equality checks.
//! * [`validate_ct4_events`] enforces unified terminal end & `RUN.REOPENED` generation
//!   invariants (`max 1 terminal event per (run_id, generation)`, reopen increments `generation`,
//!   `STAGE.STARTED` carries a non-empty canonical `role`, `paused` is `terminal: false`).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Serialize};
use tamma_core::roles::{is_legacy, CanonicalRole, Tier};

use crate::engine::{self, WorkflowDefinition};

/// The checked-in flow catalog schema embedded directly from `schemas/flow-catalog.v1.json`.
pub const SHIPPED_CATALOG_JSON: &str = include_str!("../../../schemas/flow-catalog.v1.json");

/// Expected schema version for `schemas/flow-catalog.v1.json`.
pub const EXPECTED_SCHEMA_VERSION: u32 = 1;

/// Canonical engineering job areas from `docs/spec/FLOW-CATALOG.md` §5.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobArea {
    UnderstandAndDesign,
    CodeAndTest,
    DebugPerformanceAndDatabases,
    ReviewShipOpsSecurityAndSupport,
    DevopsSreAndInfrastructure,
    DocsTeamPmScrumAndStatus,
}

impl JobArea {
    pub const ALL: [JobArea; 6] = [
        JobArea::UnderstandAndDesign,
        JobArea::CodeAndTest,
        JobArea::DebugPerformanceAndDatabases,
        JobArea::ReviewShipOpsSecurityAndSupport,
        JobArea::DevopsSreAndInfrastructure,
        JobArea::DocsTeamPmScrumAndStatus,
    ];
}

/// How a flow is reached (`docs/spec/FLOW-CATALOG.md` §5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Reach {
    /// Orchestrator / chat (`ModelStartableWorkflows`).
    O,
    /// Tenant manual API / UI (`TenantStartableWorkflows`).
    M,
    /// Schedule / webhook / parent workflow.
    S,
    /// Desktop / Local runtime.
    D,
    /// Admin-only Studio / proxy.
    A,
}

/// Target Elsa seeding pool (`docs/architecture/FLOW-CATALOG.md` §2.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Pool {
    Desktop,
    Saas,
    Both,
}

/// Fixed terminal end states (`COMPLETENESS.md` A1–A11).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TerminalEnd {
    Completed,
    Failed,
    Cancelled,
    Halted,
}

impl TerminalEnd {
    pub const ALL: [TerminalEnd; 4] = [
        TerminalEnd::Completed,
        TerminalEnd::Failed,
        TerminalEnd::Cancelled,
        TerminalEnd::Halted,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            TerminalEnd::Completed => "completed",
            TerminalEnd::Failed => "failed",
            TerminalEnd::Cancelled => "cancelled",
            TerminalEnd::Halted => "halted",
        }
    }
}

/// Unified run status values (`terminal: true` for the 4 terminal ends; `false` for `running` /
/// `paused`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Running,
    Paused,
    Completed,
    Failed,
    Cancelled,
    Halted,
}

impl RunStatus {
    pub const fn is_terminal(self) -> bool {
        matches!(
            self,
            RunStatus::Completed | RunStatus::Failed | RunStatus::Cancelled | RunStatus::Halted
        )
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            RunStatus::Running => "running",
            RunStatus::Paused => "paused",
            RunStatus::Completed => "completed",
            RunStatus::Failed => "failed",
            RunStatus::Cancelled => "cancelled",
            RunStatus::Halted => "halted",
        }
    }
}

/// Unified lifecycle event types (`COMPLETENESS.md` C1–C12).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum LifecycleEventKind {
    #[serde(rename = "RUN.STARTED")]
    RunStarted,
    #[serde(rename = "STAGE.STARTED")]
    StageStarted,
    #[serde(rename = "STAGE.COMPLETED")]
    StageCompleted,
    #[serde(rename = "RUN.PAUSED")]
    RunPaused,
    #[serde(rename = "RUN.REOPENED")]
    RunReopened,
    #[serde(rename = "RUN.COMPLETED")]
    RunCompleted,
    #[serde(rename = "RUN.FAILED")]
    RunFailed,
    #[serde(rename = "RUN.CANCELLED")]
    RunCancelled,
    #[serde(rename = "RUN.HALTED")]
    RunHalted,
}

impl LifecycleEventKind {
    pub const ALL: [LifecycleEventKind; 9] = [
        LifecycleEventKind::RunStarted,
        LifecycleEventKind::StageStarted,
        LifecycleEventKind::StageCompleted,
        LifecycleEventKind::RunPaused,
        LifecycleEventKind::RunReopened,
        LifecycleEventKind::RunCompleted,
        LifecycleEventKind::RunFailed,
        LifecycleEventKind::RunCancelled,
        LifecycleEventKind::RunHalted,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            LifecycleEventKind::RunStarted => "RUN.STARTED",
            LifecycleEventKind::StageStarted => "STAGE.STARTED",
            LifecycleEventKind::StageCompleted => "STAGE.COMPLETED",
            LifecycleEventKind::RunPaused => "RUN.PAUSED",
            LifecycleEventKind::RunReopened => "RUN.REOPENED",
            LifecycleEventKind::RunCompleted => "RUN.COMPLETED",
            LifecycleEventKind::RunFailed => "RUN.FAILED",
            LifecycleEventKind::RunCancelled => "RUN.CANCELLED",
            LifecycleEventKind::RunHalted => "RUN.HALTED",
        }
    }

    pub const fn is_terminal(self) -> bool {
        matches!(
            self,
            LifecycleEventKind::RunCompleted
                | LifecycleEventKind::RunFailed
                | LifecycleEventKind::RunCancelled
                | LifecycleEventKind::RunHalted
        )
    }

    pub const fn expected_status(self) -> RunStatus {
        match self {
            LifecycleEventKind::RunStarted
            | LifecycleEventKind::StageStarted
            | LifecycleEventKind::StageCompleted
            | LifecycleEventKind::RunReopened => RunStatus::Running,
            LifecycleEventKind::RunPaused => RunStatus::Paused,
            LifecycleEventKind::RunCompleted => RunStatus::Completed,
            LifecycleEventKind::RunFailed => RunStatus::Failed,
            LifecycleEventKind::RunCancelled => RunStatus::Cancelled,
            LifecycleEventKind::RunHalted => RunStatus::Halted,
        }
    }

    pub const fn requires_reason_code(self) -> bool {
        self.is_terminal()
            || matches!(
                self,
                LifecycleEventKind::RunPaused | LifecycleEventKind::RunReopened
            )
    }
}

/// Closed reason-code vocabulary for pauses, reopens, and terminal ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReasonCode {
    Completed,
    UserCancelled,
    UserStopped,
    Failed,
    HaltedSafety,
    HaltedBudget,
    HaltedPolicy,
    AwaitingHuman,
    AwaitingEscalation,
    ReopenedByUser,
    ReopenedRemediation,
}

impl ReasonCode {
    pub const ALL: [ReasonCode; 11] = [
        ReasonCode::Completed,
        ReasonCode::UserCancelled,
        ReasonCode::UserStopped,
        ReasonCode::Failed,
        ReasonCode::HaltedSafety,
        ReasonCode::HaltedBudget,
        ReasonCode::HaltedPolicy,
        ReasonCode::AwaitingHuman,
        ReasonCode::AwaitingEscalation,
        ReasonCode::ReopenedByUser,
        ReasonCode::ReopenedRemediation,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            ReasonCode::Completed => "completed",
            ReasonCode::UserCancelled => "user_cancelled",
            ReasonCode::UserStopped => "user_stopped",
            ReasonCode::Failed => "failed",
            ReasonCode::HaltedSafety => "halted_safety",
            ReasonCode::HaltedBudget => "halted_budget",
            ReasonCode::HaltedPolicy => "halted_policy",
            ReasonCode::AwaitingHuman => "awaiting_human",
            ReasonCode::AwaitingEscalation => "awaiting_escalation",
            ReasonCode::ReopenedByUser => "reopened_by_user",
            ReasonCode::ReopenedRemediation => "reopened_remediation",
        }
    }
}

/// Unified run lifecycle event envelope validated by [`validate_ct4_events`].
///
/// Uses `#[serde(deny_unknown_fields)]` per CT-4 zero-code / strict schema discipline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct RunLifecycleEvent {
    pub definition_id: String,
    pub run_id: String,
    pub generation: u64,
    pub event_type: LifecycleEventKind,
    pub status: RunStatus,
    pub outcome: String,
    pub terminal: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason_code: Option<ReasonCode>,
}

/// Top-level checked-in contract catalog (`schemas/flow-catalog.v1.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FlowCatalog {
    pub schema_version: u32,
    pub canonical_roles: Vec<String>,
    pub terminal_ends: Vec<String>,
    pub event_vocabulary: EventVocabulary,
    pub jobs: Vec<JobEntry>,
}

/// Unified event vocabulary metadata inside `schemas/flow-catalog.v1.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventVocabulary {
    pub schema_version: u32,
    pub required_envelope_fields: Vec<String>,
    pub optional_envelope_fields: Vec<String>,
    pub non_terminal_statuses: Vec<String>,
    pub reason_codes: Vec<String>,
    pub events: BTreeMap<String, EventSpec>,
    pub invariants: EventInvariants,
}

/// Specification of one lifecycle event type in the catalog.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventSpec {
    pub terminal: bool,
    pub status: String,
    pub requires_role: bool,
    pub increments_generation: bool,
}

/// Machine-checked event invariants declared by `event_vocabulary`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventInvariants {
    pub max_terminal_events_per_generation: u32,
    pub reopen_requires_prior_terminal: bool,
    pub reopen_increments_generation: bool,
    pub stage_started_requires_canonical_role: bool,
    pub paused_is_non_terminal: bool,
}

/// One engineering job in `schemas/flow-catalog.v1.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JobEntry {
    pub job_id: String,
    pub area: JobArea,
    pub title: String,
    pub local_id: Option<String>,
    pub lite_id: Option<String>,
    pub full_id: String,
    pub planned_tiers: Vec<Tier>,
    pub implemented_tiers: Vec<Tier>,
    pub reach: Vec<Reach>,
    pub pool: Pool,
    pub ai_roles_by_tier: AiRolesByTier,
}

/// AI-turn roles (canonical wire names) per tier for a single job.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AiRolesByTier {
    #[serde(default)]
    pub local: Vec<String>,
    #[serde(default)]
    pub lite: Vec<String>,
    #[serde(default)]
    pub full: Vec<String>,
}

impl AiRolesByTier {
    pub fn for_tier(&self, tier: Tier) -> &[String] {
        match tier {
            Tier::Local => &self.local,
            Tier::Lite => &self.lite,
            Tier::Full => &self.full,
        }
    }
}

/// Job counts per tier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TierCounts {
    pub local: usize,
    pub lite: usize,
    pub full: usize,
}

/// Structured contract violation reported by CT-1a, CT-1b, CT-2, or CT-4.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContractViolation {
    pub gate: &'static str,
    pub subject: String,
    pub message: String,
}

impl ContractViolation {
    fn new(gate: &'static str, subject: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            gate,
            subject: subject.into(),
            message: message.into(),
        }
    }
}

impl fmt::Display for ContractViolation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{}] {}: {}", self.gate, self.subject, self.message)
    }
}

/// Parses a flow catalog from JSON text.
pub fn parse_catalog(json: &str) -> std::result::Result<FlowCatalog, serde_json::Error> {
    serde_json::from_str(json)
}

/// Loads and parses the shipped `schemas/flow-catalog.v1.json`.
pub fn load_shipped() -> std::result::Result<FlowCatalog, serde_json::Error> {
    parse_catalog(SHIPPED_CATALOG_JSON)
}

impl FlowCatalog {
    /// Counts how many jobs are planned for each tier.
    pub fn planned_counts(&self) -> TierCounts {
        TierCounts {
            local: self
                .jobs
                .iter()
                .filter(|j| j.planned_tiers.contains(&Tier::Local))
                .count(),
            lite: self
                .jobs
                .iter()
                .filter(|j| j.planned_tiers.contains(&Tier::Lite))
                .count(),
            full: self
                .jobs
                .iter()
                .filter(|j| j.planned_tiers.contains(&Tier::Full))
                .count(),
        }
    }

    /// Counts how many jobs are marked implemented for each tier.
    pub fn implemented_counts(&self) -> TierCounts {
        TierCounts {
            local: self
                .jobs
                .iter()
                .filter(|j| j.implemented_tiers.contains(&Tier::Local))
                .count(),
            lite: self
                .jobs
                .iter()
                .filter(|j| j.implemented_tiers.contains(&Tier::Lite))
                .count(),
            full: self
                .jobs
                .iter()
                .filter(|j| j.implemented_tiers.contains(&Tier::Full))
                .count(),
        }
    }

    /// Finds a job by its `job_id`.
    pub fn job(&self, job_id: &str) -> Option<&JobEntry> {
        self.jobs.iter().find(|j| j.job_id == job_id)
    }

    /// Union of canonical AI-turn roles across all jobs **planned** for `tier`.
    pub fn planned_ai_roles_for_tier(&self, tier: Tier) -> BTreeSet<CanonicalRole> {
        self.jobs
            .iter()
            .filter(|j| j.planned_tiers.contains(&tier))
            .flat_map(|j| j.ai_roles_by_tier.for_tier(tier))
            .filter_map(|r| CanonicalRole::parse(r))
            .collect()
    }

    /// Union of canonical AI-turn roles across all jobs **implemented** for `tier`, ready for
    /// incremental `SettingsRoles(T) == Union(ai_roles_by_tier[T] for implemented(T))` checks.
    pub fn implemented_ai_roles_for_tier(&self, tier: Tier) -> BTreeSet<CanonicalRole> {
        self.jobs
            .iter()
            .filter(|j| j.implemented_tiers.contains(&tier))
            .flat_map(|j| j.ai_roles_by_tier.for_tier(tier))
            .filter_map(|r| CanonicalRole::parse(r))
            .collect()
    }
}

/// **CT-1a**: validates schema metadata, canonical role table, event vocabulary, ID uniqueness,
/// strict planned tier nesting (`Local ⊂ Lite ⊂ Full` and `local_count < lite_count < full_count`),
/// and canonical-only AI roles across all jobs.
pub fn validate_ct1a(catalog: &FlowCatalog) -> std::result::Result<(), Vec<ContractViolation>> {
    let mut violations = Vec::new();
    let gate = "CT-1a";

    if catalog.schema_version != EXPECTED_SCHEMA_VERSION {
        violations.push(ContractViolation::new(
            gate,
            "schema_version",
            format!(
                "expected schema_version {EXPECTED_SCHEMA_VERSION}, got {}",
                catalog.schema_version
            ),
        ));
    }

    // 1. Canonical roles list must match CanonicalRole::ALL exactly (15 unique roles, zero legacy).
    let expected_roles: BTreeSet<&str> = CanonicalRole::ALL.iter().map(|r| r.as_str()).collect();
    let mut seen_canonical = BTreeSet::new();
    for role in &catalog.canonical_roles {
        if !seen_canonical.insert(role.as_str()) {
            violations.push(ContractViolation::new(
                gate,
                "canonical_roles",
                format!("duplicate canonical role `{role}`"),
            ));
        }
        if CanonicalRole::parse(role).is_none() {
            let extra = if is_legacy(role) {
                " (legacy role is forbidden)"
            } else {
                ""
            };
            violations.push(ContractViolation::new(
                gate,
                "canonical_roles",
                format!("non-canonical role `{role}`{extra}"),
            ));
        }
    }
    for missing in expected_roles.difference(&seen_canonical) {
        violations.push(ContractViolation::new(
            gate,
            "canonical_roles",
            format!("missing canonical role `{missing}`"),
        ));
    }

    // 2. Terminal ends must match TerminalEnd::ALL exactly.
    let expected_ends: BTreeSet<&str> = TerminalEnd::ALL.iter().map(|e| e.as_str()).collect();
    let mut seen_ends = BTreeSet::new();
    for end in &catalog.terminal_ends {
        if !seen_ends.insert(end.as_str()) {
            violations.push(ContractViolation::new(
                gate,
                "terminal_ends",
                format!("duplicate terminal end `{end}`"),
            ));
        }
        if !expected_ends.contains(end.as_str()) {
            violations.push(ContractViolation::new(
                gate,
                "terminal_ends",
                format!("unexpected terminal end `{end}`"),
            ));
        }
    }
    for missing in expected_ends.difference(&seen_ends) {
        violations.push(ContractViolation::new(
            gate,
            "terminal_ends",
            format!("missing terminal end `{missing}`"),
        ));
    }

    // 3. Event vocabulary consistency.
    validate_event_vocabulary(&catalog.event_vocabulary, &mut violations);

    // 4. Job-level uniqueness, tier nesting, reach, and canonical role checks.
    let mut seen_job_ids = BTreeSet::new();
    let mut seen_local_ids = BTreeSet::new();
    let mut seen_lite_ids = BTreeSet::new();
    let mut seen_full_ids = BTreeSet::new();

    for job in &catalog.jobs {
        let subj = if job.job_id.trim().is_empty() {
            "<empty job_id>".to_owned()
        } else {
            job.job_id.clone()
        };

        if job.job_id.trim().is_empty() {
            violations.push(ContractViolation::new(
                gate,
                &subj,
                "job_id must be non-empty",
            ));
        } else if !seen_job_ids.insert(job.job_id.as_str()) {
            violations.push(ContractViolation::new(
                gate,
                &subj,
                format!("duplicate job_id `{}`", job.job_id),
            ));
        }

        if job.title.trim().is_empty() {
            violations.push(ContractViolation::new(
                gate,
                &subj,
                "title must be non-empty",
            ));
        }

        if job.reach.is_empty() {
            violations.push(ContractViolation::new(
                gate,
                &subj,
                "reach must list at least one reach code",
            ));
        } else {
            let mut seen_reach = BTreeSet::new();
            for r in &job.reach {
                if !seen_reach.insert(*r) {
                    violations.push(ContractViolation::new(
                        gate,
                        &subj,
                        format!("duplicate reach code `{r:?}`"),
                    ));
                }
            }
        }

        // Planned tier uniqueness and strict nesting: Local ⊂ Lite ⊂ Full.
        let mut planned_set = BTreeSet::new();
        for t in &job.planned_tiers {
            if !planned_set.insert(*t) {
                violations.push(ContractViolation::new(
                    gate,
                    &subj,
                    format!("duplicate planned tier `{}`", t.as_str()),
                ));
            }
        }
        let has_local = planned_set.contains(&Tier::Local);
        let has_lite = planned_set.contains(&Tier::Lite);
        let has_full = planned_set.contains(&Tier::Full);

        if !has_full {
            violations.push(ContractViolation::new(
                gate,
                &subj,
                "every job must be planned for `full`",
            ));
        }
        if has_local && (!has_lite || !has_full) {
            violations.push(ContractViolation::new(
                gate,
                &subj,
                "every Local job must also have planned Lite and Full counterparts",
            ));
        }
        if has_lite && !has_full {
            violations.push(ContractViolation::new(
                gate,
                &subj,
                "every Lite job must also have a planned Full counterpart",
            ));
        }

        // Tier IDs must match planned_tiers and be unique across jobs.
        match (&job.local_id, has_local) {
            (Some(id), true) => {
                if id.trim().is_empty() {
                    violations.push(ContractViolation::new(
                        gate,
                        &subj,
                        "local_id must be non-empty when present",
                    ));
                } else if !seen_local_ids.insert(id.as_str()) {
                    violations.push(ContractViolation::new(
                        gate,
                        &subj,
                        format!("duplicate local_id `{id}`"),
                    ));
                }
            }
            (None, true) => violations.push(ContractViolation::new(
                gate,
                &subj,
                "job planned for `local` must declare `local_id`",
            )),
            (Some(id), false) => violations.push(ContractViolation::new(
                gate,
                &subj,
                format!("job not planned for `local` must not set local_id `{id}`"),
            )),
            (None, false) => {}
        }

        match (&job.lite_id, has_lite) {
            (Some(id), true) => {
                if id.trim().is_empty() {
                    violations.push(ContractViolation::new(
                        gate,
                        &subj,
                        "lite_id must be non-empty when present",
                    ));
                } else if !seen_lite_ids.insert(id.as_str()) {
                    violations.push(ContractViolation::new(
                        gate,
                        &subj,
                        format!("duplicate lite_id `{id}`"),
                    ));
                }
            }
            (None, true) => violations.push(ContractViolation::new(
                gate,
                &subj,
                "job planned for `lite` must declare `lite_id`",
            )),
            (Some(id), false) => violations.push(ContractViolation::new(
                gate,
                &subj,
                format!("job not planned for `lite` must not set lite_id `{id}`"),
            )),
            (None, false) => {}
        }

        if job.full_id.trim().is_empty() {
            violations.push(ContractViolation::new(
                gate,
                &subj,
                "full_id must be non-empty",
            ));
        } else if !seen_full_ids.insert(job.full_id.as_str()) {
            violations.push(ContractViolation::new(
                gate,
                &subj,
                format!("duplicate full_id `{}`", job.full_id),
            ));
        }

        // Implemented tiers must be a duplicate-free subset of planned_tiers.
        let mut impl_set = BTreeSet::new();
        for t in &job.implemented_tiers {
            if !impl_set.insert(*t) {
                violations.push(ContractViolation::new(
                    gate,
                    &subj,
                    format!("duplicate implemented tier `{}`", t.as_str()),
                ));
            }
            if !planned_set.contains(t) {
                violations.push(ContractViolation::new(
                    gate,
                    &subj,
                    format!("implemented tier `{}` is not in planned_tiers", t.as_str()),
                ));
            }
        }

        // AI roles per tier: canonical only, no duplicates, empty for unplanned tiers.
        for tier in Tier::ALL {
            let roles = job.ai_roles_by_tier.for_tier(tier);
            if !planned_set.contains(&tier) && !roles.is_empty() {
                violations.push(ContractViolation::new(
                    gate,
                    &subj,
                    format!(
                        "unplanned tier `{}` must not declare AI roles ({roles:?})",
                        tier.as_str()
                    ),
                ));
            }
            let mut seen_roles = BTreeSet::new();
            for role in roles {
                if !seen_roles.insert(role.as_str()) {
                    violations.push(ContractViolation::new(
                        gate,
                        &subj,
                        format!("duplicate role `{role}` in tier `{}`", tier.as_str()),
                    ));
                }
                if CanonicalRole::parse(role).is_none() {
                    let kind = if is_legacy(role) {
                        "legacy role"
                    } else {
                        "unknown role"
                    };
                    violations.push(ContractViolation::new(
                        gate,
                        &subj,
                        format!(
                            "{kind} `{role}` in tier `{}` is not one of the 15 canonical roles",
                            tier.as_str()
                        ),
                    ));
                }
            }
        }
    }

    // 5. Strict tier-count growth: 0 < local_count < lite_count < full_count.
    let counts = catalog.planned_counts();
    if counts.local == 0 {
        violations.push(ContractViolation::new(
            gate,
            "tier_counts",
            "local_count must be > 0",
        ));
    }
    if !(counts.local < counts.lite && counts.lite < counts.full) {
        violations.push(ContractViolation::new(
            gate,
            "tier_counts",
            format!(
                "planned tier counts must satisfy local < lite < full, got {} / {} / {}",
                counts.local, counts.lite, counts.full
            ),
        ));
    }

    if violations.is_empty() {
        Ok(())
    } else {
        Err(violations)
    }
}

fn validate_event_vocabulary(vocab: &EventVocabulary, violations: &mut Vec<ContractViolation>) {
    let gate = "CT-1a";
    if vocab.schema_version != EXPECTED_SCHEMA_VERSION {
        violations.push(ContractViolation::new(
            gate,
            "event_vocabulary.schema_version",
            format!(
                "expected event_vocabulary.schema_version {EXPECTED_SCHEMA_VERSION}, got {}",
                vocab.schema_version
            ),
        ));
    }

    for required in [
        "definitionId",
        "runId",
        "generation",
        "status",
        "outcome",
        "terminal",
    ] {
        if !vocab.required_envelope_fields.iter().any(|f| f == required) {
            violations.push(ContractViolation::new(
                gate,
                "event_vocabulary.required_envelope_fields",
                format!("missing required envelope field `{required}`"),
            ));
        }
    }

    for kind in LifecycleEventKind::ALL {
        let name = kind.as_str();
        match vocab.events.get(name) {
            None => violations.push(ContractViolation::new(
                gate,
                "event_vocabulary.events",
                format!("missing canonical lifecycle event `{name}`"),
            )),
            Some(spec) => {
                if spec.terminal != kind.is_terminal() {
                    violations.push(ContractViolation::new(
                        gate,
                        format!("event_vocabulary.events.{name}"),
                        format!(
                            "expected terminal={}, got {}",
                            kind.is_terminal(),
                            spec.terminal
                        ),
                    ));
                }
                if spec.status != kind.expected_status().as_str() {
                    violations.push(ContractViolation::new(
                        gate,
                        format!("event_vocabulary.events.{name}"),
                        format!(
                            "expected status=`{}`, got `{}`",
                            kind.expected_status().as_str(),
                            spec.status
                        ),
                    ));
                }
                let expected_role = kind == LifecycleEventKind::StageStarted;
                if spec.requires_role != expected_role {
                    violations.push(ContractViolation::new(
                        gate,
                        format!("event_vocabulary.events.{name}"),
                        format!(
                            "expected requires_role={expected_role}, got {}",
                            spec.requires_role
                        ),
                    ));
                }
                let expected_inc = kind == LifecycleEventKind::RunReopened;
                if spec.increments_generation != expected_inc {
                    violations.push(ContractViolation::new(
                        gate,
                        format!("event_vocabulary.events.{name}"),
                        format!(
                            "expected increments_generation={expected_inc}, got {}",
                            spec.increments_generation
                        ),
                    ));
                }
            }
        }
    }

    if vocab.invariants.max_terminal_events_per_generation != 1 {
        violations.push(ContractViolation::new(
            gate,
            "event_vocabulary.invariants",
            "max_terminal_events_per_generation must be 1",
        ));
    }
    if !vocab.invariants.reopen_requires_prior_terminal
        || !vocab.invariants.reopen_increments_generation
        || !vocab.invariants.stage_started_requires_canonical_role
        || !vocab.invariants.paused_is_non_terminal
    {
        violations.push(ContractViolation::new(
            gate,
            "event_vocabulary.invariants",
            "all boolean CT-4 event invariants must be enabled",
        ));
    }
}

/// **CT-1b** (Local executable resolution): every job listing `"local"` in `implemented_tiers`
/// resolves to an actual executable definition in [`crate::engine::catalog`] and
/// [`crate::engine::definition`], and every definition in [`crate::engine::catalog`] is declared
/// as implemented for Local in the catalog.
pub fn validate_ct1b_local(
    catalog: &FlowCatalog,
) -> std::result::Result<(), Vec<ContractViolation>> {
    validate_ct1b_local_against(catalog, &engine::catalog(), |id| {
        engine::definition(id).is_some()
    })
}

/// Testable core of [`validate_ct1b_local`] against an explicit list of local definitions and a
/// definition resolver.
pub fn validate_ct1b_local_against(
    catalog: &FlowCatalog,
    local_definitions: &[WorkflowDefinition],
    resolves_definition: impl Fn(&str) -> bool,
) -> std::result::Result<(), Vec<ContractViolation>> {
    let mut violations = Vec::new();
    let gate = "CT-1b";
    let engine_ids: BTreeSet<&str> = local_definitions.iter().map(|d| d.id.as_str()).collect();
    let mut claimed_local_ids = BTreeSet::new();

    for job in &catalog.jobs {
        if job.implemented_tiers.contains(&Tier::Local) {
            match &job.local_id {
                None => violations.push(ContractViolation::new(
                    gate,
                    &job.job_id,
                    "job lists `local` in implemented_tiers but has no `local_id`",
                )),
                Some(local_id) => {
                    claimed_local_ids.insert(local_id.as_str());
                    if !engine_ids.contains(local_id.as_str()) && !resolves_definition(local_id) {
                        violations.push(ContractViolation::new(
                            gate,
                            &job.job_id,
                            format!(
                                "local_id `{local_id}` is marked implemented but does not resolve in engine::catalog() or engine::definition()"
                            ),
                        ));
                    }
                }
            }
        }
        if job.implemented_tiers.contains(&Tier::Lite) && job.lite_id.is_none() {
            violations.push(ContractViolation::new(
                gate,
                &job.job_id,
                "job lists `lite` in implemented_tiers but has no `lite_id`",
            ));
        }
        if job.implemented_tiers.contains(&Tier::Full) && job.full_id.trim().is_empty() {
            violations.push(ContractViolation::new(
                gate,
                &job.job_id,
                "job lists `full` in implemented_tiers but has empty `full_id`",
            ));
        }
    }

    for def_id in &engine_ids {
        if !claimed_local_ids.contains(def_id) {
            violations.push(ContractViolation::new(
                gate,
                *def_id,
                format!(
                    "executable engine::catalog() definition `{def_id}` is not marked implemented for `local` in flow-catalog.v1.json"
                ),
            ));
        }
    }

    if violations.is_empty() {
        Ok(())
    } else {
        Err(violations)
    }
}

/// **CT-2**: validates that every tier's derived AI roles (`Union(ai_roles_by_tier[T])`) are
/// subsets of the 15 canonical roles (zero legacy names), planned tier role sets nest
/// (`Local ⊆ Lite ⊆ Full == ALL_15`), and implemented tier role sets are subsets of their tier's
/// planned roles.
pub fn validate_ct2(catalog: &FlowCatalog) -> std::result::Result<(), Vec<ContractViolation>> {
    let mut violations = Vec::new();
    let gate = "CT-2";
    let all_canonical: BTreeSet<CanonicalRole> = CanonicalRole::ALL.into_iter().collect();

    for job in &catalog.jobs {
        for tier in Tier::ALL {
            for role in job.ai_roles_by_tier.for_tier(tier) {
                if CanonicalRole::parse(role).is_none() {
                    violations.push(ContractViolation::new(
                        gate,
                        &job.job_id,
                        format!(
                            "tier `{}` references non-canonical role `{role}`",
                            tier.as_str()
                        ),
                    ));
                }
            }
        }
    }

    let planned_local = catalog.planned_ai_roles_for_tier(Tier::Local);
    let planned_lite = catalog.planned_ai_roles_for_tier(Tier::Lite);
    let planned_full = catalog.planned_ai_roles_for_tier(Tier::Full);

    if !planned_local.is_subset(&planned_lite) {
        let extra: Vec<&str> = planned_local
            .difference(&planned_lite)
            .map(|r| r.as_str())
            .collect();
        violations.push(ContractViolation::new(
            gate,
            "planned_roles",
            format!("Local planned AI roles are not a subset of Lite: extra {extra:?}"),
        ));
    }
    if !planned_lite.is_subset(&planned_full) {
        let extra: Vec<&str> = planned_lite
            .difference(&planned_full)
            .map(|r| r.as_str())
            .collect();
        violations.push(ContractViolation::new(
            gate,
            "planned_roles",
            format!("Lite planned AI roles are not a subset of Full: extra {extra:?}"),
        ));
    }
    if planned_full != all_canonical {
        let missing: Vec<&str> = all_canonical
            .difference(&planned_full)
            .map(|r| r.as_str())
            .collect();
        violations.push(ContractViolation::new(
            gate,
            "planned_roles",
            format!(
                "Full planned AI roles do not cover all 15 canonical roles; missing {missing:?}"
            ),
        ));
    }

    for tier in Tier::ALL {
        let impl_roles = catalog.implemented_ai_roles_for_tier(tier);
        let planned_roles = catalog.planned_ai_roles_for_tier(tier);
        if !impl_roles.is_subset(&planned_roles) {
            let extra: Vec<&str> = impl_roles
                .difference(&planned_roles)
                .map(|r| r.as_str())
                .collect();
            violations.push(ContractViolation::new(
                gate,
                format!("implemented_roles.{}", tier.as_str()),
                format!(
                    "implemented AI roles for `{}` exceed planned roles: {extra:?}",
                    tier.as_str()
                ),
            ));
        }
    }

    if violations.is_empty() {
        Ok(())
    } else {
        Err(violations)
    }
}

/// Checks incremental **CT-2** exact equality:
/// `SettingsRoles(tier) == Union(ai_roles_by_tier[tier] for implemented(tier))`.
pub fn check_settings_roles_match(
    catalog: &FlowCatalog,
    tier: Tier,
    settings_roles: &[CanonicalRole],
) -> std::result::Result<(), Vec<ContractViolation>> {
    let expected = catalog.implemented_ai_roles_for_tier(tier);
    let actual: BTreeSet<CanonicalRole> = settings_roles.iter().copied().collect();
    let mut violations = Vec::new();
    let subject = format!("settings_roles.{}", tier.as_str());

    for unused in actual.difference(&expected) {
        violations.push(ContractViolation::new(
            "CT-2",
            &subject,
            format!(
                "role `{}` is shown in Settings for `{}` but not used by any implemented flow",
                unused.as_str(),
                tier.as_str()
            ),
        ));
    }
    for missing in expected.difference(&actual) {
        violations.push(ContractViolation::new(
            "CT-2",
            &subject,
            format!(
                "role `{}` is used by an implemented `{}` flow but missing from Settings",
                missing.as_str(),
                tier.as_str()
            ),
        ));
    }

    if violations.is_empty() {
        Ok(())
    } else {
        Err(violations)
    }
}

/// **CT-4**: validates unified terminal end & `RUN.REOPENED` generation invariants across an
/// ordered event stream (which may interleave multiple `run_id`s).
///
/// Enforced invariants:
/// * `definitionId` and `runId` are non-empty and distinct;
/// * `generation >= 1` and monotonic per `runId`;
/// * `terminal` matches the event kind (`paused` is `terminal: false`; terminal ends are `true`);
/// * `status` matches the event kind and `outcome` is non-empty;
/// * `STAGE.STARTED` carries a non-empty `stageId` and a non-empty canonical `role` (never legacy);
/// * `STAGE.COMPLETED` carries a non-empty `stageId` (and canonical `role` if present);
/// * `turnId`, when present, is non-empty;
/// * terminal ends, `RUN.PAUSED`, and `RUN.REOPENED` carry a closed `reasonCode`;
/// * at most **one** terminal event per `(run_id, generation)`;
/// * no event may continue an already-terminated `(run_id, generation)`;
/// * `RUN.REOPENED` requires a prior terminated generation `g` and emits `generation == g + 1`;
/// * generation advances only via `RUN.REOPENED`.
pub fn validate_ct4_events(
    events: &[RunLifecycleEvent],
) -> std::result::Result<(), Vec<ContractViolation>> {
    #[derive(Default)]
    struct RunState {
        current_generation: Option<u64>,
        terminated_generations: BTreeSet<u64>,
    }

    let mut violations = Vec::new();
    let gate = "CT-4";
    let mut runs: BTreeMap<&str, RunState> = BTreeMap::new();

    for (idx, ev) in events.iter().enumerate() {
        let subj = format!("event[{idx}] ({}:g{})", ev.run_id, ev.generation);

        if ev.definition_id.trim().is_empty() {
            violations.push(ContractViolation::new(
                gate,
                &subj,
                "definitionId must be non-empty",
            ));
        }
        if ev.run_id.trim().is_empty() {
            violations.push(ContractViolation::new(
                gate,
                &subj,
                "runId must be non-empty",
            ));
        }
        if !ev.definition_id.is_empty() && ev.definition_id == ev.run_id {
            violations.push(ContractViolation::new(
                gate,
                &subj,
                "definitionId and runId must be separate identifiers",
            ));
        }
        if ev.generation == 0 {
            violations.push(ContractViolation::new(
                gate,
                &subj,
                "generation must be >= 1",
            ));
        }
        if ev.terminal != ev.event_type.is_terminal() {
            violations.push(ContractViolation::new(
                gate,
                &subj,
                format!(
                    "event `{}` must have terminal={}, got {}",
                    ev.event_type.as_str(),
                    ev.event_type.is_terminal(),
                    ev.terminal
                ),
            ));
        }
        if ev.status != ev.event_type.expected_status() {
            violations.push(ContractViolation::new(
                gate,
                &subj,
                format!(
                    "event `{}` must have status `{}`, got `{}`",
                    ev.event_type.as_str(),
                    ev.event_type.expected_status().as_str(),
                    ev.status.as_str()
                ),
            ));
        }
        if ev.outcome.trim().is_empty() {
            violations.push(ContractViolation::new(
                gate,
                &subj,
                "outcome must be non-empty",
            ));
        }
        if let Some(turn_id) = &ev.turn_id {
            if turn_id.trim().is_empty() {
                violations.push(ContractViolation::new(
                    gate,
                    &subj,
                    "turnId, when present, must be non-empty",
                ));
            }
        }
        if ev.event_type.requires_reason_code() && ev.reason_code.is_none() {
            violations.push(ContractViolation::new(
                gate,
                &subj,
                format!(
                    "event `{}` must carry a closed reasonCode",
                    ev.event_type.as_str()
                ),
            ));
        }

        // Role and stageId rules.
        match ev.event_type {
            LifecycleEventKind::StageStarted => {
                if ev.stage_id.as_deref().is_none_or(|s| s.trim().is_empty()) {
                    violations.push(ContractViolation::new(
                        gate,
                        &subj,
                        "STAGE.STARTED must carry a non-empty stageId",
                    ));
                }
                match ev.role.as_deref() {
                    None => violations.push(ContractViolation::new(
                        gate,
                        &subj,
                        "STAGE.STARTED must carry a non-empty canonical role",
                    )),
                    Some(r) if r.trim().is_empty() => violations.push(ContractViolation::new(
                        gate,
                        &subj,
                        "STAGE.STARTED role must be non-empty",
                    )),
                    Some(r) if CanonicalRole::parse(r).is_none() => {
                        violations.push(ContractViolation::new(
                            gate,
                            &subj,
                            format!(
                                "STAGE.STARTED role `{r}` is not one of the 15 canonical roles"
                            ),
                        ));
                    }
                    Some(_) => {}
                }
            }
            LifecycleEventKind::StageCompleted => {
                if ev.stage_id.as_deref().is_none_or(|s| s.trim().is_empty()) {
                    violations.push(ContractViolation::new(
                        gate,
                        &subj,
                        "STAGE.COMPLETED must carry a non-empty stageId",
                    ));
                }
                if let Some(r) = ev.role.as_deref() {
                    if CanonicalRole::parse(r).is_none() {
                        violations.push(ContractViolation::new(
                            gate,
                            &subj,
                            format!(
                                "STAGE.COMPLETED role `{r}` is not one of the 15 canonical roles"
                            ),
                        ));
                    }
                }
            }
            _ => {
                if let Some(r) = ev.role.as_deref() {
                    if CanonicalRole::parse(r).is_none() {
                        violations.push(ContractViolation::new(
                            gate,
                            &subj,
                            format!("role `{r}` is not one of the 15 canonical roles"),
                        ));
                    }
                }
            }
        }

        // Per-run generation & terminal-end invariants.
        let state = runs.entry(ev.run_id.as_str()).or_default();
        match ev.event_type {
            LifecycleEventKind::RunReopened => match state.current_generation {
                None => violations.push(ContractViolation::new(
                    gate,
                    &subj,
                    "RUN.REOPENED requires a prior terminated generation",
                )),
                Some(prev) => {
                    if !state.terminated_generations.contains(&prev) {
                        violations.push(ContractViolation::new(
                            gate,
                            &subj,
                            format!(
                                "RUN.REOPENED cannot reopen generation {prev} before it has reached a terminal end"
                            ),
                        ));
                    }
                    if ev.generation != prev.saturating_add(1) {
                        violations.push(ContractViolation::new(
                            gate,
                            &subj,
                            format!(
                                "RUN.REOPENED must increment generation from {prev} to {}, got {}",
                                prev.saturating_add(1),
                                ev.generation
                            ),
                        ));
                    }
                }
            },
            _ => {
                if let Some(prev) = state.current_generation {
                    if ev.generation < prev {
                        violations.push(ContractViolation::new(
                            gate,
                            &subj,
                            format!("generation regressed from {prev} to {}", ev.generation),
                        ));
                    } else if ev.generation > prev {
                        violations.push(ContractViolation::new(
                            gate,
                            &subj,
                            format!(
                                "generation advanced from {prev} to {} without RUN.REOPENED",
                                ev.generation
                            ),
                        ));
                    }
                }

                if ev.event_type.is_terminal() {
                    if state.terminated_generations.contains(&ev.generation) {
                        violations.push(ContractViolation::new(
                            gate,
                            &subj,
                            format!(
                                "second terminal event `{}` on already-terminated ({}, g{})",
                                ev.event_type.as_str(),
                                ev.run_id,
                                ev.generation
                            ),
                        ));
                    } else {
                        state.terminated_generations.insert(ev.generation);
                    }
                } else if state.terminated_generations.contains(&ev.generation) {
                    violations.push(ContractViolation::new(
                        gate,
                        &subj,
                        format!(
                            "event `{}` emitted on already-terminated ({}, g{}) without RUN.REOPENED",
                            ev.event_type.as_str(),
                            ev.run_id,
                            ev.generation
                        ),
                    ));
                }
            }
        }

        if ev.generation >= 1 {
            state.current_generation = Some(
                state
                    .current_generation
                    .map_or(ev.generation, |g| g.max(ev.generation)),
            );
        }
    }

    if violations.is_empty() {
        Ok(())
    } else {
        Err(violations)
    }
}

/// Runs `CT-1a`, `CT-1b` (local), and `CT-2` together and returns all collected violations.
pub fn validate_all(catalog: &FlowCatalog) -> std::result::Result<(), Vec<ContractViolation>> {
    let mut violations = Vec::new();
    if let Err(mut v) = validate_ct1a(catalog) {
        violations.append(&mut v);
    }
    if let Err(mut v) = validate_ct1b_local(catalog) {
        violations.append(&mut v);
    }
    if let Err(mut v) = validate_ct2(catalog) {
        violations.append(&mut v);
    }
    if violations.is_empty() {
        Ok(())
    } else {
        Err(violations)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    #[test]
    fn shipped_catalog_parses_and_passes_all_catalog_contracts() {
        let catalog = load_shipped().expect("shipped flow-catalog.v1.json parses cleanly");
        assert_eq!(catalog.jobs.len(), 120);
        let counts = catalog.planned_counts();
        assert_eq!(
            counts,
            TierCounts {
                local: 17,
                lite: 40,
                full: 120
            }
        );
        assert_eq!(catalog.implemented_counts(), counts);
        validate_all(&catalog).expect("shipped catalog passes CT-1a, CT-1b, and CT-2");
    }
}
