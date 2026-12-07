//! The built-in environment access floor (5i part A).
//!
//! The person labels each target Tamma can reach (a connector account, an SSH host, a kube
//! context or a database) with an [`Environment`]. Labels live in Tamma's own state root, never
//! in a repository, so agents cannot change them. **Unlabeled targets are `prod`.**
//!
//! [`FLOOR`] is a const table of seven [`EnvAction`]s × five environments. The level an action
//! needs is `max(floor, existing rules)`: the floor only ever raises, so it is safe to enforce
//! everywhere. Part B will merge signed custom rules with the same [`Floor::max`].
//!
//! Wire alignment with the cloud `action_assignments` rows (Epic 43): higher = more human,
//! [`Floor::Human`] is `AlwaysHuman` (`101`), [`Floor::Never`] is `enabled = false`, and each
//! row carries an `environment` column ([`EnvAssignment`]).
//!
//! Not built yet (follow-ups): time-limited prod access, break-glass for real user data, and a
//! deploy flow that can lift `env.db.write` in prod from `never` to `human`.

mod command;
mod store;

pub use command::{classify_command, mentions_tool, Ambient, EnvHit, EnvTargetRef, Place};
pub use store::{
    discover_kube_contexts, discover_ssh_hosts, kube_current_context, labels_path, load_labels,
    save_labels, set_state_root, state_root, LABELS_FILE, MAX_TARGETS,
};

use serde::{Deserialize, Serialize};

use crate::decision::{ActionEntry, DecisionReason, ReasonCode, ALWAYS_HUMAN};

/// The level `ask` maps to: asks at the default dial (75), runs by itself at 85 and above.
pub const ASK_LEVEL: u8 = 85;

/// Where a target runs. Ordered from least to most sensitive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Environment {
    Local,
    Dev,
    Qa,
    Staging,
    Prod,
}

impl Environment {
    pub const ALL: [Environment; 5] = [
        Environment::Local,
        Environment::Dev,
        Environment::Qa,
        Environment::Staging,
        Environment::Prod,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Environment::Local => "local",
            Environment::Dev => "dev",
            Environment::Qa => "qa",
            Environment::Staging => "staging",
            Environment::Prod => "prod",
        }
    }

    const fn index(self) -> usize {
        self as usize
    }
}

/// The seven environment actions the floor governs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum EnvAction {
    /// Read logs, metrics or traces.
    ObserveRead,
    /// Open a shell on a server.
    Shell,
    /// Attach a debugger.
    DebugAttach,
    /// Read a database.
    DbRead,
    /// Write to a database or run a migration.
    DbWrite,
    /// See real user data.
    UserDataRead,
    /// Change hosting or configuration.
    ConfigChange,
}

impl EnvAction {
    pub const ALL: [EnvAction; 7] = [
        EnvAction::ObserveRead,
        EnvAction::Shell,
        EnvAction::DebugAttach,
        EnvAction::DbRead,
        EnvAction::DbWrite,
        EnvAction::UserDataRead,
        EnvAction::ConfigChange,
    ];

    /// Catalog action key (`effect:` namespace of the shipped Action Catalog).
    pub const fn action_key(self) -> &'static str {
        match self {
            EnvAction::ObserveRead => "effect:env.observe.read",
            EnvAction::Shell => "effect:env.shell",
            EnvAction::DebugAttach => "effect:env.debug.attach",
            EnvAction::DbRead => "effect:env.db.read",
            EnvAction::DbWrite => "effect:env.db.write",
            EnvAction::UserDataRead => "effect:env.userdata.read",
            EnvAction::ConfigChange => "effect:env.config.change",
        }
    }

    /// Plain label safe for the Activity view.
    pub const fn label(self) -> &'static str {
        match self {
            EnvAction::ObserveRead => "Read logs, metrics or traces",
            EnvAction::Shell => "Open a server shell",
            EnvAction::DebugAttach => "Attach a debugger",
            EnvAction::DbRead => "Read a database",
            EnvAction::DbWrite => "Change a database",
            EnvAction::UserDataRead => "See real user data",
            EnvAction::ConfigChange => "Change hosting or configuration",
        }
    }

    pub fn from_action_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|a| a.action_key() == key)
    }

    const fn index(self) -> usize {
        self as usize
    }
}

/// One floor outcome. Ordered from least to most human, so `max` merges.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Floor {
    /// No floor: the action's normal level and the dial apply as today.
    Auto,
    /// [`ASK_LEVEL`] (85).
    Ask,
    /// Always a person ([`ALWAYS_HUMAN`], 101).
    Human,
    /// Denied.
    Never,
}

impl Floor {
    /// Merges two floors: the more human one wins.
    pub fn max(self, other: Floor) -> Floor {
        std::cmp::max(self, other)
    }

    /// `min_autonomy` for an `action_assignments` row (`None` = no floor or disabled).
    pub const fn min_autonomy(self) -> Option<u8> {
        match self {
            Floor::Auto | Floor::Never => None,
            Floor::Ask => Some(ASK_LEVEL),
            Floor::Human => Some(ALWAYS_HUMAN),
        }
    }

    /// `enabled` for an `action_assignments` row (`Some(false)` = never).
    pub const fn enabled(self) -> Option<bool> {
        match self {
            Floor::Never => Some(false),
            _ => None,
        }
    }

    /// Raises an existing level (`None` = unknown, kept unknown). Never lowers it.
    pub fn raise(self, level: Option<u8>) -> Option<u8> {
        let level = level?;
        Some(match self {
            Floor::Auto => level,
            Floor::Ask => level.max(ASK_LEVEL),
            Floor::Human | Floor::Never => ALWAYS_HUMAN,
        })
    }

    /// The decision entry that carries this floor next to the action's own entry, or `None`
    /// for [`Floor::Auto`]. `Human` escalates at every dial; `Never` is refused outright.
    pub fn entry(self, action: EnvAction) -> Option<ActionEntry> {
        let (key, label) = (action.action_key(), action.label());
        match self {
            Floor::Auto => None,
            Floor::Ask => Some(ActionEntry::known(key, label, ASK_LEVEL)),
            Floor::Human => Some(ActionEntry::always_human(key, label)),
            Floor::Never => Some(
                ActionEntry::always_human(key, label)
                    .with_refused(true, Some(DecisionReason::new(ReasonCode::PolicyDisabled))),
            ),
        }
    }
}

/// What a profile (label) says about how Tamma reaches a target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Condition {
    /// The profile logs in with a read-only role.
    ReadOnlyRole,
    /// The profile's output is redacted (no secrets or user data in logs).
    Redacting,
    /// The action runs inside Tamma's deploy flow.
    DeployFlow,
}

/// One cell of the floor: `then` when the condition holds, `otherwise` when it does not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cell {
    pub otherwise: Floor,
    pub when: Option<(Condition, Floor)>,
}

const fn plain(f: Floor) -> Cell {
    Cell {
        otherwise: f,
        when: None,
    }
}

const fn when(c: Condition, then: Floor, otherwise: Floor) -> Cell {
    Cell {
        otherwise,
        when: Some((c, then)),
    }
}

use Condition::{DeployFlow, ReadOnlyRole, Redacting};
use Floor::{Ask, Auto, Human, Never};

/// The floor, by [`EnvAction`] then [`Environment`] (local, dev, qa, staging, prod).
///
/// `n/a` cells (user data outside staging and prod) are [`Floor::Auto`].
pub const FLOOR: [[Cell; 5]; 7] = [
    // read logs / metrics / traces
    [
        plain(Auto),
        plain(Auto),
        plain(Auto),
        plain(Auto),
        when(Redacting, Auto, Human),
    ],
    // server shell
    [
        plain(Auto),
        plain(Auto),
        plain(Ask),
        plain(Human),
        when(ReadOnlyRole, Human, Never),
    ],
    // attach debugger
    [
        plain(Auto),
        plain(Auto),
        plain(Ask),
        plain(Human),
        plain(Never),
    ],
    // read DB
    [
        plain(Auto),
        plain(Auto),
        plain(Auto),
        plain(Auto),
        when(ReadOnlyRole, Auto, Human),
    ],
    // write DB / migrate
    [
        plain(Auto),
        plain(Auto),
        plain(Auto),
        plain(Ask),
        when(DeployFlow, Human, Never),
    ],
    // see real user data (break-glass is not built, so prod is denied)
    [
        plain(Auto),
        plain(Auto),
        plain(Auto),
        plain(Human),
        plain(Never),
    ],
    // change hosting / config
    [
        plain(Auto),
        plain(Ask),
        plain(Ask),
        plain(Human),
        plain(Human),
    ],
];

/// The facts a cell's condition is checked against.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FloorContext {
    pub read_only_role: bool,
    pub redacting: bool,
    pub in_deploy_flow: bool,
}

impl FloorContext {
    fn holds(self, c: Condition) -> bool {
        match c {
            ReadOnlyRole => self.read_only_role,
            Redacting => self.redacting,
            DeployFlow => self.in_deploy_flow,
        }
    }
}

/// The floor for one action in one environment.
pub fn floor(action: EnvAction, env: Environment, ctx: FloorContext) -> Floor {
    let cell = FLOOR[action.index()][env.index()];
    match cell.when {
        Some((c, then)) if ctx.holds(c) => then,
        _ => cell.otherwise,
    }
}

/// One `action_assignments`-shaped row of the floor (Epic 43, plus `environment`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvAssignment {
    pub action_key: String,
    pub environment: Environment,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_autonomy: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

/// The unconditional floor as assignment rows (conditional cells use their `otherwise`).
pub fn floor_assignments() -> Vec<EnvAssignment> {
    let mut rows = Vec::new();
    for action in EnvAction::ALL {
        for env in Environment::ALL {
            let f = floor(action, env, FloorContext::default());
            if f != Floor::Auto {
                rows.push(EnvAssignment {
                    action_key: action.action_key().to_owned(),
                    environment: env,
                    min_autonomy: f.min_autonomy(),
                    enabled: f.enabled(),
                });
            }
        }
    }
    rows
}

/// Kinds of target the person can label.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TargetKind {
    Connector,
    Ssh,
    Kube,
    Db,
}

/// One labeled target with its profile flags.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvLabel {
    pub kind: TargetKind,
    pub name: String,
    pub environment: Environment,
    #[serde(default)]
    pub read_only_role: bool,
    #[serde(default)]
    pub redacting: bool,
}

/// Every label the person set.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvLabels {
    #[serde(default)]
    pub targets: Vec<EnvLabel>,
}

impl EnvLabels {
    /// The label for a target, if any.
    pub fn get(&self, kind: TargetKind, name: &str) -> Option<&EnvLabel> {
        self.targets
            .iter()
            .find(|l| l.kind == kind && l.name.eq_ignore_ascii_case(name))
    }

    /// Environment and profile facts for a target. Unlabeled (or unknown) = prod.
    pub fn resolve(&self, kind: TargetKind, name: Option<&str>) -> (Environment, FloorContext) {
        match name.and_then(|n| self.get(kind, n)) {
            Some(l) => (
                l.environment,
                FloorContext {
                    read_only_role: l.read_only_role,
                    redacting: l.redacting,
                    in_deploy_flow: false,
                },
            ),
            None => (Environment::Prod, FloorContext::default()),
        }
    }
}

/// The floor for a shell command against these labels: the highest floor among the targets
/// it reaches, with the action that set it. `None` when the command names no v1 tool.
pub fn command_floor(
    command: &str,
    place: Place<'_>,
    ambient: &Ambient,
    labels: &EnvLabels,
) -> Option<(EnvAction, Floor)> {
    hits_floor(command::classify_with(command, place, ambient), labels)
}

/// [`command_floor`] against the person's saved labels and this process's environment. The
/// labels file is read only when the command names a v1 tool.
pub fn live_command_floor(command: &str, place: Place<'_>) -> Option<(EnvAction, Floor)> {
    let hits = classify_command(command, place);
    if hits.is_empty() {
        return None;
    }
    let labels = labels_path().map(|p| load_labels(&p)).unwrap_or_default();
    hits_floor(hits, &labels)
}

fn hits_floor(hits: Vec<EnvHit>, labels: &EnvLabels) -> Option<(EnvAction, Floor)> {
    hits.into_iter()
        .map(|hit| {
            let floor = if hit.target.local {
                floor(hit.action, Environment::Local, FloorContext::default())
            } else if hit.target.name.is_none() {
                // In scope but not positively identified (not an allowlisted form, or no
                // target): always a person, who can still allow it.
                Floor::Human
            } else {
                let (env, ctx) = labels.resolve(hit.target.kind, hit.target.name.as_deref());
                floor(hit.action, env, ctx)
            };
            (hit.action, floor)
        })
        .max_by_key(|(_, f)| *f)
}

/// The floor for a connector effect on one account. Only the seven environment actions are
/// governed; every other connector effect (pull requests, issues, checks, messages) keeps
/// today's rules.
pub fn connector_floor(action_key: &str, account_id: &str, labels: &EnvLabels) -> Floor {
    let Some(action) = EnvAction::from_action_key(action_key) else {
        return Floor::Auto;
    };
    let (env, ctx) = labels.resolve(TargetKind::Connector, Some(account_id));
    floor(action, env, ctx)
}

/// [`connector_floor`] against the person's saved labels (read only for environment actions).
pub fn live_connector_floor(action_key: &str, account_id: &str) -> Floor {
    if EnvAction::from_action_key(action_key).is_none() {
        return Floor::Auto;
    }
    let labels = labels_path().map(|p| load_labels(&p)).unwrap_or_default();
    connector_floor(action_key, account_id, &labels)
}

#[cfg(test)]
mod tests;
